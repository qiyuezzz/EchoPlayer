//! 管理播放队列的后续加载。离开原页面后，播放队列仍可独立获取下一页。

use super::{QUEUE_PREFETCH_THRESHOLD, QueueFeed, Ui};
use crate::catalog::Page;
use gtk::glib;
use std::rc::Rc;

impl QueueFeed {
    /// 只处理当前队列的结果。返回值表示是否需要续播，空页也会消耗本次等待标记。
    fn finish_page(&mut self, queue_id: u64, next: Option<u64>, added_tracks: bool) -> bool {
        if self.queue_id != queue_id {
            return false;
        }
        self.next_cursor = next;
        self.loading = false;
        std::mem::take(&mut self.advance_when_loaded) && added_tracks
    }

    fn fail_page(&mut self, queue_id: u64) {
        // 保留失败页的游标，便于下次从同一位置重试。
        self.finish_page(queue_id, self.next_cursor, false);
    }
}

impl Ui {
    pub(super) fn finish_queue_page(
        self: &Rc<Self>,
        queue_id: u64,
        next: Option<u64>,
        added_tracks: bool,
    ) {
        let advance = self
            .queue_feed
            .borrow_mut()
            .as_mut()
            .is_some_and(|feed| feed.finish_page(queue_id, next, added_tracks));
        // 续播可能再次触发预取，调用前先释放对队列状态的可变借用。
        if advance {
            self.advance_from_ended();
        }
    }

    pub(super) fn fail_queue_page(&self, queue_id: u64) {
        if let Some(feed) = self.queue_feed.borrow_mut().as_mut() {
            feed.fail_page(queue_id);
        }
    }

    pub fn clear_queue_feed(&self) {
        self.queue_feed.replace(None);
    }

    fn active_view_owns_queue(&self, queue_id: u64) -> bool {
        self.track_list
            .borrow()
            .as_ref()
            .and_then(|v| v.queue_id.get())
            == Some(queue_id)
    }

    pub fn maybe_prefetch_queue(self: &Rc<Self>, advance_when_loaded: bool) {
        enum Action {
            None,
            LoadMore,
            Background(u64, Page, u64),
        }

        let current_qid = self.player.current_queue_id();
        let remaining = self.player.remaining_tracks_ahead();
        let owns_active_view = self.active_view_owns_queue(current_qid);

        // 先在借用期间确定加载方式，再释放借用并发起请求。前台翻页会再次访问队列状态。
        let action = {
            let mut slot = self.queue_feed.borrow_mut();
            let Some(feed) = slot.as_mut() else {
                return;
            };
            if feed.queue_id != current_qid {
                *slot = None;
                return;
            }
            if advance_when_loaded {
                feed.advance_when_loaded = true;
            }
            if !advance_when_loaded && remaining > QUEUE_PREFETCH_THRESHOLD {
                Action::None
            } else if owns_active_view {
                if self.next_cursor.get().is_none() || self.loading_more.get() {
                    if self.next_cursor.get().is_none() {
                        feed.advance_when_loaded = false;
                    }
                    Action::None
                } else {
                    feed.loading = true;
                    Action::LoadMore
                }
            } else if feed.loading {
                Action::None
            } else if let Some(cursor) = feed.next_cursor {
                feed.loading = true;
                Action::Background(current_qid, feed.page.clone(), cursor)
            } else {
                feed.advance_when_loaded = false;
                Action::None
            }
        };

        match action {
            Action::None => {}
            Action::LoadMore => self.load_more(),
            Action::Background(qid, page, cursor) => {
                self.prefetch_queue_background(qid, page, cursor);
            }
        }
    }

    fn prefetch_queue_background(self: &Rc<Self>, queue_id: u64, page: Page, cursor: u64) {
        let account_epoch = self.account_epoch();
        let task = self.request_page(page, cursor);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(ui) = weak.upgrade() else { return };
            if !ui.player.is_queue(queue_id) {
                return;
            }
            match result {
                Ok(content) => {
                    let added_tracks = !content.tracks.is_empty();
                    if added_tracks {
                        ui.player.append_queue_tracks(queue_id, &content.tracks);
                    }
                    ui.finish_queue_page(queue_id, content.next, added_tracks);
                }
                Err(error) => {
                    ui.fail_queue_page(queue_id);
                    ui.expire_account(&error, account_epoch);
                }
            }
        });
    }

    pub(super) fn continue_queue_load(
        self: &Rc<Self>,
        page: Page,
        cursor: u64,
        queue_id: u64,
        remaining_pages: usize,
    ) {
        if remaining_pages == 0 || !self.player.is_queue(queue_id) {
            return;
        }
        let task = self.request_page(page.clone(), cursor);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(content) = task.await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if !ui.player.is_queue(queue_id) {
                return;
            }
            ui.player.append_queue_tracks(queue_id, &content.tracks);
            if let Some(next) = content.next {
                ui.continue_queue_load(page, next, queue_id, remaining_pages - 1);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting_feed() -> QueueFeed {
        QueueFeed {
            queue_id: 7,
            page: Page::Guess,
            next_cursor: Some(30),
            loading: true,
            advance_when_loaded: true,
        }
    }

    #[test]
    fn stale_results_leave_current_feed_untouched() {
        let mut feed = waiting_feed();
        assert!(!feed.finish_page(6, None, true));
        feed.fail_page(6);
        assert_eq!(feed.next_cursor, Some(30));
        assert!(feed.loading && feed.advance_when_loaded);
    }

    #[test]
    fn advances_once_only_if_more_tracks_arrive() {
        let mut feed = waiting_feed();
        assert!(feed.finish_page(7, Some(60), true));
        assert_eq!(feed.next_cursor, Some(60));
        assert!(!feed.loading);
        assert!(!feed.finish_page(7, None, true));
        let mut empty = waiting_feed();
        assert!(!empty.finish_page(7, None, false));
        assert_eq!(empty.next_cursor, None);
        assert!(!empty.loading && !empty.advance_when_loaded);
    }

    #[test]
    fn failure_preserves_cursor_for_retry() {
        let mut feed = waiting_feed();
        feed.fail_page(7);
        assert_eq!(feed.next_cursor, Some(30));
        assert!(!feed.loading && !feed.advance_when_loaded);
    }
}
