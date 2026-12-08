use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, glib};
use qqmusic_api::{
    OAuthLoginProvider,
    auth::oauth_callback_contract,
    models::login::QR,
    modules::LoginApi,
};
use rand::RngCore;
use reqwest::Url;
use webkit6::prelude::*;

use crate::{
    api::{Error, QrChannel, QrPoll, Result},
    ui::{Ui, column, label},
};

const CHANNELS: [(QrChannel, &str); 2] = [(QrChannel::Qq, "手机 QQ"), (QrChannel::Wechat, "微信")];
const QR_SIZE: i32 = 180;

pub fn show(ui: &Rc<Ui>) {
    let dialog = adw::Dialog::builder()
        .title("QQ 音乐账号")
        .follows_content_size(true)
        .build();
    let content = column(16);
    content.add_css_class("account-dialog-body");
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .min_content_width(400)
        .max_content_width(460)
        .child(&content)
        .build();
    let frame = adw::ToolbarView::new();
    frame.add_top_bar(&adw::HeaderBar::new());
    frame.set_content(Some(&scroll));
    dialog.set_child(Some(&frame));

    if let Some(account) = ui.account.borrow().clone() {
        let profile = column(8);
        profile.set_halign(gtk::Align::Center);
        let avatar = adw::Avatar::new(72, Some(&account.name), true);
        avatar.set_custom_image(account.avatar.as_ref());
        avatar.set_halign(gtk::Align::Center);
        let name = label(&account.name, "title-2");
        name.set_halign(gtk::Align::Center);
        let badge = label("已登录 QQ 音乐", "dim-label");
        badge.set_halign(gtk::Align::Center);
        profile.append(&avatar);
        profile.append(&name);
        profile.append(&badge);
        content.append(&profile);

        let status = label("", "dim-label");
        status.set_halign(gtk::Align::Center);
        status.set_justify(gtk::Justification::Center);
        status.set_wrap(true);
        status.set_visible(false);
        content.append(&status);

        let logout = gtk::Button::with_label("退出登录");
        logout.add_css_class("pill");
        logout.add_css_class("destructive-action");
        logout.set_halign(gtk::Align::Center);
        content.append(&logout);

        logout.connect_clicked(glib::clone!(
            #[weak]
            ui,
            #[weak]
            dialog,
            #[weak]
            status,
            move |button| {
                button.set_sensitive(false);
                status.set_text("正在退出…");
                status.set_visible(true);
                let api = ui.api.clone();
                let task = ui.runtime.spawn(async move {
                    api.logout().await;
                });
                let weak_ui = Rc::downgrade(&ui);
                let weak_dialog = dialog.downgrade();
                glib::spawn_future_local(async move {
                    let _ = task.await;
                    if let Some(ui) = weak_ui.upgrade() {
                        ui.set_account(None);
                        ui.report("已退出 QQ 音乐");
                    }
                    if let Some(dialog) = weak_dialog.upgrade() {
                        dialog.close();
                    }
                });
            }
        ));
    } else {
        login_options(ui, &dialog, &content);
    }
    dialog.present(Some(&ui.window));
}

fn login_options(ui: &Rc<Ui>, dialog: &adw::Dialog, content: &gtk::Box) {
    let quick_group = adw::PreferencesGroup::builder()
        .title("快捷登录")
        .build();
    let quick_btn = gtk::Button::with_label("QQ 快捷登录");
    quick_btn.add_css_class("pill");
    quick_btn.add_css_class("suggested-action");
    quick_btn.set_valign(gtk::Align::Center);

    let quick_row = adw::ActionRow::builder()
        .title("QQ 官方授权")
        .subtitle("支持本机已登录 QQ 点击头像一键授权，或手机 QQ 扫码")
        .activatable_widget(&quick_btn)
        .build();
    quick_row.add_suffix(&quick_btn);
    quick_group.add(&quick_row);
    content.append(&quick_group);

    let qr_group = adw::PreferencesGroup::builder()
        .title("直接扫码")
        .build();
    let names: Vec<&str> = CHANNELS.iter().map(|(_, name)| *name).collect();
    let channels = adw::ComboRow::builder()
        .title("扫码方式")
        .model(&gtk::StringList::new(&names))
        .selected(0)
        .build();
    qr_group.add(&channels);
    content.append(&qr_group);

    let qr_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    qr_card.add_css_class("qr-card");
    qr_card.set_halign(gtk::Align::Center);
    qr_card.set_valign(gtk::Align::Center);
    qr_card.set_visible(false);
    let picture = gtk::Image::builder()
        .pixel_size(QR_SIZE)
        .width_request(QR_SIZE)
        .height_request(QR_SIZE)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    qr_card.append(&picture);
    content.append(&qr_card);

    let status = label(
        "推荐点击上方「QQ 快捷登录」，或生成二维码直接扫码。",
        "dim-label",
    );
    status.set_halign(gtk::Align::Center);
    status.set_justify(gtk::Justification::Center);
    status.set_wrap(true);
    status.set_ellipsize(gtk::pango::EllipsizeMode::None);
    content.append(&status);

    let start = gtk::Button::with_label("生成二维码");
    start.add_css_class("pill");
    start.set_halign(gtk::Align::Center);
    content.append(&start);

    let generation = Rc::new(Cell::new(0_u64));
    let auth_window: Rc<RefCell<Option<glib::WeakRef<adw::Window>>>> = Rc::new(RefCell::new(None));

    dialog.connect_closed({
        let generation = generation.clone();
        let auth_window = auth_window.clone();
        move |_| {
            generation.set(generation.get() + 1);
            if let Some(win) = auth_window.borrow_mut().take().and_then(|w| w.upgrade()) {
                win.close();
            }
        }
    });

    quick_btn.connect_clicked(glib::clone!(
        #[weak]
        ui,
        #[weak]
        dialog,
        #[weak]
        channels,
        #[weak]
        qr_card,
        #[weak]
        status,
        #[weak]
        start,
        #[strong]
        generation,
        #[strong]
        auth_window,
        move |quick_btn| {
            let id = generation.get() + 1;
            generation.set(id);
            if let Some(win) = auth_window.borrow_mut().take().and_then(|w| w.upgrade()) {
                win.close();
            }
            qr_card.set_visible(false);
            quick_btn.set_sensitive(false);
            start.set_sensitive(false);
            channels.set_sensitive(false);
            status.set_text("请在「QQ 音乐官方授权」窗口中点击头像或扫码授权…");
            open_qq_oauth(
                &ui,
                &dialog,
                quick_btn,
                &start,
                &channels,
                &status,
                &generation,
                &auth_window,
                id,
            );
        }
    ));

    start.connect_clicked(glib::clone!(
        #[weak]
        ui,
        #[weak]
        dialog,
        #[weak]
        channels,
        #[weak]
        status,
        #[weak]
        qr_card,
        #[weak]
        picture,
        #[weak]
        quick_btn,
        #[strong]
        generation,
        #[strong]
        auth_window,
        move |button| {
            let Some(&(channel, scanner)) = CHANNELS.get(channels.selected() as usize) else {
                return;
            };
            let id = generation.get() + 1;
            generation.set(id);
            if let Some(win) = auth_window.borrow_mut().take().and_then(|w| w.upgrade()) {
                win.close();
            }
            qr_card.set_visible(false);
            channels.set_sensitive(false);
            quick_btn.set_sensitive(false);
            button.set_sensitive(false);
            status.set_text("正在生成二维码…");
            let view = QrView {
                ui: Rc::downgrade(&ui),
                dialog: dialog.downgrade(),
                qr_card: qr_card.downgrade(),
                picture: picture.downgrade(),
                channels: channels.downgrade(),
                status: status.downgrade(),
                quick_btn: quick_btn.downgrade(),
                start: button.downgrade(),
                generation: generation.clone(),
                id,
            };
            glib::spawn_future_local(async move {
                view.run(channel, scanner).await;
            });
        }
    ));
}

#[allow(clippy::too_many_arguments)]
fn open_qq_oauth(
    ui: &Rc<Ui>,
    dialog: &adw::Dialog,
    quick_btn: &gtk::Button,
    start: &gtk::Button,
    channels: &adw::ComboRow,
    status: &gtk::Label,
    generation: &Rc<Cell<u64>>,
    auth_window_slot: &Rc<RefCell<Option<glib::WeakRef<adw::Window>>>>,
    id: u64,
) {
    let restore_controls = |msg: Option<&str>| {
        if generation.get() != id || !dialog.is_mapped() {
            return;
        }
        quick_btn.set_sensitive(true);
        start.set_sensitive(true);
        channels.set_sensitive(true);
        if let Some(msg) = msg {
            status.set_text(msg);
        }
    };

    let mut random = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let expected_state: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let url = match LoginApi::build_oauth_authorize_url(OAuthLoginProvider::Qq, &expected_state) {
        Ok(url) => url,
        Err(_) => {
            restore_controls(Some("无法创建 QQ 官方授权链接，请重试或使用直接扫码。"));
            return;
        }
    };

    let network_session = webkit6::NetworkSession::new_ephemeral();
    let webview = webkit6::WebView::builder()
        .network_session(&network_session)
        .hexpand(true)
        .vexpand(true)
        .build();

    let frame = adw::ToolbarView::new();
    frame.add_top_bar(&adw::HeaderBar::new());
    frame.set_content(Some(&webview));

    let win = adw::Window::builder()
        .title("QQ 音乐官方授权")
        .default_width(760)
        .default_height(640)
        .modal(true)
        .transient_for(&ui.window)
        .content(&frame)
        .build();
    auth_window_slot.replace(Some(win.downgrade()));

    let consumed = Rc::new(Cell::new(false));
    let contract = oauth_callback_contract(OAuthLoginProvider::Qq);

    webview.connect_decide_policy(glib::clone!(
        #[weak]
        ui,
        #[weak]
        dialog,
        #[weak]
        win,
        #[weak]
        quick_btn,
        #[weak]
        start,
        #[weak]
        channels,
        #[weak]
        status,
        #[strong]
        generation,
        #[strong]
        consumed,
        #[strong]
        expected_state,
        #[upgrade_or]
        false,
        move |_, decision, decision_type| {
            match decision_type {
                webkit6::PolicyDecisionType::NewWindowAction => {
                    decision.ignore();
                    true
                }
                webkit6::PolicyDecisionType::NavigationAction => {
                    let Ok(nav) = decision.clone().downcast::<webkit6::NavigationPolicyDecision>() else {
                        return false;
                    };
                    let Some(uri) = nav
                        .navigation_action()
                        .and_then(|action| action.request())
                        .and_then(|req| req.uri())
                    else {
                        decision.ignore();
                        return true;
                    };
                    let uri = uri.as_str();
                    if uri == "about:blank" {
                        decision.use_();
                        return true;
                    }
                    let Ok(parsed) = Url::parse(uri) else {
                        decision.ignore();
                        return true;
                    };
                    if parsed.host_str() == Some(contract.host) && parsed.path() == contract.path {
                        decision.ignore();
                        if consumed.replace(true) {
                            return true;
                        }
                        win.close();
                        if generation.get() != id || !dialog.is_mapped() {
                            return true;
                        }
                        let code = match callback_code(&parsed, &expected_state) {
                            Ok(code) => code,
                            Err(msg) => {
                                quick_btn.set_sensitive(true);
                                start.set_sensitive(true);
                                channels.set_sensitive(true);
                                status.set_text(msg);
                                return true;
                            }
                        };
                        status.set_text("授权成功，正在登录 QQ 音乐…");
                        let api = ui.api.clone();
                        let task = ui.run_request(async move { api.exchange_oauth_code(&code).await });
                        let weak_ui = Rc::downgrade(&ui);
                        let weak_dialog = dialog.downgrade();
                        let weak_quick = quick_btn.downgrade();
                        let weak_start = start.downgrade();
                        let weak_channels = channels.downgrade();
                        let weak_status = status.downgrade();
                        let gen_ref = generation.clone();
                        glib::spawn_future_local(async move {
                            let result = task.await;
                            if gen_ref.get() != id {
                                return;
                            }
                            let Some(dialog) = weak_dialog.upgrade().filter(|d| d.is_mapped()) else {
                                return;
                            };
                            match result {
                                Ok((credential, profile)) => {
                                    dialog.close();
                                    if let Some(ui) = weak_ui.upgrade() {
                                        ui.finish_login(credential, profile);
                                        ui.report("已登录 QQ 音乐");
                                    }
                                }
                                Err(error) => {
                                    if let Some(s) = weak_status.upgrade() {
                                        s.set_text(&error.message);
                                    }
                                    if let Some(b) = weak_quick.upgrade() {
                                        b.set_sensitive(true);
                                    }
                                    if let Some(b) = weak_start.upgrade() {
                                        b.set_sensitive(true);
                                    }
                                    if let Some(c) = weak_channels.upgrade() {
                                        c.set_sensitive(true);
                                    }
                                }
                            }
                        });
                        return true;
                    }
                    if allowed_navigation(&parsed) {
                        decision.use_();
                    } else {
                        decision.ignore();
                    }
                    true
                }
                _ => false,
            }
        }
    ));

    win.connect_close_request(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        quick_btn,
        #[weak]
        start,
        #[weak]
        channels,
        #[weak]
        status,
        #[strong]
        generation,
        #[strong]
        consumed,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_| {
            if !consumed.get() && generation.get() == id && dialog.is_mapped() {
                generation.set(id + 1);
                quick_btn.set_sensitive(true);
                start.set_sensitive(true);
                channels.set_sensitive(true);
                status.set_text("已取消 QQ 快捷登录。");
            }
            glib::Propagation::Proceed
        }
    ));

    let weak_win = win.downgrade();
    let gen_ref = generation.clone();
    glib::spawn_future_local(async move {
        glib::timeout_future(Duration::from_secs(300)).await;
        if gen_ref.get() == id
            && let Some(win) = weak_win.upgrade()
        {
            win.close();
        }
    });

    webview.load_uri(url.as_str());
    win.present();
}

fn exact_query(url: &Url, key: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(name, _)| name == key);
    let (_, value) = values.next()?;
    if values.next().is_some() {
        return None;
    }
    Some(value.into_owned())
}

fn callback_code(url: &Url, expected_state: &str) -> std::result::Result<String, &'static str> {
    let contract = oauth_callback_contract(OAuthLoginProvider::Qq);
    if url.scheme() != "https"
        || url.host_str() != Some(contract.host)
        || url.path() != contract.path
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("QQ 授权回调地址不匹配，请重试。");
    }
    if exact_query(url, "state").as_deref() != Some(expected_state) {
        return Err("QQ 授权状态已失效，请重新打开官方授权。");
    }
    if exact_query(url, "login_type").as_deref() != Some(contract.login_type)
        || exact_query(url, "surl").as_deref() != Some(contract.surl)
    {
        return Err("QQ 授权回调参数不匹配，请重试。");
    }
    if url.query_pairs().any(|(name, _)| name == "error") {
        return Err("QQ 未同意此次授权。");
    }
    exact_query(url, "code")
        .filter(|code| {
            !code.is_empty() && code.len() <= 2048 && !code.bytes().any(|b| b.is_ascii_control())
        })
        .ok_or("QQ 授权回调未返回有效的授权码。")
}

fn allowed_navigation(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "graph.qq.com"
                    | "xui.ptlogin2.qq.com"
                    | "ui.ptlogin2.qq.com"
                    | "ssl.ptlogin2.qq.com"
                    | "ptlogin2.qq.com"
                    | "ssl.ptlogin2.graph.qq.com"
                    | "openmobile.qq.com"
            )
        )
}

struct QrView {
    ui: Weak<Ui>,
    dialog: glib::WeakRef<adw::Dialog>,
    qr_card: glib::WeakRef<gtk::Box>,
    picture: glib::WeakRef<gtk::Image>,
    channels: glib::WeakRef<adw::ComboRow>,
    status: glib::WeakRef<gtk::Label>,
    quick_btn: glib::WeakRef<gtk::Button>,
    start: glib::WeakRef<gtk::Button>,
    generation: Rc<Cell<u64>>,
    id: u64,
}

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

    async fn run(&self, channel: QrChannel, scanner: &'static str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let api = ui.api.clone();
        let runtime = ui.runtime.clone();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_qq_oauth_callback_and_navigation_hosts() {
        let url = "https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https%3A%2F%2Fy.qq.com%2F&state=TEST_STATE&code=SYNTHETIC_CODE";
        assert_eq!(
            callback_code(&Url::parse(url).unwrap(), "TEST_STATE"),
            Ok("SYNTHETIC_CODE".into())
        );
        for bad in [
            url.replace("y.qq.com/portal", "evil.test/portal"),
            url.replace("https:", "http:"),
            url.replace("state=TEST_STATE", "state=WRONG"),
            url.replace("login_type=1", "login_type=2"),
            format!("{url}&code=SECOND"),
        ] {
            assert!(callback_code(&Url::parse(&bad).unwrap(), "TEST_STATE").is_err());
        }
        assert!(allowed_navigation(
            &Url::parse("https://graph.qq.com/oauth2.0/authorize").unwrap()
        ));
        assert!(!allowed_navigation(
            &Url::parse("https://graph.qq.com.evil.test/").unwrap()
        ));
    }
}
