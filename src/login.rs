//! 构建账号对话框，在快捷授权与二维码登录之间切换，并管理当前登录尝试的编号。

mod oauth;
mod qr;

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use adw::prelude::*;
use gtk::glib;

use crate::{
    api::QrChannel,
    ui::{Ui, column, label},
};

use oauth::open_qq_oauth;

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
    let quick_group = adw::PreferencesGroup::builder().title("快捷登录").build();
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

    let qr_group = adw::PreferencesGroup::builder().title("直接扫码").build();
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
