use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::{
    api::{AccountProfile, Api, Error, Result},
    catalog::{self, Card, Content, Page, Track},
    player::Player,
    settings::Settings,
    theme::CoverTheme,
};

type Location = (Page, u64);

#[derive(Clone)]
pub struct Account {
    pub credential: qqmusic_api::Credential,
    pub name: String,
    pub avatar: Option<gdk::Texture>,
}

pub struct Ui {
    pub window: adw::ApplicationWindow,
    pub api: Api,
    pub runtime: tokio::runtime::Handle,
    pub player: Player,
    pub theme: Rc<CoverTheme>,
    pub account: RefCell<Option<Account>>,
    account_epoch: Cell<u64>,
    artwork_cache: Rc<RefCell<HashMap<String, gdk::Texture>>>,
    account_actions: gio::Menu,
    account_header: AccountMenuHeader,
    toasts: adw::ToastOverlay,
    toast: RefCell<Option<adw::Toast>>,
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
}

impl Ui {
    pub fn new(app: &adw::Application, api: Api, runtime: tokio::runtime::Handle) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("EchoPlayer")
            .default_width(1180)
            .default_height(780)
            .width_request(360)
            .height_request(480)
            .build();

        let window_title = adw::WindowTitle::new(Page::Discover.title(), "");
        let content_header = adw::HeaderBar::builder()
            .title_widget(&window_title)
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();

        let sidebar_toggle = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("显示 / 隐藏侧栏")
            .build();
        sidebar_toggle.update_property(&[gtk::accessible::Property::Label("显示 / 隐藏侧栏")]);
        let back = icon_button("go-previous-symbolic", "返回上一页");
        back.set_visible(false);
        content_header.pack_start(&sidebar_toggle);
        content_header.pack_start(&back);

        let refresh = icon_button("view-refresh-symbolic", "刷新");
        let search_toggle = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text("搜索")
            .build();
        search_toggle.update_property(&[gtk::accessible::Property::Label("搜索")]);
        content_header.pack_end(&search_toggle);
        content_header.pack_end(&refresh);

        let search = gtk::SearchEntry::builder()
            .placeholder_text("搜索歌曲、歌手或歌单")
            .hexpand(true)
            .build();
        let search_clamp = adw::Clamp::builder()
            .maximum_size(440)
            .child(&search)
            .build();
        let search_bar = gtk::SearchBar::builder()
            .child(&search_clamp)
            .show_close_button(false)
            .build();
        search_bar.connect_entry(&search);
        search_toggle
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();

        let banner = adw::Banner::builder()
            .title("QQ 音乐只返回了部分内容。")
            .revealed(false)
            .build();

        let account_menu = gio::Menu::new();
        let profile_item = gio::MenuItem::new(None, None);
        profile_item.set_attribute_value("custom", Some(&"account-profile".to_variant()));
        account_menu.append_item(&profile_item);
        let account_actions = gio::Menu::new();
        account_actions.append(Some("登录 QQ 音乐"), Some("win.qq-account"));
        account_menu.append_section(None, &account_actions);
        let app_actions = gio::Menu::new();
        app_actions.append(Some("偏好设置"), Some("win.preferences"));
        app_actions.append(Some("关于 EchoPlayer"), Some("win.about"));
        account_menu.append_section(None, &app_actions);

        let sidebar_header = adw::HeaderBar::builder()
            .show_title(true)
            .show_end_title_buttons(false)
            .build();
        let (sidebar_menu, account_header) = primary_menu(&account_menu);
        sidebar_header.pack_end(&sidebar_menu);

        let sidebar_list = gtk::ListBox::new();
        sidebar_list.add_css_class("navigation-sidebar");
        sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
        sidebar_list.set_activate_on_single_click(true);

        let sidebar_items = [
            (Page::Discover, "view-grid-symbolic"),
            (Page::Charts, "view-list-ordered-symbolic"),
            (Page::Library, "folder-music-symbolic"),
            (Page::Liked, "starred-symbolic"),
            (Page::Daily, "x-office-calendar-symbolic"),
            (Page::PersonalFm, "network-wireless-symbolic"),
        ];
        let mut sidebar_pages = Vec::with_capacity(sidebar_items.len());
        for (page, icon) in sidebar_items {
            let row = gtk::ListBoxRow::new();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            content.append(&gtk::Image::from_icon_name(icon));
            let text = label(page.title(), "nav-label");
            text.set_hexpand(true);
            content.append(&text);
            row.set_child(Some(&content));
            sidebar_list.append(&row);
            sidebar_pages.push(page);
        }
        sidebar_list.set_header_func(|row, _| {
            let title = match row.index() {
                0 => Some(("浏览", true)),
                2 => Some(("我的音乐", false)),
                _ => None,
            };
            if let Some((text, first)) = title {
                if row.header().is_none() {
                    let header = label(text, "sidebar-section-title");
                    header.add_css_class("caption-heading");
                    header.add_css_class("dim-label");
                    if first {
                        header.add_css_class("sidebar-section-first");
                    }
                    row.set_header(Some(&header));
                }
            } else if row.header().is_some() {
                row.set_header(None::<&gtk::Widget>);
            }
        });

        let shell = adw::ToolbarView::new();
        shell.add_css_class("echo-shell");
        shell.set_bottom_bar_style(adw::ToolbarStyle::Flat);

        let settings = Settings::load();
        let theme = CoverTheme::new(shell.clone(), settings.cover_gradient);

        let rail_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&sidebar_list)
            .build();
        let sidebar_frame = adw::ToolbarView::new();
        sidebar_frame.add_css_class("echo-sidebar-frame");
        sidebar_frame.set_top_bar_style(adw::ToolbarStyle::Flat);
        sidebar_frame.add_top_bar(&sidebar_header);
        sidebar_frame.set_content(Some(&rail_scroll));

        let sidebar_overlay = gtk::Overlay::new();
        sidebar_overlay.set_child(Some(&theme.drawer_backdrop));
        sidebar_overlay.add_overlay(&sidebar_frame);
        sidebar_overlay.set_measure_overlay(&sidebar_frame, true);

        let sidebar_page = adw::NavigationPage::builder()
            .title("EchoPlayer")
            .tag("sidebar")
            .child(&sidebar_overlay)
            .build();

        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let canvas = column(18);
        canvas.add_css_class("content-canvas");

        let sub_header_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        sub_header_row.set_visible(false);
        let intro = label("", "dim-label");
        intro.set_hexpand(true);
        intro.set_ellipsize(pango::EllipsizeMode::None);
        intro.set_wrap(true);
        intro.set_valign(gtk::Align::Center);
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        tools.set_valign(gtk::Align::Center);
        sub_header_row.append(&intro);
        sub_header_row.append(&tools);
        canvas.append(&sub_header_row);

        let inline_spinner_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        inline_spinner_box.set_halign(gtk::Align::Center);
        inline_spinner_box.set_visible(false);
        let inline_spinner = gtk::Spinner::new();
        let inline_loading_label = label("正在加载…", "dim-label");
        inline_spinner_box.append(&inline_spinner);
        inline_spinner_box.append(&inline_loading_label);

        let results = column(18);
        canvas.append(&results);
        canvas.append(&inline_spinner_box);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::Center);
        canvas.append(&footer);

        let content_clamp = adw::Clamp::builder()
            .maximum_size(920)
            .tightening_threshold(680)
            .child(&canvas)
            .build();
        scroll.set_child(Some(&content_clamp));

        let loading_box = column(12);
        loading_box.set_valign(gtk::Align::Center);
        loading_box.set_halign(gtk::Align::Center);
        let page_spinner = gtk::Spinner::new();
        page_spinner.set_size_request(32, 32);
        let loading_label = label("正在加载…", "dim-label");
        loading_label.set_halign(gtk::Align::Center);
        loading_box.append(&page_spinner);
        loading_box.append(&loading_label);

        let status_page = adw::StatusPage::builder().vexpand(true).build();

        let content_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(150)
            .hexpand(true)
            .vexpand(true)
            .build();
        content_stack.add_named(&scroll, Some("content"));
        content_stack.add_named(&loading_box, Some("loading"));
        content_stack.add_named(&status_page, Some("status"));

        let content_frame = adw::ToolbarView::new();
        content_frame.add_css_class("echo-content-frame");
        content_frame.set_top_bar_style(adw::ToolbarStyle::Flat);
        content_frame.set_hexpand(true);
        content_frame.add_top_bar(&content_header);
        content_frame.add_top_bar(&search_bar);
        content_frame.add_top_bar(&banner);
        content_frame.set_content(Some(&content_stack));

        let player = Player::new();
        let main_panes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        main_panes.append(&content_frame);
        main_panes.append(&player.side_panel);

        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar_page)
            .content(&main_panes)
            .min_sidebar_width(190.0)
            .max_sidebar_width(220.0)
            .sidebar_width_fraction(0.20)
            .build();
        sidebar_toggle
            .bind_property("active", &split, "show-sidebar")
            .bidirectional()
            .sync_create()
            .build();

        let medium = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 980sp").expect("有效的中等宽度断点"),
        );
        medium.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(medium);

        let compact = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 760sp").expect("有效的窄窗口断点"),
        );
        compact.add_setter(&split, "collapsed", Some(&true.to_value()));
        compact.add_setter(&player.side_panel, "visible", Some(&false.to_value()));
        compact.add_setter(&player.mini_bar, "visible", Some(&true.to_value()));
        compact.add_setter(&content_header, "show-end-title-buttons", Some(&true.to_value()));
        window.add_breakpoint(compact);

        let sync_drawer = glib::clone!(
            #[weak]
            sidebar_frame,
            #[weak]
            theme,
            move |split: &adw::OverlaySplitView| {
                let collapsed = split.is_collapsed();
                if collapsed {
                    sidebar_frame.add_css_class("drawer-mode");
                } else {
                    sidebar_frame.remove_css_class("drawer-mode");
                }
                theme.set_drawer_mode(collapsed);
            }
        );
        sync_drawer(&split);
        split.connect_collapsed_notify(sync_drawer);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));

        shell.set_content(Some(&toasts));
        shell.add_bottom_bar(&player.mini_bar);

        let root_overlay = gtk::Overlay::new();
        root_overlay.set_child(Some(&theme.backdrop));
        root_overlay.add_overlay(&shell);
        root_overlay.set_measure_overlay(&shell, true);
        window.set_content(Some(&root_overlay));

        let ui = Rc::new(Self {
            window,
            api,
            runtime,
            player,
            theme,
            account: RefCell::new(None),
            account_epoch: Cell::new(0),
            artwork_cache: Rc::new(RefCell::new(HashMap::new())),
            account_actions,
            account_header,
            toasts,
            toast: RefCell::new(None),
            split,
            window_title,
            search_bar,
            search,
            banner,
            sidebar_list,
            sidebar_pages,
            content_stack,
            status_page,
            page_spinner,
            inline_spinner_box,
            inline_spinner,
            sub_header_row,
            intro,
            back,
            refresh,
            tools,
            scroll,
            results,
            footer,
            location: RefCell::new((Page::Discover, 0)),
            history: RefCell::new(Vec::new()),
            view_request: Cell::new(0),
        });

        ui.connect(app);
        ui
    }

    fn connect(self: &Rc<Self>, app: &adw::Application) {
        let account = gio::SimpleAction::new("qq-account", None);
        account.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                crate::login::show(&ui);
            }
        ));
        self.window.add_action(&account);

        let preferences = gio::SimpleAction::new("preferences", None);
        preferences.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                crate::settings::show(&ui);
            }
        ));
        self.window.add_action(&preferences);

        let about = gio::SimpleAction::new("about", None);
        about.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                let dialog = adw::AboutDialog::builder()
                    .application_name("EchoPlayer")
                    .version(env!("CARGO_PKG_VERSION"))
                    .comments("使用 Rust、GTK4 与 libadwaita 编写的 QQ 音乐桌面播放器")
                    .application_icon("folder-music-symbolic")
                    .build();
                dialog.present(Some(&ui.window));
            }
        ));
        self.window.add_action(&about);

        let search_action = gio::SimpleAction::new("search", None);
        search_action.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                if ui.split.is_collapsed() {
                    ui.split.set_show_sidebar(false);
                }
                ui.search_bar.set_search_mode(true);
                ui.search.grab_focus();
            }
        ));
        self.window.add_action(&search_action);

        let refresh_action = gio::SimpleAction::new("refresh", None);
        refresh_action.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                ui.reload();
            }
        ));
        self.window.add_action(&refresh_action);

        let back_action = gio::SimpleAction::new("back", None);
        back_action.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                ui.go_back();
            }
        ));
        self.window.add_action(&back_action);

        if app.lookup_action("quit").is_none() {
            let quit = gio::SimpleAction::new("quit", None);
            quit.connect_activate(glib::clone!(
                #[weak]
                app,
                move |_, _| {
                    app.quit();
                }
            ));
            app.add_action(&quit);
        }

        app.set_accels_for_action("win.preferences", &["<Primary>comma"]);
        app.set_accels_for_action("win.search", &["<Primary>f"]);
        app.set_accels_for_action("win.refresh", &["F5", "<Primary>r"]);
        app.set_accels_for_action("win.back", &["<Alt>Left"]);
        app.set_accels_for_action("app.quit", &["<Primary>q"]);

        self.search_bar
            .connect_search_mode_enabled_notify(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |bar| {
                    if bar.is_search_mode() {
                        ui.search.grab_focus();
                    }
                }
            ));

        self.back.connect_clicked(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| {
                ui.go_back();
            }
        ));
        self.refresh.connect_clicked(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| {
                ui.reload();
            }
        ));
        self.search.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |entry| {
                let keyword = entry.text().trim().to_owned();
                if keyword.chars().count() > 60 {
                    ui.report("搜索关键词最多 60 个字符。");
                } else if !keyword.is_empty() {
                    ui.report("");
                    if ui.split.is_collapsed() {
                        ui.split.set_show_sidebar(false);
                    }
                    ui.open(
                        Page::Search {
                            keyword,
                            playlists: false,
                        },
                        true,
                    );
                }
            }
        ));
        self.sidebar_list.connect_row_activated(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, row| {
                if let Ok(index) = usize::try_from(row.index())
                    && let Some(page) = ui.sidebar_pages.get(index)
                {
                    ui.open(page.clone(), true);
                    if ui.split.is_collapsed() {
                        ui.split.set_show_sidebar(false);
                    }
                }
            }
        ));
        self.player.connect(self);
    }

    fn go_back(self: &Rc<Self>) {
        let previous = self.history.borrow_mut().pop();
        if let Some(previous) = previous {
            self.load(previous);
        }
    }

    pub fn open(self: &Rc<Self>, page: Page, remember: bool) {
        self.navigate((page, 0), remember);
    }

    fn navigate(self: &Rc<Self>, location: Location, remember: bool) {
        let old = self.location.borrow().clone();
        if remember && location != old {
            self.history.borrow_mut().push(old);
        }
        self.load(location);
    }

    pub fn refresh_liked_page(self: &Rc<Self>) {
        if self.location.borrow().0 == Page::Liked {
            self.open(Page::Liked, false);
        }
    }

    pub fn reload(self: &Rc<Self>) {
        let current = self.location.borrow().clone();
        self.load(current);
    }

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

    pub fn credential(&self) -> Option<qqmusic_api::Credential> {
        self.account.borrow().as_ref().map(|a| a.credential.clone())
    }

    pub fn account_epoch(&self) -> u64 {
        self.account_epoch.get()
    }

    pub fn restore_account(self: &Rc<Self>) {
        let epoch = self.account_epoch.get();
        let api = self.api.clone();
        let task = self.runtime.spawn(async move { api.restore_session().await });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(Some((credential, profile))) = task.await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if ui.account_epoch.get() == epoch && ui.account.borrow().is_none() {
                ui.finish_login(credential, profile);
            }
        });
    }

    pub fn finish_login(
        self: &Rc<Self>,
        credential: qqmusic_api::Credential,
        profile: AccountProfile,
    ) {
        let name = if profile.nickname.trim().is_empty() {
            "QQ 音乐账号".into()
        } else {
            profile.nickname
        };
        self.set_account(Some(Account {
            credential,
            name,
            avatar: None,
        }));
        if let Some(url) = profile.avatar_url {
            self.load_account_avatar(url, self.account_epoch.get());
        }
    }

    pub fn set_account(self: &Rc<Self>, account: Option<Account>) {
        let epoch = self.account_epoch.get() + 1;
        self.account_epoch.set(epoch);
        let logged_in = account.is_some();
        self.account_header
            .set_name(account.as_ref().map(|account| account.name.as_str()));
        self.account_header
            .avatar
            .set_custom_image(account.as_ref().and_then(|a| a.avatar.as_ref()));
        self.account.replace(account);
        self.account_actions.remove_all();
        let caption = if logged_in {
            "管理 QQ 音乐账号"
        } else {
            "登录 QQ 音乐"
        };
        self.account_actions
            .append(Some(caption), Some("win.qq-account"));
        if logged_in {
            self.update_liked();
        } else {
            self.player.clear();
            self.theme.set_texture(None);
        }
        self.reload();
    }

    pub fn set_cover_gradient(&self, enabled: bool) {
        self.theme.set_enabled(enabled);
        Settings {
            cover_gradient: enabled,
        }
        .save();
    }

    fn load_account_avatar(self: &Rc<Self>, url: String, expected_epoch: u64) {
        let api = self.api.clone();
        let download = self.runtime.spawn(async move { api.artwork(url).await });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(Some(bytes)) = download.await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if ui.account_epoch.get() == expected_epoch
                && let Ok(texture) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
            {
                if let Some(account) = ui.account.borrow_mut().as_mut() {
                    account.avatar = Some(texture.clone());
                }
                ui.account_header.avatar.set_custom_image(Some(&texture));
            }
        });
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

    pub fn expire_account(self: &Rc<Self>, error: &Error, expected_epoch: u64) -> bool {
        if error.auth_expired
            && self.credential().is_some()
            && self.account_epoch.get() == expected_epoch
        {
            let api = self.api.clone();
            self.runtime.spawn(async move {
                api.logout().await;
            });
            self.set_account(None);
            self.report("QQ 音乐登录已过期，请重新登录。");
            return true;
        }
        false
    }

    fn sync_sub_header(&self) {
        let visible = self.intro.is_visible() || self.tools.first_child().is_some();
        self.sub_header_row.set_visible(visible);
    }

    fn load(self: &Rc<Self>, location: Location) {
        let (page, cursor) = location.clone();
        self.location.replace(location);
        let request = self.view_request.get() + 1;
        self.view_request.set(request);

        let has_history = !self.history.borrow().is_empty();
        self.back.set_visible(has_history);
        self.back.set_sensitive(has_history);
        self.scroll.vadjustment().set_value(0.0);

        self.window_title.set_title(page.title());
        self.intro.set_text(page.intro());
        self.intro.set_visible(!page.intro().is_empty());
        self.banner.set_revealed(false);

        if let Some(index) = self.sidebar_pages.iter().position(|target| *target == page) {
            let row = self.sidebar_list.row_at_index(index as i32);
            self.sidebar_list.select_row(row.as_ref());
        } else {
            self.sidebar_list.unselect_all();
        }

        clear(&self.tools);
        clear(&self.results);
        clear(&self.footer);
        self.busy(false, false);

        if let Page::Search { keyword, playlists } = &page {
            self.search_bar.set_search_mode(true);
            if self.search.text() != *keyword {
                self.search.set_text(keyword);
            }
            let switcher = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            switcher.add_css_class("linked");
            let songs_btn = gtk::ToggleButton::with_label("歌曲");
            let playlists_btn = gtk::ToggleButton::with_label("歌单");
            playlists_btn.set_group(Some(&songs_btn));
            songs_btn.set_active(!*playlists);
            playlists_btn.set_active(*playlists);
            for (kind, button) in [(false, &songs_btn), (true, &playlists_btn)] {
                let target = Page::Search {
                    keyword: keyword.clone(),
                    playlists: kind,
                };
                let is_current = kind == *playlists;
                button.connect_toggled(glib::clone!(
                    #[weak(rename_to = ui)]
                    self,
                    move |btn| {
                        if btn.is_active() && !is_current {
                            ui.open(target.clone(), true);
                        }
                    }
                ));
                switcher.append(button);
            }
            self.tools.append(&switcher);
        }
        self.sync_sub_header();

        let credential = self.credential();
        let account_epoch = self.account_epoch();
        let has_shortcuts = if page == Page::Discover {
            self.cards(catalog::channel_links(), &self.results, true);
            true
        } else if page == Page::Library && credential.is_some() {
            self.cards(catalog::library_links(), &self.results, true);
            true
        } else {
            false
        };

        if page.needs_account() && credential.is_none() {
            let login_btn = gtk::Button::with_label("登录 QQ 音乐");
            login_btn.add_css_class("pill");
            login_btn.add_css_class("suggested-action");
            login_btn.set_halign(gtk::Align::Center);
            login_btn.connect_clicked(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_| {
                    crate::login::show(&ui);
                }
            ));
            self.show_status(
                "avatar-default-symbolic",
                "需要登录 QQ 音乐",
                "登录后即可访问你的乐库、我喜欢、每日推荐和私人 FM。",
                Some(&login_btn),
            );
            return;
        }

        self.busy(true, has_shortcuts);
        if has_shortcuts {
            self.content_stack.set_visible_child_name("content");
        } else {
            self.content_stack.set_visible_child_name("loading");
        }

        let api = self.api.clone();
        let target = page.clone();
        let task = self.run_request(async move {
            catalog::load(&api, &target, cursor, credential.as_ref()).await
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if ui.view_request.get() != request {
                return;
            }
            ui.busy(false, has_shortcuts);
            match result {
                Ok(content) => ui.render(&page, content, has_shortcuts),
                Err(error) => {
                    if !ui.expire_account(&error, account_epoch) {
                        let retry_btn = gtk::Button::with_label("重新加载");
                        retry_btn.add_css_class("pill");
                        retry_btn.set_halign(gtk::Align::Center);
                        retry_btn.connect_clicked(glib::clone!(
                            #[weak]
                            ui,
                            move |_| {
                                ui.reload();
                            }
                        ));
                        if has_shortcuts {
                            let status = adw::StatusPage::builder()
                                .icon_name("network-error-symbolic")
                                .title("无法加载推荐内容")
                                .description(&error.message)
                                .child(&retry_btn)
                                .build();
                            status.add_css_class("compact");
                            ui.results.append(&status);
                            ui.content_stack.set_visible_child_name("content");
                        } else {
                            ui.show_status(
                                "network-error-symbolic",
                                "无法加载页面",
                                &error.message,
                                Some(&retry_btn),
                            );
                        }
                    }
                }
            }
        });
    }

    fn busy(&self, busy: bool, inline: bool) {
        self.refresh.set_sensitive(!busy);
        if inline || !busy {
            self.inline_spinner_box.set_visible(busy && inline);
            self.inline_spinner.set_spinning(busy && inline);
        }
        if !inline || !busy {
            self.page_spinner.set_spinning(busy && !inline);
        }
    }

    fn show_status(
        &self,
        icon: &str,
        title: &str,
        description: &str,
        child: Option<&impl IsA<gtk::Widget>>,
    ) {
        self.status_page.set_icon_name(Some(icon));
        self.status_page.set_title(title);
        self.status_page.set_description(Some(description));
        self.status_page
            .set_child(child.map(|widget| widget.as_ref()));
        self.content_stack.set_visible_child_name("status");
    }

    fn render(self: &Rc<Self>, page: &Page, content: Content, has_shortcuts: bool) {
        let has_content = !content.cards.is_empty() || !content.tracks.is_empty();
        if page == &Page::Discover && !content.cards.is_empty() {
            self.results.append(&label("推荐歌单", "title-3"));
        }
        if page == &Page::Library && !content.cards.is_empty() {
            self.results.append(&label("自建与收藏", "title-3"));
        }
        if !content.cards.is_empty() {
            self.cards(content.cards, &self.results, false);
        }
        if !content.tracks.is_empty() {
            self.tracks(content.tracks);
        }
        self.sync_sub_header();
        self.banner.set_revealed(content.partial);
        if let Some(cursor) = content.next {
            let location = (page.clone(), cursor);
            let next = gtk::Button::with_label("下一页");
            next.add_css_class("pill");
            next.connect_clicked(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_| {
                    ui.navigate(location.clone(), true);
                }
            ));
            self.footer.append(&next);
        }
        if !has_content {
            if has_shortcuts {
                let empty = adw::StatusPage::builder()
                    .icon_name("folder-music-symbolic")
                    .title("这里暂时没有内容")
                    .build();
                empty.add_css_class("compact");
                self.results.append(&empty);
                self.content_stack.set_visible_child_name("content");
            } else {
                self.show_status(
                    "folder-music-symbolic",
                    "这里暂时没有内容",
                    "换个关键词或稍后再试。",
                    None::<&gtk::Widget>,
                );
            }
        } else {
            self.content_stack.set_visible_child_name("content");
        }
    }

    fn cards(self: &Rc<Self>, cards: Vec<Card>, container: &gtk::Box, shortcuts: bool) {
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(4)
            .column_spacing(12)
            .row_spacing(12)
            .build();
        grid.add_css_class("card-grid");
        for card in cards {
            let button = gtk::Button::new();
            button.add_css_class("card");
            if shortcuts {
                button.add_css_class("shortcut-tile");
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.set_valign(gtk::Align::Center);
                let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                badge.add_css_class("shortcut-icon");
                badge.set_valign(gtk::Align::Center);
                let icon = gtk::Image::from_icon_name(card.icon);
                icon.set_hexpand(true);
                icon.set_halign(gtk::Align::Center);
                badge.append(&icon);
                let title = label(&card.title, "heading");
                title.set_width_chars(1);
                title.set_hexpand(true);
                let arrow = gtk::Image::from_icon_name("go-next-symbolic");
                arrow.add_css_class("dim-label");
                row.append(&badge);
                row.append(&title);
                row.append(&arrow);
                button.set_child(Some(&row));
            } else {
                button.add_css_class("media-card");
                let content = column(8);
                let cover = artwork_box(card.icon, 148);
                cover.0.set_size_request(116, 148);
                cover.0.set_hexpand(true);
                content.append(&cover.0);
                let title = label(&card.title, "heading");
                title.set_width_chars(1);
                title.set_max_width_chars(14);
                content.append(&title);
                if !card.subtitle.is_empty() {
                    let sub = label(&card.subtitle, "caption");
                    sub.add_css_class("dim-label");
                    sub.set_width_chars(1);
                    sub.set_max_width_chars(14);
                    content.append(&sub);
                }
                button.set_child(Some(&content));
                if !card.cover.is_empty() {
                    self.artwork(card.cover, &cover.1);
                }
            }
            button.set_tooltip_text(Some(&card.title));
            let target = card.target;
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_| {
                    ui.open(target.clone(), true);
                }
            ));
            grid.append(&button);
        }
        container.append(&grid);
    }

    fn tracks(self: &Rc<Self>, tracks: Vec<Track>) {
        let tracks = Rc::new(tracks);
        let play_content = adw::ButtonContent::builder()
            .icon_name("media-playback-start-symbolic")
            .label("播放全部")
            .build();
        let play = gtk::Button::builder().child(&play_content).build();
        play.add_css_class("pill");
        play.add_css_class("ambient-pill");
        let queue = tracks.clone();
        play.connect_clicked(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| {
                ui.play_queue(queue.clone(), 0);
            }
        ));
        self.tools.append(&play);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("ambient-track-list");
        for (index, track) in tracks.iter().enumerate() {
            let row = gtk::ListBoxRow::new();
            row.add_css_class("track-list-row");
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            line.add_css_class("track-row");

            let number = label(&format!("{:02}", index + 1), "caption");
            number.add_css_class("dim-label");
            number.add_css_class("numeric");
            number.set_width_chars(2);
            number.set_xalign(1.0);

            let (cover, picture) = artwork_box("audio-x-generic-symbolic", 44);
            cover.set_width_request(44);
            cover.add_css_class("track-artwork");
            if !track.cover.is_empty() {
                self.artwork(track.cover.clone(), &picture);
            }

            let words = column(2);
            words.set_hexpand(true);
            words.set_valign(gtk::Align::Center);
            let name = label(&track.title, "heading");
            name.set_width_chars(1);
            name.set_tooltip_text(Some(&track.title));
            let artist = label(&track.artist, "caption");
            artist.add_css_class("dim-label");
            artist.set_width_chars(1);
            words.append(&name);
            words.append(&artist);

            let album = label(&track.album, "caption");
            album.add_css_class("dim-label");
            album.set_max_width_chars(16);
            album.set_halign(gtk::Align::End);
            album.set_visible(!track.album.is_empty());

            let duration_text = if track.seconds == 0 {
                "—".into()
            } else {
                catalog::time(track.seconds)
            };
            let duration = label(&duration_text, "caption");
            duration.add_css_class("dim-label");
            duration.add_css_class("numeric");
            duration.set_width_chars(5);
            duration.set_xalign(1.0);

            let play_icon = gtk::Image::from_icon_name("media-playback-start-symbolic");
            play_icon.add_css_class("row-play-icon");

            line.append(&number);
            line.append(&cover);
            line.append(&words);
            line.append(&album);
            line.append(&duration);
            line.append(&play_icon);
            row.set_child(Some(&line));
            list.append(&row);
        }
        list.connect_row_activated(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, row| {
                if let Ok(index) = usize::try_from(row.index()) {
                    ui.play_queue(tracks.clone(), index);
                }
            }
        ));
        self.results.append(&list);
    }

    pub fn artwork(&self, url: String, picture: &gtk::Picture) {
        self.load_artwork(url, &[picture], None);
    }

    pub fn player_artwork(
        self: &Rc<Self>,
        url: String,
        main_picture: &gtk::Picture,
        mini_picture: &gtk::Picture,
        request: u64,
    ) {
        self.load_artwork(url, &[main_picture, mini_picture], Some((self, request)));
    }

    fn load_artwork(
        &self,
        url: String,
        pictures: &[&gtk::Picture],
        player_req: Option<(&Rc<Self>, u64)>,
    ) {
        for pic in pictures {
            pic.set_paintable(None::<&gdk::Texture>);
        }
        if url.is_empty() {
            if player_req.is_some() {
                self.theme.set_texture(None);
            }
            return;
        }
        if let Some(texture) = self.artwork_cache.borrow().get(&url) {
            for pic in pictures {
                pic.set_paintable(Some(texture));
            }
            if player_req.is_some() {
                self.theme.set_texture(Some(texture));
            }
            return;
        }
        let api = self.api.clone();
        let fetch_url = url.clone();
        let task = self.runtime.spawn(async move { api.artwork(fetch_url).await });
        let weak_pics = pictures
            .iter()
            .map(|pic| pic.downgrade())
            .collect::<Vec<_>>();
        let cache = self.artwork_cache.clone();
        let player_target = player_req.map(|(ui, req)| (Rc::downgrade(ui), req));
        glib::spawn_future_local(async move {
            let decoded = task.await.ok().flatten().and_then(|bytes| {
                gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
            });
            if let Some(ref texture) = decoded {
                let mut map = cache.borrow_mut();
                if map.len() >= 200 {
                    map.clear();
                }
                map.insert(url, texture.clone());
            }
            if let Some(ref texture) = decoded {
                for weak_pic in weak_pics {
                    if let Some(picture) = weak_pic.upgrade() {
                        picture.set_paintable(Some(texture));
                    }
                }
            }
            if let Some((weak_ui, req)) = player_target
                && let Some(ui) = weak_ui.upgrade()
                && ui.player.is_request(req)
            {
                ui.theme.set_texture(decoded.as_ref());
            }
        });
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

pub fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub fn clear_list(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

pub fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    label.add_css_class(class);
    label
}

pub fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button
}

pub fn artwork_box(icon: &str, size: i32) -> (gtk::Overlay, gtk::Picture) {
    let cover = gtk::Overlay::new();
    cover.set_height_request(size);
    cover.set_overflow(gtk::Overflow::Hidden);
    cover.add_css_class("artwork");
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size((size / 3).clamp(17, 36));
    cover.set_child(Some(&image));
    let picture = gtk::Picture::builder()
        .can_shrink(true)
        .content_fit(gtk::ContentFit::Cover)
        .build();
    cover.add_overlay(&picture);
    (cover, picture)
}
