use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use adw::prelude::*;
use gtk::{gdk, glib, pango};

use crate::{
    catalog::{Track, time},
    stream::HttpAudioStream,
    ui::{Ui, artwork_box, clear_list, column, icon_button, label},
};

pub struct Player {
    pub side_panel: adw::Clamp,
    pub mini_bar: gtk::Box,
    media: RefCell<gtk::MediaFile>,
    audio_stream: RefCell<Option<HttpAudioStream>>,
    media_id: Cell<u64>,
    ui_ref: RefCell<Option<Weak<Ui>>>,
    dragging: Cell<bool>,
    pending_seek: Cell<Option<f64>>,
    seek_target: Cell<Option<f64>>,
    seek_timer: RefCell<Option<glib::SourceId>>,
    title: gtk::Label,
    subtitle: gtk::Label,
    album: gtk::Label,
    cover: gtk::Overlay,
    picture: RefCell<gtk::Picture>,
    mini_title: gtk::Label,
    mini_subtitle: gtk::Label,
    mini_cover: gtk::Overlay,
    mini_picture: RefCell<gtk::Picture>,
    previous: gtk::Button,
    next: gtk::Button,
    toggle: gtk::Button,
    mini_prev: gtk::Button,
    mini_next: gtk::Button,
    mini_toggle: gtk::Button,
    heart: gtk::Button,
    queue_button: gtk::MenuButton,
    queue_counter: gtk::Label,
    queue_popover: gtk::Popover,
    queue_list: gtk::ListBox,
    volume_button: gtk::MenuButton,
    mute_button: gtk::Button,
    volume_label: gtk::Label,
    seek_adjustment: gtk::Adjustment,
    seek: gtk::Scale,
    mini_seek: gtk::Scale,
    elapsed: gtk::Label,
    total: gtk::Label,
    volume: gtk::Scale,
    last_volume: Cell<f64>,
    queue: RefCell<Rc<Vec<Track>>>,
    index: Cell<usize>,
    request: Cell<u64>,
    like_request: Cell<u64>,
    like: Cell<Option<bool>>,
    loading: Cell<bool>,
    loaded: Cell<bool>,
}

impl Player {
    pub fn new() -> Self {
        let queue_list = gtk::ListBox::new();
        queue_list.set_selection_mode(gtk::SelectionMode::Single);
        queue_list.set_activate_on_single_click(true);
        queue_list.add_css_class("boxed-list");
        let queue_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_width(280)
            .max_content_height(320)
            .propagate_natural_height(true)
            .child(&queue_list)
            .build();
        let queue_box = column(8);
        queue_box.add_css_class("queue-popover-box");
        queue_box.append(&label("播放队列", "heading"));
        queue_box.append(&queue_scroll);
        let queue_popover = gtk::Popover::builder().child(&queue_box).build();

        let queue_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        queue_btn_content.append(&gtk::Image::from_icon_name("view-list-symbolic"));
        let queue_counter = label("", "caption");
        queue_counter.add_css_class("dim-label");
        queue_counter.add_css_class("numeric");
        queue_counter.set_visible(false);
        queue_btn_content.append(&queue_counter);

        let queue_button = gtk::MenuButton::builder()
            .child(&queue_btn_content)
            .tooltip_text("播放队列")
            .popover(&queue_popover)
            .sensitive(false)
            .build();
        queue_button.add_css_class("flat");
        queue_button.update_property(&[gtk::accessible::Property::Label("播放队列")]);

        let side_header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(true)
            .show_title(false)
            .build();
        side_header.pack_start(&queue_button);

        let (cover, picture) = artwork_box("audio-x-generic-symbolic", 236);
        cover.set_size_request(236, 236);
        cover.set_halign(gtk::Align::Center);
        cover.add_css_class("now-playing-cover");

        let metadata = column(4);
        metadata.set_halign(gtk::Align::Fill);
        let title = gtk::Label::builder()
            .label("尚未播放")
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .width_chars(1)
            .max_width_chars(14)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        title.add_css_class("title-2");

        let subtitle = gtk::Label::builder()
            .label("")
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .width_chars(1)
            .max_width_chars(18)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        subtitle.add_css_class("body");
        subtitle.add_css_class("dim-label");

        let album = gtk::Label::builder()
            .label("")
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .width_chars(1)
            .max_width_chars(18)
            .ellipsize(pango::EllipsizeMode::End)
            .visible(false)
            .build();
        album.add_css_class("caption");
        album.add_css_class("dim-label");

        metadata.append(&title);
        metadata.append(&subtitle);
        metadata.append(&album);

        let seek_adjustment = gtk::Adjustment::new(0.0, 0.0, 1.0, 0.1, 5.0, 0.0);
        let seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&seek_adjustment));
        seek.add_css_class("seek-scale");
        seek.set_draw_value(false);
        seek.set_hexpand(true);
        seek.update_property(&[gtk::accessible::Property::Label("播放进度")]);

        let elapsed = label("0:00", "caption");
        elapsed.add_css_class("dim-label");
        elapsed.add_css_class("numeric");
        let total = label("0:00", "caption");
        total.add_css_class("dim-label");
        total.add_css_class("numeric");
        total.set_xalign(1.0);

        let time_row = gtk::CenterBox::new();
        time_row.set_start_widget(Some(&elapsed));
        time_row.set_end_widget(Some(&total));

        let timeline_box = column(4);
        timeline_box.append(&seek);
        timeline_box.append(&time_row);

        let heart = icon_button("non-starred-symbolic", "登录后可操作红心");
        heart.add_css_class("flat");
        heart.add_css_class("circular");

        let previous = icon_button("media-skip-backward-symbolic", "上一首");
        previous.add_css_class("flat");
        previous.add_css_class("circular");

        let toggle = icon_button("media-playback-start-symbolic", "播放 / 暂停");
        toggle.add_css_class("circular");
        toggle.add_css_class("play-hero-button");

        let next = icon_button("media-skip-forward-symbolic", "下一首");
        next.add_css_class("flat");
        next.add_css_class("circular");

        let mute_button = icon_button("audio-volume-medium-symbolic", "静音 / 取消静音");
        mute_button.add_css_class("flat");
        mute_button.add_css_class("circular");
        let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.05);
        volume.set_draw_value(false);
        volume.set_width_request(150);
        volume.set_valign(gtk::Align::Center);
        volume.set_value(0.7);
        volume.update_property(&[gtk::accessible::Property::Label("音量")]);
        let volume_label = label("70%", "caption");
        volume_label.add_css_class("dim-label");
        volume_label.add_css_class("numeric");
        volume_label.set_width_chars(4);
        volume_label.set_xalign(1.0);
        let volume_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        volume_box.add_css_class("volume-popover-box");
        volume_box.append(&mute_button);
        volume_box.append(&volume);
        volume_box.append(&volume_label);
        let volume_popover = gtk::Popover::builder().child(&volume_box).build();
        let volume_button = gtk::MenuButton::builder()
            .icon_name("audio-volume-medium-symbolic")
            .tooltip_text("音量")
            .popover(&volume_popover)
            .build();
        volume_button.add_css_class("flat");
        volume_button.add_css_class("circular");
        volume_button.update_property(&[gtk::accessible::Property::Label("音量")]);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        controls.set_halign(gtk::Align::Center);
        controls.set_valign(gtk::Align::Center);
        controls.append(&heart);
        controls.append(&previous);
        controls.append(&toggle);
        controls.append(&next);
        controls.append(&volume_button);

        let body = column(18);
        body.add_css_class("now-playing-body");
        body.set_valign(gtk::Align::Center);
        body.set_halign(gtk::Align::Fill);
        body.set_vexpand(true);
        body.append(&cover);
        body.append(&metadata);
        body.append(&timeline_box);
        body.append(&controls);

        let side_toolbar = adw::ToolbarView::new();
        side_toolbar.add_css_class("now-playing-pane");
        side_toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        side_toolbar.add_top_bar(&side_header);
        side_toolbar.set_content(Some(&body));

        let side_panel = adw::Clamp::builder()
            .maximum_size(344)
            .tightening_threshold(344)
            .width_request(344)
            .hexpand(false)
            .child(&side_toolbar)
            .build();

        let mini_bar = column(4);
        mini_bar.add_css_class("mini-player-bar");
        mini_bar.set_visible(false);

        let mini_main = gtk::CenterBox::new();
        mini_main.add_css_class("mini-player-main");

        let mini_info = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        mini_info.set_valign(gtk::Align::Center);
        let (mini_cover, mini_picture) = artwork_box("audio-x-generic-symbolic", 40);
        mini_cover.set_size_request(40, 40);
        mini_cover.add_css_class("track-artwork");
        let mini_meta = column(2);
        mini_meta.set_valign(gtk::Align::Center);
        let mini_title = label("尚未播放", "heading");
        mini_title.set_max_width_chars(16);
        let mini_subtitle = label("", "caption");
        mini_subtitle.add_css_class("dim-label");
        mini_subtitle.set_max_width_chars(16);
        mini_meta.append(&mini_title);
        mini_meta.append(&mini_subtitle);
        mini_info.append(&mini_cover);
        mini_info.append(&mini_meta);

        let mini_prev = icon_button("media-skip-backward-symbolic", "上一首");
        mini_prev.add_css_class("flat");
        mini_prev.add_css_class("circular");
        let mini_toggle = icon_button("media-playback-start-symbolic", "播放 / 暂停");
        mini_toggle.add_css_class("circular");
        mini_toggle.add_css_class("play-mini-button");
        let mini_next = icon_button("media-skip-forward-symbolic", "下一首");
        mini_next.add_css_class("flat");
        mini_next.add_css_class("circular");

        let mini_controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        mini_controls.set_valign(gtk::Align::Center);
        mini_controls.append(&mini_prev);
        mini_controls.append(&mini_toggle);
        mini_controls.append(&mini_next);

        mini_main.set_start_widget(Some(&mini_info));
        mini_main.set_end_widget(Some(&mini_controls));

        let mini_seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&seek_adjustment));
        mini_seek.add_css_class("seek-scale");
        mini_seek.set_draw_value(false);
        mini_seek.set_hexpand(true);
        mini_seek.update_property(&[gtk::accessible::Property::Label("播放进度")]);

        mini_bar.append(&mini_main);
        mini_bar.append(&mini_seek);

        let media = RefCell::new(gtk::MediaFile::new());
        let player = Self {
            side_panel,
            mini_bar,
            media,
            audio_stream: RefCell::new(None),
            media_id: Cell::new(0),
            ui_ref: RefCell::new(None),
            dragging: Cell::new(false),
            pending_seek: Cell::new(None),
            seek_target: Cell::new(None),
            seek_timer: RefCell::new(None),
            title,
            subtitle,
            album,
            cover,
            picture: RefCell::new(picture),
            mini_title,
            mini_subtitle,
            mini_cover,
            mini_picture: RefCell::new(mini_picture),
            previous,
            next,
            toggle,
            mini_prev,
            mini_next,
            mini_toggle,
            heart,
            queue_button,
            queue_counter,
            queue_popover,
            queue_list,
            volume_button,
            mute_button,
            volume_label,
            seek_adjustment,
            seek,
            mini_seek,
            elapsed,
            total,
            volume,
            last_volume: Cell::new(0.7),
            queue: RefCell::new(Rc::new(Vec::new())),
            index: Cell::default(),
            request: Cell::default(),
            like_request: Cell::default(),
            like: Cell::default(),
            loading: Cell::default(),
            loaded: Cell::default(),
        };
        player.buttons();
        player.set_heart(None);
        player.sync_time();
        player.sync_volume_ui(0.7);
        player
    }

    pub fn is_request(&self, request: u64) -> bool {
        self.request.get() == request
    }

    fn current_media(&self) -> gtk::MediaFile {
        self.media.borrow().clone()
    }

    fn cancel_seek_timer(&self) {
        if let Some(id) = self.seek_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn stop_media(&self) {
        self.media_id.set(self.media_id.get() + 1);
        self.dragging.set(false);
        self.pending_seek.set(None);
        self.seek_target.set(None);
        self.cancel_seek_timer();
        if let Some(stream) = self.audio_stream.borrow_mut().take() {
            stream.abort();
        }
        let old = self.media.replace(gtk::MediaFile::new());
        old.pause();
        old.clear();
    }

    fn mount_media(&self, stream: HttpAudioStream) {
        self.stop_media();
        let media = gtk::MediaFile::new();
        let id = self.media_id.get() + 1;
        self.media_id.set(id);

        if let Some(ui) = self.ui_ref.borrow().as_ref().and_then(Weak::upgrade) {
            for property in ["timestamp", "duration", "seekable", "seeking"] {
                media.connect_notify_local(
                    Some(property),
                    glib::clone!(
                        #[weak]
                        ui,
                        move |_, _| {
                            if ui.player.media_id.get() == id {
                                ui.player.sync_time();
                            }
                        }
                    ),
                );
            }
            media.connect_playing_notify(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    if ui.player.media_id.get() == id {
                        ui.player.buttons();
                    }
                }
            ));
            media.connect_ended_notify(glib::clone!(
                #[weak]
                ui,
                move |media| {
                    if ui.player.media_id.get() != id || !media.is_ended() {
                        return;
                    }
                    let index = ui.player.index.get() + 1;
                    if index < ui.player.queue.borrow().len() {
                        let weak = Rc::downgrade(&ui);
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade()
                                && ui.player.media_id.get() == id
                                && ui.player.current_media().is_ended()
                            {
                                ui.play(index);
                            }
                        });
                    }
                }
            ));
            media.connect_error_notify(glib::clone!(
                #[weak]
                ui,
                move |media| {
                    if ui.player.media_id.get() == id && media.error().is_some() {
                        ui.report("音频播放失败，请检查网络、音频解码插件或尝试其他歌曲。");
                        ui.player.buttons();
                    }
                }
            ));
        }

        self.media.replace(media.clone());
        self.audio_stream.replace(Some(stream.clone()));
        self.loaded.set(true);
        media.set_input_stream(Some(&stream));
        media.set_volume(self.volume.value());
        media.play();
    }

    fn commit_pending_seek(&self) {
        self.cancel_seek_timer();
        let Some(raw_target) = self.pending_seek.take() else {
            return;
        };
        let media = self.current_media();
        if !self.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration = media.duration().max(0) as f64 / 1_000_000.0;
        if duration <= 0.0 {
            return;
        }
        let target = raw_target.clamp(0.0, (duration - 0.5).max(0.0));
        let was_playing = media.is_playing();
        self.seek_target.set(Some(target));
        self.elapsed.set_text(&time(target as u64));
        self.seek_adjustment.set_value(target);
        media.seek((target * 1_000_000.0).round() as i64);
        if was_playing && !media.is_playing() {
            media.play();
        }
    }

    pub fn connect(&self, ui: &Rc<Ui>) {
        self.ui_ref.replace(Some(Rc::downgrade(ui)));
        for btn in [&self.previous, &self.mini_prev] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    if let Some(index) = ui.player.index.get().checked_sub(1) {
                        ui.play(index);
                    }
                }
            ));
        }
        for btn in [&self.next, &self.mini_next] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.play(ui.player.index.get() + 1);
                }
            ));
        }
        for btn in [&self.toggle, &self.mini_toggle] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    let player = &ui.player;
                    let media = player.current_media();
                    if media.is_playing() {
                        media.pause();
                    } else if player.loaded.get() && media.error().is_none() && !media.is_ended() {
                        media.play();
                    } else {
                        ui.play(player.index.get());
                    }
                }
            ));
        }
        self.heart.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                ui.toggle_liked();
            }
        ));
        self.mute_button.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                let player = &ui.player;
                let current = player.volume.value();
                if current > 0.001 {
                    player.last_volume.set(current);
                    player.volume.set_value(0.0);
                } else {
                    let restored = player.last_volume.get();
                    player
                        .volume
                        .set_value(if restored > 0.05 { restored } else { 0.7 });
                }
            }
        ));
        self.volume.connect_value_changed(glib::clone!(
            #[weak]
            ui,
            move |scale| {
                let value = scale.value();
                if value > 0.001 {
                    ui.player.last_volume.set(value);
                }
                ui.player.sync_volume_ui(value);
                if ui.player.loaded.get() {
                    ui.player.current_media().set_volume(value);
                }
            }
        ));
        self.queue_list.connect_row_activated(glib::clone!(
            #[weak]
            ui,
            move |_, row| {
                if let Ok(index) = usize::try_from(row.index()) {
                    ui.player.queue_popover.popdown();
                    ui.play(index);
                }
            }
        ));
        for scale in [&self.seek, &self.mini_seek] {
            let controller = gtk::EventControllerLegacy::new();
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
            controller.connect_event(glib::clone!(
                #[weak]
                ui,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, event| {
                    match event.event_type() {
                        gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                            ui.player.dragging.set(true);
                            ui.player.cancel_seek_timer();
                        }
                        gdk::EventType::ButtonRelease
                        | gdk::EventType::TouchEnd
                        | gdk::EventType::TouchCancel
                        | gdk::EventType::GrabBroken
                            if ui.player.dragging.replace(false) =>
                        {
                            let weak = Rc::downgrade(&ui);
                            glib::idle_add_local_once(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.player.commit_pending_seek();
                                }
                            });
                        }
                        _ => {}
                    }
                    glib::Propagation::Proceed
                }
            ));
            scale.add_controller(controller);

            scale.connect_change_value(glib::clone!(
                #[weak]
                ui,
                #[upgrade_or]
                glib::Propagation::Stop,
                move |_, _, seconds| {
                    let media = ui.player.current_media();
                    let duration = media.duration().max(0) as f64 / 1_000_000.0;
                    if !ui.player.loaded.get() || duration <= 0.0 || !media.is_seekable() {
                        return glib::Propagation::Stop;
                    }
                    let max_seek = (duration - 0.5).max(0.0);
                    let target = seconds.clamp(0.0, max_seek);
                    ui.player.elapsed.set_text(&time(target as u64));
                    ui.player.pending_seek.set(Some(target));
                    if !ui.player.dragging.get() {
                        ui.player.cancel_seek_timer();
                        let weak = Rc::downgrade(&ui);
                        let source = glib::timeout_add_local_once(
                            Duration::from_millis(120),
                            move || {
                                if let Some(ui) = weak.upgrade() {
                                    let _ = ui.player.seek_timer.borrow_mut().take();
                                    ui.player.commit_pending_seek();
                                }
                            },
                        );
                        ui.player.seek_timer.replace(Some(source));
                    }
                    glib::Propagation::Proceed
                }
            ));
        }
    }

    pub fn clear(&self) {
        self.request.set(self.request.get() + 1);
        self.like_request.set(self.like_request.get() + 1);
        self.queue.replace(Rc::new(Vec::new()));
        self.index.set(0);
        self.loading.set(false);
        self.loaded.set(false);
        self.stop_media();
        self.set_titles("尚未播放", "", "");
        self.fresh_pictures();
        self.set_heart(None);
        self.sync_queue_list();
        self.buttons();
        self.sync_time();
    }

    fn set_titles(&self, title: &str, subtitle: &str, album: &str) {
        let tip = if title == "尚未播放" || title.is_empty() {
            None
        } else {
            Some(title)
        };
        self.title.set_text(title);
        self.title.set_tooltip_text(tip);
        self.subtitle.set_text(subtitle);
        self.album.set_text(album);
        self.album.set_visible(!album.is_empty());

        self.mini_title.set_text(title);
        self.mini_title.set_tooltip_text(tip);
        self.mini_subtitle.set_text(subtitle);
    }

    fn set_subtitle(&self, subtitle: &str) {
        self.subtitle.set_text(subtitle);
        self.mini_subtitle.set_text(subtitle);
    }

    fn fresh_pictures(&self) -> (gtk::Picture, gtk::Picture) {
        let build = || {
            gtk::Picture::builder()
                .can_shrink(true)
                .content_fit(gtk::ContentFit::Cover)
                .build()
        };
        let main_pic = build();
        self.cover.remove_overlay(&*self.picture.borrow());
        self.cover.add_overlay(&main_pic);
        self.picture.replace(main_pic.clone());

        let mini_pic = build();
        self.mini_cover
            .remove_overlay(&*self.mini_picture.borrow());
        self.mini_cover.add_overlay(&mini_pic);
        self.mini_picture.replace(mini_pic.clone());

        (main_pic, mini_pic)
    }

    fn buttons(&self) {
        let length = self.queue.borrow().len();
        let can_prev = length > 0 && self.index.get() > 0;
        let can_next = self.index.get() + 1 < length;
        let can_toggle = length > 0 && !self.loading.get();
        let media = self.current_media();
        let icon = if media.is_playing() {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        };

        for btn in [&self.previous, &self.mini_prev] {
            btn.set_sensitive(can_prev);
        }
        for btn in [&self.next, &self.mini_next] {
            btn.set_sensitive(can_next);
        }
        for btn in [&self.toggle, &self.mini_toggle] {
            btn.set_sensitive(can_toggle);
            btn.set_icon_name(icon);
        }
        self.queue_button.set_sensitive(length > 0);
    }

    fn sync_volume_ui(&self, value: f64) {
        let icon = if value <= 0.001 {
            "audio-volume-muted-symbolic"
        } else if value < 0.34 {
            "audio-volume-low-symbolic"
        } else if value < 0.67 {
            "audio-volume-medium-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        self.volume_button.set_icon_name(icon);
        self.mute_button.set_icon_name(icon);
        let pct = (value * 100.0).round() as u32;
        self.volume_label.set_text(&format!("{pct}%"));
    }

    fn sync_queue_list(&self) {
        clear_list(&self.queue_list);
        let queue = self.queue.borrow();
        let current = self.index.get();
        if queue.is_empty() {
            self.queue_counter.set_visible(false);
            self.queue_counter.set_text("");
        } else {
            self.queue_counter
                .set_text(&format!("{} / {}", current + 1, queue.len()));
            self.queue_counter.set_visible(true);
        }
        for (idx, track) in queue.iter().enumerate() {
            let row = gtk::ListBoxRow::new();
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            line.add_css_class("track-row");
            let num = label(&format!("{:02}", idx + 1), "caption");
            num.add_css_class("dim-label");
            num.add_css_class("numeric");
            num.set_width_chars(2);
            num.set_xalign(1.0);
            let words = column(2);
            words.set_hexpand(true);
            let name = label(&track.title, "heading");
            name.set_max_width_chars(24);
            let artist = label(&track.artist, "caption");
            artist.add_css_class("dim-label");
            artist.set_max_width_chars(24);
            words.append(&name);
            words.append(&artist);
            line.append(&num);
            line.append(&words);
            if idx == current {
                let playing = gtk::Image::from_icon_name("media-playback-start-symbolic");
                playing.add_css_class("accent");
                line.append(&playing);
            }
            row.set_child(Some(&line));
            self.queue_list.append(&row);
            if idx == current {
                self.queue_list.select_row(Some(&row));
            }
        }
    }

    fn sync_time(&self) {
        let media = self.current_media();
        let duration = media.duration().max(0) as f64 / 1_000_000.0;
        let position = media.timestamp().max(0) as f64 / 1_000_000.0;
        self.total.set_text(&time(duration as u64));
        let seekable = self.loaded.get() && duration > 0.0 && media.is_seekable();
        self.seek.set_sensitive(seekable);
        self.mini_seek.set_sensitive(seekable);
        let upper = duration.max(1.0);
        if (self.seek_adjustment.upper() - upper).abs() > f64::EPSILON {
            self.seek_adjustment.set_upper(upper);
        }
        if self.dragging.get() {
            return;
        }
        if let Some(target) = self.seek_target.get() {
            if media.is_seeking() {
                self.elapsed.set_text(&time(target as u64));
                self.seek_adjustment.set_value(target.clamp(0.0, upper));
                return;
            }
            self.seek_target.set(None);
        }
        self.elapsed.set_text(&time(position as u64));
        self.seek_adjustment.set_value(position.clamp(0.0, upper));
    }

    fn track(&self) -> Option<Track> {
        self.queue.borrow().get(self.index.get()).cloned()
    }

    fn set_heart(&self, liked: Option<bool>) {
        self.like.set(liked);
        self.heart.set_sensitive(liked.is_some());
        self.heart.remove_css_class("liked");
        if liked == Some(true) {
            self.heart.add_css_class("liked");
            self.heart.set_icon_name("starred-symbolic");
        } else {
            self.heart.set_icon_name("non-starred-symbolic");
        }
        let action = match liked {
            Some(true) => "移出我喜欢",
            Some(false) => "加入我喜欢",
            None => "登录后可操作红心",
        };
        self.heart.set_tooltip_text(Some(action));
        self.heart
            .update_property(&[gtk::accessible::Property::Label(action)]);
    }
}

impl Ui {
    pub fn play_queue(self: &Rc<Self>, queue: Rc<Vec<Track>>, index: usize) {
        self.player.queue.replace(queue);
        self.play(index);
    }

    fn play(self: &Rc<Self>, index: usize) {
        let player = &self.player;
        let Some(track) = player.queue.borrow().get(index).cloned() else {
            return;
        };
        let request = player.request.get() + 1;
        player.request.set(request);
        player.index.set(index);
        player.loading.set(true);
        player.loaded.set(false);
        player.stop_media();
        player.set_titles(&track.title, "正在获取音源…", &track.album);
        player.sync_queue_list();
        player.buttons();
        player.sync_time();
        self.report("");
        let (main_pic, mini_pic) = player.fresh_pictures();
        self.player_artwork(track.cover.clone(), &main_pic, &mini_pic, request);
        self.update_liked();

        let api = self.api.clone();
        let credential = self.credential();
        let account_epoch = self.account_epoch();
        let mid = track.mid;
        let runtime = self.runtime.clone();
        let task = self.run_request(async move {
            let playback = api.playback(&mid, credential.as_ref()).await?;
            let opened = api.open_audio(&playback.url, runtime).await?;
            Ok::<_, crate::api::Error>((playback.preview, opened))
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let player = &ui.player;
            if request != player.request.get() {
                return;
            }
            player.loading.set(false);
            match result {
                Ok((preview, opened)) => {
                    let artist = if track.artist.is_empty() {
                        "QQ 音乐"
                    } else {
                        &track.artist
                    };
                    let subtitle = if preview {
                        format!("{artist} · 试听")
                    } else {
                        artist.to_owned()
                    };
                    player.set_subtitle(&subtitle);
                    player.mount_media(HttpAudioStream::from_opened(opened));
                }
                Err(error) => {
                    if ui.expire_account(&error, account_epoch) {
                        return;
                    }
                    player.set_subtitle("暂时无法播放");
                    ui.report(&error.message);
                }
            }
            player.buttons();
        });
    }

    pub fn update_liked(self: &Rc<Self>) {
        let player = &self.player;
        let request = player.like_request.get() + 1;
        player.like_request.set(request);
        player.set_heart(None);
        let (Some(credential), Some(track)) = (self.credential(), player.track()) else {
            return;
        };
        if track.id.is_none() {
            return;
        }
        let account_epoch = self.account_epoch();
        let api = self.api.clone();
        let task = self.run_request(async move { api.liked(&track.mid, &credential).await });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if ui.player.like_request.get() != request {
                return;
            }
            match result {
                Ok(liked) => ui.player.set_heart(liked),
                Err(error) => {
                    ui.expire_account(&error, account_epoch);
                }
            }
        });
    }

    fn toggle_liked(self: &Rc<Self>) {
        let player = &self.player;
        let (Some(credential), Some(track), Some(liked)) =
            (self.credential(), player.track(), player.like.get())
        else {
            return;
        };
        let Some(id) = track.id else { return };
        player.heart.set_sensitive(false);
        let request = player.like_request.get() + 1;
        player.like_request.set(request);
        let account_epoch = self.account_epoch();
        let api = self.api.clone();
        let task = self.run_request(async move {
            api.set_liked(id, track.song_type, !liked, &credential)
                .await
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if ui.account_epoch() != account_epoch {
                return;
            }
            match result {
                Ok(()) => {
                    if ui.player.like_request.get() == request {
                        ui.player.set_heart(Some(!liked));
                    }
                    ui.refresh_liked_page();
                    ui.report(if liked {
                        "已移出「我喜欢」"
                    } else {
                        "已加入「我喜欢」"
                    });
                }
                Err(error) => {
                    if ui.expire_account(&error, account_epoch) {
                        return;
                    }
                    if ui.player.like_request.get() == request {
                        ui.update_liked();
                    }
                    ui.report(&error.message);
                }
            }
        });
    }
}
