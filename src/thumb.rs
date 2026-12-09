//! Feed-card cover fetching, caching, and decoding.
//!
//! Terminals that cannot show inline pictures draw cards with unicode
//! quadrant blocks: every cover is decoded once into the exact pixel canvas
//! used on screen (2×2 pixels per cell), a few kilobytes per card. Terminals
//! speaking the Kitty graphics protocol get a real high-resolution picture
//! instead, encoded once as a 640×366 PNG and cached on disk separately from
//! the small block canvas. Both paths share the download chain, so a cover
//! that only exists as a 320×180 still degrades gracefully.

use anyhow::{bail, Context, Result};
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{DynamicImage, ImageEncoder, RgbaImage};
use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

/// Art box of one card, in terminal cells.
pub const CARD_ART_COLS: u16 = 24;
pub const CARD_ART_ROWS: u16 = 7;

/// Quadrant blocks split a cell 2×2, so the canvas is twice the cell box.
const CARD_PX_WIDTH: u32 = CARD_ART_COLS as u32 * 2;
const CARD_PX_HEIGHT: u32 = CARD_ART_ROWS as u32 * 2;

/// The card's *visual* aspect: cells are roughly 1:2, so the cell box is
/// about 1.7:1 on screen. Covers are cropped to this before the canvas
/// stretch.
pub(crate) const CARD_ASPECT: f64 = CARD_ART_COLS as f64 / (CARD_ART_ROWS as f64 * 2.0);

/// Kitty covers are encoded at twice the cell box's pixel density. That is
/// sharp on a HiDPI display while staying around 400 KB per PNG, so a few
/// dozen covers fit in the cache's byte budget. The height follows the card
/// aspect, so the picture is never squashed into the cell box.
const HD_PX_WIDTH: u32 = 640;
const HD_PX_HEIGHT: u32 = HD_PX_WIDTH * (CARD_ART_ROWS as u32 * 2) / CARD_ART_COLS as u32;

/// YouTube's `hq720` variant is 1280×720. Anything narrower than this is a
/// placeholder (or a genuinely tiny still), so the next candidate is tried.
const MIN_HD_SOURCE_WIDTH: u32 = 200;

/// Thumbnail cache files (one per video) stay bounded too — beyond this
/// count the oldest images are dropped on each write.
const MAX_THUMB_CACHE_FILES: usize = 200;

/// HD PNGs are much larger than the block canvases, so keep fewer of them.
const MAX_HD_CACHE_FILES: usize = 120;

/// A decoded cover, ready for the caller to wrap in a cache entry.
#[derive(Debug)]
pub enum CardImage {
    Blocks(RgbaImage),
    /// Encoded PNG for the terminal's inline image.
    Kitty(Arc<Vec<u8>>),
}

/// Load a card cover from the on-disk cache, downloading and decoding it on a
/// cache miss. Block covers are already sized for the quadrant canvas; Kitty
/// covers are a card-sized PNG.
pub async fn load_card(
    url: &str,
    cache_path: &Path,
    kitty_path: &Path,
    kitty: bool,
) -> Result<CardImage> {
    if kitty {
        // A blank card is worse than a block-art one: when the high-resolution
        // PNG cannot be built (a tiny still, a failed variant) fall back to
        // the same quadrant canvas other terminals use.
        return match load_hd(url, kitty_path).await {
            Ok(png) => Ok(CardImage::Kitty(png)),
            Err(_) => load_blocks(url, cache_path).await.map(CardImage::Blocks),
        };
    }
    load_blocks(url, cache_path).await.map(CardImage::Blocks)
}

async fn load_blocks(url: &str, cache_path: &Path) -> Result<RgbaImage> {
    let bytes = match tokio::fs::read(cache_path).await {
        Ok(bytes) => bytes,
        Err(_) => {
            let small = card_url(url);
            let bytes = match download(small.as_ref()).await {
                Ok(bytes) => bytes,
                // A missing mqdefault still has the larger still yt-dlp gave
                // us, so a card is never blank for want of one variant.
                Err(_) if small.as_ref() != url => download(url).await?,
                Err(error) => return Err(error),
            };
            write_cache(cache_path, &bytes, MAX_THUMB_CACHE_FILES).await;
            bytes
        }
    };

    tokio::task::spawn_blocking(move || {
        image::load_from_memory(&bytes)
            .map(block_canvas)
            .context("could not decode thumbnail")
    })
    .await
    .context("thumbnail decoding task failed")?
}

async fn load_hd(url: &str, cache_path: &Path) -> Result<Arc<Vec<u8>>> {
    if let Ok(bytes) = tokio::fs::read(cache_path).await {
        if !bytes.is_empty() {
            return Ok(Arc::new(bytes));
        }
    }

    let candidates = hd_urls(url);
    let mut last_error = None;
    for candidate in &candidates {
        let bytes = match download(candidate.as_ref()).await {
            Ok(bytes) => bytes,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let built = tokio::task::spawn_blocking(move || build_hd_png(&bytes))
            .await
            .context("HD cover encoding task failed")?;
        match built {
            Ok(png) => {
                write_cache(cache_path, &png, MAX_HD_CACHE_FILES).await;
                return Ok(Arc::new(png));
            }
            Err(error) => last_error = Some(error),
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no cover candidates for {url}")))
}

async fn write_cache(path: &Path, bytes: &[u8], keep: usize) {
    if let Some(parent) = path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let _ = tokio::fs::write(path, bytes).await;
    if let Some(parent) = path.parent() {
        crate::util::prune_cache_dir(parent, keep);
    }
}

/// Build the card-sized PNG the terminal will show. Sources are cropped to
/// the card's visual aspect and resized with a high-quality filter; tiny
/// placeholders are rejected so the caller can try another variant.
fn build_hd_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let image = image::load_from_memory(bytes).context("could not decode thumbnail")?;
    if image.width() < MIN_HD_SOURCE_WIDTH {
        bail!("cover is only {}px wide", image.width());
    }
    let canvas = hd_canvas(image);
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, PngFilter::Adaptive)
        .write_image(
            canvas.as_raw(),
            canvas.width(),
            canvas.height(),
            image::ExtendedColorType::Rgba8,
        )
        .context("could not encode HD cover")?;
    Ok(png)
}

/// Ask YouTube for its small 16:9 still instead of the 1280×720 one yt-dlp
/// reports. Cards are only a couple of dozen cells wide, so the extra pixels
/// would only be decoded and thrown away. Signed `i.ytimg.com` URLs keep their path token
/// in the signature, so the unsigned `mqdefault.jpg` form is used instead.
fn card_url(url: &str) -> Cow<'_, str> {
    match ytimg_id(url) {
        Some(id) => Cow::Owned(format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")),
        None => Cow::Borrowed(url),
    }
}

/// The stills to try for a Kitty cover, best first: the sharp `hq720` frame,
/// the small still that almost always exists, then whatever URL yt-dlp gave
/// us (which may be signed and cannot be rewritten). Candidates are deduped
/// while keeping their order.
fn hd_urls(url: &str) -> Vec<Cow<'_, str>> {
    let mut candidates: Vec<Cow<'_, str>> = Vec::new();
    if let Some(id) = ytimg_id(url) {
        candidates.push(Cow::Owned(format!("https://i.ytimg.com/vi/{id}/hq720.jpg")));
        candidates.push(Cow::Owned(format!(
            "https://i.ytimg.com/vi/{id}/mqdefault.jpg"
        )));
    }
    candidates.push(Cow::Borrowed(url));
    let mut unique: Vec<Cow<'_, str>> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !unique.iter().any(|seen| seen == &candidate) {
            unique.push(candidate);
        }
    }
    unique
}

/// The video id of an unsigned YouTube still URL, if this is one.
fn ytimg_id(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://i.ytimg.com/vi/")?;
    let (id, _) = rest.split_once('/')?;
    (!id.is_empty()).then_some(id)
}

/// Centre-crop to the card's visual aspect, then scale onto the block canvas.
/// The canvas is twice as wide as the picture looks, because quadrant blocks
/// map two canvas pixels into each (roughly 1:2) cell axis.
fn block_canvas(image: DynamicImage) -> RgbaImage {
    let cropped = centre_crop(image, CARD_ASPECT);
    if cropped.width() == 0 || cropped.height() == 0 {
        return cropped.into_rgba8();
    }
    cropped
        .resize_exact(
            CARD_PX_WIDTH,
            CARD_PX_HEIGHT,
            image::imageops::FilterType::Triangle,
        )
        .into_rgba8()
}

fn hd_canvas(image: DynamicImage) -> RgbaImage {
    let cropped = centre_crop(image, CARD_ASPECT);
    if cropped.width() == 0 || cropped.height() == 0 {
        return cropped.into_rgba8();
    }
    cropped
        .resize_exact(
            HD_PX_WIDTH,
            HD_PX_HEIGHT,
            image::imageops::FilterType::Lanczos3,
        )
        .into_rgba8()
}

/// Centre-crop to `aspect`, returning the picture untouched when it is empty
/// or degenerate.
fn centre_crop(image: DynamicImage, aspect: f64) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return image;
    }
    let current = f64::from(width) / f64::from(height);
    let (crop_width, crop_height) = if current > aspect {
        let w = (f64::from(height) * aspect).round() as u32;
        (w.clamp(1, width), height)
    } else {
        let h = (f64::from(width) / aspect).round() as u32;
        (width, h.clamp(1, height))
    };
    let x = (width - crop_width) / 2;
    let y = (height - crop_height) / 2;
    image.crop_imm(x, y, crop_width, crop_height)
}

/// One HTTP client for every cover. The first download builds it, later ones
/// reuse its connection pool — no new socket, TLS session, or pool per image.
fn http_client() -> Result<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::Client::builder()
        .user_agent(concat!("utui/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("could not build HTTP client")?;
    Ok(CLIENT.get_or_init(|| built))
}

async fn download(url: &str) -> Result<Vec<u8>> {
    let client = http_client()?;
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("could not fetch thumbnail {url}"))?
        .error_for_status()
        .with_context(|| format!("thumbnail request failed for {url}"))?;
    let bytes = response
        .bytes()
        .await
        .context("could not read thumbnail body")?;
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn image(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
            width,
            height,
            Rgba([20u8, 40, 60, 255]),
        ))
    }

    #[test]
    fn block_canvas_scales_every_source_to_the_card_canvas() {
        for (width, height) in [(1280u32, 720u32), (480, 360), (320, 180), (640, 480)] {
            let out = block_canvas(image(width, height));
            assert_eq!(out.width(), CARD_PX_WIDTH, "width for {width}x{height}");
            assert_eq!(out.height(), CARD_PX_HEIGHT, "height for {width}x{height}");
        }
    }

    #[test]
    fn block_canvas_leaves_degenerate_images_alone() {
        let out = block_canvas(image(0, 0));
        assert_eq!(out.width(), 0);
        assert_eq!(out.height(), 0);
    }

    #[test]
    fn hd_canvas_keeps_the_card_aspect_at_high_resolution() {
        let out = hd_canvas(image(1280, 720));
        assert_eq!((out.width(), out.height()), (HD_PX_WIDTH, HD_PX_HEIGHT));
        let aspect = f64::from(out.width()) / f64::from(out.height());
        assert!((aspect - CARD_ASPECT).abs() < 0.01, "{aspect}");
    }

    #[test]
    fn hd_sources_are_cropped_to_the_card_not_squashed() {
        // A square source must lose its top and bottom, not stretch.
        let out = hd_canvas(image(1000, 1000));
        assert_eq!((out.width(), out.height()), (HD_PX_WIDTH, HD_PX_HEIGHT));
    }

    #[test]
    fn youtube_thumbnails_use_the_small_still() {
        assert_eq!(
            card_url("https://i.ytimg.com/vi/abc_DEF-1/hq720.jpg?sqp=sig&rs=more"),
            "https://i.ytimg.com/vi/abc_DEF-1/mqdefault.jpg"
        );
        // Other hosts, and URLs without a video id, are left untouched.
        assert_eq!(
            card_url("https://example.com/thumb.jpg"),
            "https://example.com/thumb.jpg"
        );
        assert_eq!(
            card_url("https://i.ytimg.com/vi/"),
            "https://i.ytimg.com/vi/"
        );
    }

    #[test]
    fn hd_candidates_try_the_sharp_still_before_the_small_one() {
        let urls: Vec<String> = hd_urls("https://i.ytimg.com/vi/abc/hq720.jpg?sqp=sig")
            .into_iter()
            .map(Cow::into_owned)
            .collect();
        assert_eq!(
            urls,
            [
                "https://i.ytimg.com/vi/abc/hq720.jpg",
                "https://i.ytimg.com/vi/abc/mqdefault.jpg",
                "https://i.ytimg.com/vi/abc/hq720.jpg?sqp=sig",
            ]
        );
    }

    #[test]
    fn hd_candidates_keep_signed_urls_and_dedup_the_rest() {
        let urls: Vec<String> = hd_urls("https://i.ytimg.com/vi/abc/hq720.jpg")
            .into_iter()
            .map(Cow::into_owned)
            .collect();
        assert_eq!(
            urls,
            [
                "https://i.ytimg.com/vi/abc/hq720.jpg",
                "https://i.ytimg.com/vi/abc/mqdefault.jpg",
            ]
        );
        assert_eq!(
            hd_urls("https://example.com/a.jpg")
                .into_iter()
                .map(Cow::into_owned)
                .collect::<Vec<_>>(),
            ["https://example.com/a.jpg"]
        );
    }

    #[test]
    fn tiny_placeholders_are_rejected_in_favour_of_the_next_candidate() {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[200u8; 120 * 90 * 4],
                120,
                90,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        assert!(build_hd_png(&png).is_err());

        let mut big = Vec::new();
        PngEncoder::new(&mut big)
            .write_image(
                &[200u8; 320 * 180 * 4],
                320,
                180,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let built = build_hd_png(&big).unwrap();
        let decoded = image::load_from_memory(&built).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (HD_PX_WIDTH, HD_PX_HEIGHT)
        );
    }
}
