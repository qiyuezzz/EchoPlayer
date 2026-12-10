//! 在界面与播放器之间编排播放流程，包括队列切换、音源加载、暂停和续播。

use crate::catalog::Track;
use crate::mpris::{cached_art_uri, normalize_art_url};
use crate::stream::HttpAudioStream;
use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

impl Ui {
    pub fn play_queue(self: &Rc<Self>, queue: Rc<Vec<Track>>, index: usize) -> u64 {
        let len = queue.len();
        let queue_id = self.player.queue_id.get() + 1;
        self.player.queue_id.set(queue_id);
        self.player.queue.replace(queue);
        self.player.order.borrow_mut().reset_queue(len, index);
        self.clear_queue_feed();
        self.play(index);
        queue_id
    }

    pub fn play_previous(self: &Rc<Self>) {
        let target = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().previous(len, current)
        };
        if let Some(index) = target {
            self.play(index);
        }
    }

    pub fn play_next(self: &Rc<Self>) {
        let target = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().next_manual(len, current)
        };
        if let Some(index) = target {
            self.play(index);
        }
    }

    pub fn advance_from_ended(self: &Rc<Self>) {
        if !self.player.is_waiting_at_end() {
            return;
        }
        let next_index = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().next_on_ended(len, current)
        };
        if let Some(index) = next_index {
            self.play(index);
        }
    }

    pub fn play_or_resume(self: &Rc<Self>) {
        let player = &self.player;
        let media = player.current_media();
        if media.is_playing() {
            return;
        }
        if player.loaded.get() && media.error().is_none() && !media.is_ended() {
            media.play();
            player.buttons();
        } else if !player.loading.get() {
            self.play(player.index.get());
        }
    }

    pub fn pause_playback(&self) {
        let media = self.player.current_media();
        if media.is_playing() {
            media.pause();
            self.player.buttons();
        }
    }

    pub fn toggle_playback(self: &Rc<Self>) {
        let media = self.player.current_media();
        if media.is_playing() {
            self.pause_playback();
        } else {
            self.play_or_resume();
        }
    }

    pub fn stop_playback(&self) {
        let player = &self.player;
        player.request.set(player.request.get() + 1);
        player.cancel_play_task();
        player.loading.set(false);
        player.loaded.set(false);
        player.stop_media();
        if let Some(track) = player.track() {
            player.set_subtitle(&track.artist);
        }
        player.sync_lyric_position(None);
        player.buttons();
        player.sync_time();
    }

    pub fn seek_relative_us(self: &Rc<Self>, offset_us: i64) {
        let player = &self.player;
        let media = player.current_media();
        if !player.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration_us = media.duration().max(0);
        if duration_us <= 0 {
            return;
        }
        let current_us = media.timestamp().max(0);
        let target_us = current_us.saturating_add(offset_us);
        if target_us >= duration_us {
            let has_next = {
                let len = player.queue.borrow().len();
                let current = player.index.get();
                player.order.borrow().can_next(len, current)
            };
            if has_next {
                self.play_next();
                return;
            }
        }
        let clamped_seconds = (target_us.max(0) as f64) / 1_000_000.0;
        player.seek_to_seconds(clamped_seconds);
    }

    /// 开始播放指定队列索引。音源、封面与歌词独立加载，共用本次播放请求编号。
    pub(super) fn play(self: &Rc<Self>, index: usize) {
        let player = &self.player;
        let Some(track) = player.queue.borrow().get(index).cloned() else {
            return;
        };
        // 先使旧请求失效再取消任务。已经投递到主线程的回调仍可能执行。
        let request = player.request.get() + 1;
        player.request.set(request);
        player.cancel_play_task();
        player.index.set(index);
        player.loading.set(true);
        player.loaded.set(false);
        player.stop_media();
        let initial_art = cached_art_uri(&track.cover).or_else(|| normalize_art_url(&track.cover));
        player.mpris_art_url.replace(initial_art);
        player.begin_lyrics_loading(&track.title, &track.artist);
        let initial_artist = if track.artist.is_empty() {
            "QQ 音乐"
        } else {
            &track.artist
        };
        player.set_titles(&track.title, initial_artist, &track.album);
        player.buttons();
        player.sync_time();
        self.report("");
        let (main_pic, mini_pic, sheet_pic) = player.fresh_pictures();
        self.player_artwork(
            track.cover.clone(),
            &main_pic,
            &mini_pic,
            &sheet_pic,
            request,
        );
        self.update_liked();
        self.maybe_prefetch_queue(false);

        let lyric_api = self.api.clone();
        let lyric_mid = track.mid.clone();
        let song_type = track.song_type;
        let lyric_task =
            self.run_request(async move { lyric_api.lyrics(&lyric_mid, song_type).await });
        let weak_lyrics = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = lyric_task.await;
            let Some(ui) = weak_lyrics.upgrade() else {
                return;
            };
            if !ui.player.is_request(request) {
                return;
            }
            ui.player.apply_lyrics(result);
        });

        let api = self.api.clone();
        let credential = self.credential();
        let account_epoch = self.account_epoch();
        let mid = track.mid;
        let runtime = self.runtime.clone();
        let refresh_api = api.clone();
        let refresh_mid = mid.clone();
        let refresh_cred = credential.clone();
        let handle = self.runtime.spawn(async move {
            let playback = api.playback(&mid, credential.as_ref()).await?;
            let opened = api.open_audio(&playback.url, runtime).await?;
            Ok::<_, crate::api::Error>((playback.preview, opened))
        });
        player.play_task.replace(Some(handle.abort_handle()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle
                .await
                .unwrap_or_else(|_| Err(crate::api::Error::new("网络任务已中断")));
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let player = &ui.player;
            if request != player.request.get() {
                return;
            }
            let _ = player.play_task.borrow_mut().take();
            player.loading.set(false);
            match result {
                Ok((preview, opened)) => {
                    // 流在后续分段请求时可能遇到过期地址，刷新时沿用本次播放的曲目和凭据。
                    let refresher: crate::stream::UrlRefresher = std::sync::Arc::new(move || {
                        let api = refresh_api.clone();
                        let mid = refresh_mid.clone();
                        let cred = refresh_cred.clone();
                        Box::pin(async move {
                            api.refresh_audio_url(&mid, cred.as_ref())
                                .await
                                .map_err(|e| e.message)
                        })
                    });
                    let opened = opened.with_url_refresher(refresher);
                    let artist = if track.artist.is_empty() {
                        "QQ 音乐"
                    } else {
                        &track.artist
                    };
                    let subtitle = if preview {
                        format!("{artist} · 试听")
                    } else {
                        artist.to_owned()
                    };
                    player.set_subtitle(&subtitle);
                    player.mount_media(HttpAudioStream::from_opened(opened));
                }
                Err(error) => {
                    if ui.expire_account(&error, account_epoch) {
                        return;
                    }
                    player.set_subtitle("暂时无法播放");
                    ui.report(&error.message);
                }
            }
            player.buttons();
        });
    }
}
