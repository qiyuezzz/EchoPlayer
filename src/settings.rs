//! 定义播放模式和偏好设置，负责本地配置读写及偏好对话框。

use std::{fs, path::PathBuf, rc::Rc};

use adw::prelude::*;
use serde_json::json;

use crate::ui::Ui;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayMode {
    #[default]
    Sequential,
    RepeatOne,
    Shuffle,
}

impl PlayMode {
    pub fn next(self) -> Self {
        match self {
            Self::Sequential => Self::RepeatOne,
            Self::RepeatOne => Self::Shuffle,
            Self::Shuffle => Self::Sequential,
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Sequential => "media-playlist-consecutive-symbolic",
            Self::RepeatOne => "media-playlist-repeat-song-symbolic",
            Self::Shuffle => "media-playlist-shuffle-symbolic",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sequential => "顺序播放",
            Self::RepeatOne => "单曲循环",
            Self::Shuffle => "随机播放",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::RepeatOne => "repeat_one",
            Self::Shuffle => "shuffle",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "repeat_one" => Self::RepeatOne,
            "shuffle" => Self::Shuffle,
            _ => Self::Sequential,
        }
    }

    pub fn mpris_loop_status(self) -> &'static str {
        match self {
            Self::RepeatOne => "Track",
            Self::Sequential | Self::Shuffle => "None",
        }
    }

    pub fn is_shuffle(self) -> bool {
        matches!(self, Self::Shuffle)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub cover_gradient: bool,
    pub top_bar_lyrics: bool,
    pub play_mode: PlayMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cover_gradient: true,
            top_bar_lyrics: true,
            play_mode: PlayMode::Sequential,
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("echoplayer").join("settings.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Self::default();
        };
        Self {
            cover_gradient: value["cover_gradient"].as_bool().unwrap_or(true),
            top_bar_lyrics: value["top_bar_lyrics"].as_bool().unwrap_or(true),
            play_mode: value["play_mode"]
                .as_str()
                .map(PlayMode::parse)
                .unwrap_or_default(),
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = json!({
            "cover_gradient": self.cover_gradient,
            "top_bar_lyrics": self.top_bar_lyrics,
            "play_mode": self.play_mode.as_str(),
        });
        if let Ok(serialized) = serde_json::to_string_pretty(&body) {
            let _ = fs::write(path, serialized);
        }
    }
}

pub fn show(ui: &Rc<Ui>) {
    let dialog = adw::PreferencesDialog::builder().title("偏好设置").build();
    let page = adw::PreferencesPage::builder()
        .title("外观")
        .icon_name("preferences-desktop-appearance-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("外观")
        .description("自定义播放器视觉效果")
        .build();

    let gradient_row = adw::SwitchRow::builder()
        .title("封面动态渐变背景")
        .subtitle("根据当前播放歌曲的专辑封面提取主色调，为窗口呈现柔和渐变背景")
        .active(ui.theme.is_enabled())
        .build();

    let weak_ui = Rc::downgrade(ui);
    gradient_row.connect_active_notify(move |row| {
        if let Some(ui) = weak_ui.upgrade() {
            ui.set_cover_gradient(row.is_active());
        }
    });

    group.add(&gradient_row);
    page.add(&group);

    let lyrics_group = adw::PreferencesGroup::builder()
        .title("歌词与系统集成")
        .build();
    let top_bar_row = adw::SwitchRow::builder()
        .title("顶部栏同步显示歌词")
        .subtitle("播放时通过 MPRIS 同步当前句歌词，在 GNOME 顶部栏及媒体控制扩展中显示")
        .active(ui.top_bar_lyrics())
        .build();
    let weak_ui_lyrics = Rc::downgrade(ui);
    top_bar_row.connect_active_notify(move |row| {
        if let Some(ui) = weak_ui_lyrics.upgrade() {
            ui.set_top_bar_lyrics(row.is_active());
        }
    });
    lyrics_group.add(&top_bar_row);
    page.add(&lyrics_group);

    dialog.add(&page);
    dialog.present(Some(&ui.window));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_mode_cycles_and_parses() {
        assert_eq!(PlayMode::Sequential.next(), PlayMode::RepeatOne);
        assert_eq!(PlayMode::RepeatOne.next(), PlayMode::Shuffle);
        assert_eq!(PlayMode::Shuffle.next(), PlayMode::Sequential);

        for mode in [PlayMode::Sequential, PlayMode::RepeatOne, PlayMode::Shuffle] {
            assert_eq!(PlayMode::parse(mode.as_str()), mode);
        }
        assert_eq!(PlayMode::parse("unknown"), PlayMode::Sequential);
        assert_eq!(PlayMode::RepeatOne.mpris_loop_status(), "Track");
        assert_eq!(PlayMode::Sequential.mpris_loop_status(), "None");
        assert!(PlayMode::Shuffle.is_shuffle());
        assert!(!PlayMode::Sequential.is_shuffle());
    }
}
