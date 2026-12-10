//! 将播放状态和曲目信息编码为 D-Bus 属性，计算需要通知客户端的变化。

use super::{MprisMetadata, MprisState, PLAYER_IFACE};
use adw::prelude::*;
use gtk::glib;

/// 仅编码相对上次状态发生变化的属性。没有变化时返回 None，避免重复发送总线信号。
pub fn build_changed_properties(prev: &MprisState, next: &MprisState) -> Option<glib::Variant> {
    let dict = glib::VariantDict::new(None);
    let mut any = false;

    if prev.playback_status != next.playback_status {
        dict.insert("PlaybackStatus", next.playback_status);
        any = true;
    }
    if prev.loop_status != next.loop_status {
        dict.insert("LoopStatus", next.loop_status);
        any = true;
    }
    if prev.shuffle != next.shuffle {
        dict.insert("Shuffle", next.shuffle);
        any = true;
    }
    if prev.can_go_next != next.can_go_next {
        dict.insert("CanGoNext", next.can_go_next);
        any = true;
    }
    if prev.can_go_previous != next.can_go_previous {
        dict.insert("CanGoPrevious", next.can_go_previous);
        any = true;
    }
    if prev.can_play != next.can_play {
        dict.insert("CanPlay", next.can_play);
        any = true;
    }
    if prev.can_pause != next.can_pause {
        dict.insert("CanPause", next.can_pause);
        any = true;
    }
    if prev.can_seek != next.can_seek {
        dict.insert("CanSeek", next.can_seek);
        any = true;
    }
    if (prev.volume - next.volume).abs() > 1e-4 {
        dict.insert("Volume", next.volume.clamp(0.0, 1.0));
        any = true;
    }
    if prev.metadata != next.metadata {
        let meta = metadata_to_variant(&next.metadata);
        dict.insert_value("Metadata", &meta);
        any = true;
    }

    if !any {
        return None;
    }

    Some(glib::Variant::tuple_from_iter([
        PLAYER_IFACE.to_variant(),
        dict.end(),
        Vec::<String>::new().to_variant(),
    ]))
}

pub fn metadata_to_variant(meta: &MprisMetadata) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    if let Some(track_id) = &meta.track_id
        && let Ok(path) = glib::variant::ObjectPath::try_from(track_id.as_str())
    {
        dict.insert("mpris:trackid", &path);
    }
    if !meta.title.is_empty() {
        dict.insert("xesam:title", meta.title.as_str());
    }
    if !meta.artists.is_empty() {
        dict.insert("xesam:artist", &meta.artists);
    }
    if !meta.album.is_empty() {
        dict.insert("xesam:album", meta.album.as_str());
    }
    if meta.length_us > 0 {
        dict.insert("mpris:length", meta.length_us);
    }
    if let Some(art_url) = &meta.art_url
        && !art_url.is_empty()
    {
        dict.insert("mpris:artUrl", art_url.as_str());
    }
    if let Some(lyrics) = &meta.lyrics
        && !lyrics.is_empty()
    {
        dict.insert("xesam:asText", lyrics.as_str());
    }
    dict.end()
}

pub fn track_object_path(mid: &str) -> String {
    let sanitized: String = mid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let suffix = if sanitized.is_empty() {
        "unknown"
    } else {
        sanitized.as_str()
    };
    format!("/io/github/echoplayer/track/{suffix}")
}

pub fn split_artists(artist: &str) -> Vec<String> {
    artist
        .split(" / ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}
