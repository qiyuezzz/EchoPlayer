//! EchoPlayer 应用入口。初始化资源和网络运行时，在 GTK 主线程管理窗口及播放器的生命周期。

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

use std::{cell::RefCell, rc::Rc, sync::Once};

use gtk::{gdk, gio, glib, prelude::*};

pub const APP_ID: &str = "io.github.echoplayer.Desktop";
const RESOURCE_ICON_PATH: &str = "/io/github/echoplayer/Desktop/icons";
static REGISTER_RESOURCES: Once = Once::new();

/// 每个进程只注册一次编译进程序的 GResource 资源包。
fn register_resources() {
    REGISTER_RESOURCES.call_once(|| {
        let bytes = glib::Bytes::from_static(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/echoplayer.gresource"
        )));
        let resource = gio::Resource::from_data(&bytes).expect("无法加载内嵌应用图标资源");
        gio::resources_register(&resource);
    });
}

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
    register_resources();
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name(APP_ID);
        let provider = gtk::CssProvider::new();
        provider.load_from_data(include_str!("style.css"));
        if let Some(display) = gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path(RESOURCE_ICON_PATH);
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });

    // 重复激活时复用同一窗口。关闭回调只持有弱引用，避免窗口和 Ui 相互保活。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_scalable_and_symbolic_icon_resources() {
        register_resources();
        // 连续调用两次，验证重复注册不会产生副作用。
        register_resources();

        for path in [
            format!("{RESOURCE_ICON_PATH}/scalable/apps/{APP_ID}.svg"),
            format!("{RESOURCE_ICON_PATH}/symbolic/apps/{APP_ID}-symbolic.svg"),
        ] {
            let bytes = gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE)
                .unwrap_or_else(|err| panic!("missing resource {path}: {err}"));
            let svg = std::str::from_utf8(bytes.as_ref()).expect("icon resource is valid UTF-8");
            assert!(svg.contains("<svg"), "resource {path} should contain <svg");
        }
    }
}
