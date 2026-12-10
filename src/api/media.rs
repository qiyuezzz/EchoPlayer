//! 获取可播放音源、封面与歌词，并为音频流提供地址刷新和首次连接。

use super::{Api, Error, Result};
use qqmusic_api::media::best_playable;
use qqmusic_api::modules::song::{SongFileInfo, SpecialSongFileType};
use qqmusic_api::playback::normalize_cdn_url;
use qqmusic_api::{Credential, ErrorCategory};
use reqwest::Url;

pub struct Playback {
    pub url: String,
    pub preview: bool,
}

impl Api {
    pub async fn playback(&self, mid: &str, credential: Option<&Credential>) -> Result<Playback> {
        let song = self.song(mid).await?;
        match best_playable(&self.client.song, &song, credential, false).await {
            Ok(source) => Ok(Playback {
                url: source.url,
                preview: false,
            }),
            Err(err) => {
                if !matches!(
                    err.category(),
                    ErrorCategory::Auth | ErrorCategory::Network | ErrorCategory::RateLimit
                ) && !song.file.media_mid.is_empty()
                {
                    let info = SongFileInfo::new(&song.mid)
                        .with_song_type(song.r#type)
                        .with_media_mid(&song.file.media_mid)
                        .with_type_ref(&SpecialSongFileType::Try);
                    if let Ok(urls) = self
                        .client
                        .song
                        .get_song_urls(&[info], &SpecialSongFileType::Try, credential)
                        .await
                        && let Some(item) = urls.data.first()
                        && item.result == 0
                        && !item.purl.trim().is_empty()
                        && let Ok(url) =
                            normalize_cdn_url("https://isure.stream.qqmusic.qq.com/", &item.purl)
                    {
                        return Ok(Playback { url, preview: true });
                    }
                }
                Err(Error::from_qm(err))
            }
        }
    }

    pub async fn refresh_audio_url(
        &self,
        mid: &str,
        credential: Option<&Credential>,
    ) -> Result<String> {
        let playback = self.playback(mid, credential).await?;
        let valid_url = media_url(&playback.url)
            .ok_or_else(|| Error::new("音频播放地址无效，请尝试其他歌曲"))?;
        Ok(valid_url.into())
    }

    pub async fn open_audio(
        &self,
        url: &str,
        runtime: tokio::runtime::Handle,
    ) -> Result<crate::stream::OpenedAudio> {
        let valid_url =
            media_url(url).ok_or_else(|| Error::new("音频播放地址无效，请尝试其他歌曲"))?;
        crate::stream::OpenedAudio::open(self.stream_http.clone(), valid_url.into(), runtime)
            .await
            .map_err(|_| Error::new("音频流连接失败，请检查网络或尝试其他歌曲"))
    }

    pub async fn artwork(&self, url: String) -> Option<Vec<u8>> {
        let url = media_url(&url)?;
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(bytes)
    }

    pub async fn lyrics(
        &self,
        mid: &str,
        song_type: i64,
    ) -> Result<Option<crate::lyrics::TrackLyrics>> {
        if mid.is_empty() || mid.len() > 64 || !mid.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(Error::new("无效的 QQ 音乐歌曲标识"));
        }
        if let Some(cached) = self
            .lyrics_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(mid)
            .cloned()
        {
            return Ok(cached);
        }

        // 优先请求 QRC。响应成功但没有可解析的歌词时，再尝试普通 LRC。
        let qrc_resp = self
            .client
            .lyric
            .get_lyric(mid, song_type, true, true, false, false)
            .await
            .map_err(Error::from_qm)?;
        let mut parsed = crate::lyrics::TrackLyrics::from_response(&qrc_resp);
        if parsed.is_none()
            && let Ok(lrc_resp) = self
                .client
                .lyric
                .get_lyric(mid, song_type, false, true, false, false)
                .await
        {
            parsed = crate::lyrics::TrackLyrics::from_response(&lrc_resp);
        }

        let mut cache = self.lyrics_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 100 {
            cache.clear();
        }
        cache.insert(mid.to_owned(), parsed.clone());
        Ok(parsed)
    }
}

pub(super) fn media_url(value: &str) -> Option<Url> {
    let value = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.to_owned()
    };
    let url = Url::parse(&value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}
