//! 封装 QQ 音乐客户端、共享缓存和错误转换。子模块按会话、传输、媒体和收藏划分请求逻辑。

mod favorites;
mod media;
mod session;
mod transport;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use qqmusic_api::{Client, Credential, ErrorCategory, QmError, Song};

use favorites::LikedCache;
pub(crate) use favorites::parse_liked_page_songs;
use media::media_url;
pub use session::{AccountProfile, QrChannel, QrPoll};
use transport::new_qq_client;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    pub auth_expired: bool,
    pub message: String,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            auth_expired: false,
            message: message.into(),
        }
    }

    pub fn from_qm(error: QmError) -> Self {
        let auth_expired = error.category() == ErrorCategory::Auth;
        let message = match error.category() {
            ErrorCategory::Auth => "QQ 音乐登录已失效，请重新登录",
            ErrorCategory::Permission => "当前账号无权访问此内容，或需要会员权限",
            ErrorCategory::Network => "QQ 音乐连接失败，请检查网络后重试",
            ErrorCategory::RateLimit => "QQ 音乐请求过于频繁，请稍后重试",
            ErrorCategory::NotFound => "QQ 音乐暂无此内容",
            _ => "QQ 音乐请求失败，请稍后重试",
        };
        Self {
            auth_expired,
            message: message.into(),
        }
    }

    pub fn login(stage: &str, error: QmError) -> Self {
        let auth_expired = error.category() == ErrorCategory::Auth;
        let code = match &error {
            QmError::GlobalApi { code, .. }
            | QmError::CgiApi { code, .. }
            | QmError::Login { code, .. } => Some(*code),
            QmError::Http { status, .. } => Some(i64::from(*status)),
            _ => None,
        };
        let detail = match &error {
            QmError::Protocol { message, .. } | QmError::ApiData(message) => {
                login_protocol_detail(message).to_owned()
            }
            QmError::Deserialize(_) => "音乐登录凭据格式不兼容，请使用 QQ 快捷登录".to_owned(),
            _ => Self::from_qm(error).message,
        };
        let message = if let Some(code) = code {
            format!("{stage}失败（代码 {code}）：{detail}")
        } else {
            format!("{stage}失败：{detail}")
        };
        Self {
            auth_expired,
            message,
        }
    }
}

fn login_protocol_detail(reason: &str) -> &'static str {
    match reason {
        "invalid ptuiCB callback envelope"
        | "invalid ptuiCB argument"
        | "missing ptuiCB separator"
        | "unterminated ptuiCB argument"
        | "unrecognized QR login status" => "二维码状态响应不兼容，请重试或使用 QQ 快捷登录",
        "missing check_sig callback"
        | "invalid check_sig URL"
        | "check_sig did not redirect"
        | "missing p_skey" => "QQ 扫码确认未返回有效会话，请改用 QQ 快捷登录",
        "authorize did not redirect"
        | "authorization redirect contract mismatch"
        | "authorization redirect returned an error"
        | "missing or duplicate authorization code"
        | "unexpected QR redirect endpoint"
        | "ambiguous QR response header" => "QQ 授权跳转异常，请使用 QQ 快捷登录",
        "exchange business failure" => "QQ 音乐登录服务拒绝了此次授权",
        "invalid or conflicting music identity" | "missing music key" | "invalid login data" => {
            "音乐登录服务未返回有效的账号凭据"
        }
        _ => "登录响应异常，请重试或切换登录方式",
    }
}

#[derive(Clone)]
pub struct Api {
    pub client: Arc<Client>,
    http: reqwest::Client,
    stream_http: reqwest::Client,
    songs: Arc<Mutex<HashMap<String, Song>>>,
    lyrics_cache: Arc<Mutex<HashMap<String, Option<crate::lyrics::TrackLyrics>>>>,
    liked_cache: Arc<Mutex<LikedCache>>,
}

impl Api {
    pub fn new() -> Result<Self> {
        let client = new_qq_client(None).map_err(Error::from_qm)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(22))
            .build()
            .map_err(|_| Error::new("无法初始化网络连接"))?;
        let stream_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.stop()
                } else if media_url(attempt.url().as_str()).is_some() {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .connect_timeout(Duration::from_secs(6))
            .read_timeout(Duration::from_secs(6))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .map_err(|_| Error::new("无法初始化音频流网络客户端"))?;
        Ok(Self {
            client: Arc::new(client),
            http,
            stream_http,
            songs: Arc::new(Mutex::new(HashMap::new())),
            lyrics_cache: Arc::new(Mutex::new(HashMap::new())),
            liked_cache: Arc::new(Mutex::new(LikedCache::default())),
        })
    }

    pub fn remember(&self, songs: &[Song]) {
        let mut cache = self.songs.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() + songs.len() > 1500 {
            cache.clear();
        }
        for song in songs {
            if !song.mid.is_empty() {
                cache.insert(song.mid.clone(), song.clone());
            }
        }
    }

    pub fn client_for(&self, credential: Option<&Credential>) -> Result<Client> {
        match credential {
            Some(cred) => new_qq_client(Some(cred.clone())).map_err(Error::from_qm),
            None => Ok((*self.client).clone()),
        }
    }

    pub async fn song(&self, mid: &str) -> Result<Song> {
        if mid.is_empty() || mid.len() > 64 || !mid.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(Error::new("无效的 QQ 音乐歌曲标识"));
        }
        if let Some(song) = self
            .songs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(mid)
            .cloned()
        {
            return Ok(song);
        }
        let detail = self
            .client
            .song
            .get_detail(mid)
            .await
            .map_err(Error::from_qm)?;
        if detail.track.mid != mid {
            return Err(Error::new("QQ 音乐歌曲信息不匹配"));
        }
        self.remember(std::slice::from_ref(&detail.track));
        Ok(detail.track)
    }
}
