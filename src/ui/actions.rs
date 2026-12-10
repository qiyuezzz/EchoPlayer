//! 绑定窗口操作、快捷键、侧栏导航、搜索和滚动事件。

use super::Ui;
use crate::catalog::Page;
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::rc::Rc;

impl Ui {
    pub(super) fn connect(self: &Rc<Self>, app: &adw::Application) {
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
                    .application_icon(crate::APP_ID)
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
        self.scroll
            .vadjustment()
            .connect_value_changed(glib::clone!(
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
}
