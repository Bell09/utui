//! Bounded cache for feed-card covers.
//!
//! Feeds render as a grid of small cards, so every visible video needs a tiny
//! 16:9 cover. Covers are decoded straight to the block-art canvas (a few
//! kilobytes each) and kept in a FIFO cache. That keeps a whole page of cards
//! far cheaper than the old full-size details-pane thumbnail, and the cap
//! stops long browsing sessions from pinning every picture ever seen.

use image::RgbaImage;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

/// One cover the UI wants fetched, handed to the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverRequest {
    pub id: String,
    pub url: String,
    pub path: PathBuf,
}

/// Where a cover is in its lifecycle.
pub enum CoverState {
    Loading,
    Ready(RgbaImage),
    Failed,
}

/// Covers keyed by video id, oldest insertion evicted first once full.
pub struct CoverCache {
    entries: HashMap<String, CoverState>,
    order: VecDeque<String>,
    capacity: usize,
}

impl CoverCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// The decoded picture, when this cover is ready to draw.
    pub fn image(&self, id: &str) -> Option<&RgbaImage> {
        match self.entries.get(id) {
            Some(CoverState::Ready(image)) => Some(image),
            _ => None,
        }
    }

    /// Whether a cover is already queued, loading, failed, or ready. Failed
    /// covers stay known so a broken URL is not retried every frame.
    pub fn is_known(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    pub fn mark_loading(&mut self, id: String) {
        if self.entries.contains_key(&id) {
            return;
        }
        self.entries.insert(id.clone(), CoverState::Loading);
        self.order.push_back(id);
        self.evict();
    }

    pub fn mark_failed(&mut self, id: String) {
        if let Some(slot) = self.entries.get_mut(&id) {
            *slot = CoverState::Failed;
            return;
        }
        self.entries.insert(id.clone(), CoverState::Failed);
        self.order.push_back(id);
        self.evict();
    }

    pub fn insert_ready(&mut self, id: String, image: RgbaImage) {
        let fresh = self.entries.insert(id.clone(), CoverState::Ready(image));
        if fresh.is_none() {
            self.order.push_back(id);
        }
        self.evict();
    }

    fn evict(&mut self) {
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            // A request in flight may still land for an evicted id; keeping
            // the old order entry would then fail to evict it next time.
            self.entries.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn cover(red: u8) -> RgbaImage {
        RgbaImage::from_pixel(2, 2, Rgba([red, 0, 0, 255]))
    }

    #[test]
    fn ready_covers_are_returned_and_loading_ones_are_not() {
        let mut cache = CoverCache::new(4);
        cache.mark_loading("a".into());
        assert!(cache.is_known("a"));
        assert!(cache.image("a").is_none());

        cache.insert_ready("a".into(), cover(7));
        assert_eq!(cache.image("a").unwrap().get_pixel(0, 0)[0], 7);
    }

    #[test]
    fn oldest_covers_are_evicted_at_the_capacity() {
        let mut cache = CoverCache::new(2);
        cache.insert_ready("a".into(), cover(1));
        cache.insert_ready("b".into(), cover(2));
        cache.insert_ready("c".into(), cover(3));

        assert!(!cache.is_known("a"), "oldest entry should be gone");
        assert!(cache.is_known("b"));
        assert!(cache.is_known("c"));
    }

    #[test]
    fn failed_covers_stay_known_so_they_are_not_refetched() {
        let mut cache = CoverCache::new(2);
        cache.mark_failed("bad".into());
        assert!(cache.is_known("bad"));
        assert!(cache.image("bad").is_none());
    }
}
