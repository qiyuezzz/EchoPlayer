//! 实现 GIO 输入流和定位接口，将媒体后端的读取、跳转和关闭操作转交给共享音频流。

use super::{
    SharedStream, StreamAbort, cancelled_error, failed_error, read_from_shared,
    wake_worker_if_needed,
};
use gtk::gio::subclass::prelude::*;
use gtk::{gio, glib};
use std::sync::{Arc, Mutex};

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
        // 定位只更新字节位置并唤醒预取任务。需要等待网络数据时，由下一次读取负责。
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
        Err(glib::Error::new(
            gio::IOErrorEnum::NotSupported,
            "read-only",
        ))
    }
}
