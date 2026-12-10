//! 管理封面背景层，响应主题和布局变化，在新旧封面间执行淡入淡出。

mod blur;

use blur::BlurredCover;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::{gdk, glib};

pub struct CoverTheme {
    pub backdrop: gtk::Overlay,
    pub drawer_backdrop: gtk::Overlay,
    pub sheet_backdrop: gtk::Overlay,
    bg_back: gtk::Picture,
    bg_front: gtk::Picture,
    drawer_back: gtk::Picture,
    drawer_front: gtk::Picture,
    sheet_back: gtk::Picture,
    sheet_front: gtk::Picture,
    shell: adw::ToolbarView,
    sheet: adw::ToolbarView,
    enabled: Cell<bool>,
    drawer_mode: Cell<bool>,
    cover: RefCell<Option<BlurredCover>>,
    anim_id: Cell<u64>,
}

impl CoverTheme {
    pub fn new(shell: adw::ToolbarView, sheet: adw::ToolbarView, enabled: bool) -> Rc<Self> {
        let make_layer = |fit: gtk::ContentFit, opacity: f64| {
            gtk::Picture::builder()
                .content_fit(fit)
                .can_shrink(true)
                .hexpand(true)
                .vexpand(true)
                .opacity(opacity)
                .build()
        };

        let bg_back = make_layer(gtk::ContentFit::Cover, 1.0);
        let bg_front = make_layer(gtk::ContentFit::Cover, 0.0);
        let backdrop = gtk::Overlay::new();
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.set_visible(false);
        backdrop.set_child(Some(&bg_back));
        backdrop.add_overlay(&bg_front);

        let drawer_back = make_layer(gtk::ContentFit::Fill, 1.0);
        let drawer_front = make_layer(gtk::ContentFit::Fill, 0.0);
        let drawer_backdrop = gtk::Overlay::new();
        drawer_backdrop.set_hexpand(true);
        drawer_backdrop.set_vexpand(true);
        drawer_backdrop.set_visible(false);
        drawer_backdrop.set_child(Some(&drawer_back));
        drawer_backdrop.add_overlay(&drawer_front);

        let sheet_back = make_layer(gtk::ContentFit::Cover, 1.0);
        let sheet_front = make_layer(gtk::ContentFit::Cover, 0.0);
        let sheet_backdrop = gtk::Overlay::new();
        sheet_backdrop.set_hexpand(true);
        sheet_backdrop.set_vexpand(true);
        sheet_backdrop.set_visible(false);
        sheet_backdrop.set_child(Some(&sheet_back));
        sheet_backdrop.add_overlay(&sheet_front);

        let theme = Rc::new(Self {
            backdrop,
            drawer_backdrop,
            sheet_backdrop,
            bg_back,
            bg_front,
            drawer_back,
            drawer_front,
            sheet_back,
            sheet_front,
            shell,
            sheet,
            enabled: Cell::new(enabled),
            drawer_mode: Cell::new(false),
            cover: RefCell::new(None),
            anim_id: Cell::new(0),
        });

        let style_manager = adw::StyleManager::default();
        let weak = Rc::downgrade(&theme);
        style_manager.connect_dark_notify(move |manager| {
            if let Some(theme) = weak.upgrade()
                && theme.enabled.get()
                && let Some(cover) = theme.cover.borrow().as_ref()
            {
                theme.anim_id.set(theme.anim_id.get() + 1);
                let dark = manager.is_dark();
                let tex = cover.to_texture(dark);
                let drawer_tex = cover.to_drawer_texture(dark);
                theme.bg_back.set_paintable(Some(&tex));
                theme.bg_front.set_paintable(Some(&tex));
                theme.bg_front.set_opacity(1.0);
                theme.drawer_back.set_paintable(Some(&drawer_tex));
                theme.drawer_front.set_paintable(Some(&drawer_tex));
                theme.drawer_front.set_opacity(1.0);
                theme.sheet_back.set_paintable(Some(&tex));
                theme.sheet_front.set_paintable(Some(&tex));
                theme.sheet_front.set_opacity(1.0);
            }
        });
        theme
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    pub fn set_drawer_mode(&self, drawer: bool) {
        self.drawer_mode.set(drawer);
        self.drawer_backdrop
            .set_visible(drawer && self.backdrop.is_visible());
    }

    pub fn set_enabled(self: &Rc<Self>, enabled: bool) {
        self.enabled.set(enabled);
        if enabled {
            if let Some(cover) = self.cover.borrow().clone() {
                self.crossfade_to(&cover);
            }
        } else {
            self.clear_visuals();
        }
    }

    pub fn set_texture(self: &Rc<Self>, texture: Option<&gdk::Texture>) {
        let next = texture.and_then(BlurredCover::from_texture);
        self.cover.replace(next.clone());
        if !self.enabled.get() {
            return;
        }
        if let Some(cover) = next {
            self.crossfade_to(&cover);
        } else {
            self.clear_visuals();
        }
    }

    fn clear_visuals(&self) {
        self.anim_id.set(self.anim_id.get() + 1);
        self.shell.remove_css_class("cover-gradient");
        self.sheet.remove_css_class("cover-gradient");
        self.backdrop.set_visible(false);
        self.drawer_backdrop.set_visible(false);
        self.sheet_backdrop.set_visible(false);
        self.bg_back.set_paintable(None::<&gdk::Paintable>);
        self.bg_front.set_paintable(None::<&gdk::Paintable>);
        self.bg_front.set_opacity(0.0);
        self.drawer_back.set_paintable(None::<&gdk::Paintable>);
        self.drawer_front.set_paintable(None::<&gdk::Paintable>);
        self.drawer_front.set_opacity(0.0);
        self.sheet_back.set_paintable(None::<&gdk::Paintable>);
        self.sheet_front.set_paintable(None::<&gdk::Paintable>);
        self.sheet_front.set_opacity(0.0);
    }

    fn crossfade_to(self: &Rc<Self>, cover: &BlurredCover) {
        const STEPS: u32 = 18;
        let dark = adw::StyleManager::default().is_dark();
        let next_tex = cover.to_texture(dark);
        let drawer_tex = cover.to_drawer_texture(dark);

        if self.backdrop.is_visible() {
            if let Some(prev) = self.bg_front.paintable() {
                self.bg_back.set_paintable(Some(&prev));
            }
            if let Some(prev_drawer) = self.drawer_front.paintable() {
                self.drawer_back.set_paintable(Some(&prev_drawer));
            }
            if let Some(prev_sheet) = self.sheet_front.paintable() {
                self.sheet_back.set_paintable(Some(&prev_sheet));
            }
        } else {
            self.bg_back.set_paintable(None::<&gdk::Paintable>);
            self.drawer_back.set_paintable(None::<&gdk::Paintable>);
            self.sheet_back.set_paintable(None::<&gdk::Paintable>);
        }

        self.bg_front.set_paintable(Some(&next_tex));
        self.bg_front.set_opacity(0.0);
        self.drawer_front.set_paintable(Some(&drawer_tex));
        self.drawer_front.set_opacity(0.0);
        self.sheet_front.set_paintable(Some(&next_tex));
        self.sheet_front.set_opacity(0.0);
        self.backdrop.set_visible(true);
        self.drawer_backdrop.set_visible(self.drawer_mode.get());
        self.sheet_backdrop.set_visible(true);
        self.shell.add_css_class("cover-gradient");
        self.sheet.add_css_class("cover-gradient");

        let id = self.anim_id.get() + 1;
        self.anim_id.set(id);

        let mut step = 0_u32;
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(25), move || {
            let Some(theme) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if theme.anim_id.get() != id || !theme.enabled.get() {
                return glib::ControlFlow::Break;
            }
            step += 1;
            let raw_t = (step as f64 / STEPS as f64).min(1.0);
            let eased = 1.0 - (1.0 - raw_t).powi(3);
            theme.bg_front.set_opacity(eased);
            theme.drawer_front.set_opacity(eased);
            theme.sheet_front.set_opacity(eased);
            if step >= STEPS {
                theme.bg_back.set_paintable(Some(&next_tex));
                theme.drawer_back.set_paintable(Some(&drawer_tex));
                theme.sheet_back.set_paintable(Some(&next_tex));
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}
