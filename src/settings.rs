use std::{fs, path::PathBuf, rc::Rc};

use adw::prelude::*;
use serde_json::json;

use crate::ui::Ui;

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub cover_gradient: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cover_gradient: true,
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
        });
        if let Ok(serialized) = serde_json::to_string_pretty(&body) {
            let _ = fs::write(path, serialized);
        }
    }
}

pub fn show(ui: &Rc<Ui>) {
    let dialog = adw::PreferencesDialog::builder()
        .title("偏好设置")
        .build();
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
    dialog.add(&page);
    dialog.present(Some(&ui.window));
}
