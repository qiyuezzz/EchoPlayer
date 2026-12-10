//! 构建播放器侧栏、迷你播放条和歌词页，复用时间轴、音量及播放控制组件。

use super::{HeartState, LyricsView, MINI_BAR_HEIGHT, PlaybackOrder, Player};
use crate::settings::PlayMode;
use crate::ui::{artwork_box, column, icon_button, label};
use adw::prelude::*;
use gtk::pango;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn build_timeline(adjustment: &gtk::Adjustment) -> (gtk::Box, gtk::Scale, gtk::Label, gtk::Label) {
    let seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(adjustment));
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
    (timeline_box, seek, elapsed, total)
}

fn build_volume_popover(
    adjustment: &gtk::Adjustment,
) -> (gtk::MenuButton, gtk::Button, gtk::Scale, gtk::Label) {
    let mute_button = icon_button("audio-volume-medium-symbolic", "静音 / 取消静音");
    mute_button.add_css_class("flat");
    mute_button.add_css_class("circular");
    let volume = gtk::Scale::new(gtk::Orientation::Horizontal, Some(adjustment));
    volume.set_draw_value(false);
    volume.set_width_request(150);
    volume.set_valign(gtk::Align::Center);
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
    (volume_button, mute_button, volume, volume_label)
}

fn flat_circular_button(icon: &str, tooltip: &str) -> gtk::Button {
    let btn = icon_button(icon, tooltip);
    btn.add_css_class("flat");
    btn.add_css_class("circular");
    btn
}

fn hero_play_button() -> gtk::Button {
    let btn = icon_button("media-playback-start-symbolic", "播放 / 暂停");
    btn.add_css_class("circular");
    btn.add_css_class("play-hero-button");
    btn
}

fn build_transport_bar(
    mode: &gtk::Button,
    prev: &gtk::Button,
    toggle: &gtk::Button,
    next: &gtk::Button,
    volume: &gtk::MenuButton,
) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_halign(gtk::Align::Center);
    bar.set_valign(gtk::Align::Center);
    for widget in [
        mode.upcast_ref::<gtk::Widget>(),
        prev.upcast_ref::<gtk::Widget>(),
        toggle.upcast_ref::<gtk::Widget>(),
        next.upcast_ref::<gtk::Widget>(),
        volume.upcast_ref::<gtk::Widget>(),
    ] {
        widget.set_valign(gtk::Align::Center);
        bar.append(widget);
    }
    bar
}

impl Player {
    pub fn new(top_bar_lyrics: bool, play_mode: PlayMode) -> Self {
        let mode_button = flat_circular_button(play_mode.icon_name(), play_mode.label());

        let lyrics_toggle = gtk::ToggleButton::builder()
            .icon_name("media-view-subtitles-symbolic")
            .tooltip_text("歌词 (Ctrl+L)")
            .build();
        lyrics_toggle.add_css_class("flat");
        lyrics_toggle.update_property(&[gtk::accessible::Property::Label("歌词")]);

        let heart = icon_button("non-starred-symbolic", "登录后可操作红心");
        heart.add_css_class("flat");

        let side_header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(true)
            .show_title(false)
            .build();
        side_header.pack_start(&lyrics_toggle);
        side_header.pack_start(&heart);

        let (cover, picture) = artwork_box("audio-x-generic-symbolic", 236);
        cover.set_size_request(236, 236);
        cover.set_hexpand(false);
        cover.set_vexpand(false);
        cover.set_halign(gtk::Align::Center);
        cover.set_valign(gtk::Align::Center);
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

        let lyric_preview_label = gtk::Label::builder()
            .label("")
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .ellipsize(pango::EllipsizeMode::End)
            .width_chars(1)
            .max_width_chars(18)
            .build();
        lyric_preview_label.add_css_class("caption");
        let lyric_preview = gtk::Button::builder()
            .child(&lyric_preview_label)
            .tooltip_text("查看同步歌词")
            .halign(gtk::Align::Center)
            .visible(false)
            .build();
        lyric_preview.add_css_class("flat");
        lyric_preview.add_css_class("lyric-preview-button");

        let cover_stage = column(16);
        cover_stage.set_valign(gtk::Align::Center);
        cover_stage.set_halign(gtk::Align::Fill);
        cover_stage.set_vexpand(true);
        cover_stage.append(&cover);
        cover_stage.append(&metadata);
        cover_stage.append(&lyric_preview);

        let lyrics_view = LyricsView::new(true, 18);

        let stage_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(150)
            .vexpand(true)
            .hexpand(true)
            .build();
        stage_stack.add_named(&cover_stage, Some("cover"));
        stage_stack.add_named(&lyrics_view.root, Some("lyrics"));
        stage_stack.set_visible_child_name("cover");

        let seek_adjustment = gtk::Adjustment::new(0.0, 0.0, 1.0, 0.1, 5.0, 0.0);
        let (timeline_box, seek, elapsed, total) = build_timeline(&seek_adjustment);

        let previous = flat_circular_button("media-skip-backward-symbolic", "上一首");
        let toggle = hero_play_button();
        let next = flat_circular_button("media-skip-forward-symbolic", "下一首");

        let volume_adjustment = gtk::Adjustment::new(0.7, 0.0, 1.0, 0.05, 0.1, 0.0);
        let (volume_button, mute_button, volume, volume_label) =
            build_volume_popover(&volume_adjustment);

        let controls = build_transport_bar(&mode_button, &previous, &toggle, &next, &volume_button);

        let body = column(18);
        body.add_css_class("now-playing-body");
        body.set_valign(gtk::Align::Fill);
        body.set_halign(gtk::Align::Fill);
        body.set_vexpand(true);
        body.append(&stage_stack);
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

        let mini_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        mini_spacer.set_height_request(MINI_BAR_HEIGHT);
        mini_spacer.set_hexpand(true);
        mini_spacer.set_vexpand(false);
        mini_spacer.set_can_target(false);

        let mini_content = column(2);
        mini_content.add_css_class("mini-player-bar");
        mini_content.set_hexpand(true);
        mini_content.set_vexpand(true);

        let mini_main = gtk::CenterBox::new();
        mini_main.add_css_class("mini-player-main");
        mini_main.set_vexpand(true);
        mini_main.set_valign(gtk::Align::Center);

        let mini_info = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        mini_info.set_valign(gtk::Align::Center);
        let (mini_cover, mini_picture) = artwork_box("audio-x-generic-symbolic", 44);
        mini_cover.set_size_request(44, 44);
        mini_cover.set_hexpand(false);
        mini_cover.set_vexpand(false);
        mini_cover.set_halign(gtk::Align::Center);
        mini_cover.set_valign(gtk::Align::Center);

        let expand_icon = gtk::Image::from_icon_name("pan-up-symbolic");
        expand_icon.set_hexpand(true);
        expand_icon.set_vexpand(true);
        expand_icon.set_halign(gtk::Align::Center);
        expand_icon.set_valign(gtk::Align::Center);
        let expand_overlay = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        expand_overlay.add_css_class("mini-cover-overlay");
        expand_overlay.set_can_target(false);
        expand_overlay.set_hexpand(true);
        expand_overlay.set_vexpand(true);
        expand_overlay.append(&expand_icon);

        let mini_cover_frame = gtk::Overlay::new();
        mini_cover_frame.set_size_request(44, 44);
        mini_cover_frame.set_hexpand(false);
        mini_cover_frame.set_vexpand(false);
        mini_cover_frame.set_halign(gtk::Align::Center);
        mini_cover_frame.set_valign(gtk::Align::Center);
        mini_cover_frame.set_overflow(gtk::Overflow::Hidden);
        mini_cover_frame.add_css_class("track-artwork");
        mini_cover_frame.set_child(Some(&mini_cover));
        mini_cover_frame.add_overlay(&expand_overlay);

        let mini_cover_button = gtk::Button::builder()
            .child(&mini_cover_frame)
            .tooltip_text("展开歌词")
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .hexpand(false)
            .vexpand(false)
            .build();
        mini_cover_button.add_css_class("flat");
        mini_cover_button.add_css_class("mini-cover-button");
        mini_cover_button.set_cursor_from_name(Some("pointer"));
        mini_cover_button.update_property(&[gtk::accessible::Property::Label("展开歌词")]);

        let mini_meta = column(1);
        mini_meta.set_valign(gtk::Align::Center);
        let mini_title = label("尚未播放", "heading");
        mini_title.set_width_chars(1);
        mini_title.set_max_width_chars(16);
        mini_title.set_single_line_mode(true);
        let mini_subtitle = label("", "caption");
        mini_subtitle.add_css_class("dim-label");
        mini_subtitle.set_width_chars(1);
        mini_subtitle.set_max_width_chars(16);
        mini_subtitle.set_single_line_mode(true);
        mini_meta.append(&mini_title);
        mini_meta.append(&mini_subtitle);
        let mini_heart = flat_circular_button("non-starred-symbolic", "登录后可操作红心");
        mini_heart.set_valign(gtk::Align::Center);

        mini_info.append(&mini_cover_button);
        mini_info.append(&mini_meta);
        mini_info.append(&mini_heart);

        let mini_mode = flat_circular_button(play_mode.icon_name(), play_mode.label());
        let mini_prev = flat_circular_button("media-skip-backward-symbolic", "上一首");
        let mini_toggle = icon_button("media-playback-start-symbolic", "播放 / 暂停");
        mini_toggle.add_css_class("circular");
        mini_toggle.add_css_class("play-mini-button");
        let mini_next = flat_circular_button("media-skip-forward-symbolic", "下一首");
        let (mini_volume_button, mini_mute_button, _mini_volume, mini_volume_label) =
            build_volume_popover(&volume_adjustment);

        let mini_controls = build_transport_bar(
            &mini_mode,
            &mini_prev,
            &mini_toggle,
            &mini_next,
            &mini_volume_button,
        );

        mini_main.set_start_widget(Some(&mini_info));
        mini_main.set_center_widget(Some(&mini_controls));

        let mini_seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&seek_adjustment));
        mini_seek.add_css_class("seek-scale");
        mini_seek.set_draw_value(false);
        mini_seek.set_hexpand(true);
        mini_seek.set_vexpand(false);
        mini_seek.set_valign(gtk::Align::End);
        mini_seek.update_property(&[gtk::accessible::Property::Label("播放进度")]);

        mini_content.append(&mini_main);
        mini_content.append(&mini_seek);

        let mini_bar = gtk::Overlay::new();
        mini_bar.set_hexpand(true);
        mini_bar.set_vexpand(false);
        mini_bar.set_visible(false);
        mini_bar.set_child(Some(&mini_spacer));
        mini_bar.add_overlay(&mini_content);

        let sheet_close = flat_circular_button("pan-down-symbolic", "收起 (Esc)");
        let sheet_header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(true)
            .show_title(false)
            .build();
        sheet_header.pack_start(&sheet_close);

        let sheet_lyrics = LyricsView::new(true, 36);
        let (sheet_cover, sheet_picture) = artwork_box("audio-x-generic-symbolic", 52);
        sheet_cover.set_size_request(52, 52);
        sheet_cover.set_hexpand(false);
        sheet_cover.set_vexpand(false);
        sheet_cover.set_halign(gtk::Align::Center);
        sheet_cover.set_valign(gtk::Align::Center);
        sheet_cover.add_css_class("track-artwork");
        sheet_cover.add_css_class("lyrics-sheet-cover");
        let sheet_heart = flat_circular_button("non-starred-symbolic", "登录后可操作红心");
        sheet_heart.set_valign(gtk::Align::Center);
        sheet_lyrics.header.prepend(&sheet_cover);
        sheet_lyrics.header.append(&sheet_heart);

        let (sheet_timeline_box, sheet_seek, sheet_elapsed, sheet_total) =
            build_timeline(&seek_adjustment);

        let sheet_mode = flat_circular_button(play_mode.icon_name(), play_mode.label());
        let sheet_prev = flat_circular_button("media-skip-backward-symbolic", "上一首");
        let sheet_toggle = hero_play_button();
        let sheet_next = flat_circular_button("media-skip-forward-symbolic", "下一首");
        let (sheet_volume_button, sheet_mute_button, _sheet_volume, sheet_volume_label) =
            build_volume_popover(&volume_adjustment);

        let sheet_controls = build_transport_bar(
            &sheet_mode,
            &sheet_prev,
            &sheet_toggle,
            &sheet_next,
            &sheet_volume_button,
        );

        let sheet_body = column(12);
        sheet_body.add_css_class("lyrics-sheet-body");
        sheet_body.set_valign(gtk::Align::Fill);
        sheet_body.set_halign(gtk::Align::Fill);
        sheet_body.set_vexpand(true);
        sheet_body.append(&sheet_lyrics.root);
        sheet_body.append(&sheet_timeline_box);
        sheet_body.append(&sheet_controls);

        let sheet_clamp = adw::Clamp::builder()
            .maximum_size(600)
            .tightening_threshold(420)
            .child(&sheet_body)
            .build();

        let lyrics_sheet = adw::ToolbarView::new();
        lyrics_sheet.add_css_class("lyrics-sheet");
        lyrics_sheet.set_top_bar_style(adw::ToolbarStyle::Flat);
        lyrics_sheet.add_top_bar(&sheet_header);
        lyrics_sheet.set_content(Some(&sheet_clamp));

        let media = RefCell::new(gtk::MediaFile::new());
        let player = Self {
            side_panel,
            mini_bar,
            lyrics_sheet,
            media,
            audio_stream: RefCell::new(None),
            play_task: RefCell::new(None),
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
            stage_stack,
            lyrics_toggle,
            lyric_preview,
            lyric_preview_label,
            lyrics_view,
            sheet_close,
            sheet_cover,
            sheet_picture: RefCell::new(sheet_picture),
            sheet_lyrics,
            mini_title,
            mini_subtitle,
            mini_cover_button,
            mini_cover,
            mini_picture: RefCell::new(mini_picture),
            mini_mode,
            previous,
            next,
            toggle,
            mini_prev,
            mini_next,
            mini_toggle,
            sheet_prev,
            sheet_next,
            sheet_toggle,
            heart,
            mini_heart,
            sheet_heart,
            mode_button,
            sheet_mode,
            volume_button,
            mini_volume_button,
            sheet_volume_button,
            mute_button,
            mini_mute_button,
            sheet_mute_button,
            volume_label,
            mini_volume_label,
            sheet_volume_label,
            seek_adjustment,
            seek,
            mini_seek,
            sheet_seek,
            elapsed,
            sheet_elapsed,
            total,
            sheet_total,
            volume,
            last_volume: Cell::new(0.7),
            queue: RefCell::new(Rc::new(Vec::new())),
            queue_id: Cell::new(0),
            index: Cell::default(),
            order: RefCell::new(PlaybackOrder::new(play_mode)),
            request: Cell::default(),
            like_request: Cell::default(),
            like: Cell::default(),
            loading: Cell::default(),
            loaded: Cell::default(),
            lyrics: Rc::new(RefCell::new(None)),
            lyrics_loading: Cell::default(),
            active_lyric: Cell::new(None),
            show_translation: Cell::new(true),
            top_bar_lyrics: Cell::new(top_bar_lyrics),
            mpris: RefCell::new(None),
            mpris_art_url: RefCell::new(None),
        };
        player.sync_mode_ui();
        player.buttons();
        player.set_heart(HeartState::LoggedOut);
        player.sync_time();
        player.sync_volume_ui(0.7);
        player
    }
}
