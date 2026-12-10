//! 绑定侧栏、迷你播放条和歌词页的控制事件，将操作交给同一套播放逻辑。

use super::Player;
use crate::catalog::time;
use crate::ui::Ui;
use adw::prelude::*;
use gtk::{gdk, glib};
use std::rc::Rc;
use std::time::Duration;

impl Player {
    pub fn connect(&self, ui: &Rc<Ui>, app: &adw::Application) {
        self.ui_ref.replace(Some(Rc::downgrade(ui)));
        for btn in [&self.previous, &self.mini_prev, &self.sheet_prev] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.play_previous();
                }
            ));
        }
        for btn in [&self.next, &self.mini_next, &self.sheet_next] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.play_next();
                }
            ));
        }
        for btn in [&self.toggle, &self.mini_toggle, &self.sheet_toggle] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.toggle_playback();
                }
            ));
        }
        self.connect_mpris(ui, app);
        for view in [&self.lyrics_view, &self.sheet_lyrics] {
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
        }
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
        self.mini_cover_button.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                ui.set_lyrics_sheet_open(true);
            }
        ));
        self.sheet_close.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                ui.set_lyrics_sheet_open(false);
            }
        ));
        for btn in [&self.mode_button, &self.mini_mode, &self.sheet_mode] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.cycle_play_mode();
                }
            ));
        }
        for btn in [&self.heart, &self.mini_heart, &self.sheet_heart] {
            btn.connect_clicked(glib::clone!(
                #[weak]
                ui,
                move |_| {
                    ui.toggle_liked();
                }
            ));
        }
        for btn in [
            &self.mute_button,
            &self.mini_mute_button,
            &self.sheet_mute_button,
        ] {
            btn.connect_clicked(glib::clone!(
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
        }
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
        for scale in [&self.seek, &self.mini_seek, &self.sheet_seek] {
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
                    let formatted = time(target as u64);
                    ui.player.elapsed.set_text(&formatted);
                    ui.player.sheet_elapsed.set_text(&formatted);
                    // 拖动过程中只记录最新位置，松手时提交。键盘等非拖动操作由定时器合并。
                    ui.player.pending_seek.set(Some(target));
                    if !ui.player.dragging.get() {
                        ui.player.cancel_seek_timer();
                        let weak = Rc::downgrade(&ui);
                        let source =
                            glib::timeout_add_local_once(Duration::from_millis(120), move || {
                                if let Some(ui) = weak.upgrade() {
                                    let _ = ui.player.seek_timer.borrow_mut().take();
                                    ui.player.commit_pending_seek();
                                }
                            });
                        ui.player.seek_timer.replace(Some(source));
                    }
                    glib::Propagation::Proceed
                }
            ));
        }
    }
}
