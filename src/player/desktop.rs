//! 将 MPRIS 命令映射到播放器操作，并从当前曲目与队列生成桌面媒体状态。

use super::Player;
use crate::mpris::{
    MprisCallbacks, MprisMetadata, MprisService, MprisState, split_artists, track_object_path,
};
use crate::settings::PlayMode;
use crate::ui::Ui;
use adw::prelude::*;
use std::rc::Rc;

fn on_ui(ui: &Rc<Ui>, action: fn(&Rc<Ui>)) -> Box<dyn Fn()> {
    let weak = Rc::downgrade(ui);
    Box::new(move || {
        if let Some(ui) = weak.upgrade() {
            action(&ui);
        }
    })
}

impl Player {
    pub(super) fn connect_mpris(&self, ui: &Rc<Ui>, app: &adw::Application) {
        let mpris_service = MprisService::new(
            app,
            MprisCallbacks {
                position_us: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || weak.upgrade().map_or(0, |ui| ui.player.position_us()))
                },
                raise: on_ui(ui, |ui| ui.window.present()),
                quit: {
                    let app_weak = app.downgrade();
                    Box::new(move || {
                        if let Some(app) = app_weak.upgrade() {
                            app.quit();
                        }
                    })
                },
                next: on_ui(ui, |ui| ui.play_next()),
                previous: on_ui(ui, |ui| ui.play_previous()),
                play: on_ui(ui, |ui| ui.play_or_resume()),
                pause: on_ui(ui, |ui| ui.pause_playback()),
                play_pause: on_ui(ui, |ui| ui.toggle_playback()),
                stop: on_ui(ui, |ui| ui.stop_playback()),
                seek: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |offset| {
                        if let Some(ui) = weak.upgrade() {
                            ui.seek_relative_us(offset);
                        }
                    })
                },
                set_position: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |track_id, pos| {
                        if let Some(ui) = weak.upgrade() {
                            ui.player.seek_position_us(&track_id, pos);
                        }
                    })
                },
                set_volume: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |value| {
                        if let Some(ui) = weak.upgrade() {
                            ui.player.set_volume_from_mpris(value);
                        }
                    })
                },
                set_loop_status: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |status| {
                        if let Some(ui) = weak.upgrade() {
                            match status.as_str() {
                                "Track" => ui.set_play_mode(PlayMode::RepeatOne),
                                "Playlist" | "None"
                                    if ui.player.play_mode() == PlayMode::RepeatOne =>
                                {
                                    ui.set_play_mode(PlayMode::Sequential);
                                }
                                _ => {}
                            }
                        }
                    })
                },
                set_shuffle: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |shuffle| {
                        if let Some(ui) = weak.upgrade() {
                            if shuffle {
                                ui.set_play_mode(PlayMode::Shuffle);
                            } else if ui.player.play_mode() == PlayMode::Shuffle {
                                ui.set_play_mode(PlayMode::Sequential);
                            }
                        }
                    })
                },
            },
        );
        self.mpris.replace(mpris_service);
        self.sync_mpris();
    }

    pub fn position_us(&self) -> i64 {
        if self.loaded.get() {
            self.current_media().timestamp().max(0)
        } else {
            0
        }
    }

    pub fn set_mpris_art_url(&self, art_url: Option<String>) {
        self.mpris_art_url.replace(art_url);
        self.sync_mpris();
    }

    pub fn seek_position_us(&self, track_id: &str, position_us: i64) {
        let Some(track) = self.track() else {
            return;
        };
        if track_object_path(&track.mid) != track_id {
            return;
        }
        let media = self.current_media();
        if !self.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration_us = media.duration().max(0);
        if position_us < 0 || position_us > duration_us {
            return;
        }
        self.seek_to_seconds(position_us as f64 / 1_000_000.0);
    }

    pub fn set_volume_from_mpris(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let clamped = value.clamp(0.0, 1.0);
        if clamped > 0.001 {
            self.last_volume.set(clamped);
        }
        self.volume.set_value(clamped);
    }

    fn mpris_state(&self) -> MprisState {
        let media = self.current_media();
        let (length, index, track) = {
            let queue = self.queue.borrow();
            let index = self.index.get();
            (queue.len(), index, queue.get(index).cloned())
        };
        let playback_status = if media.is_playing() {
            "Playing"
        } else if (self.loaded.get() && media.error().is_none() && !media.is_ended())
            || (self.loading.get() && track.is_some())
        {
            "Paused"
        } else {
            "Stopped"
        };
        let (active_lyric_line, plain_lyrics) = {
            let lyrics_ref = self.lyrics.borrow();
            let active_line = if self.top_bar_lyrics.get() && playback_status != "Stopped" {
                lyrics_ref
                    .as_ref()
                    .and_then(|l| l.active_line_text(self.active_lyric.get()))
            } else {
                None
            };
            let plain = lyrics_ref
                .as_ref()
                .map(|l| l.plain_text.clone())
                .filter(|s| !s.is_empty());
            (active_line, plain)
        };
        let metadata = if let Some(track) = track {
            let media_duration = media.duration();
            let length_us = if self.loaded.get() && media_duration > 0 {
                (media_duration / 1_000_000) * 1_000_000
            } else {
                (track.seconds as i64).saturating_mul(1_000_000)
            };
            let (title, artists) = if let Some(lyric_line) = active_lyric_line {
                (lyric_line, Vec::new())
            } else {
                (track.title, split_artists(&track.artist))
            };
            MprisMetadata {
                track_id: Some(track_object_path(&track.mid)),
                title,
                artists,
                album: track.album,
                length_us,
                art_url: self.mpris_art_url.borrow().clone(),
                lyrics: plain_lyrics,
            }
        } else {
            MprisMetadata::default()
        };
        let (mode, can_go_previous, can_go_next) = {
            let order = self.order.borrow();
            (
                order.mode(),
                order.can_previous(length, index),
                order.can_next(length, index),
            )
        };
        MprisState {
            playback_status,
            loop_status: mode.mpris_loop_status(),
            shuffle: mode.is_shuffle(),
            can_go_next,
            can_go_previous,
            can_play: length > 0,
            can_pause: length > 0,
            can_seek: self.loaded.get() && media.duration() > 0 && media.is_seekable(),
            volume: self.volume.value().clamp(0.0, 1.0),
            metadata,
        }
    }

    pub(super) fn sync_mpris(&self) {
        if self.mpris.borrow().is_none() {
            return;
        }
        let state = self.mpris_state();
        if let Some(mpris) = self.mpris.borrow().as_ref() {
            mpris.sync(state);
        }
    }
}
