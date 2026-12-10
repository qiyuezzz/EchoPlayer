//! 在 WebKit 授权窗口中限制导航范围，校验 QQ 回调并用授权码换取会话。

use rand::RngCore;

use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use qqmusic_api::OAuthLoginProvider;
use qqmusic_api::auth::oauth_callback_contract;
use qqmusic_api::modules::LoginApi;
use reqwest::Url;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use webkit6::prelude::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn open_qq_oauth(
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
                    let Ok(nav) = decision
                        .clone()
                        .downcast::<webkit6::NavigationPolicyDecision>()
                    else {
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
                        let task =
                            ui.run_request(async move { api.exchange_oauth_code(&code).await });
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
                            let Some(dialog) = weak_dialog.upgrade().filter(|d| d.is_mapped())
                            else {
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

/// 仅接受恰好出现一次的参数，防止多个同名值让回调校验和取值产生歧义。
fn exact_query(url: &Url, key: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(name, _)| name == key);
    let (_, value) = values.next()?;
    if values.next().is_some() {
        return None;
    }
    Some(value.into_owned())
}

/// 先核对回调地址和本次授权的随机 state，再读取一次性授权码。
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
