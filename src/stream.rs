use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use gtk::{
    gio::{self, prelude::*, subclass::prelude::*},
    glib,
};
use reqwest::StatusCode;

const CHUNK_SIZE: u64 = 65_536;
const MAX_CACHED_CHUNKS: usize = 1024;
const FORWARD_SKIP_REUSE: u64 = 256 * 1024;

struct ActiveResponse {
    next_offset: u64,
    response: reqwest::Response,
}

struct StreamInner {
    url: String,
    http: reqwest::Client,
    runtime: tokio::runtime::Handle,
    total_len: Option<u64>,
    pos: u64,
    closed: bool,
    active: Option<ActiveResponse>,
    chunks: HashMap<u64, Vec<u8>>,
    partial: Option<(u64, Vec<u8>)>,
}

impl StreamInner {
    fn read_cached(&mut self, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let chunk_idx = self.pos / CHUNK_SIZE;
        let offset = (self.pos % CHUNK_SIZE) as usize;
        let slice = if let Some(chunk) = self.chunks.get(&chunk_idx)
            && offset < chunk.len()
        {
            &chunk[offset..]
        } else if let Some((p_idx, p_buf)) = &self.partial
            && *p_idx == chunk_idx
            && offset < p_buf.len()
        {
            &p_buf[offset..]
        } else {
            return 0;
        };
        let n = out.len().min(slice.len());
        out[..n].copy_from_slice(&slice[..n]);
        self.pos += n as u64;
        n
    }

    fn insert_chunk(&mut self, idx: u64, data: Vec<u8>, current_chunk_idx: u64) {
        self.chunks.insert(idx, data);
        let last_idx = self.total_len.map(|t| t.saturating_sub(1) / CHUNK_SIZE);
        while self.chunks.len() > MAX_CACHED_CHUNKS {
            let victim = self
                .chunks
                .keys()
                .copied()
                .filter(|&k| k != idx && k != 0 && Some(k) != last_idx)
                .max_by_key(|&k| k.abs_diff(current_chunk_idx))
                .or_else(|| self.chunks.keys().copied().find(|&k| k != idx));
            if let Some(k) = victim {
                self.chunks.remove(&k);
            } else {
                break;
            }
        }
    }

    fn flush_partial(&mut self, current_chunk_idx: u64) {
        if let Some((idx, buf)) = self.partial.take()
            && !buf.is_empty()
        {
            self.insert_chunk(idx, buf, current_chunk_idx);
        }
    }

    fn store_bytes(&mut self, mut offset: u64, mut data: &[u8], current_chunk_idx: u64) {
        while !data.is_empty() {
            let chunk_idx = offset / CHUNK_SIZE;
            let offset_in_chunk = (offset % CHUNK_SIZE) as usize;
            let avail = (CHUNK_SIZE as usize) - offset_in_chunk;
            let take = data.len().min(avail);
            let piece = &data[..take];

            if offset_in_chunk == 0 && take == CHUNK_SIZE as usize {
                if self.partial.as_ref().is_some_and(|(p_idx, _)| *p_idx == chunk_idx) {
                    self.partial = None;
                }
                self.insert_chunk(chunk_idx, piece.to_vec(), current_chunk_idx);
            } else if let Some(existing) = self.chunks.get_mut(&chunk_idx) {
                if offset_in_chunk <= existing.len() {
                    let already = existing.len() - offset_in_chunk;
                    if piece.len() > already {
                        existing.extend_from_slice(&piece[already..]);
                    }
                }
            } else {
                let matches_partial = self
                    .partial
                    .as_ref()
                    .is_some_and(|(p_idx, _)| *p_idx == chunk_idx);
                if !matches_partial {
                    if offset_in_chunk == 0 {
                        self.partial = Some((chunk_idx, piece.to_vec()));
                    }
                } else if let Some((_, p_buf)) = &mut self.partial {
                    if offset_in_chunk <= p_buf.len() {
                        let already = p_buf.len() - offset_in_chunk;
                        if piece.len() > already {
                            p_buf.extend_from_slice(&piece[already..]);
                        }
                    } else {
                        self.partial = None;
                    }
                }

                if self
                    .partial
                    .as_ref()
                    .is_some_and(|(p_idx, p_buf)| *p_idx == chunk_idx && p_buf.len() == CHUNK_SIZE as usize)
                    && let Some((idx, buf)) = self.partial.take()
                {
                    self.insert_chunk(idx, buf, current_chunk_idx);
                }
            }

            offset += take as u64;
            data = &data[take..];
        }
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
}

impl StreamAbort {
    fn trigger(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self, cancellable: Option<&gio::Cancellable>) -> bool {
        self.aborted.load(Ordering::SeqCst) || cancellable.is_some_and(|c| c.is_cancelled())
    }
}

async fn await_cancellable<F, T>(
    cancel: &StreamAbort,
    cancellable: Option<&gio::Cancellable>,
    fut: F,
) -> Result<T, glib::Error>
where
    F: std::future::Future<Output = T>,
{
    let cancel_fut = cancel.notify.notified();
    tokio::pin!(cancel_fut);
    cancel_fut.as_mut().enable();
    if cancel.is_cancelled(cancellable) {
        return Err(cancelled_error());
    }
    tokio::pin!(fut);
    if let Some(c) = cancellable {
        let gio_cancel = c.future();
        tokio::select! {
            biased;
            _ = &mut cancel_fut => Err(cancelled_error()),
            _ = gio_cancel => Err(cancelled_error()),
            res = &mut fut => {
                if cancel.is_cancelled(Some(c)) {
                    Err(cancelled_error())
                } else {
                    Ok(res)
                }
            }
        }
    } else {
        tokio::select! {
            biased;
            _ = &mut cancel_fut => Err(cancelled_error()),
            res = &mut fut => {
                if cancel.is_cancelled(None) {
                    Err(cancelled_error())
                } else {
                    Ok(res)
                }
            }
        }
    }
}

async fn open_range_response(
    http: &reqwest::Client,
    url: &str,
    aligned_start: u64,
    pos: u64,
    total_len: &mut Option<u64>,
    cancel: &StreamAbort,
    cancellable: Option<&gio::Cancellable>,
) -> Result<Option<ActiveResponse>, glib::Error> {
    let mut attempt = 0;
    loop {
        let req = http
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={aligned_start}-"))
            .send();
        let resp = match await_cancellable(cancel, cancellable, req).await? {
            Ok(resp) => resp,
            Err(_) if attempt == 0 => {
                attempt += 1;
                continue;
            }
            Err(_) => return Err(failed_error("HTTP range request failed")),
        };

        let status = resp.status();
        if status == StatusCode::PARTIAL_CONTENT {
            let (start, range_total) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .unwrap_or((aligned_start, None));
            if total_len.is_none() {
                *total_len = range_total;
            }
            if start > pos {
                return Err(failed_error("HTTP server returned range past requested offset"));
            }
            return Ok(Some(ActiveResponse {
                next_offset: start,
                response: resp,
            }));
        } else if status == StatusCode::OK {
            if total_len.is_none() {
                *total_len = resp.content_length();
            }
            return Ok(Some(ActiveResponse {
                next_offset: 0,
                response: resp,
            }));
        } else if status == StatusCode::RANGE_NOT_SATISFIABLE {
            if total_len.is_some_and(|t| pos >= t) {
                return Ok(None);
            }
            return Err(failed_error("HTTP range not satisfiable"));
        } else {
            return Err(failed_error("HTTP audio request returned error status"));
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HttpAudioStream {
        pub(super) cancel: StreamAbort,
        pub(super) inner: Mutex<Option<StreamInner>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HttpAudioStream {
        const NAME: &'static str = "EchoHttpAudioStream";
        type Type = super::HttpAudioStream;
        type ParentType = gio::InputStream;
        type Interfaces = (gio::Seekable,);
    }

    impl ObjectImpl for HttpAudioStream {}

    impl InputStreamImpl for HttpAudioStream {
        fn read(
            &self,
            buffer: &mut [u8],
            cancellable: Option<&gio::Cancellable>,
        ) -> Result<usize, glib::Error> {
            if buffer.is_empty() {
                return Ok(0);
            }
            if self.cancel.is_cancelled(cancellable) {
                return Err(cancelled_error());
            }

            let mut guard = self
                .inner
                .lock()
                .map_err(|_| failed_error("audio stream lock poisoned"))?;
            let state = guard
                .as_mut()
                .ok_or_else(|| failed_error("audio stream not initialized"))?;

            if state.closed {
                return Err(cancelled_error());
            }
            if let Some(total) = state.total_len
                && state.pos >= total
            {
                return Ok(0);
            }

            let cached = state.read_cached(buffer);
            if cached > 0 {
                return Ok(cached);
            }

            let runtime = state.runtime.clone();
            let http = state.http.clone();
            let url = state.url.clone();
            let cancel = self.cancel.clone();

            let pos = state.pos;
            let current_chunk_idx = pos / CHUNK_SIZE;
            let aligned_start = current_chunk_idx * CHUNK_SIZE;
            let can_reuse = state.active.as_ref().is_some_and(|a| {
                a.next_offset <= pos && pos - a.next_offset <= FORWARD_SKIP_REUSE
            });
            if !can_reuse {
                state.active = None;
                state.partial = None;
            }

            let mut retried = false;
            loop {
                if cancel.is_cancelled(cancellable) {
                    return Err(cancelled_error());
                }
                if let Some(total) = state.total_len
                    && state.pos >= total
                {
                    return Ok(0);
                }

                if state.active.is_none() {
                    let opened = runtime.block_on(open_range_response(
                        &http,
                        &url,
                        aligned_start,
                        pos,
                        &mut state.total_len,
                        &cancel,
                        cancellable,
                    ))?;
                    let Some(active) = opened else {
                        return Ok(0);
                    };
                    state.active = Some(active);
                }

                let active = state.active.as_mut().expect("active response must exist");
                let chunk_res = runtime.block_on(await_cancellable(
                    &cancel,
                    cancellable,
                    active.response.chunk(),
                ))?;

                match chunk_res {
                    Ok(Some(bytes)) => {
                        if bytes.is_empty() {
                            continue;
                        }
                        let start = active.next_offset;
                        let end = start + bytes.len() as u64;
                        active.next_offset = end;
                        state.store_bytes(start, &bytes, current_chunk_idx);

                        if pos >= start && pos < end {
                            let slice = &bytes[(pos - start) as usize..];
                            let n = buffer.len().min(slice.len());
                            buffer[..n].copy_from_slice(&slice[..n]);
                            state.pos += n as u64;
                            return Ok(n);
                        }
                    }
                    Ok(None) => {
                        let end = active.next_offset;
                        state.active = None;
                        state.flush_partial(current_chunk_idx);
                        if state.total_len.is_none() {
                            state.total_len = Some(end);
                        }
                        if state.total_len.is_some_and(|t| pos >= t) {
                            return Ok(0);
                        }
                        if state.total_len.is_some_and(|t| end < t) && !retried {
                            retried = true;
                            continue;
                        }
                        return Ok(0);
                    }
                    Err(_) => {
                        state.active = None;
                        if !retried {
                            retried = true;
                            continue;
                        }
                        return Err(failed_error("HTTP audio chunk read failed"));
                    }
                }
            }
        }

        fn close(&self, _cancellable: Option<&gio::Cancellable>) -> Result<(), glib::Error> {
            self.obj().abort();
            if let Ok(mut guard) = self.inner.lock()
                && let Some(state) = guard.as_mut()
            {
                state.closed = true;
                state.active = None;
                state.partial = None;
                state.chunks.clear();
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
            if let Ok(mut guard) = self.inner.lock()
                && let Some(state) = guard.as_mut()
                && let Some(total) = state.total_len
            {
                if state.closed {
                    return Err(cancelled_error());
                }
                let prev = state.pos;
                state.pos = state.pos.saturating_add(count as u64).min(total);
                return Ok((state.pos - prev) as usize);
            }
            self.parent_skip(count, cancellable)
        }
    }

    impl SeekableImpl for HttpAudioStream {
        fn tell(&self) -> i64 {
            self.inner
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.pos as i64))
                .unwrap_or(0)
        }

        fn can_seek(&self) -> bool {
            self.inner
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.total_len.is_some()))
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
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| failed_error("audio stream lock poisoned"))?;
            let state = guard
                .as_mut()
                .ok_or_else(|| failed_error("audio stream not initialized"))?;
            if state.closed {
                return Err(cancelled_error());
            }
            let Some(total) = state.total_len else {
                return Err(glib::Error::new(
                    gio::IOErrorEnum::NotSupported,
                    "stream length unknown",
                ));
            };
            let total_i64 = i64::try_from(total)
                .map_err(|_| glib::Error::new(gio::IOErrorEnum::InvalidArgument, "length overflow"))?;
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
        })
    }
}

impl HttpAudioStream {
    pub fn from_opened(opened: OpenedAudio) -> Self {
        let obj: Self = glib::Object::new();
        let inner = StreamInner {
            url: opened.url,
            http: opened.http,
            runtime: opened.runtime,
            total_len: opened.total_len,
            pos: 0,
            closed: false,
            active: Some(ActiveResponse {
                next_offset: opened.next_offset,
                response: opened.response,
            }),
            chunks: HashMap::new(),
            partial: None,
        };
        if let Ok(mut guard) = obj.imp().inner.lock() {
            *guard = Some(inner);
        }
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
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::AtomicUsize,
        time::Duration,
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
    }

    fn spawn_test_server(
        payload: Arc<Vec<u8>>,
        honor_range: bool,
        stall_range: bool,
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

                hits_clone.fetch_add(1, Ordering::SeqCst);
                let payload = payload.clone();
                workers.push(std::thread::spawn(move || {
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

                    if stall_range && let Some(start) = range_start {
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
                    }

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

        // 1. Range-supporting server: sequential read, backward cache hit, forward jump, SeekType::End
        let (url, hits, server) = spawn_test_server(data.clone(), true, false);
        let stream = rt
            .block_on(HttpAudioStream::open(http.clone(), url.clone(), rt.handle().clone()))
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

        // Seek back to 128 -> must hit chunk 0 cache with zero extra HTTP requests
        let hits_before_back = hits.load(Ordering::SeqCst);
        stream.seek(128, glib::SeekType::Set, gio::Cancellable::NONE).unwrap();
        let mut back = vec![0u8; 256];
        stream.read_all(&mut back, gio::Cancellable::NONE).unwrap();
        assert_eq!(&back[..], &data[128..384]);
        assert_eq!(hits.load(Ordering::SeqCst), hits_before_back);

        // Jump forward past 256 KiB reuse threshold -> issues Range request
        let jump_pos = 384 * 1024;
        stream
            .seek(jump_pos as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let mut jumped = vec![0u8; 512];
        stream.read_all(&mut jumped, gio::Cancellable::NONE).unwrap();
        assert_eq!(&jumped[..], &data[jump_pos..jump_pos + 512]);
        assert!(hits.load(Ordering::SeqCst) > hits_before_back);

        // SeekType::End size probe
        stream.seek(-128, glib::SeekType::End, gio::Cancellable::NONE).unwrap();
        assert_eq!(stream.tell() as usize, data.len() - 128);
        let mut tail = vec![0u8; 128];
        stream.read_all(&mut tail, gio::Cancellable::NONE).unwrap();
        assert_eq!(&tail[..], &data[data.len() - 128..]);

        // EOF read returns 0
        let mut eof = [0u8; 16];
        assert_eq!(stream.read(&mut eof, gio::Cancellable::NONE).unwrap(), 0);

        stream.close(gio::Cancellable::NONE).unwrap();
        let quit_url = url.replace("/audio.bin", "/quit");
        let _ = rt.block_on(http.get(&quit_url).send());
        let _ = server.join();

        // 2. Fallback 200 OK when server ignores Range
        let (url2, _, server2) = spawn_test_server(data.clone(), false, false);
        let stream2 = rt
            .block_on(HttpAudioStream::open(http.clone(), url2.clone(), rt.handle().clone()))
            .unwrap();
        let target = 300 * 1024;
        stream2
            .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let mut buf2 = vec![0u8; 256];
        stream2.read_all(&mut buf2, gio::Cancellable::NONE).unwrap();
        assert_eq!(&buf2[..], &data[target..target + 256]);
        stream2.close(gio::Cancellable::NONE).unwrap();
        let _ = rt.block_on(http.get(url2.replace("/audio.bin", "/quit")).send());
        let _ = server2.join();

        // 3. Immediate cancellation via abort()
        let (url3, _, server3) = spawn_test_server(data, true, true);
        let stream3 = rt
            .block_on(HttpAudioStream::open(http.clone(), url3.clone(), rt.handle().clone()))
            .unwrap();
        stream3
            .seek((300 * 1024) as i64, glib::SeekType::Set, gio::Cancellable::NONE)
            .unwrap();
        let cancel3 = stream3.imp().cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancel3.trigger();
        });
        let started = std::time::Instant::now();
        let mut buf3 = [0u8; 64];
        let err = stream3.read(&mut buf3, gio::Cancellable::NONE).unwrap_err();
        assert!(err.matches(gio::IOErrorEnum::Cancelled));
        assert!(started.elapsed() < Duration::from_millis(500));
        let _ = rt.block_on(http.get(url3.replace("/audio.bin", "/quit")).send());
        let _ = server3.join();
    }
}
