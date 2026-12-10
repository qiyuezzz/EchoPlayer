//! 按账号缓存收藏歌曲，协调分页查询、单曲状态查询和收藏写入后的结果确认。

use super::{Api, Error, Result};
use qqmusic_api::account::{AccountRead, AccountWrite, WriteOutcome, read_page, write_checked};
use qqmusic_api::models::songlist::GetSonglistDetailResponse;
use qqmusic_api::{CancellationToken, Credential, ErrorCategory, Song};
use serde_json::{Value, json};
use std::collections::HashSet;

const MAX_LIKED_PAGES: usize = 20;

#[derive(Default)]
pub(super) struct LikedCache {
    musicid: i64,
    loaded: bool,
    complete: bool,
    mids: HashSet<String>,
    ids: HashSet<i64>,
}

impl LikedCache {
    fn reset_for(&mut self, musicid: i64) {
        if self.musicid != musicid {
            self.musicid = musicid;
            self.loaded = false;
            self.complete = false;
            self.mids.clear();
            self.ids.clear();
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// 命中即可确认已收藏。只有当前账号的列表完整时，未命中才能判定为未收藏。
    /// 账号不匹配或缓存不完整且未命中时返回 None，由调用方继续查询。
    fn contains(&self, musicid: i64, mid: &str, id: Option<i64>) -> Option<bool> {
        if self.musicid != musicid {
            return None;
        }
        if self.mids.contains(mid)
            || id.is_some_and(|song_id| song_id > 0 && self.ids.contains(&song_id))
        {
            return Some(true);
        }
        if self.loaded && self.complete {
            return Some(false);
        }
        None
    }

    fn insert_songs(&mut self, musicid: i64, songs: &[Song]) {
        self.reset_for(musicid);
        for song in songs {
            if !song.mid.is_empty() {
                self.mids.insert(song.mid.clone());
            }
            if song.id > 0 {
                self.ids.insert(song.id);
            }
        }
    }

    fn set_song(&mut self, musicid: i64, mid: &str, id: i64, liked: bool) {
        self.reset_for(musicid);
        if liked {
            if !mid.is_empty() {
                self.mids.insert(mid.to_owned());
            }
            if id > 0 {
                self.ids.insert(id);
            }
        } else {
            self.mids.remove(mid);
            if id > 0 {
                self.ids.remove(&id);
            }
        }
    }
}

impl Api {
    pub fn remember_liked_songs(&self, musicid: i64, songs: &[Song]) {
        self.liked_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert_songs(musicid, songs);
    }

    async fn load_liked_cache(&self, credential: &Credential, force_refresh: bool) -> Result<bool> {
        if !force_refresh {
            let cache = self.liked_cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache.musicid == credential.musicid && cache.loaded {
                return Ok(cache.complete);
            }
        }

        let client = self.client_for(Some(credential))?;
        let mut mids = HashSet::new();
        let mut ids = HashSet::new();
        let mut offset = 0u64;
        let mut complete = false;

        for _ in 0..MAX_LIKED_PAGES {
            let page = read_page(
                &client,
                credential,
                AccountRead::FavoriteSongs,
                offset,
                100,
                CancellationToken::new(),
            )
            .await
            .map_err(Error::from_qm)?;
            let bytes = page.compatibility_json().map_err(Error::from_qm)?;
            let songs = parse_liked_page_songs(&bytes)?;
            self.remember(&songs);
            for song in &songs {
                if !song.mid.is_empty() {
                    mids.insert(song.mid.clone());
                }
                if song.id > 0 {
                    ids.insert(song.id);
                }
            }
            match page.next_offset {
                Some(next) if next > offset => offset = next,
                _ => {
                    complete = true;
                    break;
                }
            }
        }

        let mut cache = self.liked_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.musicid = credential.musicid;
        cache.loaded = true;
        cache.complete = complete;
        cache.mids = mids;
        cache.ids = ids;
        Ok(complete)
    }

    pub async fn liked(&self, mid: &str, id: Option<i64>, credential: &Credential) -> Result<bool> {
        if let Some(known) = self
            .liked_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(credential.musicid, mid, id)
        {
            return Ok(known);
        }

        match self.load_liked_cache(credential, false).await {
            Ok(complete) => {
                if let Some(known) = self
                    .liked_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(credential.musicid, mid, id)
                {
                    return Ok(known);
                }
                if complete {
                    return Ok(false);
                }
            }
            Err(err) if err.auth_expired => return Err(err),
            Err(_) => {}
        }

        let client = self.client_for(Some(credential))?;
        match client
            .song
            .raw_is_song_fan_by_mid(
                json!({ "v_songMid": [mid], "songmid": [mid] }),
                Some(credential),
            )
            .await
        {
            Ok(data) => Ok(parse_song_fan_flag(&data, mid).unwrap_or(false)),
            Err(err) if err.category() == ErrorCategory::Auth => Err(Error::from_qm(err)),
            Err(_) => Ok(false),
        }
    }

    pub async fn set_liked(
        &self,
        mid: &str,
        id: Option<i64>,
        song_type: i64,
        liked: bool,
        credential: &Credential,
    ) -> Result<()> {
        let (song_id, resolved_song_type) = match id.filter(|id| *id > 0) {
            Some(id) => (id, song_type.max(0)),
            None => {
                let song = self.song(mid).await?;
                if song.id <= 0 {
                    return Err(Error::new("该歌曲暂不支持操作红心"));
                }
                (song.id, song.r#type.max(0))
            }
        };

        let client = self.client_for(Some(credential))?;
        let outcome = write_checked(
            &client,
            credential,
            AccountWrite::FavoriteSong {
                add: liked,
                song_id,
                song_type: resolved_song_type,
            },
            CancellationToken::new(),
        )
        .await
        .map_err(Error::from_qm)?;
        match outcome {
            WriteOutcome::Accepted => {
                self.liked_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_song(credential.musicid, mid, song_id, liked);
                Ok(())
            }
            WriteOutcome::Rejected => Err(Error::new("QQ 音乐未接受收藏操作")),
            // 写入可能已在服务端生效，先回读确认，避免重复提交同一操作。
            WriteOutcome::Unknown => {
                if self.load_liked_cache(credential, true).await.is_ok() {
                    let confirmed = self
                        .liked_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(credential.musicid, mid, Some(song_id));
                    if confirmed == Some(liked) {
                        return Ok(());
                    }
                }
                Err(Error::new("收藏结果暂无法确认，请刷新查看"))
            }
        }
    }
}
pub(crate) fn parse_liked_page_songs(bytes: &[u8]) -> Result<Vec<Song>> {
    let envelope: Value =
        serde_json::from_slice(bytes).map_err(|_| Error::new("收藏列表解析失败"))?;
    let data = envelope
        .pointer("/req/data")
        .or_else(|| envelope.pointer("/req_0/data"))
        .ok_or_else(|| Error::new("收藏列表结构已变化"))?;
    let detail: GetSonglistDetailResponse =
        serde_json::from_value(data.clone()).map_err(|_| Error::new("收藏歌曲解析失败"))?;
    Ok(detail.songs)
}

fn parse_song_fan_flag(data: &Value, mid: &str) -> Option<bool> {
    let flag = data["m_isFan"]
        .get(mid)
        .or_else(|| data["map_isFan"].get(mid))
        .or_else(|| data["v_isFan"].get(0))
        .or_else(|| data["isFan"].get(0))
        .or_else(|| data["is_fan"].get(0))?;
    flag.as_bool()
        .or_else(|| flag.as_i64().map(|n| n != 0))
        .or_else(|| flag.as_str().map(|s| s == "1" || s == "true"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liked_cache_tracks_songs_mutations_and_account_switches() {
        let mut cache = LikedCache::default();
        assert_eq!(cache.contains(101, "mid1", Some(1)), None);

        let song = Song {
            id: 42,
            mid: "mid42".into(),
            ..Default::default()
        };
        cache.insert_songs(101, std::slice::from_ref(&song));
        cache.loaded = true;
        cache.complete = true;

        assert_eq!(cache.contains(101, "mid42", Some(42)), Some(true));
        assert_eq!(cache.contains(101, "other", Some(42)), Some(true));
        assert_eq!(cache.contains(101, "missing", Some(99)), Some(false));
        assert_eq!(cache.contains(202, "mid42", Some(42)), None);

        cache.set_song(101, "mid42", 42, false);
        assert_eq!(cache.contains(101, "mid42", Some(42)), Some(false));

        cache.set_song(101, "mid99", 99, true);
        assert_eq!(cache.contains(101, "mid99", None), Some(true));

        cache.set_song(202, "mid7", 7, true);
        assert_eq!(cache.contains(101, "mid99", None), None);
        assert_eq!(cache.contains(202, "mid7", Some(7)), Some(true));
    }

    #[test]
    fn parses_liked_page_songs_and_fan_flags() {
        let bytes = serde_json::to_vec(&json!({
            "code": 0,
            "req": {
                "code": 0,
                "data": {
                    "songlist": [
                        { "id": 123, "mid": "001abc", "name": "Song A", "title": "Song A" }
                    ]
                }
            }
        }))
        .unwrap();
        let songs = parse_liked_page_songs(&bytes).unwrap();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].id, 123);
        assert_eq!(songs[0].mid, "001abc");

        assert_eq!(
            parse_song_fan_flag(&json!({ "m_isFan": { "001abc": 1 } }), "001abc"),
            Some(true)
        );
        assert_eq!(
            parse_song_fan_flag(&json!({ "v_isFan": [0] }), "001abc"),
            Some(false)
        );
        assert_eq!(parse_song_fan_flag(&json!({}), "001abc"), None);
    }
}
