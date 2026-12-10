mod api;
mod catalog;
mod login;
mod lyrics;
mod mpris;
mod player;
mod settings;
mod stream;
mod theme;
mod ui;

use std::{cell::RefCell, rc::Rc};

use gtk::{gdk, glib, prelude::*};

fn main() -> glib::ExitCode {
    let api = match api::Api::new() {
        Ok(api) => api,
        Err(error) => {
            eprintln!("{}", error.message);
            return glib::ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("无法启动网络运行时");
    let handle = runtime.handle().clone();
    let app = adw::Application::builder()
        .application_id("io.github.echoplayer.Desktop")
        .build();
    app.connect_startup(|_| {
        let provider = gtk::CssProvider::new();
        provider.load_from_data(include_str!("style.css"));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });

    let active = Rc::new(RefCell::new(None::<Rc<ui::Ui>>));
    app.connect_activate(move |app| {
        if let Some(ui) = active.borrow().as_ref() {
            ui.window.present();
            return;
        }
        let ui = ui::Ui::new(app, api.clone(), handle.clone());
        let owner = Rc::downgrade(&active);
        let ui_weak = Rc::downgrade(&ui);
        ui.window.connect_close_request(move |_| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.player.shutdown();
            }
            if let Some(owner) = owner.upgrade() {
                owner.borrow_mut().take();
            }
            glib::Propagation::Proceed
        });
        ui.window.present();
        ui.restore_account();
        ui.open(catalog::Page::Liked, false);
        active.replace(Some(ui));
    });
    let result = app.run();
    runtime.shutdown_background();
    result
}
