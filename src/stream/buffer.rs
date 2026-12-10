//! 管理按字节位置索引的分块缓存，为同步读取提供数据，并在缓存不足时唤醒预取任务。

use super::{
    CHUNK_SIZE, FORWARD_SKIP_REUSE, MAX_CACHED_CHUNKS, READAHEAD_HIGH, READAHEAD_LOW, SharedStream,
    StreamAbort, StreamState, cancelled_error, failed_error,
};
use gtk::{gio, glib};
use std::collections::HashMap;
use std::time::Duration;

impl StreamState {
    pub(super) fn new(total_len: Option<u64>, worker_in_flight: Option<u64>) -> Self {
        Self {
            total_len,
            pos: 0,
            closed: false,
            chunks: HashMap::new(),
            urgent_pos: None,
            urgent_epoch: 0,
            worker_in_flight,
            range_supported: true,
            worker_sleeping: false,
            buffered_until: 0,
            terminal_error: None,
        }
    }

    pub(super) fn has_byte_at(&self, pos: u64) -> bool {
        let chunk_idx = pos / CHUNK_SIZE;
        let offset = (pos % CHUNK_SIZE) as usize;
        self.chunks
            .get(&chunk_idx)
            .is_some_and(|chunk| offset < chunk.len())
    }

    fn read_cached(&mut self, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let chunk_idx = self.pos / CHUNK_SIZE;
        let offset = (self.pos % CHUNK_SIZE) as usize;
        let Some(chunk) = self.chunks.get(&chunk_idx) else {
            return 0;
        };
        if offset >= chunk.len() {
            return 0;
        }
        let slice = &chunk[offset..];
        let n = out.len().min(slice.len());
        out[..n].copy_from_slice(&slice[..n]);
        self.pos += n as u64;
        n
    }

    fn insert_chunk(&mut self, idx: u64, data: Vec<u8>, anchor_chunk: u64) {
        self.chunks.insert(idx, data);
        let last_idx = self.total_len.map(|t| t.saturating_sub(1) / CHUNK_SIZE);
        let window_end = anchor_chunk.saturating_add(READAHEAD_HIGH / CHUNK_SIZE);
        // 优先淘汰预读窗口外最远的块，尽量保留首尾块，供解码器反复探测文件信息。
        while self.chunks.len() > MAX_CACHED_CHUNKS {
            let victim = self
                .chunks
                .keys()
                .copied()
                .filter(|&k| {
                    k != idx
                        && k != 0
                        && Some(k) != last_idx
                        && (k < anchor_chunk || k > window_end)
                })
                .max_by_key(|&k| k.abs_diff(anchor_chunk))
                .or_else(|| {
                    self.chunks
                        .keys()
                        .copied()
                        .filter(|&k| k != idx && k != 0 && Some(k) != last_idx)
                        .max_by_key(|&k| k.abs_diff(anchor_chunk))
                })
                .or_else(|| self.chunks.keys().copied().find(|&k| k != idx));
            if let Some(k) = victim {
                self.chunks.remove(&k);
            } else {
                break;
            }
        }
    }

    pub(super) fn store_bytes(&mut self, mut offset: u64, mut data: &[u8], anchor_chunk: u64) {
        while !data.is_empty() {
            let chunk_idx = offset / CHUNK_SIZE;
            let offset_in_chunk = (offset % CHUNK_SIZE) as usize;
            let avail = (CHUNK_SIZE as usize) - offset_in_chunk;
            let take = data.len().min(avail);
            let piece = &data[..take];

            if let Some(existing) = self.chunks.get_mut(&chunk_idx) {
                if offset_in_chunk <= existing.len() {
                    let already = existing.len() - offset_in_chunk;
                    if piece.len() > already {
                        existing.extend_from_slice(&piece[already..]);
                    }
                }
            } else if offset_in_chunk == 0 {
                self.insert_chunk(chunk_idx, piece.to_vec(), anchor_chunk);
            }

            offset += take as u64;
            data = &data[take..];
        }
    }

    pub(super) fn next_missing_offset(&self, from: u64, limit: u64) -> Option<u64> {
        let end_limit = self.total_len.map_or(limit, |t| limit.min(t));
        if from >= end_limit {
            return None;
        }
        let mut chunk_idx = from / CHUNK_SIZE;
        let end_chunk = (end_limit - 1) / CHUNK_SIZE;
        while chunk_idx <= end_chunk {
            let chunk_start = chunk_idx * CHUNK_SIZE;
            let expected_end = end_limit.min(chunk_start + CHUNK_SIZE);
            let expected_len = (expected_end - chunk_start) as usize;
            match self.chunks.get(&chunk_idx) {
                Some(buf) if buf.len() >= expected_len => {
                    chunk_idx += 1;
                }
                Some(buf) => {
                    return Some(chunk_start + buf.len() as u64);
                }
                None => {
                    return Some(chunk_start);
                }
            }
        }
        None
    }

    fn should_wake_for_readahead(&self) -> bool {
        self.worker_sleeping
            && self.buffered_until != u64::MAX
            && self.pos.saturating_add(READAHEAD_LOW) >= self.buffered_until
    }
}

pub(super) fn read_from_shared(
    shared: &SharedStream,
    cancel: &StreamAbort,
    buffer: &mut [u8],
    cancellable: Option<&gio::Cancellable>,
) -> Result<usize, glib::Error> {
    if buffer.is_empty() {
        return Ok(0);
    }
    if cancel.is_cancelled(cancellable) {
        return Err(cancelled_error());
    }

    let mut guard = shared
        .state
        .lock()
        .map_err(|_| failed_error("audio stream lock poisoned"))?;

    loop {
        if cancel.is_cancelled(cancellable) || guard.closed {
            return Err(cancelled_error());
        }
        if let Some(total) = guard.total_len
            && guard.pos >= total
        {
            return Ok(0);
        }

        let cached = guard.read_cached(buffer);
        if cached > 0 {
            if guard.should_wake_for_readahead() {
                guard.worker_sleeping = false;
                shared.worker_wake.notify_one();
            }
            return Ok(cached);
        }

        if let Some(ref err) = guard.terminal_error {
            return Err(failed_error(err));
        }

        let pos = guard.pos;
        // 当前连接能顺序读到目标时复用它。同一位置的重复等待不能反复打断正在建立的连接。
        let already_requested = guard.urgent_pos == Some(pos);
        guard.urgent_pos = Some(pos);
        let covered = guard
            .worker_in_flight
            .is_some_and(|c| c <= pos && (pos - c <= FORWARD_SKIP_REUSE || !guard.range_supported));
        if !covered && !already_requested {
            guard.urgent_epoch = guard.urgent_epoch.wrapping_add(1);
            shared.retarget.notify_one();
        }
        let should_wake = guard.worker_sleeping
            || guard.worker_in_flight.is_none()
            || (!covered && !already_requested);
        if should_wake {
            guard.worker_sleeping = false;
            shared.worker_wake.notify_one();
        }

        // 定时醒来检查 GIO 取消状态。等待超时只会重新检查条件，不代表 HTTP 请求超时。
        let (next_guard, _) = shared
            .data_ready
            .wait_timeout(guard, Duration::from_millis(25))
            .map_err(|_| failed_error("audio stream lock poisoned"))?;
        guard = next_guard;
    }
}

pub(super) fn wake_worker_if_needed(state: &mut StreamState, shared: &SharedStream) {
    let needs_wake = if state.worker_sleeping {
        state
            .next_missing_offset(state.pos, state.pos.saturating_add(READAHEAD_HIGH))
            .is_some()
    } else {
        !state.has_byte_at(state.pos)
    };
    if needs_wake {
        state.worker_sleeping = false;
        state.buffered_until = 0;
        shared.worker_wake.notify_one();
    }
}
