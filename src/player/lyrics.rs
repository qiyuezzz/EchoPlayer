//! 将歌词请求结果和播放进度同步到歌词视图与单行预览，控制译文显示。

use super::Player;
use crate::api::Result as ApiResult;
use crate::lyrics::TrackLyrics;
use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;
use std::time::Duration;

impl Player {
    pub fn toggle_lyrics_view(&self, ui: &Rc<Ui>) {
        if self.side_panel.is_visible() {
            let next = !self.lyrics_toggle.is_active();
            self.lyrics_toggle.set_active(next);
        } else {
            ui.set_lyrics_sheet_open(!ui.is_lyrics_sheet_open());
        }
    }

    pub fn scroll_sheet_to_active(&self) {
        let view = self.sheet_lyrics.clone();
        let active = self.active_lyric.clone();
        glib::idle_add_local_once(move || {
            if view.scroll.vadjustment().page_size() > 0.0 {
                view.set_active(active.get(), true);
            } else {
                let view_retry = view.clone();
                let active_retry = active.clone();
                glib::timeout_add_local_once(Duration::from_millis(60), move || {
                    view_retry.set_active(active_retry.get(), true);
                });
            }
        });
    }

    pub(super) fn show_lyrics_page(&self, show: bool) {
        self.stage_stack
            .set_visible_child_name(if show { "lyrics" } else { "cover" });
        if show {
            let view = self.lyrics_view.clone();
            let active = self.active_lyric.clone();
            glib::idle_add_local_once(move || {
                view.set_active(active.get(), true);
            });
        }
    }

    pub(super) fn set_translation_visible(&self, visible: bool) {
        self.show_translation.set(visible);
        self.lyrics_view.set_translation_visible(visible);
        self.sheet_lyrics.set_translation_visible(visible);
    }

    pub(super) fn reset_lyrics(&self, title: &str, subtitle: &str, status: &str) {
        self.lyrics.replace(None);
        self.lyrics_loading.set(false);
        self.active_lyric.set(None);
        for view in [&self.lyrics_view, &self.sheet_lyrics] {
            view.set_track_info(title, subtitle);
            view.set_status(status);
        }
        self.update_lyric_preview();
    }

    pub(super) fn begin_lyrics_loading(&self, title: &str, subtitle: &str) {
        self.reset_lyrics(title, subtitle, "正在加载歌词…");
        self.lyrics_loading.set(true);
    }

    pub(super) fn apply_lyrics(&self, result: ApiResult<Option<TrackLyrics>>) {
        self.lyrics_loading.set(false);
        match result {
            Ok(Some(lyrics)) => {
                let show_trans = self.show_translation.get();
                self.lyrics_view.set_lyrics(&lyrics, show_trans);
                self.sheet_lyrics.set_lyrics(&lyrics, show_trans);
                self.lyrics.replace(Some(lyrics));
                let pos_ms = self.current_lyric_position_ms();
                let next_active = pos_ms.and_then(|ms| {
                    self.lyrics
                        .borrow()
                        .as_ref()
                        .and_then(|l| l.active_index(ms))
                });
                self.active_lyric.set(next_active);
                self.update_lyric_highlight(true);
                let main_view = self.lyrics_view.clone();
                let sheet_view = self.sheet_lyrics.clone();
                glib::idle_add_local_once(move || {
                    main_view.set_active(next_active, true);
                    sheet_view.set_active(next_active, true);
                });
            }
            Ok(None) => {
                self.lyrics.replace(None);
                self.active_lyric.set(None);
                self.lyrics_view.set_status("暂无歌词");
                self.sheet_lyrics.set_status("暂无歌词");
                self.update_lyric_preview();
            }
            Err(_) => {
                self.lyrics.replace(None);
                self.active_lyric.set(None);
                self.lyrics_view.set_status("歌词加载失败");
                self.sheet_lyrics.set_status("歌词加载失败");
                self.update_lyric_preview();
            }
        }
        self.sync_mpris();
    }

    pub(super) fn current_lyric_position_ms(&self) -> Option<u64> {
        let media = self.current_media();
        if self.loaded.get() && media.error().is_none() && !media.is_ended() {
            Some((media.timestamp().max(0) / 1000) as u64)
        } else {
            None
        }
    }

    pub(super) fn sync_lyric_position(&self, position_ms: Option<u64>) {
        let next_active = position_ms.and_then(|ms| {
            self.lyrics
                .borrow()
                .as_ref()
                .and_then(|l| l.active_index(ms))
        });
        if next_active != self.active_lyric.get() {
            self.active_lyric.set(next_active);
            self.update_lyric_highlight(false);
        }
    }

    fn update_lyric_highlight(&self, force_scroll: bool) {
        let active = self.active_lyric.get();
        self.lyrics_view.set_active(active, force_scroll);
        self.sheet_lyrics.set_active(active, force_scroll);
        self.update_lyric_preview();
    }

    fn update_lyric_preview(&self) {
        let preview = self
            .lyrics
            .borrow()
            .as_ref()
            .and_then(|l| l.active_line_text(self.active_lyric.get()));
        match preview {
            Some(text) => {
                self.lyric_preview_label.set_text(&text);
                self.lyric_preview.set_tooltip_text(Some(&text));
                self.lyric_preview.set_visible(true);
            }
            None => {
                self.lyric_preview_label.set_text("");
                self.lyric_preview.set_visible(false);
            }
        }
    }
}
