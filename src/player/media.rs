//! 管理 GTK 媒体对象与底层音频流的生命周期，处理媒体通知和进度跳转。

use super::Player;
use crate::catalog::time;
use crate::stream::HttpAudioStream;
use adw::prelude::*;
use gtk::glib;
use std::rc::{Rc, Weak};

impl Player {
    pub(super) fn current_media(&self) -> gtk::MediaFile {
        self.media.borrow().clone()
    }

    pub(super) fn cancel_seek_timer(&self) {
        if let Some(id) = self.seek_timer.borrow_mut().take() {
            id.remove();
        }
    }

    pub(super) fn cancel_play_task(&self) {
        if let Some(handle) = self.play_task.borrow_mut().take() {
            handle.abort();
        }
    }

    pub(super) fn stop_media(&self) {
        // 先使旧媒体的信号失效，避免 pause 或 clear 触发的通知改动新曲目的状态。
        self.media_id.set(self.media_id.get() + 1);
        self.dragging.set(false);
        self.pending_seek.set(None);
        self.seek_target.set(None);
        self.cancel_seek_timer();
        if let Some(stream) = self.audio_stream.borrow_mut().take() {
            stream.abort();
        }
        let old = self.media.replace(gtk::MediaFile::new());
        old.pause();
        old.clear();
    }

    pub(super) fn mount_media(&self, stream: HttpAudioStream) {
        self.stop_media();
        let media = gtk::MediaFile::new();
        let id = self.media_id.get() + 1;
        self.media_id.set(id);

        if let Some(ui) = self.ui_ref.borrow().as_ref().and_then(Weak::upgrade) {
            for property in ["timestamp", "duration", "seekable", "seeking"] {
                media.connect_notify_local(
                    Some(property),
                    glib::clone!(
                        #[weak]
                        ui,
                        move |_, _| {
                            if ui.player.media_id.get() == id {
                                ui.player.sync_time();
                            }
                        }
                    ),
                );
            }
            media.connect_playing_notify(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    if ui.player.media_id.get() == id {
                        ui.player.buttons();
                    }
                }
            ));
            media.connect_ended_notify(glib::clone!(
                #[weak]
                ui,
                move |media| {
                    if ui.player.media_id.get() != id || !media.is_ended() {
                        return;
                    }
                    ui.player.buttons();
                    let next_index = {
                        let len = ui.player.queue.borrow().len();
                        let current = ui.player.index.get();
                        ui.player.order.borrow_mut().next_on_ended(len, current)
                    };
                    if let Some(index) = next_index {
                        let weak = Rc::downgrade(&ui);
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade()
                                && ui.player.media_id.get() == id
                                && ui.player.current_media().is_ended()
                            {
                                ui.play(index);
                            }
                        });
                    } else {
                        ui.maybe_prefetch_queue(true);
                    }
                }
            ));
            media.connect_error_notify(glib::clone!(
                #[weak]
                ui,
                move |media| {
                    if ui.player.media_id.get() == id && media.error().is_some() {
                        ui.report("音频播放失败，请检查网络、音频解码插件或尝试其他歌曲。");
                        ui.player.buttons();
                    }
                }
            ));
        }

        self.media.replace(media.clone());
        self.audio_stream.replace(Some(stream.clone()));
        self.loaded.set(true);
        media.set_input_stream(Some(&stream));
        media.set_volume(self.volume.value());
        media.play();
        self.sync_mpris();
    }

    pub(super) fn commit_pending_seek(&self) {
        self.cancel_seek_timer();
        let Some(raw_target) = self.pending_seek.take() else {
            return;
        };
        self.seek_to_seconds(raw_target);
    }

    pub(super) fn seek_to_seconds(&self, raw_target: f64) {
        let media = self.current_media();
        if !self.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration = media.duration().max(0) as f64 / 1_000_000.0;
        if duration <= 0.0 {
            return;
        }
        // 进度条以秒为单位，GTK 和 MPRIS 使用微秒。预留半秒避免直接跳到结束位置。
        let target = raw_target.clamp(0.0, (duration - 0.5).max(0.0));
        let target_us = (target * 1_000_000.0).round() as i64;
        let was_playing = media.is_playing();
        self.seek_target.set(Some(target));
        self.elapsed.set_text(&time(target as u64));
        self.sheet_elapsed.set_text(&time(target as u64));
        self.seek_adjustment.set_value(target);
        media.seek(target_us);
        if was_playing && !media.is_playing() {
            media.play();
        }
        if let Some(mpris) = self.mpris.borrow().as_ref() {
            mpris.emit_seeked(target_us);
        }
    }
}
