//! 管理二维码展示、扫码状态轮询、超时和重试。对话框关闭或重新生成后，旧任务退出。

use super::{QR_SIZE, QrView};
use crate::api::{Error, QrChannel, QrPoll, Result};
use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, glib};
use qqmusic_api::models::login::QR;
use std::time::{Duration, Instant};

impl QrView {
    fn active(&self) -> bool {
        self.generation.get() == self.id && self.dialog.upgrade().is_some_and(|d| d.is_mapped())
    }

    fn status(&self, message: &str) {
        if self.active()
            && let Some(label) = self.status.upgrade()
        {
            label.set_text(message);
        }
    }

    pub(super) async fn run(&self, channel: QrChannel, scanner: &'static str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let api = ui.api.clone();
        let runtime = ui.runtime.clone();
        // 轮询可能持续数分钟，只保留网络请求所需的对象，让窗口可以正常释放。
        drop(ui);

        let qr = match request(&runtime, {
            let api = api.clone();
            async move { api.create_qr(channel).await }
        })
        .await
        {
            Ok(qr) => qr,
            Err(error) => {
                self.reset(&error.message);
                return;
            }
        };

        if !self.active() {
            return;
        }
        if let Err(err) = self.show_qr(&qr, scanner) {
            self.reset(&err.message);
            return;
        }

        let deadline = Instant::now() + Duration::from_secs(180);
        let mut missed_polls = 0;
        while self.active() && Instant::now() < deadline {
            glib::timeout_future(Duration::from_millis(2500)).await;
            if !self.active() {
                break;
            }
            let result = request(&runtime, {
                let (api, qr) = (api.clone(), qr.clone());
                async move { api.poll_qr(&qr).await }
            })
            .await;
            let poll = match result {
                Ok(poll) => {
                    missed_polls = 0;
                    poll
                }
                Err(error) if !error.auth_expired && missed_polls < 2 => {
                    missed_polls += 1;
                    self.status("暂时无法获取扫码状态，正在重试…");
                    continue;
                }
                Err(error) => {
                    self.reset(&error.message);
                    return;
                }
            };
            match poll {
                QrPoll::Waiting => self.status(&format!("请用{scanner}扫码。")),
                QrPoll::Scanned => self.status("已扫码，请在手机上确认并等待登录完成。"),
                QrPoll::Expired => {
                    self.reset("二维码已过期，请重新生成。");
                    return;
                }
                QrPoll::Refused => {
                    self.reset("手机端取消了本次登录，请重新生成二维码。");
                    return;
                }
                QrPoll::Done(credential, profile) => {
                    if self.active()
                        && let Some(ui) = self.ui.upgrade()
                    {
                        if let Some(dialog) = self.dialog.upgrade() {
                            dialog.close();
                        }
                        ui.finish_login(*credential, profile);
                        ui.report("已登录 QQ 音乐");
                    }
                    return;
                }
            }
        }

        if self.active() {
            self.reset("二维码已超时，请重新生成。");
        }
    }

    fn show_qr(&self, qr: &QR, scanner: &str) -> Result<()> {
        let loader = gdk_pixbuf::PixbufLoader::new();
        let load = loader.write(&qr.data);
        let close = loader.close();
        let invalid = || Error::new("无法显示二维码，请重新生成");
        load.and(close).map_err(|_| invalid())?;
        let pixbuf = loader
            .pixbuf()
            .and_then(|px| px.scale_simple(QR_SIZE, QR_SIZE, gdk_pixbuf::InterpType::Nearest))
            .ok_or_else(invalid)?;
        if let Some(picture) = self.picture.upgrade() {
            picture.set_paintable(Some(&gdk::Texture::for_pixbuf(&pixbuf)));
        }
        if let Some(card) = self.qr_card.upgrade() {
            card.set_visible(true);
        }
        self.status(&format!("请用{scanner}扫码。"));
        Ok(())
    }

    fn reset(&self, message: &str) {
        if !self.active() {
            return;
        }
        self.status(message);
        if let Some(card) = self.qr_card.upgrade() {
            card.set_visible(false);
        }
        if let Some(channels) = self.channels.upgrade() {
            channels.set_sensitive(true);
        }
        if let Some(quick_btn) = self.quick_btn.upgrade() {
            quick_btn.set_sensitive(true);
        }
        if let Some(start) = self.start.upgrade() {
            start.set_label("重新生成");
            start.set_sensitive(true);
        }
    }
}

async fn request<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    future: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    runtime
        .spawn(future)
        .await
        .unwrap_or_else(|_| Err(Error::new("网络任务已中断")))
}
