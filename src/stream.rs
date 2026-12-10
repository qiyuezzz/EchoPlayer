//! 将 HTTP 音频响应包装成可定位的 GIO 输入流。同步读取和异步预取通过共享状态协调。

mod buffer;
mod imp;
mod worker;

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use gtk::{
    gio::{self, prelude::*, subclass::prelude::*},
    glib,
};

use buffer::{read_from_shared, wake_worker_if_needed};
use worker::spawn_prefetch_worker;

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

/// 连接 GIO 同步读取线程与 Tokio 预取任务。读端等待 data_ready，
/// 预取端通过 worker_wake 恢复工作，通过 retarget 中断已过时的请求。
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
mod tests;
