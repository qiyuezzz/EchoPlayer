use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::{gdk, glib, pango};
use rand::seq::SliceRandom;

use crate::{
    api::Result as ApiResult,
    catalog::{Track, time},
    lyrics::TrackLyrics,
    mpris::{
        MprisCallbacks, MprisMetadata, MprisService, MprisState, cached_art_uri, normalize_art_url,
        split_artists, track_object_path,
    },
    settings::PlayMode,
    stream::HttpAudioStream,
    ui::{Ui, artwork_box, clear_list, column, icon_button, label},
};

struct PlaybackOrder {
    mode: PlayMode,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
}

impl PlaybackOrder {
    fn new(mode: PlayMode) -> Self {
        Self {
            mode,
            shuffle_order: Vec::new(),
            shuffle_pos: 0,
        }
    }

    fn mode(&self) -> PlayMode {
        self.mode
    }

    fn rebuild_shuffle(&mut self, queue_len: usize, current: usize, avoid_first: Option<usize>) {
        self.shuffle_order.clear();
        self.shuffle_pos = 0;
        if queue_len == 0 {
            return;
        }
        let mut rng = rand::thread_rng();
        let mut indices: Vec<usize> = (0..queue_len).collect();
        if let Some(avoid) = avoid_first {
            indices.shuffle(&mut rng);
            if queue_len > 1 && indices[0] == avoid {
                indices.swap(0, 1);
            }
            self.shuffle_order = indices;
            return;
        }
        if current < queue_len {
            let mut rest: Vec<usize> = (0..queue_len).filter(|&i| i != current).collect();
            rest.shuffle(&mut rng);
            self.shuffle_order.push(current);
            self.shuffle_order.extend(rest);
        } else {
            indices.shuffle(&mut rng);
            self.shuffle_order = indices;
        }
    }

    fn set_mode(&mut self, mode: PlayMode, queue_len: usize, current: usize) {
        self.mode = mode;
        if mode == PlayMode::Shuffle {
            self.rebuild_shuffle(queue_len, current, None);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    fn reset_queue(&mut self, queue_len: usize, current: usize) {
        if self.mode == PlayMode::Shuffle {
            self.rebuild_shuffle(queue_len, current, None);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    fn extend_queue(&mut self, old_len: usize, new_len: usize) {
        if self.mode != PlayMode::Shuffle || new_len <= old_len || self.shuffle_order.len() != old_len
        {
            return;
        }
        let split = (self.shuffle_pos + 1).min(self.shuffle_order.len());
        let mut tail = self.shuffle_order.split_off(split);
        tail.extend(old_len..new_len);
        tail.shuffle(&mut rand::thread_rng());
        self.shuffle_order.extend(tail);
    }

    fn remaining_ahead(&self, queue_len: usize, current: usize) -> usize {
        match self.mode {
            PlayMode::Shuffle => {
                if self.shuffle_order.len() == queue_len {
                    self.shuffle_order.len().saturating_sub(self.shuffle_pos + 1)
                } else {
                    queue_len.saturating_sub(current + 1)
                }
            }
            PlayMode::Sequential | PlayMode::RepeatOne => queue_len.saturating_sub(current + 1),
        }
    }

    fn can_previous(&self, queue_len: usize, current: usize) -> bool {
        match self.mode {
            PlayMode::Shuffle => queue_len > 1 && self.shuffle_pos > 0,
            PlayMode::Sequential | PlayMode::RepeatOne => queue_len > 0 && current > 0,
        }
    }

    fn can_next(&self, queue_len: usize, current: usize) -> bool {
        match self.mode {
            PlayMode::Shuffle => queue_len > 1,
            PlayMode::Sequential | PlayMode::RepeatOne => current + 1 < queue_len,
        }
    }

    fn previous(&mut self, queue_len: usize, current: usize) -> Option<usize> {
        match self.mode {
            PlayMode::Shuffle => {
                if queue_len <= 1 || self.shuffle_pos == 0 || self.shuffle_order.len() != queue_len
                {
                    return None;
                }
                self.shuffle_pos -= 1;
                self.shuffle_order.get(self.shuffle_pos).copied()
            }
            PlayMode::Sequential | PlayMode::RepeatOne => {
                (queue_len > 0).then(|| current.checked_sub(1)).flatten()
            }
        }
    }

    fn next_manual(&mut self, queue_len: usize, current: usize) -> Option<usize> {
        match self.mode {
            PlayMode::Shuffle => {
                if queue_len <= 1 {
                    return None;
                }
                if self.shuffle_order.len() != queue_len {
                    self.rebuild_shuffle(queue_len, current, None);
                }
                if self.shuffle_pos + 1 < self.shuffle_order.len() {
                    self.shuffle_pos += 1;
                    self.shuffle_order.get(self.shuffle_pos).copied()
                } else {
                    self.rebuild_shuffle(queue_len, current, Some(current));
                    self.shuffle_order.first().copied()
                }
            }
            PlayMode::Sequential | PlayMode::RepeatOne => {
                (current + 1 < queue_len).then_some(current + 1)
            }
        }
    }

    fn next_on_ended(&mut self, queue_len: usize, current: usize) -> Option<usize> {
        match self.mode {
            PlayMode::RepeatOne => (current < queue_len).then_some(current),
            PlayMode::Sequential => (current + 1 < queue_len).then_some(current + 1),
            PlayMode::Shuffle => self.next_manual(queue_len, current),
        }
    }
}

struct LyricsView {
    root: gtk::Box,
    header_title: gtk::Label,
    header_subtitle: gtk::Label,
    trans_toggle: gtk::ToggleButton,
    stack: gtk::Stack,
    status_label: gtk::Label,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListBox,
    rows: RefCell<Vec<(gtk::ListBoxRow, gtk::Label, Option<gtk::Label>)>>,
    active_index: Cell<Option<usize>>,
    programmatic_scroll: Cell<bool>,
    manual_scroll_until: Cell<Option<Instant>>,
    syncing_trans_toggle: Cell<bool>,
}

impl LyricsView {
    fn new(show_translation: bool) -> Rc<Self> {
        let root = column(10);
        root.set_vexpand(true);
        root.set_hexpand(true);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("lyrics-header");
        let meta = column(2);
        meta.set_hexpand(true);
        let header_title = gtk::Label::builder()
            .label("尚未播放")
            .xalign(0.0)
            .width_chars(1)
            .max_width_chars(16)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        header_title.add_css_class("heading");
        let header_subtitle = gtk::Label::builder()
            .label("")
            .xalign(0.0)
            .width_chars(1)
            .max_width_chars(18)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        header_subtitle.add_css_class("caption");
        header_subtitle.add_css_class("dim-label");
        meta.append(&header_title);
        meta.append(&header_subtitle);

        let trans_toggle = gtk::ToggleButton::builder()
            .label("译")
            .tooltip_text("显示 / 隐藏翻译")
            .active(show_translation)
            .visible(false)
            .valign(gtk::Align::Center)
            .build();
        trans_toggle.add_css_class("flat");
        trans_toggle.add_css_class("circular");
        trans_toggle.add_css_class("lyrics-trans-toggle");
        trans_toggle.update_property(&[gtk::accessible::Property::Label("显示 / 隐藏翻译")]);

        header.append(&meta);
        header.append(&trans_toggle);

        let status_label = gtk::Label::builder()
            .label("播放歌曲后显示歌词")
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .width_chars(1)
            .max_width_chars(18)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        status_label.add_css_class("dim-label");

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        list.add_css_class("lyrics-list");

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .min_content_width(1)
            .vexpand(true)
            .hexpand(true)
            .child(&list)
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .vexpand(true)
            .hexpand(true)
            .build();
        stack.add_named(&status_label, Some("status"));
        stack.add_named(&scroll, Some("list"));
        stack.set_visible_child_name("status");

        root.append(&header);
        root.append(&stack);

        let view = Rc::new(Self {
            root,
            header_title,
            header_subtitle,
            trans_toggle,
            stack,
            status_label,
            scroll,
            list,
            rows: RefCell::new(Vec::new()),
            active_index: Cell::new(None),
            programmatic_scroll: Cell::new(false),
            manual_scroll_until: Cell::new(None),
            syncing_trans_toggle: Cell::new(false),
        });

        let vadj = view.scroll.vadjustment();
        let weak = Rc::downgrade(&view);
        vadj.connect_value_changed(move |_| {
            if let Some(view) = weak.upgrade()
                && !view.programmatic_scroll.get()
            {
                view.manual_scroll_until
                    .set(Some(Instant::now() + Duration::from_secs(3)));
            }
        });

        view
    }

    fn connect_controls<FSeek, FTrans>(
        &self,
        lyrics: Rc<RefCell<Option<TrackLyrics>>>,
        on_seek: FSeek,
        on_toggle_trans: FTrans,
    ) where
        FSeek: Fn(u64) + 'static,
        FTrans: Fn(bool) + 'static,
    {
        let manual_scroll = self.manual_scroll_until.clone();
        self.list.connect_row_activated(move |_, row| {
            let Ok(idx) = usize::try_from(row.index()) else {
                return;
            };
            let start_ms = lyrics
                .borrow()
                .as_ref()
                .and_then(|l| l.lines.get(idx))
                .and_then(|entry| entry.start_ms);
            if let Some(ms) = start_ms {
                manual_scroll.set(None);
                on_seek(ms);
            }
        });

        let syncing = self.syncing_trans_toggle.clone();
        self.trans_toggle.connect_toggled(move |btn| {
            if !syncing.get() {
                on_toggle_trans(btn.is_active());
            }
        });
    }

    fn set_track_info(&self, title: &str, subtitle: &str) {
        self.header_title.set_text(title);
        self.header_subtitle.set_text(subtitle);
        self.header_subtitle.set_visible(!subtitle.is_empty());
    }

    fn set_status(&self, message: &str) {
        clear_list(&self.list);
        self.rows.borrow_mut().clear();
        self.active_index.set(None);
        self.manual_scroll_until.set(None);
        self.trans_toggle.set_visible(false);
        self.status_label.set_text(message);
        self.stack.set_visible_child_name("status");
    }

    fn set_translation_visible(&self, visible: bool) {
        self.syncing_trans_toggle.set(true);
        self.trans_toggle.set_active(visible);
        self.syncing_trans_toggle.set(false);
        for (_, _, trans_lbl) in self.rows.borrow().iter() {
            if let Some(lbl) = trans_lbl {
                lbl.set_visible(visible);
            }
        }
    }

    fn set_lyrics(&self, lyrics: &TrackLyrics, show_translation: bool) {
        clear_list(&self.list);
        self.active_index.set(None);
        self.manual_scroll_until.set(None);

        self.syncing_trans_toggle.set(true);
        self.trans_toggle.set_active(show_translation);
        self.syncing_trans_toggle.set(false);
        self.trans_toggle.set_visible(lyrics.has_translation);

        let mut rows = Vec::with_capacity(lyrics.lines.len());
        for entry in &lyrics.lines {
            let row = gtk::ListBoxRow::new();
            row.set_activatable(entry.start_ms.is_some());
            let box_ = column(2);
            box_.set_halign(gtk::Align::Fill);

            let main_lbl = gtk::Label::builder()
                .label(&entry.text)
                .xalign(0.5)
                .justify(gtk::Justification::Center)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .width_chars(1)
                .max_width_chars(18)
                .build();
            main_lbl.add_css_class("lyric-line");
            box_.append(&main_lbl);

            let trans_lbl = entry.translation.as_ref().map(|trans| {
                let lbl = gtk::Label::builder()
                    .label(trans)
                    .xalign(0.5)
                    .justify(gtk::Justification::Center)
                    .wrap(true)
                    .wrap_mode(pango::WrapMode::WordChar)
                    .width_chars(1)
                    .max_width_chars(20)
                    .visible(show_translation)
                    .build();
                lbl.add_css_class("caption");
                lbl.add_css_class("dim-label");
                lbl.add_css_class("lyric-trans");
                box_.append(&lbl);
                lbl
            });

            row.set_child(Some(&box_));
            self.list.append(&row);
            rows.push((row, main_lbl, trans_lbl));
        }

        *self.rows.borrow_mut() = rows;
        self.stack.set_visible_child_name("list");

        self.programmatic_scroll.set(true);
        self.scroll.vadjustment().set_value(0.0);
        self.programmatic_scroll.set(false);
    }

    fn set_active(&self, index: Option<usize>, force_scroll: bool) {
        if force_scroll {
            self.manual_scroll_until.set(None);
        }
        let prev = self.active_index.replace(index);
        let rows = self.rows.borrow();
        if let Some(prev_idx) = prev
            && prev_idx != index.unwrap_or(usize::MAX)
            && let Some((_, main_lbl, _)) = rows.get(prev_idx)
        {
            main_lbl.remove_css_class("active");
        }
        if let Some(idx) = index
            && let Some((row, main_lbl, _)) = rows.get(idx)
        {
            main_lbl.add_css_class("active");
            let allow_scroll = force_scroll
                || self
                    .manual_scroll_until
                    .get()
                    .is_none_or(|until| Instant::now() >= until);
            if allow_scroll && let Some(bounds) = row.compute_bounds(&self.list) {
                let adj = self.scroll.vadjustment();
                let page = adj.page_size();
                let upper = adj.upper();
                if page > 0.0 && upper > page {
                    let center_y = f64::from(bounds.y()) + f64::from(bounds.height()) * 0.5;
                    let target = (center_y - page * 0.5).clamp(0.0, upper - page);
                    self.programmatic_scroll.set(true);
                    adj.set_value(target);
                    self.programmatic_scroll.set(false);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum HeartState {
    #[default]
    LoggedOut,
    Loading,
    Ready(bool),
}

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
    stage_stack: gtk::Stack,
    lyrics_toggle: gtk::ToggleButton,
    lyric_preview: gtk::Button,
    lyric_preview_label: gtk::Label,
    lyrics_view: Rc<LyricsView>,
    compact_lyrics: RefCell<Option<Rc<LyricsView>>>,
    mini_title: gtk::Label,
    mini_subtitle: gtk::Label,
    mini_cover: gtk::Overlay,
    mini_picture: RefCell<gtk::Picture>,
    mini_mode: gtk::Button,
    mini_lyrics: gtk::Button,
    previous: gtk::Button,
    next: gtk::Button,
    toggle: gtk::Button,
    mini_prev: gtk::Button,
    mini_next: gtk::Button,
    mini_toggle: gtk::Button,
    heart: gtk::Button,
    mode_button: gtk::Button,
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
    queue_id: Cell<u64>,
    index: Cell<usize>,
    order: RefCell<PlaybackOrder>,
    request: Cell<u64>,
    like_request: Cell<u64>,
    like: Cell<HeartState>,
    loading: Cell<bool>,
    loaded: Cell<bool>,
    lyrics: Rc<RefCell<Option<TrackLyrics>>>,
    lyrics_loading: Cell<bool>,
    active_lyric: Cell<Option<usize>>,
    show_translation: Cell<bool>,
    top_bar_lyrics: Cell<bool>,
    mpris: RefCell<Option<MprisService>>,
    mpris_art_url: RefCell<Option<String>>,
}

impl Player {
    pub fn new(top_bar_lyrics: bool, play_mode: PlayMode) -> Self {
        let mode_button = icon_button(play_mode.icon_name(), play_mode.label());
        mode_button.add_css_class("flat");
        mode_button.add_css_class("circular");

        let lyrics_toggle = gtk::ToggleButton::builder()
            .icon_name("media-view-subtitles-symbolic")
            .tooltip_text("歌词 (Ctrl+L)")
            .build();
        lyrics_toggle.add_css_class("flat");
        lyrics_toggle.update_property(&[gtk::accessible::Property::Label("歌词")]);

        let side_header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(true)
            .show_title(false)
            .build();
        side_header.pack_start(&lyrics_toggle);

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

        let lyrics_view = LyricsView::new(true);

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

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        controls.set_halign(gtk::Align::Center);
        controls.set_valign(gtk::Align::Center);
        controls.append(&mode_button);
        controls.append(&previous);
        controls.append(&toggle);
        controls.append(&next);
        controls.append(&heart);
        controls.append(&volume_button);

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

        let mini_mode = icon_button(play_mode.icon_name(), play_mode.label());
        mini_mode.add_css_class("flat");
        mini_mode.add_css_class("circular");
        let mini_lyrics = icon_button("media-view-subtitles-symbolic", "歌词");
        mini_lyrics.add_css_class("flat");
        mini_lyrics.add_css_class("circular");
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
        mini_controls.append(&mini_mode);
        mini_controls.append(&mini_lyrics);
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
            stage_stack,
            lyrics_toggle,
            lyric_preview,
            lyric_preview_label,
            lyrics_view,
            compact_lyrics: RefCell::new(None),
            mini_title,
            mini_subtitle,
            mini_cover,
            mini_picture: RefCell::new(mini_picture),
            mini_mode,
            mini_lyrics,
            previous,
            next,
            toggle,
            mini_prev,
            mini_next,
            mini_toggle,
            heart,
            mode_button,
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
                    ui.player.buttons();
                    let next_index = {
                        let len = ui.player.queue.borrow().len();
                        let current = ui.player.index.get();
                        ui.player.order.borrow_mut().next_on_ended(len, current)
                    };
                    if let Some(index) = next_index {
                        let weak = Rc::downgrade(&ui);
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade()
                                && ui.player.media_id.get() == id
                                && ui.player.current_media().is_ended()
                            {
                                ui.play(index);
                            }
                        });
                    } else {
                        ui.maybe_prefetch_queue(true);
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
        self.sync_mpris();
    }

    fn commit_pending_seek(&self) {
        self.cancel_seek_timer();
        let Some(raw_target) = self.pending_seek.take() else {
            return;
        };
        self.seek_to_seconds(raw_target);
    }

    fn seek_to_seconds(&self, raw_target: f64) {
        let media = self.current_media();
        if !self.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration = media.duration().max(0) as f64 / 1_000_000.0;
        if duration <= 0.0 {
            return;
        }
        let target = raw_target.clamp(0.0, (duration - 0.5).max(0.0));
        let target_us = (target * 1_000_000.0).round() as i64;
        let was_playing = media.is_playing();
        self.seek_target.set(Some(target));
        self.elapsed.set_text(&time(target as u64));
        self.seek_adjustment.set_value(target);
        media.seek(target_us);
        if was_playing && !media.is_playing() {
            media.play();
        }
        if let Some(mpris) = self.mpris.borrow().as_ref() {
            mpris.emit_seeked(target_us);
        }
    }

    pub fn connect(&self, ui: &Rc<Ui>, app: &adw::Application) {
        self.ui_ref.replace(Some(Rc::downgrade(ui)));
        for btn in [&self.previous, &self.mini_prev] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.play_previous();
                }
            ));
        }
        for btn in [&self.next, &self.mini_next] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.play_next();
                }
            ));
        }
        for btn in [&self.toggle, &self.mini_toggle] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.toggle_playback();
                }
            ));
        }
        let mpris_service = MprisService::new(
            app,
            MprisCallbacks {
                position_us: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || weak.upgrade().map_or(0, |ui| ui.player.position_us()))
                },
                raise: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.window.present();
                        }
                    })
                },
                quit: {
                    let app_weak = app.downgrade();
                    Box::new(move || {
                        if let Some(app) = app_weak.upgrade() {
                            app.quit();
                        }
                    })
                },
                next: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.play_next();
                        }
                    })
                },
                previous: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.play_previous();
                        }
                    })
                },
                play: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.play_or_resume();
                        }
                    })
                },
                pause: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.pause_playback();
                        }
                    })
                },
                play_pause: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.toggle_playback();
                        }
                    })
                },
                stop: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.stop_playback();
                        }
                    })
                },
                seek: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |offset| {
                        if let Some(ui) = weak.upgrade() {
                            ui.seek_relative_us(offset);
                        }
                    })
                },
                set_position: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |track_id, pos| {
                        if let Some(ui) = weak.upgrade() {
                            ui.player.seek_position_us(&track_id, pos);
                        }
                    })
                },
                set_volume: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |value| {
                        if let Some(ui) = weak.upgrade() {
                            ui.player.set_volume_from_mpris(value);
                        }
                    })
                },
                set_loop_status: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |status| {
                        if let Some(ui) = weak.upgrade() {
                            match status.as_str() {
                                "Track" => ui.set_play_mode(PlayMode::RepeatOne),
                                "Playlist" | "None"
                                    if ui.player.play_mode() == PlayMode::RepeatOne =>
                                {
                                    ui.set_play_mode(PlayMode::Sequential);
                                }
                                _ => {}
                            }
                        }
                    })
                },
                set_shuffle: {
                    let weak = Rc::downgrade(ui);
                    Box::new(move |shuffle| {
                        if let Some(ui) = weak.upgrade() {
                            if shuffle {
                                ui.set_play_mode(PlayMode::Shuffle);
                            } else if ui.player.play_mode() == PlayMode::Shuffle {
                                ui.set_play_mode(PlayMode::Sequential);
                            }
                        }
                    })
                },
            },
        );
        self.mpris.replace(mpris_service);
        self.sync_mpris();
        self.lyrics_view.connect_controls(
            self.lyrics.clone(),
            glib::clone!(
                #[weak]
                ui,
                move |ms| {
                    ui.player.seek_to_seconds(ms as f64 / 1000.0);
                }
            ),
            glib::clone!(
                #[weak]
                ui,
                move |visible| {
                    ui.player.set_translation_visible(visible);
                }
            ),
        );
        self.lyrics_toggle.connect_toggled(glib::clone!(
            #[weak]
            ui,
            move |btn| {
                ui.player.show_lyrics_page(btn.is_active());
            }
        ));
        self.lyric_preview.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                ui.player.lyrics_toggle.set_active(true);
            }
        ));
        self.mini_lyrics.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                ui.player.open_compact_lyrics(&ui);
            }
        ));
        for btn in [&self.mode_button, &self.mini_mode] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.cycle_play_mode();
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
        self.queue_id.set(self.queue_id.get() + 1);
        self.queue.replace(Rc::new(Vec::new()));
        self.index.set(0);
        self.order.borrow_mut().reset_queue(0, 0);
        self.loading.set(false);
        self.loaded.set(false);
        self.mpris_art_url.replace(None);
        self.reset_lyrics("尚未播放", "", "播放歌曲后显示歌词");
        self.stop_media();
        self.set_titles("尚未播放", "", "");
        self.fresh_pictures();
        self.set_heart(HeartState::LoggedOut);
        self.buttons();
        self.sync_time();
    }

    pub fn is_queue(&self, queue_id: u64) -> bool {
        self.queue_id.get() == queue_id
    }

    pub fn current_queue_id(&self) -> u64 {
        self.queue_id.get()
    }

    pub fn remaining_tracks_ahead(&self) -> usize {
        let len = self.queue.borrow().len();
        let current = self.index.get();
        self.order.borrow().remaining_ahead(len, current)
    }

    pub fn is_waiting_at_end(&self) -> bool {
        let media = self.current_media();
        !self.loading.get() && self.loaded.get() && media.is_ended()
    }

    pub fn append_queue_tracks(&self, expected_queue_id: u64, extra: &[Track]) {
        if self.queue_id.get() != expected_queue_id || extra.is_empty() {
            return;
        }
        let (old_len, new_len) = {
            let mut queue = self.queue.borrow_mut();
            let mut next = (**queue).clone();
            let old_len = next.len();
            next.extend_from_slice(extra);
            let new_len = next.len();
            *queue = Rc::new(next);
            (old_len, new_len)
        };
        self.order.borrow_mut().extend_queue(old_len, new_len);
        self.buttons();
    }

    pub fn shutdown(&self) {
        self.clear();
        let _ = self.compact_lyrics.borrow_mut().take();
        let _ = self.mpris.borrow_mut().take();
    }

    pub fn top_bar_lyrics(&self) -> bool {
        self.top_bar_lyrics.get()
    }

    pub fn set_top_bar_lyrics(&self, enabled: bool) {
        self.top_bar_lyrics.set(enabled);
        self.sync_mpris();
    }

    pub fn play_mode(&self) -> PlayMode {
        self.order.borrow().mode()
    }

    pub fn set_play_mode(&self, mode: PlayMode) {
        let len = self.queue.borrow().len();
        let current = self.index.get();
        self.order.borrow_mut().set_mode(mode, len, current);
        self.sync_mode_ui();
        self.buttons();
    }

    fn sync_mode_ui(&self) {
        let mode = self.play_mode();
        let tip = format!("播放模式：{}（点击切换，Ctrl+M）", mode.label());
        for btn in [&self.mode_button, &self.mini_mode] {
            btn.set_icon_name(mode.icon_name());
            btn.set_tooltip_text(Some(&tip));
            btn.update_property(&[gtk::accessible::Property::Label(&tip)]);
            if mode == PlayMode::Sequential {
                btn.remove_css_class("accent");
            } else {
                btn.add_css_class("accent");
            }
        }
    }

    pub fn toggle_lyrics_view(&self, ui: &Rc<Ui>) {
        if self.side_panel.is_visible() {
            let next = !self.lyrics_toggle.is_active();
            self.lyrics_toggle.set_active(next);
        } else {
            self.open_compact_lyrics(ui);
        }
    }

    fn show_lyrics_page(&self, show: bool) {
        self.stage_stack
            .set_visible_child_name(if show { "lyrics" } else { "cover" });
        if show {
            let view = self.lyrics_view.clone();
            let active = self.active_lyric.clone();
            glib::idle_add_local_once(move || {
                view.set_active(active.get(), true);
            });
        }
    }

    fn set_translation_visible(&self, visible: bool) {
        self.show_translation.set(visible);
        self.lyrics_view.set_translation_visible(visible);
        if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
            compact.set_translation_visible(visible);
        }
    }

    fn open_compact_lyrics(&self, ui: &Rc<Ui>) {
        if self.compact_lyrics.borrow().is_some() {
            return;
        }
        let view = LyricsView::new(self.show_translation.get());
        view.connect_controls(
            self.lyrics.clone(),
            glib::clone!(
                #[weak]
                ui,
                move |ms| {
                    ui.player.seek_to_seconds(ms as f64 / 1000.0);
                }
            ),
            glib::clone!(
                #[weak]
                ui,
                move |visible| {
                    ui.player.set_translation_visible(visible);
                }
            ),
        );

        let (title, subtitle) = match self.track() {
            Some(track) => (track.title, track.artist),
            None => ("尚未播放".to_owned(), String::new()),
        };
        view.set_track_info(&title, &subtitle);
        if let Some(lyrics) = self.lyrics.borrow().as_ref() {
            view.set_lyrics(lyrics, self.show_translation.get());
            let active = self.active_lyric.get();
            let view_scroll = view.clone();
            glib::idle_add_local_once(move || {
                view_scroll.set_active(active, true);
            });
        } else if self.lyrics_loading.get() {
            view.set_status("正在加载歌词…");
        } else if self.track().is_some() {
            view.set_status("暂无歌词");
        } else {
            view.set_status("播放歌曲后显示歌词");
        }

        let body = column(0);
        body.set_margin_start(14);
        body.set_margin_end(14);
        body.set_margin_bottom(14);
        body.append(&view.root);

        let header = adw::HeaderBar::new();
        let toolbar = adw::ToolbarView::new();
        toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&body));

        let dialog = adw::Dialog::builder()
            .title("歌词")
            .content_width(380)
            .content_height(520)
            .child(&toolbar)
            .build();

        self.compact_lyrics.replace(Some(view));
        let weak = Rc::downgrade(ui);
        dialog.connect_closed(move |_| {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.player.compact_lyrics.borrow_mut().take();
            }
        });
        dialog.present(Some(&ui.window));
    }

    fn reset_lyrics(&self, title: &str, subtitle: &str, status: &str) {
        self.lyrics.replace(None);
        self.lyrics_loading.set(false);
        self.active_lyric.set(None);
        self.lyrics_view.set_track_info(title, subtitle);
        self.lyrics_view.set_status(status);
        if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
            compact.set_track_info(title, subtitle);
            compact.set_status(status);
        }
        self.update_lyric_preview();
    }

    fn begin_lyrics_loading(&self, title: &str, subtitle: &str) {
        self.reset_lyrics(title, subtitle, "正在加载歌词…");
        self.lyrics_loading.set(true);
    }

    fn apply_lyrics(&self, result: ApiResult<Option<TrackLyrics>>) {
        self.lyrics_loading.set(false);
        match result {
            Ok(Some(lyrics)) => {
                let show_trans = self.show_translation.get();
                self.lyrics_view.set_lyrics(&lyrics, show_trans);
                if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
                    compact.set_lyrics(&lyrics, show_trans);
                }
                self.lyrics.replace(Some(lyrics));
                let pos_ms = self.current_lyric_position_ms();
                let next_active = pos_ms.and_then(|ms| {
                    self.lyrics
                        .borrow()
                        .as_ref()
                        .and_then(|l| l.active_index(ms))
                });
                self.active_lyric.set(next_active);
                self.update_lyric_highlight(true);
                let main_view = self.lyrics_view.clone();
                let compact_view = self.compact_lyrics.borrow().clone();
                glib::idle_add_local_once(move || {
                    main_view.set_active(next_active, true);
                    if let Some(compact) = compact_view {
                        compact.set_active(next_active, true);
                    }
                });
            }
            Ok(None) => {
                self.lyrics.replace(None);
                self.active_lyric.set(None);
                self.lyrics_view.set_status("暂无歌词");
                if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
                    compact.set_status("暂无歌词");
                }
                self.update_lyric_preview();
            }
            Err(_) => {
                self.lyrics.replace(None);
                self.active_lyric.set(None);
                self.lyrics_view.set_status("歌词加载失败");
                if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
                    compact.set_status("歌词加载失败");
                }
                self.update_lyric_preview();
            }
        }
        self.sync_mpris();
    }

    fn current_lyric_position_ms(&self) -> Option<u64> {
        let media = self.current_media();
        if self.loaded.get() && media.error().is_none() && !media.is_ended() {
            Some((media.timestamp().max(0) / 1000) as u64)
        } else {
            None
        }
    }

    fn sync_lyric_position(&self, position_ms: Option<u64>) {
        let next_active = position_ms.and_then(|ms| {
            self.lyrics
                .borrow()
                .as_ref()
                .and_then(|l| l.active_index(ms))
        });
        if next_active != self.active_lyric.get() {
            self.active_lyric.set(next_active);
            self.update_lyric_highlight(false);
        }
    }

    fn update_lyric_highlight(&self, force_scroll: bool) {
        let active = self.active_lyric.get();
        self.lyrics_view.set_active(active, force_scroll);
        if let Some(compact) = self.compact_lyrics.borrow().as_ref() {
            compact.set_active(active, force_scroll);
        }
        self.update_lyric_preview();
    }

    fn update_lyric_preview(&self) {
        let preview = self
            .lyrics
            .borrow()
            .as_ref()
            .and_then(|l| l.active_line_text(self.active_lyric.get()));
        match preview {
            Some(text) => {
                self.lyric_preview_label.set_text(&text);
                self.lyric_preview.set_tooltip_text(Some(&text));
                self.lyric_preview.set_visible(true);
            }
            None => {
                self.lyric_preview_label.set_text("");
                self.lyric_preview.set_visible(false);
            }
        }
    }

    pub fn position_us(&self) -> i64 {
        if self.loaded.get() {
            self.current_media().timestamp().max(0)
        } else {
            0
        }
    }

    pub fn set_mpris_art_url(&self, art_url: Option<String>) {
        self.mpris_art_url.replace(art_url);
        self.sync_mpris();
    }

    pub fn seek_position_us(&self, track_id: &str, position_us: i64) {
        let Some(track) = self.track() else {
            return;
        };
        if track_object_path(&track.mid) != track_id {
            return;
        }
        let media = self.current_media();
        if !self.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration_us = media.duration().max(0);
        if position_us < 0 || position_us > duration_us {
            return;
        }
        self.seek_to_seconds(position_us as f64 / 1_000_000.0);
    }

    pub fn set_volume_from_mpris(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let clamped = value.clamp(0.0, 1.0);
        if clamped > 0.001 {
            self.last_volume.set(clamped);
        }
        self.volume.set_value(clamped);
    }

    fn mpris_state(&self) -> MprisState {
        let media = self.current_media();
        let (length, index, track) = {
            let queue = self.queue.borrow();
            let index = self.index.get();
            (queue.len(), index, queue.get(index).cloned())
        };
        let playback_status = if media.is_playing() {
            "Playing"
        } else if (self.loaded.get() && media.error().is_none() && !media.is_ended())
            || (self.loading.get() && track.is_some())
        {
            "Paused"
        } else {
            "Stopped"
        };
        let (active_lyric_line, plain_lyrics) = {
            let lyrics_ref = self.lyrics.borrow();
            let active_line = if self.top_bar_lyrics.get() && playback_status != "Stopped" {
                lyrics_ref
                    .as_ref()
                    .and_then(|l| l.active_line_text(self.active_lyric.get()))
            } else {
                None
            };
            let plain = lyrics_ref
                .as_ref()
                .map(|l| l.plain_text.clone())
                .filter(|s| !s.is_empty());
            (active_line, plain)
        };
        let metadata = if let Some(track) = track {
            let media_duration = media.duration();
            let length_us = if self.loaded.get() && media_duration > 0 {
                (media_duration / 1_000_000) * 1_000_000
            } else {
                (track.seconds as i64).saturating_mul(1_000_000)
            };
            let (title, artists) = if let Some(lyric_line) = active_lyric_line {
                (lyric_line, Vec::new())
            } else {
                (track.title, split_artists(&track.artist))
            };
            MprisMetadata {
                track_id: Some(track_object_path(&track.mid)),
                title,
                artists,
                album: track.album,
                length_us,
                art_url: self.mpris_art_url.borrow().clone(),
                lyrics: plain_lyrics,
            }
        } else {
            MprisMetadata::default()
        };
        let (mode, can_go_previous, can_go_next) = {
            let order = self.order.borrow();
            (
                order.mode(),
                order.can_previous(length, index),
                order.can_next(length, index),
            )
        };
        MprisState {
            playback_status,
            loop_status: mode.mpris_loop_status(),
            shuffle: mode.is_shuffle(),
            can_go_next,
            can_go_previous,
            can_play: length > 0,
            can_pause: length > 0,
            can_seek: self.loaded.get() && media.duration() > 0 && media.is_seekable(),
            volume: self.volume.value().clamp(0.0, 1.0),
            metadata,
        }
    }

    fn sync_mpris(&self) {
        if self.mpris.borrow().is_none() {
            return;
        }
        let state = self.mpris_state();
        if let Some(mpris) = self.mpris.borrow().as_ref() {
            mpris.sync(state);
        }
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
        let current = self.index.get();
        let (can_prev, can_next) = {
            let order = self.order.borrow();
            (
                order.can_previous(length, current),
                order.can_next(length, current),
            )
        };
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
        self.sync_mpris();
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
        self.sync_mpris();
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
        self.sync_lyric_position(self.current_lyric_position_ms());
        self.sync_mpris();
    }

    fn track(&self) -> Option<Track> {
        self.queue.borrow().get(self.index.get()).cloned()
    }

    fn set_heart(&self, state: HeartState) {
        self.like.set(state);
        self.heart
            .set_sensitive(matches!(state, HeartState::Ready(_)));
        self.heart.remove_css_class("liked");
        if state == HeartState::Ready(true) {
            self.heart.add_css_class("liked");
            self.heart.set_icon_name("starred-symbolic");
        } else {
            self.heart.set_icon_name("non-starred-symbolic");
        }
        let action = match state {
            HeartState::Ready(true) => "移出收藏列表",
            HeartState::Ready(false) => "加入收藏列表",
            HeartState::Loading => "正在同步红心状态…",
            HeartState::LoggedOut => "登录后可操作红心",
        };
        self.heart.set_tooltip_text(Some(action));
        self.heart
            .update_property(&[gtk::accessible::Property::Label(action)]);
    }
}

impl Ui {
    pub fn play_queue(self: &Rc<Self>, queue: Rc<Vec<Track>>, index: usize) -> u64 {
        let len = queue.len();
        let queue_id = self.player.queue_id.get() + 1;
        self.player.queue_id.set(queue_id);
        self.player.queue.replace(queue);
        self.player.order.borrow_mut().reset_queue(len, index);
        self.clear_queue_feed();
        self.play(index);
        queue_id
    }

    pub fn play_previous(self: &Rc<Self>) {
        let target = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().previous(len, current)
        };
        if let Some(index) = target {
            self.play(index);
        }
    }

    pub fn play_next(self: &Rc<Self>) {
        let target = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().next_manual(len, current)
        };
        if let Some(index) = target {
            self.play(index);
        }
    }

    pub fn advance_from_ended(self: &Rc<Self>) {
        if !self.player.is_waiting_at_end() {
            return;
        }
        let next_index = {
            let len = self.player.queue.borrow().len();
            let current = self.player.index.get();
            self.player.order.borrow_mut().next_on_ended(len, current)
        };
        if let Some(index) = next_index {
            self.play(index);
        }
    }

    pub fn play_or_resume(self: &Rc<Self>) {
        let player = &self.player;
        let media = player.current_media();
        if media.is_playing() {
            return;
        }
        if player.loaded.get() && media.error().is_none() && !media.is_ended() {
            media.play();
            player.buttons();
        } else if !player.loading.get() {
            self.play(player.index.get());
        }
    }

    pub fn pause_playback(&self) {
        let media = self.player.current_media();
        if media.is_playing() {
            media.pause();
            self.player.buttons();
        }
    }

    pub fn toggle_playback(self: &Rc<Self>) {
        let media = self.player.current_media();
        if media.is_playing() {
            self.pause_playback();
        } else {
            self.play_or_resume();
        }
    }

    pub fn stop_playback(&self) {
        let player = &self.player;
        player.request.set(player.request.get() + 1);
        player.loading.set(false);
        player.loaded.set(false);
        player.stop_media();
        if let Some(track) = player.track() {
            player.set_subtitle(&track.artist);
        }
        player.sync_lyric_position(None);
        player.buttons();
        player.sync_time();
    }

    pub fn seek_relative_us(self: &Rc<Self>, offset_us: i64) {
        let player = &self.player;
        let media = player.current_media();
        if !player.loaded.get() || !media.is_seekable() || media.error().is_some() {
            return;
        }
        let duration_us = media.duration().max(0);
        if duration_us <= 0 {
            return;
        }
        let current_us = media.timestamp().max(0);
        let target_us = current_us.saturating_add(offset_us);
        if target_us >= duration_us {
            let has_next = {
                let len = player.queue.borrow().len();
                let current = player.index.get();
                player.order.borrow().can_next(len, current)
            };
            if has_next {
                self.play_next();
                return;
            }
        }
        let clamped_seconds = (target_us.max(0) as f64) / 1_000_000.0;
        player.seek_to_seconds(clamped_seconds);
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
        let initial_art = cached_art_uri(&track.cover).or_else(|| normalize_art_url(&track.cover));
        player.mpris_art_url.replace(initial_art);
        player.begin_lyrics_loading(&track.title, &track.artist);
        player.set_titles(&track.title, "正在获取音源…", &track.album);
        player.buttons();
        player.sync_time();
        self.report("");
        let (main_pic, mini_pic) = player.fresh_pictures();
        self.player_artwork(track.cover.clone(), &main_pic, &mini_pic, request);
        self.update_liked();
        self.maybe_prefetch_queue(false);

        let lyric_api = self.api.clone();
        let lyric_mid = track.mid.clone();
        let song_type = track.song_type;
        let lyric_task = self.run_request(async move { lyric_api.lyrics(&lyric_mid, song_type).await });
        let weak_lyrics = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = lyric_task.await;
            let Some(ui) = weak_lyrics.upgrade() else {
                return;
            };
            if !ui.player.is_request(request) {
                return;
            }
            ui.player.apply_lyrics(result);
        });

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
        let (Some(credential), Some(track)) = (self.credential(), player.track()) else {
            player.set_heart(HeartState::LoggedOut);
            return;
        };
        player.set_heart(HeartState::Loading);
        let account_epoch = self.account_epoch();
        let api = self.api.clone();
        let task = self.run_request(async move {
            api.liked(&track.mid, track.id, &credential).await
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if ui.player.like_request.get() != request {
                return;
            }
            match result {
                Ok(liked) => ui.player.set_heart(HeartState::Ready(liked)),
                Err(error) => {
                    if !ui.expire_account(&error, account_epoch) {
                        ui.player.set_heart(HeartState::Ready(false));
                    }
                }
            }
        });
    }

    fn toggle_liked(self: &Rc<Self>) {
        let player = &self.player;
        let (Some(credential), Some(track), HeartState::Ready(liked)) =
            (self.credential(), player.track(), player.like.get())
        else {
            return;
        };
        player.heart.set_sensitive(false);
        let request = player.like_request.get() + 1;
        player.like_request.set(request);
        let account_epoch = self.account_epoch();
        let api = self.api.clone();
        let mid = track.mid.clone();
        let id = track.id;
        let song_type = track.song_type;
        let task = self.run_request(async move {
            api.set_liked(&mid, id, song_type, !liked, &credential)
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
                        ui.player.set_heart(HeartState::Ready(!liked));
                    }
                    ui.sync_liked_page_track(&track, !liked);
                    ui.report(if liked {
                        "已移出「收藏列表」"
                    } else {
                        "已加入「收藏列表」"
                    });
                }
                Err(error) => {
                    if ui.expire_account(&error, account_epoch) {
                        return;
                    }
                    if ui.player.like_request.get() == request {
                        ui.player.set_heart(HeartState::Ready(liked));
                    }
                    ui.report(&error.message);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_and_repeat_one_order_behave_as_expected() {
        let mut seq = PlaybackOrder::new(PlayMode::Sequential);
        assert!(!seq.can_previous(3, 0));
        assert!(seq.can_next(3, 0));
        assert_eq!(seq.previous(3, 0), None);
        assert_eq!(seq.next_manual(3, 0), Some(1));
        assert_eq!(seq.next_on_ended(3, 1), Some(2));
        assert_eq!(seq.next_on_ended(3, 2), None);
        assert!(!seq.can_next(3, 2));

        let mut rep = PlaybackOrder::new(PlayMode::RepeatOne);
        assert_eq!(rep.next_on_ended(3, 1), Some(1));
        assert_eq!(rep.next_manual(3, 1), Some(2));
        assert_eq!(rep.next_manual(3, 2), None);
        assert_eq!(rep.previous(3, 2), Some(1));
    }

    #[test]
    fn shuffle_order_visits_all_tracks_and_supports_previous_history() {
        let mut order = PlaybackOrder::new(PlayMode::Sequential);
        order.set_mode(PlayMode::Shuffle, 5, 2);
        assert!(!order.can_previous(5, 2));
        assert!(order.can_next(5, 2));

        let mut visited = vec![2usize];
        let mut current = 2;
        for _ in 0..4 {
            let next = order.next_manual(5, current).expect("next in shuffle");
            assert_ne!(next, current);
            visited.push(next);
            current = next;
        }
        let mut sorted = visited.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3, 4]);

        // Stepping back walks the exact shuffle history in reverse.
        assert!(order.can_previous(5, current));
        for expected in visited.iter().rev().skip(1) {
            let prev = order.previous(5, current).expect("previous in shuffle");
            assert_eq!(prev, *expected);
            current = prev;
        }
        assert_eq!(current, 2);
        assert!(!order.can_previous(5, current));

        // Exhausting the cycle starts a fresh cycle without repeating the last track immediately.
        for _ in 0..4 {
            current = order.next_manual(5, current).unwrap();
        }
        let next_cycle_first = order.next_on_ended(5, current).unwrap();
        assert_ne!(next_cycle_first, current);

        // Extending the queue in shuffle mode preserves played history and shuffles new tracks into the tail.
        let mut ext = PlaybackOrder::new(PlayMode::Shuffle);
        ext.reset_queue(3, 1);
        let first = ext.next_manual(3, 1).unwrap();
        ext.extend_queue(3, 6);
        assert_eq!(ext.shuffle_order.len(), 6);
        assert_eq!(ext.previous(6, first), Some(1));
        assert_eq!(ext.next_manual(6, 1), Some(first));
        let mut remaining = vec![1, first];
        let mut cur = first;
        for _ in 0..4 {
            cur = ext.next_manual(6, cur).unwrap();
            remaining.push(cur);
        }
        remaining.sort_unstable();
        assert_eq!(remaining, vec![0, 1, 2, 3, 4, 5]);

        // Single-track queue cannot go next or previous in shuffle.
        let mut single = PlaybackOrder::new(PlayMode::Shuffle);
        single.reset_queue(1, 0);
        assert!(!single.can_next(1, 0));
        assert!(!single.can_previous(1, 0));
        assert_eq!(single.next_manual(1, 0), None);
    }

    #[test]
    fn remaining_ahead_tracks_sequential_and_shuffle() {
        let seq = PlaybackOrder::new(PlayMode::Sequential);
        assert_eq!(seq.remaining_ahead(10, 0), 9);
        assert_eq!(seq.remaining_ahead(10, 6), 3);
        assert_eq!(seq.remaining_ahead(10, 9), 0);

        let rep = PlaybackOrder::new(PlayMode::RepeatOne);
        assert_eq!(rep.remaining_ahead(5, 2), 2);
        assert_eq!(rep.remaining_ahead(5, 4), 0);

        let mut shuf = PlaybackOrder::new(PlayMode::Shuffle);
        shuf.reset_queue(4, 1);
        assert_eq!(shuf.remaining_ahead(4, 1), 3);
        let second = shuf.next_manual(4, 1).unwrap();
        assert_eq!(shuf.remaining_ahead(4, second), 2);
        shuf.extend_queue(4, 7);
        assert_eq!(shuf.remaining_ahead(7, second), 5);
    }
}
