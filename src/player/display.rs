//! 将播放状态同步到各套控件，包括标题、封面、按钮、音量和进度。

use super::Player;
use crate::catalog::time;
use adw::prelude::*;

impl Player {
    pub(super) fn set_titles(&self, title: &str, subtitle: &str, album: &str) {
        let tip = if title == "尚未播放" || title.is_empty() {
            None
        } else {
            Some(title)
        };
        self.title.set_text(title);
        self.title.set_tooltip_text(tip);
        self.subtitle.set_text(subtitle);
        self.album.set_text(album);
        self.album.set_visible(!album.is_empty());

        self.mini_title.set_text(title);
        self.mini_title.set_tooltip_text(tip);
        self.mini_subtitle.set_text(subtitle);
    }

    pub(super) fn set_subtitle(&self, subtitle: &str) {
        self.subtitle.set_text(subtitle);
        self.mini_subtitle.set_text(subtitle);
    }

    pub(super) fn fresh_pictures(&self) -> (gtk::Picture, gtk::Picture, gtk::Picture) {
        let build = || {
            gtk::Picture::builder()
                .can_shrink(true)
                .content_fit(gtk::ContentFit::Cover)
                .build()
        };
        let main_pic = build();
        self.cover.remove_overlay(&*self.picture.borrow());
        self.cover.add_overlay(&main_pic);
        self.picture.replace(main_pic.clone());

        let mini_pic = build();
        self.mini_cover.remove_overlay(&*self.mini_picture.borrow());
        self.mini_cover.add_overlay(&mini_pic);
        self.mini_picture.replace(mini_pic.clone());

        let sheet_pic = build();
        self.sheet_cover
            .remove_overlay(&*self.sheet_picture.borrow());
        self.sheet_cover.add_overlay(&sheet_pic);
        self.sheet_picture.replace(sheet_pic.clone());

        (main_pic, mini_pic, sheet_pic)
    }

    pub(super) fn buttons(&self) {
        let length = self.queue.borrow().len();
        let current = self.index.get();
        let (can_prev, can_next) = {
            let order = self.order.borrow();
            (
                order.can_previous(length, current),
                order.can_next(length, current),
            )
        };
        let can_toggle = length > 0 && !self.loading.get();
        let media = self.current_media();
        let icon = if media.is_playing() {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        };

        for btn in [&self.previous, &self.mini_prev, &self.sheet_prev] {
            btn.set_sensitive(can_prev);
        }
        for btn in [&self.next, &self.mini_next, &self.sheet_next] {
            btn.set_sensitive(can_next);
        }
        for btn in [&self.toggle, &self.mini_toggle, &self.sheet_toggle] {
            btn.set_sensitive(can_toggle);
            btn.set_icon_name(icon);
        }
        self.sync_mpris();
    }

    pub(super) fn sync_volume_ui(&self, value: f64) {
        let icon = if value <= 0.001 {
            "audio-volume-muted-symbolic"
        } else if value < 0.34 {
            "audio-volume-low-symbolic"
        } else if value < 0.67 {
            "audio-volume-medium-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        for btn in [
            &self.volume_button,
            &self.mini_volume_button,
            &self.sheet_volume_button,
        ] {
            btn.set_icon_name(icon);
        }
        for btn in [
            &self.mute_button,
            &self.mini_mute_button,
            &self.sheet_mute_button,
        ] {
            btn.set_icon_name(icon);
        }
        let pct = (value * 100.0).round() as u32;
        let text = format!("{pct}%");
        for lbl in [
            &self.volume_label,
            &self.mini_volume_label,
            &self.sheet_volume_label,
        ] {
            lbl.set_text(&text);
        }
        self.sync_mpris();
    }

    pub(super) fn sync_time(&self) {
        let media = self.current_media();
        let duration = media.duration().max(0) as f64 / 1_000_000.0;
        let position = media.timestamp().max(0) as f64 / 1_000_000.0;
        let total_text = time(duration as u64);
        self.total.set_text(&total_text);
        self.sheet_total.set_text(&total_text);
        let seekable = self.loaded.get() && duration > 0.0 && media.is_seekable();
        for scale in [&self.seek, &self.mini_seek, &self.sheet_seek] {
            scale.set_sensitive(seekable);
        }
        let upper = duration.max(1.0);
        if (self.seek_adjustment.upper() - upper).abs() > f64::EPSILON {
            self.seek_adjustment.set_upper(upper);
        }
        // 拖动时由用户控制滑块。提交跳转后，在媒体定位完成前继续显示目标位置。
        if self.dragging.get() {
            return;
        }
        if let Some(target) = self.seek_target.get() {
            if media.is_seeking() {
                let target_text = time(target as u64);
                self.elapsed.set_text(&target_text);
                self.sheet_elapsed.set_text(&target_text);
                self.seek_adjustment.set_value(target.clamp(0.0, upper));
                return;
            }
            self.seek_target.set(None);
        }
        let pos_text = time(position as u64);
        self.elapsed.set_text(&pos_text);
        self.sheet_elapsed.set_text(&pos_text);
        self.seek_adjustment.set_value(position.clamp(0.0, upper));
        self.sync_lyric_position(self.current_lyric_position_ms());
        self.sync_mpris();
    }
}
