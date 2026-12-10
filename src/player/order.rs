//! 根据播放模式和队列索引计算切歌顺序，独立于 GTK 控件和网络请求。

use rand::seq::SliceRandom;

use crate::settings::PlayMode;

pub(super) struct PlaybackOrder {
    mode: PlayMode,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
}

impl PlaybackOrder {
    pub(super) fn new(mode: PlayMode) -> Self {
        Self {
            mode,
            shuffle_order: Vec::new(),
            shuffle_pos: 0,
        }
    }

    pub(super) fn mode(&self) -> PlayMode {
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

    pub(super) fn set_mode(&mut self, mode: PlayMode, queue_len: usize, current: usize) {
        self.mode = mode;
        if mode == PlayMode::Shuffle {
            self.rebuild_shuffle(queue_len, current, None);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    pub(super) fn reset_queue(&mut self, queue_len: usize, current: usize) {
        if self.mode == PlayMode::Shuffle {
            self.rebuild_shuffle(queue_len, current, None);
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    /// 保留当前曲目和已播放历史，仅把新增索引与尚未播放的部分一起打乱。
    pub(super) fn extend_queue(&mut self, old_len: usize, new_len: usize) {
        if self.mode != PlayMode::Shuffle
            || new_len <= old_len
            || self.shuffle_order.len() != old_len
        {
            return;
        }
        let split = (self.shuffle_pos + 1).min(self.shuffle_order.len());
        let mut tail = self.shuffle_order.split_off(split);
        tail.extend(old_len..new_len);
        tail.shuffle(&mut rand::thread_rng());
        self.shuffle_order.extend(tail);
    }

    pub(super) fn remaining_ahead(&self, queue_len: usize, current: usize) -> usize {
        match self.mode {
            PlayMode::Shuffle => {
                if self.shuffle_order.len() == queue_len {
                    self.shuffle_order
                        .len()
                        .saturating_sub(self.shuffle_pos + 1)
                } else {
                    queue_len.saturating_sub(current + 1)
                }
            }
            PlayMode::Sequential | PlayMode::RepeatOne => queue_len.saturating_sub(current + 1),
        }
    }

    pub(super) fn can_previous(&self, queue_len: usize, current: usize) -> bool {
        match self.mode {
            PlayMode::Shuffle => queue_len > 1 && self.shuffle_pos > 0,
            PlayMode::Sequential | PlayMode::RepeatOne => queue_len > 0 && current > 0,
        }
    }

    pub(super) fn can_next(&self, queue_len: usize, current: usize) -> bool {
        match self.mode {
            PlayMode::Shuffle => queue_len > 1,
            PlayMode::Sequential | PlayMode::RepeatOne => current + 1 < queue_len,
        }
    }

    pub(super) fn previous(&mut self, queue_len: usize, current: usize) -> Option<usize> {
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

    pub(super) fn next_manual(&mut self, queue_len: usize, current: usize) -> Option<usize> {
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

    /// 自然结束时才执行单曲循环。手动切歌走 `next_manual`，仍能跳到下一首。
    pub(super) fn next_on_ended(&mut self, queue_len: usize, current: usize) -> Option<usize> {
        match self.mode {
            PlayMode::RepeatOne => (current < queue_len).then_some(current),
            PlayMode::Sequential => (current + 1 < queue_len).then_some(current + 1),
            PlayMode::Shuffle => self.next_manual(queue_len, current),
        }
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

        // 上一首应按实际播放历史逆序回退。
        assert!(order.can_previous(5, current));
        for expected in visited.iter().rev().skip(1) {
            let prev = order.previous(5, current).expect("previous in shuffle");
            assert_eq!(prev, *expected);
            current = prev;
        }
        assert_eq!(current, 2);
        assert!(!order.can_previous(5, current));

        // 新一轮随机播放应避开上一轮的最后一首。
        for _ in 0..4 {
            current = order.next_manual(5, current).unwrap();
        }
        let next_cycle_first = order.next_on_ended(5, current).unwrap();
        assert_ne!(next_cycle_first, current);

        // 追加歌曲时保留已播放的顺序，只打乱未播放的部分。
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

        // 随机模式下，单曲队列没有上一首和下一首。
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
