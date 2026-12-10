use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gtk::{
    gio::{self, prelude::*, subclass::prelude::*},
    glib,
};
use reqwest::StatusCode;

const CHUNK_SIZE: u64 = 65_536;
const MAX_CACHED_CHUNKS: usize = 1024;
const READAHEAD_HIGH: u64 = 16 * 1024 * 1024;
const READAHEAD_LOW: u64 = 8 * 1024 * 1024;
const FORWARD_SKIP_REUSE: u64 = 256 * 1024;
const MAX_CONSECUTIVE_RETRIES: u32 = 5;
const RETRY_BACKOFFS_MS: [u64; 5] = [150, 400, 800, 1500, 2500];
const PROGRESS_RESET_BYTES: u64 = 16 * 1024;

pub type UrlRefresher =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync>;

struct ActiveResponse {
    next_offset: u64,
    response: reqwest::Response,
    bytes_received: u64,
}

#[derive(Default)]
struct StreamState {
    total_len: Option<u64>,
    pos: u64,
    closed: bool,
    chunks: HashMap<u64, Vec<u8>>,
    urgent_pos: Option<u64>,
    urgent_epoch: u64,
    worker_in_flight: Option<u64>,
    range_supported: bool,
    worker_sleeping: bool,
    buffered_until: u64,
    terminal_error: Option<String>,
}

impl StreamState {
    fn new(total_len: Option<u64>, worker_in_flight: Option<u64>) -> Self {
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

    fn has_byte_at(&self, pos: u64) -> bool {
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

    fn store_bytes(&mut self, mut offset: u64, mut data: &[u8], anchor_chunk: u64) {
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

    fn next_missing_offset(&self, from: u64, limit: u64) -> Option<u64> {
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

struct SharedStream {
    state: Mutex<StreamState>,
    data_ready: Arc<Condvar>,
    worker_wake: tokio::sync::Notify,
    retarget: tokio::sync::Notify,
    cancel: StreamAbort,
}

impl SharedStream {
    fn new(total_len: Option<u64>, worker_in_flight: Option<u64>, cancel: StreamAbort) -> Self {
        let data_ready = cancel.condvar.clone();
        Self {
            state: Mutex::new(StreamState::new(total_len, worker_in_flight)),
            data_ready,
            worker_wake: tokio::sync::Notify::new(),
            retarget: tokio::sync::Notify::new(),
            cancel,
        }
    }

    fn abort(&self) {
        self.cancel.trigger();
        self.worker_wake.notify_one();
        self.retarget.notify_one();
        self.data_ready.notify_all();
    }
}

pub fn parse_content_range(header: &str) -> Option<(u64, Option<u64>)> {
    let rest = header.trim();
    let (unit, spec) = rest.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = spec.trim().split_once('/')?;
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if start > end {
        return None;
    }
    let total = match total_part.trim() {
        "*" => None,
        s => {
            let t: u64 = s.parse().ok()?;
            if end >= t {
                return None;
            }
            Some(t)
        }
    };
    Some((start, total))
}

fn parse_unsatisfied_range_total(header: &str) -> Option<u64> {
    let rest = header.trim();
    let (unit, spec) = rest.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = spec.trim().split_once('/')?;
    if range_part.trim() != "*" {
        return None;
    }
    total_part.trim().parse().ok()
}

fn cancelled_error() -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::Cancelled, "audio stream cancelled")
}

fn failed_error(msg: &str) -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::Failed, msg)
}

#[derive(Clone, Default)]
struct StreamAbort {
    aborted: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    condvar: Arc<Condvar>,
}

impl StreamAbort {
    fn trigger(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        self.condvar.notify_all();
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    fn is_cancelled(&self, cancellable: Option<&gio::Cancellable>) -> bool {
        self.is_aborted() || cancellable.is_some_and(|c| c.is_cancelled())
    }
}

enum WaitOutcome<T> {
    Ready(T),
    Cancelled,
    Retargeted,
}

async fn race_cancel_retarget<C, R, F, T>(
    cancel_fut: &mut C,
    retarget_fut: &mut R,
    fut: F,
) -> WaitOutcome<T>
where
    C: Future<Output = ()> + Unpin,
    R: Future<Output = ()> + Unpin,
    F: Future<Output = T>,
{
    tokio::pin!(fut);
    tokio::select! {
        biased;
        _ = cancel_fut => WaitOutcome::Cancelled,
        _ = retarget_fut => WaitOutcome::Retargeted,
        res = &mut fut => WaitOutcome::Ready(res),
    }
}

enum OpenResult {
    Active(ActiveResponse),
    ReachedEnd,
    Cancelled,
    Retargeted,
    Retryable(String),
    Fatal(String),
}

struct WorkerFetcher {
    http: reqwest::Client,
    url: String,
    url_refresher: Option<UrlRefresher>,
    refreshed_for_streak: bool,
}

async fn open_range_response_worker<C, R>(
    fetcher: &mut WorkerFetcher,
    target: u64,
    shared: &SharedStream,
    cancel_fut: &mut C,
    retarget_fut: &mut R,
) -> OpenResult
where
    C: Future<Output = ()> + Unpin,
    R: Future<Output = ()> + Unpin,
{
    loop {
        let req = fetcher
            .http
            .get(fetcher.url.as_str())
            .header(reqwest::header::RANGE, format!("bytes={target}-"))
            .send();

        let resp = match race_cancel_retarget(cancel_fut, retarget_fut, req).await {
            WaitOutcome::Cancelled => return OpenResult::Cancelled,
            WaitOutcome::Retargeted => return OpenResult::Retargeted,
            WaitOutcome::Ready(Ok(resp)) => resp,
            WaitOutcome::Ready(Err(_)) => {
                return OpenResult::Retryable("HTTP range request failed".into());
            }
        };

        let status = resp.status();
        if status == StatusCode::PARTIAL_CONTENT {
            let (start, range_total) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .unwrap_or((target, None));
            let mut state = match shared.state.lock() {
                Ok(g) => g,
                Err(_) => return OpenResult::Fatal("audio stream lock poisoned".into()),
            };
            if let (Some(existing), Some(rt)) = (state.total_len, range_total)
                && existing != rt
            {
                return OpenResult::Fatal("HTTP server returned mismatched total length".into());
            }
            if start > target {
                return OpenResult::Fatal(
                    "HTTP server returned range past requested offset".into(),
                );
            }
            if state.total_len.is_none() {
                state.total_len = range_total;
            }
            state.worker_in_flight = Some(start);
            return OpenResult::Active(ActiveResponse {
                next_offset: start,
                response: resp,
                bytes_received: 0,
            });
        } else if status == StatusCode::OK {
            let content_len = resp.content_length();
            let mut state = match shared.state.lock() {
                Ok(g) => g,
                Err(_) => return OpenResult::Fatal("audio stream lock poisoned".into()),
            };
            if target > 0 {
                state.range_supported = false;
            }
            if state.total_len.is_none() {
                state.total_len = content_len;
            }
            state.worker_in_flight = Some(0);
            return OpenResult::Active(ActiveResponse {
                next_offset: 0,
                response: resp,
                bytes_received: 0,
            });
        } else if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let parsed_total = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_unsatisfied_range_total);
            let mut state = match shared.state.lock() {
                Ok(g) => g,
                Err(_) => return OpenResult::Fatal("audio stream lock poisoned".into()),
            };
            if state.total_len.is_none() && parsed_total.is_some() {
                state.total_len = parsed_total;
            }
            if state.total_len.is_some_and(|t| target >= t) {
                shared.data_ready.notify_all();
                return OpenResult::ReachedEnd;
            }
            return OpenResult::Fatal("HTTP range not satisfiable".into());
        } else if matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::GONE
        ) {
            if let Some(refresher) = &fetcher.url_refresher
                && !fetcher.refreshed_for_streak
            {
                fetcher.refreshed_for_streak = true;
                match race_cancel_retarget(cancel_fut, retarget_fut, (refresher)()).await {
                    WaitOutcome::Cancelled => return OpenResult::Cancelled,
                    WaitOutcome::Retargeted => return OpenResult::Retargeted,
                    WaitOutcome::Ready(Ok(new_url)) => {
                        fetcher.url = new_url;
                        continue;
                    }
                    WaitOutcome::Ready(Err(msg)) => {
                        return OpenResult::Retryable(msg);
                    }
                }
            }
            return OpenResult::Fatal("HTTP audio request returned error status".into());
        } else if matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        ) || status.is_server_error()
        {
            return OpenResult::Retryable("HTTP audio server temporarily unavailable".into());
        } else {
            return OpenResult::Fatal("HTTP audio request returned error status".into());
        }
    }
}

enum BackoffOutcome {
    Retry,
    Cancelled,
    Retargeted,
    Exhausted,
}

async fn backoff_or_fail<C, R>(
    consecutive_failures: &mut u32,
    msg: String,
    shared: &SharedStream,
    cancel_fut: &mut C,
    retarget_fut: &mut R,
) -> BackoffOutcome
where
    C: Future<Output = ()> + Unpin,
    R: Future<Output = ()> + Unpin,
{
    *consecutive_failures += 1;
    if *consecutive_failures > MAX_CONSECUTIVE_RETRIES {
        set_terminal_error(shared, msg);
        return BackoffOutcome::Exhausted;
    }
    let idx = (*consecutive_failures as usize)
        .saturating_sub(1)
        .min(RETRY_BACKOFFS_MS.len() - 1);
    let delay = Duration::from_millis(RETRY_BACKOFFS_MS[idx]);
    match race_cancel_retarget(cancel_fut, retarget_fut, tokio::time::sleep(delay)).await {
        WaitOutcome::Cancelled => BackoffOutcome::Cancelled,
        WaitOutcome::Retargeted => BackoffOutcome::Retargeted,
        WaitOutcome::Ready(()) => BackoffOutcome::Retry,
    }
}

fn set_terminal_error(shared: &SharedStream, msg: String) {
    if let Ok(mut state) = shared.state.lock() {
        state.worker_in_flight = None;
        state.terminal_error = Some(msg);
    }
    shared.data_ready.notify_all();
}

fn spawn_prefetch_worker(
    runtime: &tokio::runtime::Handle,
    http: reqwest::Client,
    url: String,
    url_refresher: Option<UrlRefresher>,
    initial_active: ActiveResponse,
    shared: Arc<SharedStream>,
) {
    runtime.spawn(async move {
        let mut fetcher = WorkerFetcher {
            http,
            url,
            url_refresher,
            refreshed_for_streak: false,
        };
        let mut active: Option<ActiveResponse> = Some(initial_active);
        let mut consecutive_failures: u32 = 0;

        loop {
            let cancel_fut = shared.cancel.notify.notified();
            tokio::pin!(cancel_fut);
            cancel_fut.as_mut().enable();

            let wake_fut = shared.worker_wake.notified();
            tokio::pin!(wake_fut);
            wake_fut.as_mut().enable();

            if shared.cancel.is_aborted() {
                break;
            }

            let target_info = {
                let Ok(mut state) = shared.state.lock() else {
                    break;
                };
                if state.closed {
                    break;
                }
                let handled_epoch = state.urgent_epoch;
                let play_pos = state.pos;
                let total_len = state.total_len;
                if let Some(u) = state.urgent_pos
                    && (state.has_byte_at(u) || total_len.is_some_and(|t| u >= t))
                {
                    state.urgent_pos = None;
                }
                let base = state.urgent_pos.unwrap_or(play_pos);
                let limit = base.saturating_add(READAHEAD_HIGH);
                match state.next_missing_offset(base, limit) {
                    None => {
                        active = None;
                        state.worker_in_flight = None;
                        state.worker_sleeping = true;
                        state.buffered_until = if total_len
                            .is_some_and(|t| state.next_missing_offset(0, t).is_none())
                        {
                            u64::MAX
                        } else {
                            limit
                        };
                        None
                    }
                    Some(target) => {
                        state.worker_sleeping = false;
                        let can_reuse = active.as_ref().is_some_and(|a| {
                            a.next_offset <= target
                                && (target - a.next_offset <= FORWARD_SKIP_REUSE
                                    || !state.range_supported)
                        });
                        if let Some(a) = active.as_ref().filter(|_| can_reuse) {
                            state.worker_in_flight = Some(a.next_offset);
                        } else {
                            active = None;
                            state.worker_in_flight = Some(target);
                        }
                        Some((target, handled_epoch))
                    }
                }
            };

            let Some((target, handled_epoch)) = target_info else {
                tokio::select! {
                    biased;
                    _ = &mut cancel_fut => break,
                    _ = &mut wake_fut => continue,
                }
            };

            let retarget_fut = shared.retarget.notified();
            tokio::pin!(retarget_fut);
            retarget_fut.as_mut().enable();

            let epoch_changed = shared
                .state
                .lock()
                .map_or(true, |s| s.closed || s.urgent_epoch != handled_epoch);
            if epoch_changed {
                continue;
            }

            if active.is_none() {
                match open_range_response_worker(
                    &mut fetcher,
                    target,
                    &shared,
                    &mut cancel_fut,
                    &mut retarget_fut,
                )
                .await
                {
                    OpenResult::Active(resp) => {
                        active = Some(resp);
                    }
                    OpenResult::ReachedEnd => {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                        continue;
                    }
                    OpenResult::Cancelled => break,
                    OpenResult::Retargeted => continue,
                    OpenResult::Retryable(msg) => {
                        match backoff_or_fail(
                            &mut consecutive_failures,
                            msg,
                            &shared,
                            &mut cancel_fut,
                            &mut retarget_fut,
                        )
                        .await
                        {
                            BackoffOutcome::Retry | BackoffOutcome::Retargeted => continue,
                            BackoffOutcome::Cancelled | BackoffOutcome::Exhausted => break,
                        }
                    }
                    OpenResult::Fatal(msg) => {
                        set_terminal_error(&shared, msg);
                        break;
                    }
                }
            }

            let Some(resp_state) = active.as_mut() else {
                continue;
            };
            let chunk_res =
                race_cancel_retarget(&mut cancel_fut, &mut retarget_fut, resp_state.response.chunk())
                    .await;

            match chunk_res {
                WaitOutcome::Cancelled => break,
                WaitOutcome::Retargeted => continue,
                WaitOutcome::Ready(Ok(Some(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let start = resp_state.next_offset;
                    let end = start + bytes.len() as u64;
                    resp_state.next_offset = end;
                    resp_state.bytes_received = resp_state
                        .bytes_received
                        .saturating_add(bytes.len() as u64);
                    if resp_state.bytes_received >= PROGRESS_RESET_BYTES {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                    }

                    if let Ok(mut state) = shared.state.lock() {
                        let anchor_chunk = state.pos / CHUNK_SIZE;
                        state.store_bytes(start, &bytes, anchor_chunk);
                        state.worker_in_flight = Some(end);
                        if let Some(u) = state.urgent_pos
                            && (state.has_byte_at(u)
                                || state.total_len.is_some_and(|t| u >= t))
                        {
                            state.urgent_pos = None;
                        }
                    }
                    shared.data_ready.notify_all();
                }
                WaitOutcome::Ready(Ok(None)) => {
                    let finished = active.take().expect("active response just polled");
                    let end = finished.next_offset;
                    let made_progress = finished.bytes_received >= PROGRESS_RESET_BYTES;
                    let premature = {
                        let Ok(mut state) = shared.state.lock() else {
                            break;
                        };
                        state.worker_in_flight = Some(end);
                        if state.total_len.is_none() {
                            state.total_len = Some(end);
                            false
                        } else {
                            state.total_len.is_some_and(|t| end < t)
                        }
                    };
                    shared.data_ready.notify_all();

                    if !premature {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                        continue;
                    }
                    if made_progress {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                        continue;
                    }
                    match backoff_or_fail(
                        &mut consecutive_failures,
                        "HTTP audio stream ended prematurely".into(),
                        &shared,
                        &mut cancel_fut,
                        &mut retarget_fut,
                    )
                    .await
                    {
                        BackoffOutcome::Retry | BackoffOutcome::Retargeted => continue,
                        BackoffOutcome::Cancelled | BackoffOutcome::Exhausted => break,
                    }
                }
                WaitOutcome::Ready(Err(_)) => {
                    let failed = active.take().expect("active response just polled");
                    if failed.bytes_received >= PROGRESS_RESET_BYTES {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                    }
                    if let Ok(mut state) = shared.state.lock() {
                        state.worker_in_flight = Some(failed.next_offset);
                    }
                    match backoff_or_fail(
                        &mut consecutive_failures,
                        "HTTP audio chunk read failed".into(),
                        &shared,
                        &mut cancel_fut,
                        &mut retarget_fut,
                    )
                    .await
                    {
                        BackoffOutcome::Retry | BackoffOutcome::Retargeted => continue,
                        BackoffOutcome::Cancelled | BackoffOutcome::Exhausted => break,
                    }
                }
            }
        }
    });
}

fn read_from_shared(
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
        let already_requested = guard.urgent_pos == Some(pos);
        guard.urgent_pos = Some(pos);
        let covered = guard.worker_in_flight.is_some_and(|c| {
            c <= pos && (pos - c <= FORWARD_SKIP_REUSE || !guard.range_supported)
        });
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

        let (next_guard, _) = shared
            .data_ready
            .wait_timeout(guard, Duration::from_millis(25))
            .map_err(|_| failed_error("audio stream lock poisoned"))?;
        guard = next_guard;
    }
}

fn wake_worker_if_needed(state: &mut StreamState, shared: &SharedStream) {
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

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HttpAudioStream {
        pub(super) cancel: StreamAbort,
        pub(super) shared: Mutex<Option<Arc<SharedStream>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HttpAudioStream {
        const NAME: &'static str = "EchoHttpAudioStream";
        type Type = super::HttpAudioStream;
        type ParentType = gio::InputStream;
        type Interfaces = (gio::Seekable,);
    }

    impl ObjectImpl for HttpAudioStream {}

    impl Drop for HttpAudioStream {
        fn drop(&mut self) {
            self.cancel.trigger();
            if let Ok(guard) = self.shared.lock()
                && let Some(shared) = guard.as_ref()
            {
                shared.abort();
            }
        }
    }

    impl HttpAudioStream {
        fn shared(&self) -> Result<Arc<SharedStream>, glib::Error> {
            self.shared
                .lock()
                .map_err(|_| failed_error("audio stream lock poisoned"))?
                .clone()
                .ok_or_else(|| failed_error("audio stream not initialized"))
        }
    }

    impl InputStreamImpl for HttpAudioStream {
        fn read(
            &self,
            buffer: &mut [u8],
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<usize, glib::Error> {
            let shared = self.shared()?;
            read_from_shared(&shared, &self.cancel, buffer, cancellable)
        }

        fn close(&self, _cancellable: Option<&gio::Cancellable>) -> Result<(), glib::Error> {
            self.obj().abort();
            if let Ok(guard) = self.shared.lock()
                && let Some(shared) = guard.as_ref()
            {
                if let Ok(mut state) = shared.state.lock() {
                    state.closed = true;
                    state.chunks.clear();
                }
                shared.abort();
            }
            Ok(())
        }

        fn skip(
            &self,
            count: usize,
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<usize, glib::Error> {
            if self.cancel.is_cancelled(cancellable) {
                return Err(cancelled_error());
            }
            if let Ok(shared) = self.shared()
                && let Ok(mut state) = shared.state.lock()
                && let Some(total) = state.total_len
            {
                if state.closed {
                    return Err(cancelled_error());
                }
                let prev = state.pos;
                state.pos = state.pos.saturating_add(count as u64).min(total);
                wake_worker_if_needed(&mut state, &shared);
                return Ok((state.pos - prev) as usize);
            }
            self.parent_skip(count, cancellable)
        }
    }

    impl SeekableImpl for HttpAudioStream {
        fn tell(&self) -> i64 {
            self.shared
                .lock()
                .ok()
                .and_then(|g| g.as_ref().cloned())
                .and_then(|shared| shared.state.lock().ok().map(|s| s.pos as i64))
                .unwrap_or(0)
        }

        fn can_seek(&self) -> bool {
            self.shared
                .lock()
                .ok()
                .and_then(|g| g.as_ref().cloned())
                .and_then(|shared| shared.state.lock().ok().map(|s| s.total_len.is_some()))
                .unwrap_or(false)
        }

        fn seek(
            &self,
            offset: i64,
            type_: glib::SeekType,
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<(), glib::Error> {
            if self.cancel.is_cancelled(cancellable) {
                return Err(cancelled_error());
            }
            let shared = self.shared()?;
            let mut state = shared
                .state
                .lock()
                .map_err(|_| failed_error("audio stream lock poisoned"))?;
            if state.closed {
                return Err(cancelled_error());
            }
            let Some(total) = state.total_len else {
                return Err(glib::Error::new(
                    gio::IOErrorEnum::NotSupported,
                    "stream length unknown",
                ));
            };
            let total_i64 = i64::try_from(total).map_err(|_| {
                glib::Error::new(gio::IOErrorEnum::InvalidArgument, "length overflow")
            })?;
            let base = match type_ {
                glib::SeekType::Set => 0i64,
                glib::SeekType::Cur => i64::try_from(state.pos).unwrap_or(total_i64),
                glib::SeekType::End => total_i64,
                _ => {
                    return Err(glib::Error::new(
                        gio::IOErrorEnum::InvalidArgument,
                        "unsupported seek type",
                    ));
                }
            };
            let new_pos = base.checked_add(offset).ok_or_else(|| {
                glib::Error::new(gio::IOErrorEnum::InvalidArgument, "seek offset overflow")
            })?;
            if new_pos < 0 || new_pos > total_i64 {
                return Err(glib::Error::new(
                    gio::IOErrorEnum::InvalidArgument,
                    "seek offset out of bounds",
                ));
            }
            state.pos = new_pos as u64;
            wake_worker_if_needed(&mut state, &shared);
            Ok(())
        }

        fn can_truncate(&self) -> bool {
            false
        }

        fn truncate(
            &self,
            _offset: i64,
            _cancellable: Option<&gio::Cancellable>,
        ) -> Result<(), glib::Error> {
            Err(glib::Error::new(gio::IOErrorEnum::NotSupported, "read-only"))
        }
    }
}

glib::wrapper! {
    pub struct HttpAudioStream(ObjectSubclass<imp::HttpAudioStream>)
        @extends gio::InputStream,
        @implements gio::Seekable;
}

pub struct OpenedAudio {
    url: String,
    http: reqwest::Client,
    runtime: tokio::runtime::Handle,
    total_len: Option<u64>,
    next_offset: u64,
    response: reqwest::Response,
    url_refresher: Option<UrlRefresher>,
}

impl OpenedAudio {
    pub async fn open(
        http: reqwest::Client,
        url: String,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, String> {
        let response = http
            .get(&url)
            .send()
            .await
            .and_then(|resp| resp.error_for_status())
            .map_err(|_| "HTTP audio request failed".to_owned())?;

        let range_info = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);

        let (next_offset, total_len) = if let Some((start, range_total)) = range_info {
            let total = range_total.or_else(|| {
                if start == 0 {
                    response.content_length()
                } else {
                    None
                }
            });
            (start, total)
        } else {
            (0, response.content_length())
        };

        Ok(Self {
            url,
            http,
            runtime,
            total_len,
            next_offset,
            response,
            url_refresher: None,
        })
    }

    pub fn with_url_refresher(mut self, refresher: UrlRefresher) -> Self {
        self.url_refresher = Some(refresher);
        self
    }
}

impl HttpAudioStream {
    pub fn from_opened(opened: OpenedAudio) -> Self {
        let obj: Self = glib::Object::new();
        let cancel = obj.imp().cancel.clone();
        let shared = Arc::new(SharedStream::new(
            opened.total_len,
            Some(opened.next_offset),
            cancel,
        ));
        if let Ok(mut guard) = obj.imp().shared.lock() {
            *guard = Some(shared.clone());
        }
        let initial_active = ActiveResponse {
            next_offset: opened.next_offset,
            response: opened.response,
            bytes_received: 0,
        };
        spawn_prefetch_worker(
            &opened.runtime,
            opened.http,
            opened.url,
            opened.url_refresher,
            initial_active,
            shared,
        );
        obj
    }

    pub async fn open(
        http: reqwest::Client,
        url: String,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, String> {
        Ok(Self::from_opened(
            OpenedAudio::open(http, url, runtime).await?,
        ))
    }

    pub fn abort(&self) {
        self.imp().cancel.trigger();
        if let Ok(guard) = self.imp().shared.lock()
            && let Some(shared) = guard.as_ref()
        {
            shared.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::AtomicUsize,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn parses_content_range_headers() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some((0, Some(1000)))
        );
        assert_eq!(
            parse_content_range("bytes 65536-131071/*"),
            Some((65536, None))
        );
        assert_eq!(parse_content_range("bytes 100-50/1000"), None);
        assert_eq!(parse_content_range("bytes 0-1000/1000"), None);
        assert_eq!(parse_content_range("items 0-10/20"), None);
        assert_eq!(parse_content_range("bytes */0"), None);
        assert_eq!(parse_unsatisfied_range_total("bytes */1000"), Some(1000));
        assert_eq!(parse_unsatisfied_range_total("bytes 0-1/1000"), None);
    }

    #[derive(Clone, Copy)]
    enum ServerBehavior {
        Normal,
        IgnoreRange,
        StallRange,
        StallInitialFastRange,
        PrematureEof { cut_after: usize },
        ExpireInitialUrl,
        SlowRangeConnect { initial_cut: usize, delay_ms: u64 },
        InitialChunkStall { initial_cut: usize },
    }

    fn spawn_test_server(
        payload: Arc<Vec<u8>>,
        behavior: ServerBehavior,
    ) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();

        let handle = std::thread::spawn(move || {
            let mut workers = Vec::new();
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut req_buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut req_buf) else {
                    break;
                };
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&req_buf[..n]).into_owned();
                if req.contains("GET /quit") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                    );
                    break;
                }

                let hit_no = hits_clone.fetch_add(1, Ordering::SeqCst);
                let payload = payload.clone();
                workers.push(std::thread::spawn(move || {
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let mut range_start = None;
                    for line in req.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("range")
                            && let Some(spec) = v.trim().strip_prefix("bytes=")
                            && let Some((s, _)) = spec.split_once('-')
                            && let Ok(start) = s.parse::<usize>()
                        {
                            range_start = Some(start);
                        }
                    }

                    match behavior {
                        ServerBehavior::StallRange => {
                            if let Some(start) = range_start {
                                let end = payload.len().saturating_sub(1).max(start);
                                let _ = stream.write_all(
                                    format!(
                                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: 10\r\n\r\n",
                                        start,
                                        end,
                                        payload.len()
                                    )
                                    .as_bytes(),
                                );
                                std::thread::sleep(Duration::from_secs(2));
                                return;
                            } else {
                                let _ = stream.write_all(
                                    format!(
                                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                        payload.len()
                                    )
                                    .as_bytes(),
                                );
                                std::thread::sleep(Duration::from_secs(2));
                                return;
                            }
                        }
                        ServerBehavior::StallInitialFastRange => {
                            if range_start.is_none() {
                                let _ = stream.write_all(
                                    format!(
                                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                        payload.len()
                                    )
                                    .as_bytes(),
                                );
                                std::thread::sleep(Duration::from_secs(3));
                                return;
                            }
                        }
                        ServerBehavior::PrematureEof { cut_after } => {
                            if range_start.is_none() {
                                let cut = cut_after.min(payload.len());
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                    payload.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(&payload[..cut]);
                                return;
                            }
                        }
                        ServerBehavior::ExpireInitialUrl => {
                            if path == "/audio.bin" && range_start.is_some() {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                                );
                                return;
                            }
                            if path == "/audio.bin" && hit_no == 0 {
                                // Send only first 64 KiB then drop so next chunk needs a Range request that hits 403
                                let cut = (64 * 1024).min(payload.len());
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                    payload.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(&payload[..cut]);
                                return;
                            }
                        }
                        ServerBehavior::SlowRangeConnect {
                            initial_cut,
                            delay_ms,
                        } => {
                            if range_start.is_none() {
                                let cut = initial_cut.min(payload.len());
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                    payload.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(&payload[..cut]);
                                std::thread::sleep(Duration::from_secs(2));
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(delay_ms));
                        }
                        ServerBehavior::InitialChunkStall { initial_cut } => {
                            if range_start.is_none() {
                                let cut = initial_cut.min(payload.len());
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                                    payload.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(&payload[..cut]);
                                std::thread::sleep(Duration::from_secs(2));
                                return;
                            }
                        }
                        ServerBehavior::Normal | ServerBehavior::IgnoreRange => {}
                    }

                    let honor_range = !matches!(behavior, ServerBehavior::IgnoreRange);
                    if honor_range && let Some(start) = range_start {
                        if start >= payload.len() {
                            let _ = stream.write_all(
                                format!(
                                    "HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\n\r\n",
                                    payload.len()
                                )
                                .as_bytes(),
                            );
                        } else {
                            let slice = &payload[start..];
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                                start,
                                payload.len() - 1,
                                payload.len(),
                                slice.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(slice);
                        }
                    } else {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                            payload.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&payload);
                    }
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        (format!("http://{addr}/audio.bin"), hits, handle)
    }

    #[test]
    fn http_audio_stream_reads_seeks_caches_and_aborts() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();

        // 512 KiB deterministic pattern
        let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 251) as u8).collect());

        // 1. Range-supporting server: sequential read, background read-ahead, backward cache hit, SeekType::End, EOF
        let (url, hits, server) = spawn_test_server(data.clone(), ServerBehavior::Normal);
        let stream = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url.clone(),
                rt.handle().clone(),
            ))
            .expect("open stream");

        assert!(stream.can_seek());
        assert_eq!(stream.tell(), 0);

        let mut buf = vec![0u8; 1024];
        let mut total_read = 0;
        while total_read < buf.len() {
            let n = stream.read(&mut buf[total_read..], gio::Cancellable::NONE).unwrap();
            assert!(n > 0);
            total_read += n;
        }
        assert_eq!(&buf[..], &data[..1024]);
        assert_eq!(stream.tell(), 1024);

        // Wait briefly for background read-ahead to finish the 512 KiB payload on the single initial GET
        std::thread::sleep(Duration::from_millis(80));
        let hits_before_seeks = hits.load(Ordering::SeqCst);
        assert_eq!(hits_before_seeks, 1);

        // Seek back to 128 -> must hit chunk 0 cache with zero extra HTTP requests
        stream
            .seek(128, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let mut back = vec![0u8; 256];
        stream.read_all(&mut back, gio::Cancellable::NONE).unwrap();
        assert_eq!(&back[..], &data[128..384]);
        assert_eq!(hits.load(Ordering::SeqCst), hits_before_seeks);

        // Jump forward -> already pre-buffered by background read-ahead with zero extra requests
        let jump_pos = 384 * 1024;
        stream
            .seek(jump_pos as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let mut jumped = vec![0u8; 512];
        stream.read_all(&mut jumped, gio::Cancellable::NONE).unwrap();
        assert_eq!(&jumped[..], &data[jump_pos..jump_pos + 512]);
        assert_eq!(hits.load(Ordering::SeqCst), hits_before_seeks);

        // SeekType::End size probe
        stream
            .seek(-128, glib::SeekType::End, gio::Cancellable::NONE)
            .unwrap();
        assert_eq!(stream.tell() as usize, data.len() - 128);
        let mut tail = vec![0u8; 128];
        stream.read_all(&mut tail, gio::Cancellable::NONE).unwrap();
        assert_eq!(&tail[..], &data[data.len() - 128..]);

        // EOF read returns 0
        let mut eof = [0u8; 16];
        assert_eq!(stream.read(&mut eof, gio::Cancellable::NONE).unwrap(), 0);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();

        // 2. Fallback 200 OK when server ignores Range
        let (url2, hits2, server2) = spawn_test_server(data.clone(), ServerBehavior::IgnoreRange);
        let stream2 = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url2.clone(),
                rt.handle().clone(),
            ))
            .unwrap();
        let target = 300 * 1024;
        stream2
            .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let mut buf2 = vec![0u8; 256];
        stream2.read_all(&mut buf2, gio::Cancellable::NONE).unwrap();
        assert_eq!(&buf2[..], &data[target..target + 256]);
        assert_eq!(hits2.load(Ordering::SeqCst), 1);
        stream2.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url2.replace("/audio.bin", "/quit")).send());
        let _ = server2.join();

        // 3. Immediate cancellation via abort()
        let (url3, _, server3) = spawn_test_server(data, ServerBehavior::StallRange);
        let stream3 = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url3.clone(),
                rt.handle().clone(),
            ))
            .unwrap();
        stream3
            .seek((300 * 1024) as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let cancel3 = stream3.imp().cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancel3.trigger();
        });
        let started = Instant::now();
        let mut buf3 = [0u8; 64];
        let err = stream3.read(&mut buf3, gio::Cancellable::NONE).unwrap_err();
        assert!(err.matches(gio::IOErrorEnum::Cancelled));
        assert!(started.elapsed() < Duration::from_millis(200));
        let _ = rt.block_on(http.get(url3.replace("/audio.bin", "/quit")).send());
        let _ = server3.join();
    }

    #[test]
    fn urgent_retarget_and_nonblocking_seek_while_worker_stalled() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 241) as u8).collect());

        let (url, hits, server) =
            spawn_test_server(data.clone(), ServerBehavior::StallInitialFastRange);
        let stream = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url.clone(),
                rt.handle().clone(),
            ))
            .unwrap();

        let shared_reader = stream.imp().shared.lock().unwrap().clone().unwrap();
        let cancel_reader = stream.imp().cancel.clone();
        let reader_handle = std::thread::spawn(move || {
            let mut tmp = [0u8; 64];
            let _ = read_from_shared(&shared_reader, &cancel_reader, &mut tmp, gio::Cancellable::NONE);
        });

        // Give reader thread a moment to enter blocked wait while initial GET stalls
        std::thread::sleep(Duration::from_millis(40));

        let control_start = Instant::now();
        assert!(stream.can_seek());
        assert_eq!(stream.tell(), 0);
        let target = 320 * 1024;
        stream
            .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        assert!(control_start.elapsed() < Duration::from_millis(50));

        // Ensure reader thread wakes and completes (or retargets to new pos) quickly
        let _ = reader_handle.join();

        stream
            .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let read_start = Instant::now();
        let mut out = vec![0u8; 1024];
        stream.read_all(&mut out, gio::Cancellable::NONE).unwrap();
        assert_eq!(&out[..], &data[target..target + 1024]);
        assert!(read_start.elapsed() < Duration::from_millis(500));
        assert!(hits.load(Ordering::SeqCst) >= 2);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();
    }

    #[test]
    fn recovers_from_premature_eof_via_range() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 199) as u8).collect());

        let (url, hits, server) = spawn_test_server(
            data.clone(),
            ServerBehavior::PrematureEof {
                cut_after: 150 * 1024,
            },
        );
        let stream = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url.clone(),
                rt.handle().clone(),
            ))
            .unwrap();

        let mut received = Vec::with_capacity(data.len());
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = stream.read(&mut buf, gio::Cancellable::NONE).unwrap();
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
        }
        assert_eq!(received.len(), data.len());
        assert_eq!(&received[..], &data[..]);
        assert!(hits.load(Ordering::SeqCst) >= 2);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();
    }

    #[test]
    fn refreshes_expired_url_on_403() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        let data: Arc<Vec<u8>> = Arc::new((0..(256 * 1024)).map(|i| (i % 223) as u8).collect());

        let (url, hits, server) =
            spawn_test_server(data.clone(), ServerBehavior::ExpireInitialUrl);
        let fresh_url = url.replace("/audio.bin", "/fresh.bin");
        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let refresh_calls_clone = refresh_calls.clone();

        let opened = rt
            .block_on(OpenedAudio::open(http.clone(), url.clone(), rt.handle().clone()))
            .unwrap()
            .with_url_refresher(Arc::new(move || {
                let fresh = fresh_url.clone();
                refresh_calls_clone.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok(fresh) })
            }));
        let stream = HttpAudioStream::from_opened(opened);

        let mut received = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8192];
        loop {
            let n = stream.read(&mut buf, gio::Cancellable::NONE).unwrap();
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
        }

        assert_eq!(received.len(), data.len());
        assert_eq!(&received[..], &data[..]);
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
        assert!(hits.load(Ordering::SeqCst) >= 3);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();
    }

    #[test]
    fn slow_range_connect_is_not_cancelled_by_read_wait_timeout() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 239) as u8).collect());

        let (url, hits, server) = spawn_test_server(
            data.clone(),
            ServerBehavior::SlowRangeConnect {
                initial_cut: 64 * 1024,
                delay_ms: 120,
            },
        );
        let stream = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url.clone(),
                rt.handle().clone(),
            ))
            .unwrap();

        let mut head = [0u8; 16];
        stream.read_all(&mut head, gio::Cancellable::NONE).unwrap();
        assert_eq!(&head[..], &data[..16]);

        let target = 384 * 1024;
        stream
            .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();

        let started = Instant::now();
        let mut out = vec![0u8; 4096];
        stream.read_all(&mut out, gio::Cancellable::NONE).unwrap();
        assert_eq!(&out[..], &data[target..target + 4096]);
        assert!(started.elapsed() < Duration::from_millis(600));
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();
    }

    #[test]
    fn tail_probe_then_seek_back_wakes_prefetch_worker() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 233) as u8).collect());

        let (url, hits, server) = spawn_test_server(
            data.clone(),
            ServerBehavior::InitialChunkStall {
                initial_cut: 64 * 1024,
            },
        );
        let stream = rt
            .block_on(HttpAudioStream::open(
                http.clone(),
                url.clone(),
                rt.handle().clone(),
            ))
            .unwrap();

        let mut head = [0u8; 16];
        stream.read_all(&mut head, gio::Cancellable::NONE).unwrap();
        assert_eq!(&head[..], &data[..16]);

        // Probe file tail near EOF, then let worker go to sleep
        stream
            .seek(-128, glib::SeekType::End, gio::Cancellable::NONE)
            .unwrap();
        let mut tail = [0u8; 128];
        stream.read_all(&mut tail, gio::Cancellable::NONE).unwrap();
        assert_eq!(&tail[..], &data[data.len() - 128..]);
        std::thread::sleep(Duration::from_millis(50));
        let hits_after_tail = hits.load(Ordering::SeqCst);

        // Seek back to already-cached chunk 0 -> worker must wake and prefetch middle chunks
        stream
            .seek(1024, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        std::thread::sleep(Duration::from_millis(120));

        let shared = stream.imp().shared.lock().unwrap().clone().unwrap();
        let state = shared.state.lock().unwrap();
        assert!(state.has_byte_at(128 * 1024));
        drop(state);
        assert!(hits.load(Ordering::SeqCst) > hits_after_tail);

        stream.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
        let _ = server.join();
    }
}
