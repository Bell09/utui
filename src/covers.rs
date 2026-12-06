//! Bounded cache for feed-card covers.
//!
//! Feeds render as a grid of cards, so every visible video needs a cover.
//! Terminals without graphics draw the cover as quadrant blocks, decoded
//! straight to a tiny canvas. Terminals speaking the Kitty graphics protocol
//! hold a real picture instead: the encoded PNG is cached here and the
//! terminal is told where to show it, so scrolling costs no pixels.
//!
//! The cache is bounded both by entry count and by bytes. Block covers are a
//! few kilobytes each; Kitty covers are a few hundred, so the byte budget is
//! what keeps a long browsing session from pinning hundreds of megabytes. A
//! Kitty cover evicted here is reported back to the caller, which frees the
//! terminal's copy with the matching image id.

use image::RgbaImage;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// One cover the UI wants fetched, handed to the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverRequest {
    pub id: String,
    pub url: String,
    /// Block-mode cache file (a small decodable image).
    pub path: PathBuf,
    /// Kitty-mode cache file (a card-sized PNG).
    pub kitty_path: PathBuf,
    /// Whether the terminal shows real pictures.
    pub kitty: bool,
}

/// A cover the terminal holds as its own image.
pub struct KittyCover {
    /// Encoded PNG, shared with the placer for the initial transfer.
    pub png: Arc<Vec<u8>>,
    /// Terminal image id, allocated by `CoverPlacer`.
    pub id: u32,
}

impl KittyCover {
    fn bytes(&self) -> usize {
        self.png.len()
    }
}

/// How a ready cover can be shown.
pub enum Cover {
    /// Quadrant-block canvas for terminals without graphics support.
    Blocks(RgbaImage),
    /// A real inline image for Kitty, WezTerm, Ghostty and Konsole.
    Kitty(KittyCover),
}

impl Cover {
    fn bytes(&self) -> usize {
        match self {
            Self::Blocks(image) => image.width() as usize * image.height() as usize * 4,
            Self::Kitty(cover) => cover.bytes(),
        }
    }
}

/// Where a cover is in its lifecycle.
pub enum CoverState {
    Loading,
    Ready(Cover),
    Failed,
}

/// Covers keyed by video id, oldest insertion evicted first once full.
pub struct CoverCache {
    entries: HashMap<String, CoverState>,
    order: VecDeque<String>,
    capacity: usize,
    max_bytes: usize,
    bytes: usize,
}

impl CoverCache {
    pub fn new(capacity: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
            max_bytes: max_bytes.max(1),
            bytes: 0,
        }
    }

    /// The cover, when it is ready to draw.
    pub fn cover(&self, id: &str) -> Option<&Cover> {
        match self.entries.get(id) {
            Some(CoverState::Ready(cover)) => Some(cover),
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
            let old = std::mem::replace(slot, CoverState::Failed);
            self.drop_bytes(&old);
            return;
        }
        self.entries.insert(id.clone(), CoverState::Failed);
        self.order.push_back(id);
        self.evict();
    }

    /// Store a block cover. Returns any Kitty covers pushed out of the cache,
    /// whose terminal images the caller must free.
    pub fn insert_ready(&mut self, id: String, image: RgbaImage) -> Vec<KittyCover> {
        self.insert_cover(id, Cover::Blocks(image))
    }

    /// Store a ready cover, returning Kitty covers evicted by the entry or
    /// byte budget so their terminal images can be deleted.
    pub fn insert_cover(&mut self, id: String, cover: Cover) -> Vec<KittyCover> {
        let mut dropped = Vec::new();
        let added = cover.bytes();
        match self.entries.insert(id.clone(), CoverState::Ready(cover)) {
            Some(CoverState::Ready(old)) => {
                self.bytes = self.bytes.saturating_sub(old.bytes());
                if let Cover::Kitty(cover) = old {
                    dropped.push(cover);
                }
            }
            Some(_) => {}
            None => self.order.push_back(id),
        }
        self.bytes += added;
        dropped.extend(self.evict());
        dropped
    }

    fn drop_bytes(&mut self, state: &CoverState) {
        if let CoverState::Ready(cover) = state {
            self.bytes = self.bytes.saturating_sub(cover.bytes());
        }
    }

    fn evict(&mut self) -> Vec<KittyCover> {
        let mut dropped = Vec::new();
        while (self.entries.len() > self.capacity || self.bytes > self.max_bytes)
            && self.entries.len() > 1
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            // A request in flight may still land for an evicted id; keeping
            // the old order entry would then fail to evict it next time.
            let Some(state) = self.entries.remove(&oldest) else {
                continue;
            };
            if let CoverState::Ready(cover) = state {
                self.bytes = self.bytes.saturating_sub(cover.bytes());
                if let Cover::Kitty(cover) = cover {
                    dropped.push(cover);
                }
            }
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn cover(red: u8) -> RgbaImage {
        RgbaImage::from_pixel(2, 2, Rgba([red, 0, 0, 255]))
    }

    fn kitty(id: u32, bytes: usize) -> Cover {
        Cover::Kitty(KittyCover {
            png: Arc::new(vec![0; bytes]),
            id,
        })
    }

    #[test]
    fn ready_covers_are_returned_and_loading_ones_are_not() {
        let mut cache = CoverCache::new(4, 1 << 20);
        cache.mark_loading("a".into());
        assert!(cache.is_known("a"));
        assert!(cache.cover("a").is_none());

        cache.insert_ready("a".into(), cover(7));
        match cache.cover("a") {
            Some(Cover::Blocks(image)) => assert_eq!(image.get_pixel(0, 0)[0], 7),
            _ => panic!("expected a block cover"),
        }
    }

    #[test]
    fn oldest_covers_are_evicted_at_the_capacity() {
        let mut cache = CoverCache::new(2, 1 << 20);
        cache.insert_ready("a".into(), cover(1));
        cache.insert_ready("b".into(), cover(2));
        cache.insert_ready("c".into(), cover(3));

        assert!(!cache.is_known("a"), "oldest entry should be gone");
        assert!(cache.is_known("b"));
        assert!(cache.is_known("c"));
    }

    #[test]
    fn failed_covers_stay_known_so_they_are_not_refetched() {
        let mut cache = CoverCache::new(2, 1 << 20);
        cache.mark_failed("bad".into());
        assert!(cache.is_known("bad"));
        assert!(cache.cover("bad").is_none());
    }

    #[test]
    fn the_byte_budget_evicts_before_the_entry_cap() {
        let mut cache = CoverCache::new(100, 1_000);
        for (n, id) in ["a", "b", "c", "d"].iter().enumerate() {
            cache.insert_cover((*id).into(), kitty(n as u32, 400));
        }
        // 2 covers is 800 bytes; the third would be 1200, so only the two
        // newest survive even though the entry cap is far away.
        assert!(!cache.is_known("a"));
        assert!(!cache.is_known("b"));
        assert!(cache.is_known("c"));
        assert!(cache.is_known("d"));
    }

    #[test]
    fn the_last_cover_is_kept_even_when_it_exceeds_the_budget() {
        let mut cache = CoverCache::new(100, 100);
        cache.insert_cover("big".into(), kitty(1, 10_000));
        assert!(cache.is_known("big"));
        assert_eq!(cache.bytes, 10_000);
    }

    #[test]
    fn evicted_kitty_covers_are_reported_for_terminal_cleanup() {
        let mut cache = CoverCache::new(100, 1_000);
        let first = cache.insert_cover("a".into(), kitty(7, 600));
        assert!(first.is_empty());
        let dropped = cache.insert_cover("b".into(), kitty(8, 600));
        assert_eq!(
            dropped.iter().map(|cover| cover.id).collect::<Vec<_>>(),
            [7]
        );
        // Block covers never carry a terminal image.
        assert!(cache.insert_ready("c".into(), cover(1)).is_empty());
    }

    #[test]
    fn replacing_a_cover_frees_the_old_terminal_image() {
        let mut cache = CoverCache::new(10, 1 << 20);
        cache.insert_cover("a".into(), kitty(11, 100));
        let dropped = cache.insert_cover("a".into(), kitty(12, 200));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].id, 11);
        match cache.cover("a") {
            Some(Cover::Kitty(cover)) => assert_eq!(cover.id, 12),
            _ => panic!("expected a kitty cover"),
        }
        assert_eq!(cache.bytes, 200);
    }

    #[test]
    fn failed_and_loading_states_do_not_count_towards_the_budget() {
        let mut cache = CoverCache::new(10, 1 << 20);
        cache.insert_cover("a".into(), kitty(1, 500));
        cache.mark_loading("b".into());
        cache.mark_failed("c".into());
        assert_eq!(cache.bytes, 500);
    }
}
