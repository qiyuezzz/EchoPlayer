//! 将封面缓存为桌面媒体组件可读取的本地文件，并限制缓存文件数量。

use adw::prelude::*;
use gtk::gio;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn normalize_art_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_owned()
    };
    if normalized.starts_with("http://")
        || normalized.starts_with("https://")
        || normalized.starts_with("file://")
    {
        Some(normalized)
    } else {
        None
    }
}

pub fn cached_art_uri(url: &str) -> Option<String> {
    let dir = art_cache_dir()?;
    let path = art_cache_path(&dir, url);
    path.is_file()
        .then(|| gio::File::for_path(&path).uri().to_string())
}

pub fn cache_art_bytes(url: &str, bytes: &[u8]) -> Option<String> {
    let dir = art_cache_dir()?;
    cache_art_bytes_in_dir(&dir, url, bytes)
}

pub(super) fn cache_art_bytes_in_dir(dir: &Path, url: &str, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let normalized = normalize_art_url(url)?;
    fs::create_dir_all(dir).ok()?;
    let target = art_cache_path(dir, &normalized);
    if !target.is_file() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // 先写同目录临时文件，再重命名，避免桌面组件读到尚未写完的封面。
        let tmp = dir.join(format!(".cover-{:016x}-{nonce}.tmp", fnv1a64(&normalized)));
        fs::write(&tmp, bytes).ok()?;
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        prune_art_cache(dir, 24);
    }
    Some(gio::File::for_path(&target).uri().to_string())
}

fn art_cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("echoplayer").join("mpris"))
}

fn art_cache_path(dir: &Path, url: &str) -> PathBuf {
    let normalized = normalize_art_url(url).unwrap_or_else(|| url.to_owned());
    dir.join(format!("cover-{:016x}.img", fnv1a64(&normalized)))
}

fn fnv1a64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn prune_art_cache(dir: &Path, max_files: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !(name.starts_with("cover-") && name.ends_with(".img")) {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    let remove_count = files.len() - max_files;
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}
