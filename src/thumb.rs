//! Feed-card cover fetching, caching, and decoding.
//!
//! Cards are drawn with unicode quadrant blocks, so every cover is decoded
//! once into the exact pixel canvas used on screen: 2×2 pixels per terminal
//! cell. That is a few kilobytes per card, which keeps a full page of
//! thumbnails cheap. The same small canvas works in every terminal, with no
//! image protocol to negotiate.

use anyhow::{Context, Result};
use image::RgbaImage;
use std::borrow::Cow;
use std::path::Path;

/// Art box of one card, in terminal cells.
pub const CARD_ART_COLS: u16 = 28;
pub const CARD_ART_ROWS: u16 = 8;

/// Quadrant blocks split a cell 2×2, so the canvas is twice the cell box.
const CARD_PX_WIDTH: u32 = CARD_ART_COLS as u32 * 2;
const CARD_PX_HEIGHT: u32 = CARD_ART_ROWS as u32 * 2;

/// The card's *visual* aspect: cells are roughly 1:2, so a 28×8 cell box is
/// 1.75:1 on screen. Covers are cropped to this before the canvas stretch.
const CARD_ASPECT: f64 = CARD_ART_COLS as f64 / (CARD_ART_ROWS as f64 * 2.0);

/// Thumbnail cache files (one per video) stay bounded too — beyond this
/// count the oldest images are dropped on each write.
const MAX_THUMB_CACHE_FILES: usize = 200;

/// Load a card cover from the on-disk cache, downloading and decoding it on a
/// cache miss. The result is already sized for the block-art canvas.
pub async fn load_card(url: &str, cache_path: &Path) -> Result<RgbaImage> {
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
            if let Some(parent) = cache_path.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let _ = tokio::fs::write(cache_path, &bytes).await;
            if let Some(parent) = cache_path.parent() {
                crate::util::prune_cache_dir(parent, MAX_THUMB_CACHE_FILES);
            }
            bytes
        }
    };

    tokio::task::spawn_blocking(move || {
        image::load_from_memory(&bytes)
            .map(normalize)
            .context("could not decode thumbnail")
    })
    .await
    .context("thumbnail decoding task failed")?
}

/// Ask YouTube for its small 16:9 still instead of the 1280×720 one yt-dlp
/// reports. Cards are 28 cells wide, so the extra pixels would only be
/// decoded and thrown away. Signed `i.ytimg.com` URLs keep their path token
/// in the signature, so the unsigned `mqdefault.jpg` form is used instead.
fn card_url(url: &str) -> Cow<'_, str> {
    let Some(rest) = url.strip_prefix("https://i.ytimg.com/vi/") else {
        return Cow::Borrowed(url);
    };
    let Some((id, _)) = rest.split_once('/') else {
        return Cow::Borrowed(url);
    };
    if id.is_empty() {
        return Cow::Borrowed(url);
    }
    Cow::Owned(format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"))
}

/// Centre-crop to the card's visual aspect, then scale onto the block canvas.
/// The canvas is twice as wide as the picture looks, because quadrant blocks
/// map two canvas pixels into each (roughly 1:2) cell axis.
fn normalize(image: image::DynamicImage) -> RgbaImage {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return image.into_rgba8();
    }
    let current = f64::from(width) / f64::from(height);
    let (crop_width, crop_height) = if current > CARD_ASPECT {
        let w = (f64::from(height) * CARD_ASPECT).round() as u32;
        (w.clamp(1, width), height)
    } else {
        let h = (f64::from(width) / CARD_ASPECT).round() as u32;
        (width, h.clamp(1, height))
    };
    let x = (width - crop_width) / 2;
    let y = (height - crop_height) / 2;
    image
        .crop_imm(x, y, crop_width, crop_height)
        .resize_exact(
            CARD_PX_WIDTH,
            CARD_PX_HEIGHT,
            image::imageops::FilterType::Triangle,
        )
        .into_rgba8()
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

    fn image(width: u32, height: u32) -> image::DynamicImage {
        image::DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
            width,
            height,
            Rgba([20u8, 40, 60, 255]),
        ))
    }

    #[test]
    fn normalize_scales_every_source_to_the_card_canvas() {
        for (width, height) in [(1280u32, 720u32), (480, 360), (320, 180), (640, 480)] {
            let out = normalize(image(width, height));
            assert_eq!(out.width(), CARD_PX_WIDTH, "width for {width}x{height}");
            assert_eq!(out.height(), CARD_PX_HEIGHT, "height for {width}x{height}");
        }
    }

    #[test]
    fn normalize_leaves_degenerate_images_alone() {
        let out = normalize(image(0, 0));
        assert_eq!(out.width(), 0);
        assert_eq!(out.height(), 0);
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
}
