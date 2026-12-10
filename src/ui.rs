//! 持有主窗口、页面和账号状态，在 GTK 主线程协调用户操作及 Tokio 请求结果。

mod account;
mod actions;
mod artwork;
mod lists;
mod navigation;
mod pagination;
mod queue_feed;
mod widgets;
mod window;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio};

use crate::{
    api::{Api, Error, Result},
    catalog::{self, Content, Page, Track},
    player::Player,
    settings::{PlayMode, Settings},
    theme::CoverTheme,
};

pub use widgets::{artwork_box, clear, clear_list, column, icon_button, label};

const MAX_AUTO_PAGES: usize = 20;
const QUEUE_PREFETCH_THRESHOLD: usize = 3;

type Location = (Page, u64);

struct QueueFeed {
    queue_id: u64,
    page: Page,
    next_cursor: Option<u64>,
    loading: bool,
    advance_when_loaded: bool,
}

#[derive(Clone)]
pub struct Account {
    pub credential: qqmusic_api::Credential,
    pub name: String,
    pub avatar: Option<gdk::Texture>,
}

struct TrackListView {
    page: Page,
    list: gtk::FlowBox,
    tracks: Rc<RefCell<Vec<Track>>>,
    rows: Vec<(String, gtk::FlowBoxChild, gtk::Label)>,
    queue_id: Cell<Option<u64>>,
}

pub struct Ui {
    pub window: adw::ApplicationWindow,
    pub api: Api,
    pub runtime: tokio::runtime::Handle,
    pub player: Player,
    pub theme: Rc<CoverTheme>,
    pub account: RefCell<Option<Account>>,
    account_epoch: Cell<u64>,
    restoring_account: Cell<bool>,
    artwork_cache: Rc<RefCell<HashMap<String, gdk::Texture>>>,
    account_actions: gio::Menu,
    account_header: AccountMenuHeader,
    toasts: adw::ToastOverlay,
    toast: RefCell<Option<adw::Toast>>,
    window_stack: gtk::Stack,
    split: adw::OverlaySplitView,
    window_title: adw::WindowTitle,
    search_bar: gtk::SearchBar,
    search: gtk::SearchEntry,
    banner: adw::Banner,
    sidebar_list: gtk::ListBox,
    sidebar_pages: Vec<Page>,
    content_stack: gtk::Stack,
    status_page: adw::StatusPage,
    page_spinner: gtk::Spinner,
    inline_spinner_box: gtk::Box,
    inline_spinner: gtk::Spinner,
    sub_header_row: gtk::Box,
    intro: gtk::Label,
    back: gtk::Button,
    refresh: gtk::Button,
    tools: gtk::Box,
    scroll: gtk::ScrolledWindow,
    results: gtk::Box,
    footer: gtk::Box,
    location: RefCell<Location>,
    history: RefCell<Vec<Location>>,
    view_request: Cell<u64>,
    track_list: RefCell<Option<TrackListView>>,
    card_grid: RefCell<Option<gtk::FlowBox>>,
    next_cursor: Cell<Option<u64>>,
    loading_more: Cell<bool>,
    auto_load_all: Cell<bool>,
    loaded_pages: Cell<usize>,
    queue_feed: RefCell<Option<QueueFeed>>,
}

impl Ui {
    pub fn is_lyrics_sheet_open(&self) -> bool {
        self.window_stack.visible_child_name().as_deref() == Some("lyrics")
    }

    pub fn set_lyrics_sheet_open(&self, open: bool) {
        if open == self.is_lyrics_sheet_open() {
            return;
        }
        self.window_stack.set_transition_type(if open {
            gtk::StackTransitionType::OverUp
        } else {
            gtk::StackTransitionType::UnderDown
        });
        self.window_stack
            .set_visible_child_name(if open { "lyrics" } else { "main" });
        if open {
            self.player.scroll_sheet_to_active();
        }
    }

    /// 立即在 Tokio 上启动请求，返回的 Future 不借用 Ui。
    /// 调用方可在 GTK 主线程等待结果，再通过弱引用判断窗口是否仍然存在。
    pub fn run_request<F, T>(&self, future: F) -> impl Future<Output = Result<T>> + use<F, T>
    where
        F: Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        let task = self.runtime.spawn(future);
        async move {
            task.await
                .unwrap_or_else(|_| Err(Error::new("网络任务已中断")))
        }
    }

    /// 启动请求时复制当前凭据。调用方在结果返回后检查页面、队列或账号是否仍然匹配。
    fn request_page(
        &self,
        page: Page,
        cursor: u64,
    ) -> impl Future<Output = Result<Content>> + use<> {
        let api = self.api.clone();
        let credential = self.credential();
        self.run_request(
            async move { catalog::load(&api, &page, cursor, credential.as_ref()).await },
        )
    }

    fn save_settings(&self) {
        Settings {
            cover_gradient: self.theme.is_enabled(),
            top_bar_lyrics: self.player.top_bar_lyrics(),
            play_mode: self.player.play_mode(),
        }
        .save();
    }

    pub fn set_cover_gradient(&self, enabled: bool) {
        self.theme.set_enabled(enabled);
        self.save_settings();
    }

    pub fn top_bar_lyrics(&self) -> bool {
        self.player.top_bar_lyrics()
    }

    pub fn set_top_bar_lyrics(&self, enabled: bool) {
        self.player.set_top_bar_lyrics(enabled);
        self.save_settings();
    }

    pub fn set_play_mode(&self, mode: PlayMode) {
        self.player.set_play_mode(mode);
        self.save_settings();
    }

    pub fn cycle_play_mode(&self) {
        let next = self.player.play_mode().next();
        self.set_play_mode(next);
        self.report(&format!("播放模式：{}", next.label()));
    }

    pub fn report(&self, message: &str) {
        if let Some(toast) = self.toast.take() {
            toast.dismiss();
        }
        if !message.is_empty() {
            let toast = adw::Toast::new(message);
            toast.set_use_markup(false);
            self.toasts.add_toast(toast.clone());
            self.toast.replace(Some(toast));
        }
    }
}

struct AccountMenuHeader {
    row: gtk::Box,
    avatar: adw::Avatar,
    name: gtk::Label,
}

impl AccountMenuHeader {
    fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
        row.add_css_class("account-summary");
        row.set_visible(false);
        let avatar = adw::Avatar::new(32, None, true);
        let name = label("", "heading");
        name.set_max_width_chars(24);
        row.append(&avatar);
        row.append(&name);
        Self { row, avatar, name }
    }

    fn set_name(&self, name: Option<&str>) {
        self.name.set_text(name.unwrap_or_default());
        self.name.set_tooltip_text(name);
        self.avatar.set_text(name);
        self.row.set_visible(name.is_some());
    }
}

fn primary_menu(model: &gio::Menu) -> (gtk::MenuButton, AccountMenuHeader) {
    let popover = gtk::PopoverMenu::from_model(Some(model));
    let header = AccountMenuHeader::new();
    popover.add_child(&header.row, "account-profile");
    let menu = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("主菜单")
        .popover(&popover)
        .build();
    menu.update_property(&[gtk::accessible::Property::Label("主菜单")]);
    (menu, header)
}
