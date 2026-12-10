//! 管理当前曲目的收藏按钮状态，协调异步查询、用户操作和收藏页面更新。

use super::{HeartState, Player};
use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

impl Player {
    pub(super) fn set_heart(&self, state: HeartState) {
        self.like.set(state);
        let sensitive = matches!(state, HeartState::Ready(_));
        let action = match state {
            HeartState::Ready(true) => "移出收藏列表",
            HeartState::Ready(false) => "加入收藏列表",
            HeartState::Loading => "正在同步红心状态…",
            HeartState::LoggedOut => "登录后可操作红心",
        };
        for btn in [&self.heart, &self.mini_heart, &self.sheet_heart] {
            btn.set_sensitive(sensitive);
            btn.remove_css_class("liked");
            if state == HeartState::Ready(true) {
                btn.add_css_class("liked");
                btn.set_icon_name("starred-symbolic");
            } else {
                btn.set_icon_name("non-starred-symbolic");
            }
            btn.set_tooltip_text(Some(action));
            btn.update_property(&[gtk::accessible::Property::Label(action)]);
        }
    }
}

impl Ui {
    /// 收藏查询和写入共用独立的请求编号，防止旧查询覆盖用户刚提交的收藏状态。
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
        let task =
            self.run_request(async move { api.liked(&track.mid, track.id, &credential).await });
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

    pub(super) fn toggle_liked(self: &Rc<Self>) {
        let player = &self.player;
        let (Some(credential), Some(track), HeartState::Ready(liked)) =
            (self.credential(), player.track(), player.like.get())
        else {
            return;
        };
        player.heart.set_sensitive(false);
        player.mini_heart.set_sensitive(false);
        player.sheet_heart.set_sensitive(false);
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
