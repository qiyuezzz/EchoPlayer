//! 在 Tokio 中预取音频字节，处理 Range 请求、读取目标变化、断流重试和过期地址刷新。

use super::{
    ActiveResponse, CHUNK_SIZE, FORWARD_SKIP_REUSE, MAX_CONSECUTIVE_RETRIES, PROGRESS_RESET_BYTES,
    READAHEAD_HIGH, RETRY_BACKOFFS_MS, SharedStream, UrlRefresher, parse_content_range,
    parse_unsatisfied_range_total,
};
use reqwest::StatusCode;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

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
            // 请求非零偏移却收到完整响应，说明服务器忽略了 Range。数据必须从字节 0 开始计数。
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

pub(super) fn spawn_prefetch_worker(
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

            // 持锁计算缺失区间和连接复用策略，释放锁后再等待网络，避免阻塞读取和跳转。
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

            // 先注册通知再复查编号，覆盖选定目标到开始监听之间发生的跳转。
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
            let chunk_res = race_cancel_retarget(
                &mut cancel_fut,
                &mut retarget_fut,
                resp_state.response.chunk(),
            )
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
                    resp_state.bytes_received =
                        resp_state.bytes_received.saturating_add(bytes.len() as u64);
                    if resp_state.bytes_received >= PROGRESS_RESET_BYTES {
                        consecutive_failures = 0;
                        fetcher.refreshed_for_streak = false;
                    }

                    if let Ok(mut state) = shared.state.lock() {
                        let anchor_chunk = state.pos / CHUNK_SIZE;
                        state.store_bytes(start, &bytes, anchor_chunk);
                        state.worker_in_flight = Some(end);
                        if let Some(u) = state.urgent_pos
                            && (state.has_byte_at(u) || state.total_len.is_some_and(|t| u >= t))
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
