//! 管理扫码、OAuth 和会话恢复，共用账号资料校验及系统凭据库读写逻辑。

use super::{Api, Error, Result};
use qqmusic_api::auth::{
    DesktopQrPoll, OAuthExchange, create_desktop_qr, exchange_oauth_code, poll_desktop_qr,
};
use qqmusic_api::models::login::{QR, QRCodeLoginEvents, QRLoginType};
use qqmusic_api::{CancellationToken, Credential, ErrorCategory, OAuthLoginProvider};
use std::time::{SystemTime, UNIX_EPOCH};

const SERVICE: &str = crate::APP_ID;
const ACCOUNT: &str = "qqmusic-session";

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

#[derive(Clone)]
pub struct AccountProfile {
    pub nickname: String,
    pub avatar_url: Option<String>,
}

impl Api {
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
                let challenge = create_desktop_qr(&self.client, now_ms(), CancellationToken::new())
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

// 系统凭据库调用是同步的，读写都放在阻塞线程池中。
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
