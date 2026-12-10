//! 用本地 HTTP 服务模拟分段响应、连接停滞、提前断流及地址过期，验证读取和跳转行为。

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
                            // 只发送前 64 KiB 就断开，让下一次分段请求触发 403。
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

    // 用可复现的字节序列验证各个偏移量的数据。
    let data: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 251) as u8).collect());

    // 支持 Range 时，依次检查顺序读取、后台预读、缓存回退和文件尾定位。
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
        let n = stream
            .read(&mut buf[total_read..], gio::Cancellable::NONE)
            .unwrap();
        assert!(n > 0);
        total_read += n;
    }
    assert_eq!(&buf[..], &data[..1024]);
    assert_eq!(stream.tell(), 1024);

    // 等待后台任务通过首次 GET 预读完全部 512 KiB。
    std::thread::sleep(Duration::from_millis(80));
    let hits_before_seeks = hits.load(Ordering::SeqCst);
    assert_eq!(hits_before_seeks, 1);

    // 回到偏移量 128 时应命中首块缓存，无需额外请求。
    stream
        .seek(128, glib::SeekType::Set, gio::Cancellable::NONE)
        .unwrap();
    let mut back = vec![0u8; 256];
    stream.read_all(&mut back, gio::Cancellable::NONE).unwrap();
    assert_eq!(&back[..], &data[128..384]);
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_seeks);

    // 向前跳转的目标也已预读，不应增加请求次数。
    let jump_pos = 384 * 1024;
    stream
        .seek(jump_pos as i64, glib::SeekType::Set, gio::Cancellable::NONE)
        .unwrap();
    let mut jumped = vec![0u8; 512];
    stream
        .read_all(&mut jumped, gio::Cancellable::NONE)
        .unwrap();
    assert_eq!(&jumped[..], &data[jump_pos..jump_pos + 512]);
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_seeks);

    // 从文件尾定位，模拟媒体后端探测文件长度。
    stream
        .seek(-128, glib::SeekType::End, gio::Cancellable::NONE)
        .unwrap();
    assert_eq!(stream.tell() as usize, data.len() - 128);
    let mut tail = vec![0u8; 128];
    stream.read_all(&mut tail, gio::Cancellable::NONE).unwrap();
    assert_eq!(&tail[..], &data[data.len() - 128..]);

    // 到达文件尾后，读取应返回 0。
    let mut eof = [0u8; 16];
    assert_eq!(stream.read(&mut eof, gio::Cancellable::NONE).unwrap(), 0);

    stream.close(gio::Cancellable::NONE).unwrap();
    let _ = rt.block_on(http.get(url.replace("/audio.bin", "/quit")).send());
    let _ = server.join();

    // 服务器忽略 Range 并返回 200 时，回退到从头读取。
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

    // 调用 abort 后应立即取消读取。
    let (url3, _, server3) = spawn_test_server(data, ServerBehavior::StallRange);
    let stream3 = rt
        .block_on(HttpAudioStream::open(
            http.clone(),
            url3.clone(),
            rt.handle().clone(),
        ))
        .unwrap();
    stream3
        .seek(
            (300 * 1024) as i64,
            glib::SeekType::Set,
            gio::Cancellable::NONE,
        )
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
        let _ = read_from_shared(
            &shared_reader,
            &cancel_reader,
            &mut tmp,
            gio::Cancellable::NONE,
        );
    });

    // 首次 GET 停滞期间，等待读取线程进入阻塞状态。
    std::thread::sleep(Duration::from_millis(40));

    let control_start = Instant::now();
    assert!(stream.can_seek());
    assert_eq!(stream.tell(), 0);
    let target = 320 * 1024;
    stream
        .seek(target as i64, glib::SeekType::Set, gio::Cancellable::NONE)
        .unwrap();
    assert!(control_start.elapsed() < Duration::from_millis(50));

    // 读取线程应及时醒来，完成读取或改为等待新位置的数据。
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

    let (url, hits, server) = spawn_test_server(data.clone(), ServerBehavior::ExpireInitialUrl);
    let fresh_url = url.replace("/audio.bin", "/fresh.bin");
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_clone = refresh_calls.clone();

    let opened = rt
        .block_on(OpenedAudio::open(
            http.clone(),
            url.clone(),
            rt.handle().clone(),
        ))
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

    // 探测文件尾部后，等待预取任务休眠。
    stream
        .seek(-128, glib::SeekType::End, gio::Cancellable::NONE)
        .unwrap();
    let mut tail = [0u8; 128];
    stream.read_all(&mut tail, gio::Cancellable::NONE).unwrap();
    assert_eq!(&tail[..], &data[data.len() - 128..]);
    std::thread::sleep(Duration::from_millis(50));
    let hits_after_tail = hits.load(Ordering::SeqCst);

    // 即使首块已缓存，跳回开头也需要唤醒预取任务来补齐中间的块。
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
