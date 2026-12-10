//! 保存播放队列、媒体对象和各视图共享的状态。播放流程见 `playback`，切歌规则见 `order`。

mod controls;
mod desktop;
mod display;
mod favorites;
mod layout;
mod lyrics;
mod lyrics_view;
mod media;
mod order;
mod playback;

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use adw::prelude::*;
use gtk::glib;

use crate::{
    catalog::Track, lyrics::TrackLyrics, mpris::MprisService, settings::PlayMode,
    stream::HttpAudioStream, ui::Ui,
};

use self::{lyrics_view::LyricsView, order::PlaybackOrder};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum HeartState {
    #[default]
    LoggedOut,
    Loading,
    Ready(bool),
}

const MINI_BAR_HEIGHT: i32 = 90;

pub struct Player {
    pub side_panel: adw::Clamp,
    pub mini_bar: gtk::Overlay,
    pub lyrics_sheet: adw::ToolbarView,
    media: RefCell<gtk::MediaFile>,
    audio_stream: RefCell<Option<HttpAudioStream>>,
    play_task: RefCell<Option<tokio::task::AbortHandle>>,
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
    sheet_close: gtk::Button,
    sheet_cover: gtk::Overlay,
    sheet_picture: RefCell<gtk::Picture>,
    sheet_lyrics: Rc<LyricsView>,
    mini_title: gtk::Label,
    mini_subtitle: gtk::Label,
    mini_cover_button: gtk::Button,
    mini_cover: gtk::Overlay,
    mini_picture: RefCell<gtk::Picture>,
    mini_mode: gtk::Button,
    previous: gtk::Button,
    next: gtk::Button,
    toggle: gtk::Button,
    mini_prev: gtk::Button,
    mini_next: gtk::Button,
    mini_toggle: gtk::Button,
    sheet_prev: gtk::Button,
    sheet_next: gtk::Button,
    sheet_toggle: gtk::Button,
    heart: gtk::Button,
    mini_heart: gtk::Button,
    sheet_heart: gtk::Button,
    mode_button: gtk::Button,
    sheet_mode: gtk::Button,
    volume_button: gtk::MenuButton,
    mini_volume_button: gtk::MenuButton,
    sheet_volume_button: gtk::MenuButton,
    mute_button: gtk::Button,
    mini_mute_button: gtk::Button,
    sheet_mute_button: gtk::Button,
    volume_label: gtk::Label,
    mini_volume_label: gtk::Label,
    sheet_volume_label: gtk::Label,
    seek_adjustment: gtk::Adjustment,
    seek: gtk::Scale,
    mini_seek: gtk::Scale,
    sheet_seek: gtk::Scale,
    elapsed: gtk::Label,
    sheet_elapsed: gtk::Label,
    total: gtk::Label,
    sheet_total: gtk::Label,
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
    pub fn is_request(&self, request: u64) -> bool {
        self.request.get() == request
    }

    pub fn clear(&self) {
        self.request.set(self.request.get() + 1);
        self.like_request.set(self.like_request.get() + 1);
        self.queue_id.set(self.queue_id.get() + 1);
        self.cancel_play_task();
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
        for btn in [&self.mode_button, &self.mini_mode, &self.sheet_mode] {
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

    fn track(&self) -> Option<Track> {
        self.queue.borrow().get(self.index.get()).cloned()
    }
}
