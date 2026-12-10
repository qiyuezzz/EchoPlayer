use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use qqmusic_api::{
    ApiTransport, CancellationToken, Client, Credential, ErrorCategory, HttpBody,
    OAuthLoginProvider, Platform, QmError, ReqwestApiTransport, RetryClass, Song,
    TransportRequest, TransportResponse,
    account::{AccountRead, AccountWrite, WriteOutcome, read_page, write_checked},
    auth::{
        DesktopQrPoll, OAuthExchange, create_desktop_qr, exchange_oauth_code, poll_desktop_qr,
    },
    media::best_playable,
    models::{
        login::{QR, QRCodeLoginEvents, QRLoginType},
        songlist::GetSonglistDetailResponse,
    },
    modules::song::{SongFileInfo, SpecialSongFileType},
    playback::normalize_cdn_url,
};
use reqwest::Url;
use serde_json::{Value, json};

pub type Result<T> = std::result::Result<T, Error>;

const SERVICE: &str = "io.github.echoplayer.Desktop";
const ACCOUNT: &str = "qqmusic-session";
const MAX_LIKED_PAGES: usize = 20;

#[derive(Default)]
struct LikedCache {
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

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn contains(&self, musicid: i64, mid: &str, id: Option<i64>) -> Option<bool> {
        if self.musicid != musicid {
            return None;
        }
        if self.mids.contains(mid) || id.is_some_and(|song_id| song_id > 0 && self.ids.contains(&song_id)) {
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
            QmError::Deserialize(_) => {
                "音乐登录凭据格式不兼容，请使用 QQ 快捷登录".to_owned()
            }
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

struct LoginTransport {
    inner: Arc<dyn ApiTransport>,
}

impl LoginTransport {
    fn new(inner: Arc<dyn ApiTransport>) -> Self {
        Self { inner }
    }
}

#[async_trait::async_trait]
impl ApiTransport for LoginTransport {
    async fn execute(
        &self,
        mut request: TransportRequest,
    ) -> qqmusic_api::Result<TransportResponse> {
        let qr_poll = request.url == "https://ssl.ptlogin2.qq.com/ptqrlogin";
        let exchange = match &request.body {
            HttpBody::Json(body) => {
                body.pointer("/req/module").and_then(|value| value.as_str())
                    == Some("QQConnectLogin.LoginServer")
                    && body.pointer("/req/method").and_then(|value| value.as_str())
                        == Some("QQLogin")
            }
            _ => false,
        };
        if exchange
            || request.url == "https://graph.qq.com/oauth2.0/authorize"
            || request
                .url
                .starts_with("https://ssl.ptlogin2.graph.qq.com/check_sig?")
        {
            request.retry = RetryClass::Write;
        }
        let mut response = self.inner.execute(request).await?;
        if exchange
            && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(code) = [&body["code"], &body["req"]["code"], &body["req_0"]["code"]]
                .into_iter()
                .filter_map(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
                .find(|code| *code != 0)
        {
            return Err(QmError::CgiApi {
                code,
                data: String::new(),
            });
        }
        if qr_poll
            && response.status == 200
            && response.final_url.split('?').next() == Some("https://ssl.ptlogin2.qq.com/ptqrlogin")
            && let Some(body) = normalize_callback(&response.body)
        {
            response.body = body;
        }
        Ok(response)
    }
}

fn normalize_callback(body: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(body)
        .ok()?
        .trim()
        .trim_start_matches('\u{feff}')
        .trim();
    if !text.starts_with("ptuiCB(") {
        return None;
    }
    if text.ends_with(')') {
        Some(format!("{text};").into_bytes())
    } else if text.ends_with(");") && text.as_bytes() != body {
        Some(text.as_bytes().to_vec())
    } else {
        None
    }
}

pub fn new_qq_client(credential: Option<Credential>) -> qqmusic_api::Result<Client> {
    let transport = ReqwestApiTransport::new(Default::default())?;
    Ok(Client::new_with_transport(
        credential,
        Some(Platform::Web),
        Arc::new(LoginTransport::new(Arc::new(transport))),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QrChannel {
    Qq,
    Wechat,
}

pub enum QrPoll {
    Waiting,
    Scanned,
    Expired,
    Refused,
    Done(Box<Credential>, AccountProfile),
}

pub struct Playback {
    pub url: String,
    pub preview: bool,
}

#[derive(Clone)]
pub struct AccountProfile {
    pub nickname: String,
    pub avatar_url: Option<String>,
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

    pub async fn restore_session(&self) -> Option<(Credential, AccountProfile)> {
        let cred = load_saved_credential().await?;
        let mut cred = if cred.is_expired() {
            match self.client.login.refresh_credential(Some(&cred)).await {
                Ok(new_cred) => new_cred,
                Err(_) => return None,
            }
        } else {
            cred
        };
        let profile = self
            .client
            .user
            .get_current_profile(&cred, CancellationToken::new())
            .await;
        let account = account_from_profile(&mut cred, profile).ok()?;
        save_credential(Some(cred.clone())).await;
        Some((cred, account))
    }

    pub async fn exchange_oauth_code(&self, code: &str) -> Result<(Credential, AccountProfile)> {
        let oauth_session = exchange_oauth_code(
            &self.client,
            OAuthExchange {
                provider: OAuthLoginProvider::Qq,
                code,
                gtk: None,
                cookie_header: "",
                now_ms: now_ms(),
            },
            CancellationToken::new(),
        )
        .await
        .map_err(|error| Error::login("QQ 官方授权码交换", error))?;
        self.finalize_credential(oauth_session.credential).await
    }

    pub async fn create_qr(&self, channel: QrChannel) -> Result<QR> {
        match channel {
            QrChannel::Qq => {
                let challenge =
                    create_desktop_qr(&self.client, now_ms(), CancellationToken::new())
                        .await
                        .map_err(|error| Error::login("获取 QQ 二维码", error))?;
                Ok(QR {
                    data: challenge.image,
                    mimetype: challenge.mime_type,
                    identifier: challenge.qrsig,
                    qr_type: QRLoginType::Qq,
                })
            }
            QrChannel::Wechat => self
                .client
                .login
                .get_qrcode(QRLoginType::Wx)
                .await
                .map_err(|error| Error::login("获取微信二维码", error)),
        }
    }

    pub async fn poll_qr(&self, qr: &QR) -> Result<QrPoll> {
        if matches!(qr.qr_type, QRLoginType::Qq) {
            let result = poll_desktop_qr(
                &self.client,
                &qr.identifier,
                now_ms(),
                CancellationToken::new(),
            )
            .await
            .map_err(|error| Error::login("QQ 扫码授权", error))?;
            return match result {
                DesktopQrPoll::WaitingForScan => Ok(QrPoll::Waiting),
                DesktopQrPoll::WaitingForConfirmation => Ok(QrPoll::Scanned),
                DesktopQrPoll::Expired => Ok(QrPoll::Expired),
                DesktopQrPoll::Rejected => Ok(QrPoll::Refused),
                DesktopQrPoll::Confirmed(session) => {
                    let (cred, profile) = self.finalize_credential(session.credential).await?;
                    Ok(QrPoll::Done(Box::new(cred), profile))
                }
            };
        }
        let result = self
            .client
            .login
            .check_qrcode(qr)
            .await
            .map_err(|error| Error::login("微信扫码授权", error))?;
        match result.event {
            QRCodeLoginEvents::Scan => Ok(QrPoll::Waiting),
            QRCodeLoginEvents::Conf => Ok(QrPoll::Scanned),
            QRCodeLoginEvents::Timeout => Ok(QrPoll::Expired),
            QRCodeLoginEvents::Refuse => Ok(QrPoll::Refused),
            QRCodeLoginEvents::Done => {
                let cred = result
                    .credential
                    .ok_or_else(|| Error::new("QQ 音乐未返回有效登录凭据"))?;
                let (cred, profile) = self.finalize_credential(cred).await?;
                Ok(QrPoll::Done(Box::new(cred), profile))
            }
        }
    }

    async fn finalize_credential(
        &self,
        mut credential: Credential,
    ) -> Result<(Credential, AccountProfile)> {
        let profile = self
            .client
            .user
            .get_current_profile(&credential, CancellationToken::new())
            .await;
        let account = account_from_profile(&mut credential, profile)?;
        save_credential(Some(credential.clone())).await;
        Ok((credential, account))
    }

    pub async fn logout(&self) {
        self.liked_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        save_credential(None).await;
    }

    pub fn remember_liked_songs(&self, musicid: i64, songs: &[Song]) {
        self.liked_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert_songs(musicid, songs);
    }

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
                        && let Ok(url) = normalize_cdn_url(
                            "https://isure.stream.qqmusic.qq.com/",
                            &item.purl,
                        )
                    {
                        return Ok(Playback { url, preview: true });
                    }
                }
                Err(Error::from_qm(err))
            }
        }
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
        let valid_url = media_url(url)
            .ok_or_else(|| Error::new("音频播放地址无效，请尝试其他歌曲"))?;
        crate::stream::OpenedAudio::open(
            self.stream_http.clone(),
            valid_url.into(),
            runtime,
        )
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

fn account_from_profile(
    credential: &mut Credential,
    profile: qqmusic_api::Result<qqmusic_api::models::user::CurrentUserProfile>,
) -> Result<AccountProfile> {
    if credential.musicid <= 0 || credential.musickey.trim().is_empty() {
        return Err(Error::new("QQ 音乐授权未返回有效凭据，请重试"));
    }
    match profile {
        Ok(profile) => {
            if let Some(euin) = profile.encrypted_uin {
                credential.encrypt_uin = euin;
            }
            Ok(AccountProfile {
                nickname: profile.nickname,
                avatar_url: profile.avatar_url,
            })
        }
        Err(error) if error.category() == ErrorCategory::Auth => {
            Err(Error::login("验证音乐账号", error))
        }
        Err(_) => Ok(AccountProfile {
            nickname: "QQ 音乐用户".into(),
            avatar_url: None,
        }),
    }
}

async fn load_saved_credential() -> Option<Credential> {
    tokio::task::spawn_blocking(|| {
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).ok()?;
        let secret = entry.get_password().ok()?;
        serde_json::from_str::<Credential>(&secret).ok()
    })
    .await
    .ok()
    .flatten()
}

async fn save_credential(credential: Option<Credential>) {
    let _ = tokio::task::spawn_blocking(move || {
        let Ok(entry) = keyring::Entry::new(SERVICE, ACCOUNT) else {
            return;
        };
        if let Some(credential) = credential {
            if let Ok(secret) = serde_json::to_string(&credential) {
                let _ = entry.set_password(&secret);
            }
        } else {
            let _ = entry.delete_credential();
        }
    })
    .await;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn media_url(value: &str) -> Option<Url> {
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

fn parse_liked_page_songs(bytes: &[u8]) -> Result<Vec<Song>> {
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
    fn normalizes_optional_ptlogin_callback_semicolon() {
        let raw = b"ptuiCB('66','0','','0','waiting','')";
        assert_eq!(
            normalize_callback(raw).unwrap(),
            b"ptuiCB('66','0','','0','waiting','');"
        );
        assert!(normalize_callback(b"ptuiCB('66','0','','0','waiting','');").is_none());
        assert!(normalize_callback(b"<html>error</html>").is_none());
    }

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
