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
    settings::{PlayMode, Settings},
    theme::CoverTheme,
};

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
    pub fn new(app: &adw::Application, api: Api, runtime: tokio::runtime::Handle) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("EchoPlayer")
            .default_width(1180)
            .default_height(780)
            .width_request(360)
            .height_request(480)
            .build();

        let window_title = adw::WindowTitle::new(Page::Liked.title(), "");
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
        let player = Player::new(settings.top_bar_lyrics, settings.play_mode);
        let theme = CoverTheme::new(
            shell.clone(),
            player.lyrics_sheet.clone(),
            settings.cover_gradient,
        );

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
        let canvas = column(12);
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

        let results = column(12);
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

        shell.set_content(Some(&split));
        shell.add_bottom_bar(&player.mini_bar);

        let root_overlay = gtk::Overlay::new();
        root_overlay.set_child(Some(&theme.backdrop));
        root_overlay.add_overlay(&shell);
        root_overlay.set_measure_overlay(&shell, true);

        let lyrics_sheet_overlay = gtk::Overlay::new();
        lyrics_sheet_overlay.set_child(Some(&theme.sheet_backdrop));
        lyrics_sheet_overlay.add_overlay(&player.lyrics_sheet);
        lyrics_sheet_overlay.set_measure_overlay(&player.lyrics_sheet, true);

        let window_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::OverUpDown)
            .transition_duration(260)
            .hexpand(true)
            .vexpand(true)
            .build();
        window_stack.add_named(&root_overlay, Some("main"));
        window_stack.add_named(&lyrics_sheet_overlay, Some("lyrics"));
        window_stack.set_visible_child_name("main");

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&window_stack));
        window.set_content(Some(&toasts));

        let ui = Rc::new(Self {
            window,
            api,
            runtime,
            player,
            theme,
            account: RefCell::new(None),
            account_epoch: Cell::new(0),
            restoring_account: Cell::new(false),
            artwork_cache: Rc::new(RefCell::new(HashMap::new())),
            account_actions,
            account_header,
            toasts,
            toast: RefCell::new(None),
            window_stack,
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
            location: RefCell::new((Page::Liked, 0)),
            history: RefCell::new(Vec::new()),
            view_request: Cell::new(0),
            track_list: RefCell::new(None),
            card_grid: RefCell::new(None),
            next_cursor: Cell::new(None),
            loading_more: Cell::new(false),
            auto_load_all: Cell::new(false),
            loaded_pages: Cell::new(1),
            queue_feed: RefCell::new(None),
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
                ui.set_lyrics_sheet_open(false);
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

        let lyrics_action = gio::SimpleAction::new("lyrics", None);
        lyrics_action.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                ui.player.toggle_lyrics_view(&ui);
            }
        ));
        self.window.add_action(&lyrics_action);

        let play_mode_action = gio::SimpleAction::new("play-mode", None);
        play_mode_action.connect_activate(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, _| {
                ui.cycle_play_mode();
            }
        ));
        self.window.add_action(&play_mode_action);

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
        app.set_accels_for_action("win.lyrics", &["<Primary>l"]);
        app.set_accels_for_action("win.play-mode", &["<Primary>m"]);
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
        self.scroll.vadjustment().connect_value_changed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |adj| {
                if ui.next_cursor.get().is_some()
                    && !ui.loading_more.get()
                    && adj.upper() > 0.0
                    && adj.value() + adj.page_size() >= adj.upper() - 280.0
                {
                    ui.load_more();
                }
            }
        ));
        self.player.side_panel.connect_visible_notify(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |panel| {
                if panel.is_visible() && ui.is_lyrics_sheet_open() {
                    ui.window_stack
                        .set_transition_type(gtk::StackTransitionType::None);
                    ui.window_stack.set_visible_child_name("main");
                }
            }
        ));
        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape && ui.is_lyrics_sheet_open() {
                    ui.set_lyrics_sheet_open(false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        self.window.add_controller(key_controller);
        self.player.connect(self, app);
    }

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

    pub fn sync_liked_page_track(self: &Rc<Self>, track: &Track, liked: bool) {
        let (page, cursor) = self.location.borrow().clone();
        if page != Page::Liked {
            return;
        }
        if !liked {
            let became_empty = {
                let mut slot = self.track_list.borrow_mut();
                let Some(view) = slot.as_mut().filter(|v| v.page == Page::Liked) else {
                    return;
                };
                let Some(pos) = view.rows.iter().position(|(mid, _, _)| mid == &track.mid) else {
                    return;
                };
                let (_, row, _) = view.rows.remove(pos);
                view.tracks.borrow_mut().remove(pos);
                view.list.remove(&row);
                for (i, (_, _, num_label)) in view.rows.iter().enumerate() {
                    num_label.set_text(&format!("{:02}", i + 1));
                }
                view.rows.is_empty()
            };
            if became_empty && self.next_cursor.get().is_none() {
                self.track_list.replace(None);
                clear(&self.tools);
                clear(&self.results);
                self.sync_sub_header();
                self.show_status(
                    "folder-music-symbolic",
                    "这里暂时没有内容",
                    "换个关键词或稍后再试。",
                    None::<&gtk::Widget>,
                );
            }
            return;
        }
        if cursor != 0 {
            return;
        }
        let has_list = self
            .track_list
            .borrow()
            .as_ref()
            .is_some_and(|v| v.page == Page::Liked);
        if has_list {
            let already_present = self
                .track_list
                .borrow()
                .as_ref()
                .is_some_and(|view| view.rows.iter().any(|(mid, _, _)| mid == &track.mid));
            if already_present {
                return;
            }
            let (row, number) = self.track_row(0, track);
            let mut slot = self.track_list.borrow_mut();
            if let Some(view) = slot.as_mut() {
                view.list.prepend(&row);
                view.tracks.borrow_mut().insert(0, track.clone());
                view.rows.insert(0, (track.mid.clone(), row, number));
                for (i, (_, _, num_label)) in view.rows.iter().enumerate() {
                    num_label.set_text(&format!("{:02}", i + 1));
                }
            }
        } else {
            self.render(
                &Page::Liked,
                Content {
                    tracks: vec![track.clone()],
                    ..Default::default()
                },
                false,
            );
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
        self.restoring_account.set(true);
        let api = self.api.clone();
        let task = self.runtime.spawn(async move { api.restore_session().await });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let restored = task.await;
            let Some(ui) = weak.upgrade() else { return };
            ui.restoring_account.set(false);
            if let Ok(Some((credential, profile))) = restored
                && ui.account_epoch.get() == epoch
                && ui.account.borrow().is_none()
            {
                ui.finish_login(credential, profile);
                return;
            }
            if ui.location.borrow().0.needs_account() && ui.credential().is_none() {
                ui.reload();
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
        self.restoring_account.set(false);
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
            top_bar_lyrics: self.player.top_bar_lyrics(),
            play_mode: self.player.play_mode(),
        }
        .save();
    }

    pub fn top_bar_lyrics(&self) -> bool {
        self.player.top_bar_lyrics()
    }

    pub fn set_top_bar_lyrics(&self, enabled: bool) {
        self.player.set_top_bar_lyrics(enabled);
        Settings {
            cover_gradient: self.theme.is_enabled(),
            top_bar_lyrics: enabled,
            play_mode: self.player.play_mode(),
        }
        .save();
    }

    pub fn set_play_mode(&self, mode: PlayMode) {
        self.player.set_play_mode(mode);
        Settings {
            cover_gradient: self.theme.is_enabled(),
            top_bar_lyrics: self.player.top_bar_lyrics(),
            play_mode: mode,
        }
        .save();
    }

    pub fn cycle_play_mode(&self) {
        let next = self.player.play_mode().next();
        self.set_play_mode(next);
        self.report(&format!("播放模式：{}", next.label()));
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

        self.track_list.replace(None);
        self.card_grid.replace(None);
        self.next_cursor.set(None);
        self.loading_more.set(false);
        self.auto_load_all.set(false);
        self.loaded_pages.set(1);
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
            if self.restoring_account.get() {
                self.busy(true, false);
                self.content_stack.set_visible_child_name("loading");
                return;
            }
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
                "登录后即可访问你的乐库、收藏列表、每日推荐和私人 FM。",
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
        self.next_cursor.set(content.next);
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
            if content.next.is_some() {
                self.schedule_fill_viewport(self.view_request.get());
            }
        }
    }

    fn schedule_fill_viewport(self: &Rc<Self>, expected_request: u64) {
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.view_request.get() != expected_request
                || ui.next_cursor.get().is_none()
                || ui.loading_more.get()
            {
                return;
            }
            let adj = ui.scroll.vadjustment();
            if adj.upper() <= adj.page_size() + 120.0 {
                ui.load_more();
            }
        });
    }

    fn load_more(self: &Rc<Self>) {
        let Some(cursor) = self.next_cursor.get() else {
            return;
        };
        if self.loading_more.get() {
            return;
        }
        let page = self.location.borrow().0.clone();
        let request = self.view_request.get();
        let credential = self.credential();
        let account_epoch = self.account_epoch();
        let queue_id = self
            .track_list
            .borrow()
            .as_ref()
            .and_then(|v| v.queue_id.get());

        self.loading_more.set(true);
        if let Some(qid) = queue_id
            && let Some(feed) = self.queue_feed.borrow_mut().as_mut()
            && feed.queue_id == qid
        {
            feed.loading = true;
        }
        self.busy(true, true);
        clear(&self.footer);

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
                let target_qid = queue_id.or_else(|| {
                    ui.queue_feed
                        .borrow()
                        .as_ref()
                        .filter(|f| f.page == page && ui.player.is_queue(f.queue_id))
                        .map(|f| f.queue_id)
                });
                match result {
                    Ok(content) => {
                        if let Some(qid) = target_qid
                            && ui.player.is_queue(qid)
                        {
                            ui.player.append_queue_tracks(qid, &content.tracks);
                            if page.is_continuous_feed() {
                                let should_advance = {
                                    let mut slot = ui.queue_feed.borrow_mut();
                                    if let Some(feed) =
                                        slot.as_mut().filter(|f| f.queue_id == qid)
                                    {
                                        feed.next_cursor = content.next;
                                        feed.loading = false;
                                        let advance = feed.advance_when_loaded
                                            && !content.tracks.is_empty();
                                        feed.advance_when_loaded = false;
                                        advance
                                    } else {
                                        false
                                    }
                                };
                                if should_advance {
                                    ui.advance_from_ended();
                                }
                            } else if let Some(next) = content.next {
                                ui.continue_queue_load(
                                    page,
                                    next,
                                    qid,
                                    MAX_AUTO_PAGES.saturating_sub(1),
                                );
                            }
                        }
                    }
                    Err(_) => {
                        if let Some(qid) = target_qid
                            && let Some(feed) = ui
                                .queue_feed
                                .borrow_mut()
                                .as_mut()
                                .filter(|f| f.queue_id == qid)
                        {
                            feed.loading = false;
                            feed.advance_when_loaded = false;
                        }
                    }
                }
                return;
            }

            ui.loading_more.set(false);
            ui.busy(false, true);
            let active_qid = ui
                .track_list
                .borrow()
                .as_ref()
                .and_then(|v| v.queue_id.get())
                .or(queue_id);
            match result {
                Ok(content) => {
                    clear(&ui.footer);
                    ui.next_cursor.set(content.next);
                    ui.loaded_pages.set(ui.loaded_pages.get() + 1);
                    if content.partial {
                        ui.banner.set_revealed(true);
                    }
                    let added_tracks = !content.tracks.is_empty();
                    if let Some(qid) = active_qid
                        && added_tracks
                    {
                        ui.player.append_queue_tracks(qid, &content.tracks);
                    }
                    if !content.cards.is_empty()
                        && let Some(grid) = ui.card_grid.borrow().as_ref()
                    {
                        ui.append_cards(grid, content.cards, false);
                    }
                    if added_tracks {
                        let start_idx = ui
                            .track_list
                            .borrow()
                            .as_ref()
                            .map_or(0, |v| v.rows.len());
                        let built: Vec<(Track, gtk::FlowBoxChild, gtk::Label)> = content
                            .tracks
                            .into_iter()
                            .enumerate()
                            .map(|(offset, track)| {
                                let (row, number) = ui.track_row(start_idx + offset, &track);
                                (track, row, number)
                            })
                            .collect();
                        if let Some(view) = ui.track_list.borrow_mut().as_mut() {
                            let mut tracks_mut = view.tracks.borrow_mut();
                            for (track, row, number) in built {
                                view.list.append(&row);
                                view.rows.push((track.mid.clone(), row, number));
                                tracks_mut.push(track);
                            }
                        }
                    }
                    if let Some(qid) = active_qid {
                        let should_advance = {
                            let mut slot = ui.queue_feed.borrow_mut();
                            if let Some(feed) = slot.as_mut().filter(|f| f.queue_id == qid) {
                                feed.next_cursor = content.next;
                                feed.loading = false;
                                let advance = feed.advance_when_loaded && added_tracks;
                                feed.advance_when_loaded = false;
                                advance
                            } else {
                                false
                            }
                        };
                        if should_advance {
                            ui.advance_from_ended();
                        }
                    }
                    if ui.auto_load_all.get()
                        && content.next.is_some()
                        && ui.loaded_pages.get() < MAX_AUTO_PAGES
                    {
                        ui.load_more();
                    } else {
                        if content.next.is_none() || ui.loaded_pages.get() >= MAX_AUTO_PAGES {
                            ui.auto_load_all.set(false);
                        }
                        if content.next.is_some() {
                            ui.schedule_fill_viewport(request);
                        }
                    }
                }
                Err(error) => {
                    ui.auto_load_all.set(false);
                    if let Some(qid) = active_qid
                        && let Some(feed) = ui
                            .queue_feed
                            .borrow_mut()
                            .as_mut()
                            .filter(|f| f.queue_id == qid)
                    {
                        feed.loading = false;
                        feed.advance_when_loaded = false;
                    }
                    if !ui.expire_account(&error, account_epoch) {
                        let retry = gtk::Button::with_label("加载更多");
                        retry.add_css_class("pill");
                        retry.connect_clicked(glib::clone!(
                            #[weak]
                            ui,
                            move |_| {
                                ui.load_more();
                            }
                        ));
                        ui.footer.append(&retry);
                    }
                }
            }
        });
    }

    pub fn clear_queue_feed(&self) {
        self.queue_feed.replace(None);
    }

    fn active_view_owns_queue(&self, queue_id: u64) -> bool {
        self.track_list
            .borrow()
            .as_ref()
            .and_then(|v| v.queue_id.get())
            == Some(queue_id)
    }

    pub fn maybe_prefetch_queue(self: &Rc<Self>, advance_when_loaded: bool) {
        enum Action {
            None,
            LoadMore,
            Background(u64, Page, u64),
        }

        let current_qid = self.player.current_queue_id();
        let remaining = self.player.remaining_tracks_ahead();
        let owns_active_view = self.active_view_owns_queue(current_qid);

        let action = {
            let mut slot = self.queue_feed.borrow_mut();
            let Some(feed) = slot.as_mut() else {
                return;
            };
            if feed.queue_id != current_qid {
                *slot = None;
                return;
            }
            if advance_when_loaded {
                feed.advance_when_loaded = true;
            }
            if !advance_when_loaded && remaining > QUEUE_PREFETCH_THRESHOLD {
                Action::None
            } else if owns_active_view {
                if self.next_cursor.get().is_none() || self.loading_more.get() {
                    if self.next_cursor.get().is_none() {
                        feed.advance_when_loaded = false;
                    }
                    Action::None
                } else {
                    feed.loading = true;
                    Action::LoadMore
                }
            } else if feed.loading {
                Action::None
            } else if let Some(cursor) = feed.next_cursor {
                feed.loading = true;
                Action::Background(current_qid, feed.page.clone(), cursor)
            } else {
                feed.advance_when_loaded = false;
                Action::None
            }
        };

        match action {
            Action::None => {}
            Action::LoadMore => self.load_more(),
            Action::Background(qid, page, cursor) => {
                self.prefetch_queue_background(qid, page, cursor);
            }
        }
    }

    fn prefetch_queue_background(self: &Rc<Self>, queue_id: u64, page: Page, cursor: u64) {
        let credential = self.credential();
        let account_epoch = self.account_epoch();
        let api = self.api.clone();
        let target = page;
        let task = self.run_request(async move {
            catalog::load(&api, &target, cursor, credential.as_ref()).await
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if !ui.player.is_queue(queue_id) {
                return;
            }
            match result {
                Ok(content) => {
                    let added_tracks = !content.tracks.is_empty();
                    if added_tracks {
                        ui.player.append_queue_tracks(queue_id, &content.tracks);
                    }
                    let should_advance = {
                        let mut slot = ui.queue_feed.borrow_mut();
                        if let Some(feed) = slot.as_mut().filter(|f| f.queue_id == queue_id) {
                            feed.next_cursor = content.next;
                            feed.loading = false;
                            let advance = feed.advance_when_loaded && added_tracks;
                            feed.advance_when_loaded = false;
                            advance
                        } else {
                            false
                        }
                    };
                    if should_advance {
                        ui.advance_from_ended();
                    }
                }
                Err(error) => {
                    if let Some(feed) = ui
                        .queue_feed
                        .borrow_mut()
                        .as_mut()
                        .filter(|f| f.queue_id == queue_id)
                    {
                        feed.loading = false;
                        feed.advance_when_loaded = false;
                    }
                    ui.expire_account(&error, account_epoch);
                }
            }
        });
    }

    fn continue_queue_load(
        self: &Rc<Self>,
        page: Page,
        cursor: u64,
        queue_id: u64,
        remaining_pages: usize,
    ) {
        if remaining_pages == 0 || !self.player.is_queue(queue_id) {
            return;
        }
        let credential = self.credential();
        let api = self.api.clone();
        let target = page.clone();
        let task = self.run_request(async move {
            catalog::load(&api, &target, cursor, credential.as_ref()).await
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(content) = task.await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if !ui.player.is_queue(queue_id) {
                return;
            }
            ui.player.append_queue_tracks(queue_id, &content.tracks);
            if let Some(next) = content.next {
                ui.continue_queue_load(page, next, queue_id, remaining_pages - 1);
            }
        });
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
        self.append_cards(&grid, cards, shortcuts);
        container.append(&grid);
        if !shortcuts {
            self.card_grid.replace(Some(grid));
        }
    }

    fn append_cards(self: &Rc<Self>, grid: &gtk::FlowBox, cards: Vec<Card>, shortcuts: bool) {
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
    }

    fn track_row(&self, index: usize, track: &Track) -> (gtk::FlowBoxChild, gtk::Label) {
        let row = gtk::FlowBoxChild::new();
        row.add_css_class("track-list-row");
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        line.set_width_request(220);
        line.add_css_class("track-row");

        let number = label(&format!("{:02}", index + 1), "caption");
        number.add_css_class("dim-label");
        number.add_css_class("numeric");
        number.set_width_chars(3);
        number.set_max_width_chars(3);
        number.set_xalign(1.0);

        let (cover, picture) = artwork_box("audio-x-generic-symbolic", 36);
        cover.set_size_request(36, 36);
        cover.set_hexpand(false);
        cover.set_vexpand(false);
        cover.set_halign(gtk::Align::Center);
        cover.set_valign(gtk::Align::Center);
        cover.add_css_class("track-artwork");
        if !track.cover.is_empty() {
            self.artwork(track.cover.clone(), &picture);
        }
        let play_overlay = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        play_overlay.set_hexpand(false);
        play_overlay.set_vexpand(false);
        play_overlay.add_css_class("track-play-overlay");
        play_overlay.set_can_target(false);
        let play_icon = gtk::Image::from_icon_name("media-playback-start-symbolic");
        play_icon.set_hexpand(true);
        play_icon.set_vexpand(true);
        play_icon.set_halign(gtk::Align::Center);
        play_icon.set_valign(gtk::Align::Center);
        play_overlay.append(&play_icon);
        cover.add_overlay(&play_overlay);

        let words = column(1);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        let name = label(&track.title, "heading");
        name.set_width_chars(1);
        name.set_max_width_chars(10);
        name.set_hexpand(true);
        name.set_tooltip_text(Some(&track.title));
        let artist = label(&track.artist, "caption");
        artist.add_css_class("dim-label");
        artist.set_width_chars(1);
        artist.set_max_width_chars(12);
        artist.set_hexpand(true);
        words.append(&name);
        words.append(&artist);

        let duration_text = if track.seconds == 0 {
            "—".into()
        } else {
            catalog::time(track.seconds)
        };
        let duration = label(&duration_text, "caption");
        duration.add_css_class("dim-label");
        duration.add_css_class("numeric");
        duration.set_width_chars(4);
        duration.set_max_width_chars(5);
        duration.set_xalign(1.0);

        line.append(&number);
        line.append(&cover);
        line.append(&words);
        line.append(&duration);
        row.set_child(Some(&line));
        (row, number)
    }

    fn tracks(self: &Rc<Self>, tracks: Vec<Track>) {
        let tracks = Rc::new(RefCell::new(tracks));
        let page = self.location.borrow().0.clone();
        if !page.is_continuous_feed() {
            let play_content = adw::ButtonContent::builder()
                .icon_name("media-playback-start-symbolic")
                .label("播放全部")
                .build();
            let play = gtk::Button::builder().child(&play_content).build();
            play.add_css_class("ambient-pill");
            play.add_css_class("compact-play-all");
            let queue = tracks.clone();
            play.connect_clicked(glib::clone!(
                #[weak(rename_to = ui)]
                self,
                move |_| {
                    let snapshot = Rc::new(queue.borrow().clone());
                    let qid = ui.play_queue(snapshot, 0);
                    if let Some(view) = ui.track_list.borrow().as_ref() {
                        view.queue_id.set(Some(qid));
                    }
                    if ui.next_cursor.get().is_some() {
                        ui.auto_load_all.set(true);
                        if !ui.loading_more.get() {
                            ui.load_more();
                        }
                    }
                }
            ));
            self.tools.append(&play);
        }

        let list = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .activate_on_single_click(true)
            .homogeneous(true)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .column_spacing(8)
            .row_spacing(2)
            .valign(gtk::Align::Start)
            .build();
        list.add_css_class("ambient-track-list");
        let mut track_rows = Vec::new();
        for (index, track) in tracks.borrow().iter().enumerate() {
            let (row, number) = self.track_row(index, track);
            list.append(&row);
            track_rows.push((track.mid.clone(), row, number));
        }
        let queue = tracks.clone();
        list.connect_child_activated(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_, child| {
                if let Ok(index) = usize::try_from(child.index()) {
                    let snapshot = Rc::new(queue.borrow().clone());
                    let qid = ui.play_queue(snapshot, index);
                    let current_page = {
                        let view_ref = ui.track_list.borrow();
                        if let Some(view) = view_ref.as_ref() {
                            view.queue_id.set(Some(qid));
                            Some(view.page.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(feed_page) = current_page.filter(Page::is_continuous_feed) {
                        ui.queue_feed.replace(Some(QueueFeed {
                            queue_id: qid,
                            page: feed_page,
                            next_cursor: ui.next_cursor.get(),
                            loading: ui.loading_more.get(),
                            advance_when_loaded: false,
                        }));
                        ui.maybe_prefetch_queue(false);
                    } else if ui.next_cursor.get().is_some() {
                        ui.auto_load_all.set(true);
                        if !ui.loading_more.get() {
                            ui.load_more();
                        }
                    }
                }
            }
        ));
        self.results.append(&list);
        self.track_list.replace(Some(TrackListView {
            page,
            list,
            tracks,
            rows: track_rows,
            queue_id: Cell::new(None),
        }));
    }

    pub fn artwork(&self, url: String, picture: &gtk::Picture) {
        self.load_artwork(url, &[picture], None);
    }

    pub fn player_artwork(
        self: &Rc<Self>,
        url: String,
        main_picture: &gtk::Picture,
        mini_picture: &gtk::Picture,
        sheet_picture: &gtk::Picture,
        request: u64,
    ) {
        self.load_artwork(
            url,
            &[main_picture, mini_picture, sheet_picture],
            Some((self, request)),
        );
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
                self.player.set_mpris_art_url(None);
            }
            return;
        }
        if let Some(texture) = self.artwork_cache.borrow().get(&url) {
            for pic in pictures {
                pic.set_paintable(Some(texture));
            }
            if player_req.is_some() {
                self.theme.set_texture(Some(texture));
                if let Some(uri) = crate::mpris::cached_art_uri(&url) {
                    self.player.set_mpris_art_url(Some(uri));
                }
            }
            return;
        }
        let api = self.api.clone();
        let fetch_url = url.clone();
        let save_for_mpris = player_req.is_some();
        let task = self.runtime.spawn(async move {
            let bytes = api.artwork(fetch_url.clone()).await?;
            let art_uri = if save_for_mpris {
                crate::mpris::cache_art_bytes(&fetch_url, &bytes)
            } else {
                None
            };
            Some((bytes, art_uri))
        });
        let weak_pics = pictures
            .iter()
            .map(|pic| pic.downgrade())
            .collect::<Vec<_>>();
        let cache = self.artwork_cache.clone();
        let player_target = player_req.map(|(ui, req)| (Rc::downgrade(ui), req));
        glib::spawn_future_local(async move {
            let fetched = task.await.ok().flatten();
            let (decoded, art_uri) = match fetched {
                Some((bytes, art_uri)) => (
                    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok(),
                    art_uri,
                ),
                None => (None, None),
            };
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
                if art_uri.is_some() {
                    ui.player.set_mpris_art_url(art_uri);
                }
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
