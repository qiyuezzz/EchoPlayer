//! 追加当前页面的卡片与歌曲，协调视口补满、自动翻页和播放队列更新。

use super::{MAX_AUTO_PAGES, Ui, clear};
use crate::catalog::Track;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

impl Ui {
    pub(super) fn schedule_fill_viewport(self: &Rc<Self>, expected_request: u64) {
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.view_request.get() != expected_request
                || ui.next_cursor.get().is_none()
                || ui.loading_more.get()
            {
                return;
            }
            let adj = ui.scroll.vadjustment();
            if adj.upper() <= adj.page_size() + 120.0 {
                ui.load_more();
            }
        });
    }

    pub(super) fn load_more(self: &Rc<Self>) {
        let Some(cursor) = self.next_cursor.get() else {
            return;
        };
        if self.loading_more.get() {
            return;
        }
        let page = self.location.borrow().0.clone();
        let request = self.view_request.get();
        let account_epoch = self.account_epoch();
        let queue_id = self
            .track_list
            .borrow()
            .as_ref()
            .and_then(|v| v.queue_id.get());

        self.loading_more.set(true);
        if let Some(qid) = queue_id
            && let Some(feed) = self.queue_feed.borrow_mut().as_mut()
            && feed.queue_id == qid
        {
            feed.loading = true;
        }
        self.busy(true, true);
        clear(&self.footer);

        let task = self.request_page(page.clone(), cursor);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            // 用户已经离开原页面，不能改动新页面的列表或加载状态。
            // 原页面创建的队列可能仍在播放，匹配队列编号后继续补充曲目。
            if ui.view_request.get() != request {
                let target_qid = queue_id.or_else(|| {
                    ui.queue_feed
                        .borrow()
                        .as_ref()
                        .filter(|f| f.page == page && ui.player.is_queue(f.queue_id))
                        .map(|f| f.queue_id)
                });
                match result {
                    Ok(content) => {
                        if let Some(qid) = target_qid
                            && ui.player.is_queue(qid)
                        {
                            ui.player.append_queue_tracks(qid, &content.tracks);
                            if page.is_continuous_feed() {
                                ui.finish_queue_page(qid, content.next, !content.tracks.is_empty());
                            } else if let Some(next) = content.next {
                                ui.continue_queue_load(
                                    page,
                                    next,
                                    qid,
                                    MAX_AUTO_PAGES.saturating_sub(1),
                                );
                            }
                        }
                    }
                    Err(_) => {
                        if let Some(qid) = target_qid {
                            ui.fail_queue_page(qid);
                        }
                    }
                }
                return;
            }

            ui.loading_more.set(false);
            ui.busy(false, true);
            let active_qid = ui
                .track_list
                .borrow()
                .as_ref()
                .and_then(|v| v.queue_id.get())
                .or(queue_id);
            match result {
                Ok(content) => {
                    clear(&ui.footer);
                    ui.next_cursor.set(content.next);
                    ui.loaded_pages.set(ui.loaded_pages.get() + 1);
                    if content.partial {
                        ui.banner.set_revealed(true);
                    }
                    let added_tracks = !content.tracks.is_empty();
                    if let Some(qid) = active_qid
                        && added_tracks
                    {
                        ui.player.append_queue_tracks(qid, &content.tracks);
                    }
                    if !content.cards.is_empty()
                        && let Some(grid) = ui.card_grid.borrow().as_ref()
                    {
                        ui.append_cards(grid, content.cards, false);
                    }
                    if added_tracks {
                        let start_idx = ui.track_list.borrow().as_ref().map_or(0, |v| v.rows.len());
                        let built: Vec<(Track, gtk::FlowBoxChild, gtk::Label)> = content
                            .tracks
                            .into_iter()
                            .enumerate()
                            .map(|(offset, track)| {
                                let (row, number) = ui.track_row(start_idx + offset, &track);
                                (track, row, number)
                            })
                            .collect();
                        if let Some(view) = ui.track_list.borrow_mut().as_mut() {
                            let mut tracks_mut = view.tracks.borrow_mut();
                            for (track, row, number) in built {
                                view.list.append(&row);
                                view.rows.push((track.mid.clone(), row, number));
                                tracks_mut.push(track);
                            }
                        }
                    }
                    if let Some(qid) = active_qid {
                        ui.finish_queue_page(qid, content.next, added_tracks);
                    }
                    if ui.auto_load_all.get()
                        && content.next.is_some()
                        && ui.loaded_pages.get() < MAX_AUTO_PAGES
                    {
                        ui.load_more();
                    } else {
                        if content.next.is_none() || ui.loaded_pages.get() >= MAX_AUTO_PAGES {
                            ui.auto_load_all.set(false);
                        }
                        if content.next.is_some() {
                            ui.schedule_fill_viewport(request);
                        }
                    }
                }
                Err(error) => {
                    ui.auto_load_all.set(false);
                    if let Some(qid) = active_qid {
                        ui.fail_queue_page(qid);
                    }
                    if !ui.expire_account(&error, account_epoch) {
                        let retry = gtk::Button::with_label("加载更多");
                        retry.add_css_class("pill");
                        retry.connect_clicked(glib::clone!(
                            #[weak]
                            ui,
                            move |_| {
                                ui.load_more();
                            }
                        ));
                        ui.footer.append(&retry);
                    }
                }
            }
        });
    }
}
