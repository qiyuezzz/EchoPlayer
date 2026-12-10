//! 组装主窗口、导航栏和播放区域，初始化界面状态并连接交互事件。

use super::{Ui, column, icon_button, label, primary_menu};
use crate::api::Api;
use crate::catalog::Page;
use crate::player::Player;
use crate::settings::Settings;
use crate::theme::CoverTheme;
use adw::prelude::*;
use gtk::{gio, glib, pango};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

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
        compact.add_setter(
            &content_header,
            "show-end-title-buttons",
            Some(&true.to_value()),
        );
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
}
