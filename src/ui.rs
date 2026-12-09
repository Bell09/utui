use crate::app::{
    visible_home_items, App, FeedKind, HomeItem, Overlay, ToastKind, View, QUALITIES,
};
use crate::covers::Cover;
use crate::theme::Theme;
use crate::thumb::{CARD_ART_COLS, CARD_ART_ROWS};
use crate::util::{format_duration, format_views, truncate};
use crate::yt::{self, Video};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap};
use ratatui::Frame;
use std::time::Instant;

/// The decorative underline motif under the search input.
const TOP_RULE: &str =
    ".▷'────°,───────｡“─────────────˚｡────────────˳◜───────────｡`──────────°,──────────,'─────────`,────────.`───────',──────⸝'─────`.────.ᐣ───ᐟ.──.ᐟ─~";

/// Decorative rule provided by the user, rendered flipped (reversed)
/// just above the keybind guide.
const BOTTOM_RULE: &str =
    "°·────────°,───────────｡“───────────────˚｡──────────────˳◜─────────────｡`────────────°,────────────,'───────────`,──────────.`─────────',────────⸝'───────`.──────.ᐣ─────ᐟ.────.ᐟ───.'──'.─~";

/// Reverse a string character by character for the flipped bottom rule.
fn flip_rule(s: &str) -> String {
    s.chars().rev().collect()
}

pub fn draw(frame: &mut Frame, app: &mut App, now: Instant) {
    let area = frame.area();
    // Covers shown as real terminal images float above the cells ratatui
    // draws. Every frame declares which placements it wants; anything else is
    // removed when the frame ends.
    app.kitty_covers.begin_frame((area.width, area.height));
    // No background paint: the terminal's own surface (transparency,
    // blur, wallpaper) shows through everywhere.
    let layout = Layout::vertical([
        Constraint::Length(1), // search prompt
        Constraint::Length(1), // decorative rule
        Constraint::Min(0),    // list + preview (feed bar menu on top row)
        Constraint::Length(1), // flipped decorative rule
        Constraint::Length(1), // status message (left) + keybind guide (right)
    ])
    .split(area);

    draw_search(frame, layout[0], app);
    draw_rule(frame, layout[1], &app.theme);
    match app.view {
        View::Home => draw_home(frame, layout[2], app, now),
        View::Browse => draw_browse(frame, layout[2], app, now),
    }
    draw_bottom_rule(frame, layout[3], app);
    draw_status(frame, layout[4], app, now);

    if let Some(overlay) = &app.overlay {
        draw_overlay(frame, area, app, overlay);
    }

    // Remove placements the frame no longer wants (an overlay hides the grid,
    // the page scrolled, a cover left the cache). This only writes commands.
    app.kitty_covers.finish_frame();
}

fn draw_home(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    let sections = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);

    draw_home_menu(frame, sections[0], app);
    draw_feed_content(frame, sections[1], app, now);
}

/// The marks between the bar entries, echoing the decorative rules:
/// "f Feeds ,' w Watch Later `. l Liked videos ,` s Saved videos `, h History".
const BAR_MARKS: [&str; 4] = [",'", "`.", ",`", "`,"];

/// One compact line of feed shortcuts; each letter wears its own pywal
/// palette colour (colors 1-5), and the selected entry is also bold.
fn draw_home_menu(frame: &mut Frame, area: Rect, app: &mut App) {
    if area.height == 0 || area.width < 20 {
        return;
    }

    let items: Vec<&HomeItem> = visible_home_items().collect();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            let mark = BAR_MARKS[(index - 1) % BAR_MARKS.len()];
            spans.push(Span::styled(
                format!(" {mark} "),
                Style::default().fg(app.theme.muted),
            ));
        }
        let selected = index == app.home_index;
        // f/w/l/s/h keep their own palette colours even when selected; the
        // bold modifier and the title colour carry the selection instead.
        let mut key_style =
            Style::default().fg(app.theme.bar_keys[index % app.theme.bar_keys.len()]);
        if selected {
            key_style = key_style.add_modifier(Modifier::BOLD);
        }
        let title_style = if selected {
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.theme.text)
        };
        // The bar shows the letter that jumps to each feed on this view.
        // The letter carries the space ("f Feeds") and the separator owns
        // the padding, so each mark sits in one space on both sides.
        spans.push(Span::styled(item.key.to_string(), key_style));
        spans.push(Span::styled(format!(" {}", item.title), title_style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Left),
        area,
    );
}

fn draw_browse(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    draw_feed_content(frame, area, app, now);
}

/// Cards per row the grid aims for. Wide terminals show all of them; narrow
/// ones fit fewer rather than squeezing a card illegibly small.
const GRID_COLUMNS: usize = 8;
/// Smallest slot worth drawing a card in, art plus gap.
const MIN_CARD_SLOT: u16 = 16;
/// Empty columns between two cards' art. Kept small: with a fixed number
/// of cards per row this is the only knob that makes the art itself bigger.
const CARD_GAP_X: u16 = 2;
/// Blank rows between a card's meta row and the next row of art.
const CARD_GAP_Y: u16 = 2;
/// Breathing room between the feed banner (or decorative rule) and the grid.
const GRID_PAD_TOP: u16 = 1;

/// Where every card of one frame goes. The art box is derived from the
/// terminal width so the grid always fits its column count, while the cached
/// cover canvas keeps its fixed high-resolution aspect.
#[derive(Debug, Clone, Copy)]
struct CardGrid {
    columns: usize,
    /// Columns from one card's left edge to the next.
    slot: u16,
    /// Art box of one card, in cells.
    art_cols: u16,
    art_rows: u16,
    /// Rows from one card row's top to the next.
    row_stride: u16,
    /// Left edge of the first card.
    x: u16,
}

fn card_grid(area: Rect) -> CardGrid {
    let columns = usize::from((area.width / MIN_CARD_SLOT).clamp(1, GRID_COLUMNS as u16));
    let slot = area.width / columns as u16;
    let art_cols = slot.saturating_sub(CARD_GAP_X).max(4);
    // Keep the card's on-screen aspect (a cell is about twice as tall as it
    // is wide) while rounding the art to whole rows.
    let art_rows = ((u32::from(art_cols) * u32::from(CARD_ART_ROWS) + u32::from(CARD_ART_COLS) / 2)
        / u32::from(CARD_ART_COLS))
    .max(2) as u16;
    CardGrid {
        columns,
        slot,
        art_cols,
        art_rows,
        row_stride: art_rows + 2 + CARD_GAP_Y,
        // Centre the grid on the cards themselves: the last card in a row
        // needs no gap after it, and counting that trailing gap would make
        // the right edge look wider than the left.
        x: area.x + (area.width - (columns as u16 * slot).saturating_sub(CARD_GAP_X)) / 2,
    }
}

fn draw_feed_content(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    draw_cards(frame, area, app, now);
}

/// A one-row banner for paged feeds and the play queue, naming the window or
/// the keys that edit the queue. Returns the area left for the cards.
fn feed_banner(frame: &mut Frame, area: Rect, app: &App) -> Rect {
    if app.feed_page > 1 {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let banner = Line::from(vec![
            Span::styled(" page ", Style::default().fg(app.theme.muted)),
            Span::styled(
                app.feed_page.to_string(),
                Style::default()
                    .fg(app.theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  n next · p prev", Style::default().fg(app.theme.muted)),
        ]);
        frame.render_widget(Paragraph::new(banner), rows[0]);
        rows[1]
    } else if app.feed.kind == FeedKind::Queue {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let banner = Line::from(vec![
            Span::styled(" queue ", Style::default().fg(app.theme.muted)),
            Span::styled("J/K", Style::default().fg(app.theme.accent)),
            Span::styled(" move  ", Style::default().fg(app.theme.muted)),
            Span::styled("d", Style::default().fg(app.theme.accent)),
            Span::styled(" remove  ", Style::default().fg(app.theme.muted)),
            Span::styled("↵", Style::default().fg(app.theme.accent)),
            Span::styled(" play from here", Style::default().fg(app.theme.muted)),
        ]);
        frame.render_widget(Paragraph::new(banner), rows[0]);
        rows[1]
    } else {
        area
    }
}

/// Render the feed as a grid of thumbnail cards: a small cover, the title
/// underneath, and a number/duration/views meta row. The viewport follows the
/// selection, so `j`/`k` scroll the grid one card at a time.
fn draw_cards(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    // The page/queue banner stays visible while its items load, so a paging
    // fetch does not look like a plain empty screen.
    let area = feed_banner(frame, area, app);
    if app.feed.items.is_empty() {
        draw_empty(frame, area, app, now);
        return;
    }
    // A blank row above the grid keeps the first row of art off the banner.
    let area = Rect {
        y: area.y.saturating_add(GRID_PAD_TOP),
        height: area.height.saturating_sub(GRID_PAD_TOP),
        ..area
    };

    let grid = card_grid(area);
    // Vertical movement steps a whole row, so the key map needs the width of
    // the grid the user is looking at.
    app.grid_columns = grid.columns;
    let total_rows = app.feed.items.len().div_ceil(grid.columns);
    let visible_rows = usize::from((area.height / grid.row_stride).max(1));
    let selected = app
        .table_state
        .selected()
        .unwrap_or(0)
        .min(app.feed.items.len() - 1);
    let selected_row = selected / grid.columns;
    // Keep the selected card roughly centered, clamped to the ends, without
    // storing a scroll position that could drift from the selection.
    let first_row = selected_row
        .saturating_sub(visible_rows / 2)
        .min(total_rows.saturating_sub(visible_rows));

    let page_offset = app.feed_page.saturating_sub(1) * app.config.results;
    let show_views = !app.feed_hides_view_counts();
    // An overlay sits over the grid; hiding the pictures keeps them out of the
    // panel's way, and `finish_frame` removes them.
    let show_art = app.overlay.is_none();
    let mut wanted: Vec<usize> = Vec::new();
    // Placements are queued after the immutable walk, because `want` needs
    // the placer mutably while the cards are borrowed from `app`.
    let mut kitty: Vec<(u32, std::sync::Arc<Vec<u8>>, u16, u16)> = Vec::new();

    {
        let view = &*app;
        for row in first_row..total_rows {
            let y = area.y + ((row - first_row) * usize::from(grid.row_stride)) as u16;
            if y >= area.bottom() {
                break;
            }
            for column in 0..grid.columns {
                let index = row * grid.columns + column;
                if index >= view.feed.items.len() {
                    break;
                }
                let x = grid.x + (column * usize::from(grid.slot)) as u16;
                if x >= area.right() {
                    break;
                }
                let video = &view.feed.items[index];

                // A card on the last visible row may only partly fit; clip
                // every piece to the grid area so nothing is drawn past the
                // terminal buffer.
                let art = Rect::new(x, y, grid.art_cols, grid.art_rows).intersection(area);
                if !art.is_empty() {
                    match view.covers.cover(&video.id) {
                        Some(Cover::Blocks(image)) => draw_cover(frame, art, image),
                        Some(Cover::Kitty(cover)) if view.kitty_art => {
                            // The cells under a real image are kept blank, so
                            // nothing peeks out while it is placed or removed.
                            frame.render_widget(Clear, art);
                            // A partly visible art box would squash the
                            // picture, so wait for the row to scroll fully in.
                            if show_art && art.width == grid.art_cols && art.height == grid.art_rows
                            {
                                kitty.push((cover.id, cover.png.clone(), art.x, art.y));
                            }
                        }
                        Some(Cover::Kitty(_)) => frame.render_widget(Clear, art),
                        None => {
                            let mark = Rect::new(x, y, 1, 1).intersection(area);
                            frame.render_widget(
                                Paragraph::new("▧").style(Style::default().fg(view.theme.muted)),
                                mark,
                            );
                        }
                    }
                }

                let title = Rect::new(x, y + grid.art_rows, grid.art_cols, 1).intersection(area);
                if !title.is_empty() {
                    frame.render_widget(
                        Paragraph::new(card_title(view, video, index == selected, grid.art_cols)),
                        title,
                    );
                }
                let meta = Rect::new(x, y + grid.art_rows + 1, grid.art_cols, 1).intersection(area);
                if !meta.is_empty() {
                    frame.render_widget(
                        Paragraph::new(card_meta(
                            view,
                            video,
                            page_offset + index + 1,
                            show_views,
                            grid.art_cols,
                        )),
                        meta,
                    );
                }
                wanted.push(index);
            }
        }
    }

    for (id, png, x, y) in kitty {
        app.kitty_covers
            .want(id, &png, x, y, grid.art_cols, grid.art_rows);
    }

    // Only cards on screen ask for a cover. New cards are requested as they
    // scroll in; everything already requested keeps loading in the background.
    for index in wanted {
        app.ensure_cover(index);
    }
}

/// The title row under a card's art. The selected card gets the same full-width
/// bar as the old list rows, with the `▌` cursor; the title keeps its own
/// colours otherwise.
fn card_title(app: &App, video: &Video, selected: bool, width: u16) -> Line<'static> {
    let mut room = usize::from(width);
    let mut spans: Vec<Span<'static>> = Vec::new();
    if selected {
        spans.push(Span::raw("▌ "));
        room = room.saturating_sub(2);
    }

    let mut badges: Vec<(&'static str, Color)> = Vec::new();
    if video.is_live() {
        badges.push((" live", app.theme.error));
    }
    if app.store.is_liked(&video.id) {
        badges.push((" ♥", app.theme.error));
    }
    if app.store.is_watch_later(&video.id) {
        badges.push((" »", app.theme.warn));
    }
    if app.store.is_saved(&video.id) {
        badges.push((" ·", app.theme.accent));
    }
    let badge_width: usize = badges.iter().map(|(text, _)| text.chars().count()).sum();

    let title_style = if selected {
        Style::default()
    } else {
        Style::default().fg(app.theme.accent2)
    };
    spans.push(Span::styled(
        truncate(&video.title, room.saturating_sub(badge_width).max(4)),
        title_style,
    ));
    for (text, color) in badges {
        let style = if selected {
            Style::default()
        } else {
            Style::default().fg(color)
        };
        spans.push(Span::styled(text, style));
    }

    let mut line = Line::from(spans);
    if selected {
        let used = line.width();
        if used < usize::from(width) {
            line.spans
                .push(Span::raw(" ".repeat(usize::from(width) - used)));
        }
        line = line.style(
            Style::default()
                .fg(app.theme.selection_fg)
                .bg(app.theme.selection_bg)
                .add_modifier(Modifier::BOLD),
        );
    }
    line
}

/// The small meta row: item number, then duration and views. Numbers continue
/// across pages, so page 2 starts at 51 with a 50-item window. The card is
/// narrow when many fit per row, so each field is added only while it still
/// fits: a clipped "162" without its unit would read as a lie.
fn card_meta(
    app: &App,
    video: &Video,
    number: usize,
    show_views: bool,
    width: u16,
) -> Line<'static> {
    // Duration and views read as one white field ("15:11 ~ 23.5K"); only the
    // number separator stays muted.
    let text = Style::default().fg(Color::White);
    let mut spans = vec![
        Span::styled(number.to_string(), Style::default().fg(Color::White)),
        Span::styled(" · ", Style::default().fg(app.theme.muted)),
    ];
    let room = usize::from(width);
    let mut used: usize = spans.iter().map(Span::width).sum();

    let duration = format_duration(video.duration);
    let duration_width = duration.chars().count();
    if used + duration_width <= room {
        used += duration_width;
        spans.push(Span::styled(duration, text));
    }
    if show_views {
        if let Some(count) = video.view_count {
            let views = format_views(Some(count));
            // " ~ " plus the count itself.
            if used + 3 + views.len() <= room {
                spans.push(Span::styled(" ~ ", Style::default().fg(Color::White)));
                spans.push(Span::styled(views, text));
            }
        }
    }
    Line::from(spans)
}

/// Draw one cover into its cell box: every terminal cell is a 2×2 quadrant,
/// so the picture needs no graphics protocol and works in any terminal.
fn draw_cover(frame: &mut Frame, area: Rect, image: &image::RgbaImage) {
    if area.width == 0 || area.height == 0 || image.width() == 0 || image.height() == 0 {
        return;
    }
    // The cached canvas has a fixed size, but the card's art box follows the
    // terminal width. Map every sampled pixel back into the source so the
    // picture is scaled, never cropped to its top-left corner.
    let (box_w, box_h) = (u32::from(area.width), u32::from(area.height));
    let pixel = |x: u32, y: u32| {
        let sx = (x * image.width() / (box_w * 2)).min(image.width() - 1);
        let sy = (y * image.height() / (box_h * 2)).min(image.height() - 1);
        *image.get_pixel(sx, sy)
    };
    let mut lines = Vec::with_capacity(usize::from(area.height));
    for row in 0..area.height {
        let y = u32::from(row) * 2;
        let mut spans = Vec::with_capacity(usize::from(area.width));
        for column in 0..area.width {
            let x = u32::from(column) * 2;
            spans.push(quadrant_span(&[
                pixel(x, y),
                pixel(x + 1, y),
                pixel(x, y + 1),
                pixel(x + 1, y + 1),
            ]));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), area);
}

/// One quadrant-block cell from its four pixels: pick the most common pixel as
/// the background and draw the rest with the matching block glyph.
fn quadrant_span(pixels: &[image::Rgba<u8>; 4]) -> Span<'static> {
    let color = |pixel: &image::Rgba<u8>| Color::Rgb(pixel[0], pixel[1], pixel[2]);

    let mut counts = [0usize; 4];
    for i in 0..4 {
        for j in 0..4 {
            if pixels[j] == pixels[i] {
                counts[i] += 1;
            }
        }
    }
    let background = (0..4).max_by_key(|&i| counts[i]).unwrap_or(0);
    // At most four entries, so this stays on the stack: the cover grid calls
    // this once per cell on every frame.
    let mut minority = [0usize; 4];
    let mut distinct = 0usize;
    for (i, &pixel) in pixels.iter().enumerate() {
        if pixel != pixels[background] {
            minority[distinct] = i;
            distinct += 1;
        }
    }

    if distinct == 0 {
        return Span::styled(" ", Style::default().bg(color(&pixels[background])));
    }
    if distinct == 3 {
        // One background pixel among three distinct colours: paint it as the
        // foreground against the first minority colour.
        let glyph = ["▘", "▝", "▖", "▗"][background];
        return Span::styled(
            glyph,
            Style::default()
                .fg(color(&pixels[background]))
                .bg(color(&pixels[minority[0]])),
        );
    }
    let glyph = match distinct {
        1 => ["▘", "▝", "▖", "▗"][minority[0]],
        2 => match (minority[0], minority[1]) {
            (0, 1) => "▀",
            (2, 3) => "▄",
            (0, 2) => "▌",
            (1, 3) => "▐",
            (0, 3) => "▚",
            _ => "▞",
        },
        _ => " ",
    };
    Span::styled(
        glyph,
        Style::default()
            .fg(color(&pixels[minority[0]]))
            .bg(color(&pixels[background])),
    )
}

fn draw_empty(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    let message = if app.loading {
        format!("{} {}", app.spinner_frame(now), app.loading_label)
    } else if let Some(notice) = &app.feed.notice {
        notice.clone()
    } else {
        "no results · press / to search".to_string()
    };
    // Long yt-dlp errors are wrapped instead of clipped: an error the user
    // cannot read is no better than no error at all. The estimated line count
    // keeps short states (loading, "no results") on the middle row.
    let width = area.width.saturating_sub(4).clamp(1, 100);
    let estimated = message.chars().count().div_ceil(usize::from(width)) as u16;
    let height = estimated.clamp(1, area.height.clamp(1, 8));
    let rect = centered(area, width, height);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            message,
            Style::default().fg(app.theme.muted),
        )))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true }),
        rect,
    );
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    // Message on the left, keybind guide pinned to the right of the same row.
    let full: Vec<(&str, &str)> = vec![
        ("enter", "play"),
        ("d", "download"),
        ("c", "channel"),
        ("R", "refresh"),
        ("n", "next page"),
        ("p", "prev page"),
        ("esc", "back"),
        ("/", "search"),
        ("?", "help"),
        ("q", "quit"),
    ];
    let compact: Vec<(&str, &str)> = vec![
        ("enter", "play"),
        ("n", "next"),
        ("p", "prev"),
        ("d", "download"),
        ("/", "search"),
        ("q", "quit"),
    ];
    // Leave room for the status message before picking the guide.
    let available = usize::from(area.width).saturating_sub(24);
    let (full_guide, full_width) = guide_line(&full, " · ", &app.theme);
    let (guide, guide_w) = if full_width <= available {
        (full_guide, full_width)
    } else {
        guide_line(&compact, " · ", &app.theme)
    };
    let guide_width = if guide_w < usize::from(area.width) {
        guide_w as u16 + 1
    } else {
        area.width
    };
    let chunks =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(guide_width)]).split(area);

    // Message: live search guidance while the search row is focused,
    // otherwise toast → download → fetch spinner → library counts.
    let left = if let Some(Overlay::Search(input)) = &app.overlay {
        let hint = if crate::app::App::looks_like_url(&input.value) {
            "enter opens this url  ·  esc cancel".to_string()
        } else {
            match yt::parse_search(&input.value).filter {
                Some(filter) => format!("filter :{filter}  ·  enter search  ·  esc cancel"),
                None => "filters  :today  :week  :4k  :hd  :live  :short".to_string(),
            }
        };
        Line::from(Span::styled(
            truncate(&hint, chunks[0].width as usize),
            Style::default().fg(app.theme.muted),
        ))
    } else {
        let (text, color) = if let Some(toast) = app.active_toast(now) {
            let prefix = match toast.kind {
                ToastKind::Info => "· ",
                ToastKind::Success => "✓ ",
                ToastKind::Error => "! ",
            };
            let color = match toast.kind {
                ToastKind::Info => app.theme.muted,
                ToastKind::Success => app.theme.success,
                ToastKind::Error => app.theme.error,
            };
            (format!("{prefix}{}", toast.text), color)
        } else if let Some(download) = &app.download {
            (
                format!("↓ {}%  {}", download.percent, truncate(&download.title, 34)),
                app.theme.warn,
            )
        } else if app.loading {
            // The removed header used to carry the fetch spinner; keep it
            // visible while a feed loads and no toast is up.
            (
                format!(
                    "{} {}",
                    app.spinner_frame(now),
                    truncate(&app.loading_label, 30)
                ),
                app.theme.muted,
            )
        } else {
            (
                format!(
                    "{} saved · {} history",
                    app.store.saved.len(),
                    app.store.history.len()
                ),
                app.theme.muted,
            )
        };
        Line::from(Span::styled(
            truncate(&text, chunks[0].width as usize),
            Style::default().fg(color),
        ))
    };
    frame.render_widget(Paragraph::new(left), chunks[0]);
    frame.render_widget(Paragraph::new(guide).alignment(Alignment::Right), chunks[1]);
}

fn draw_overlay(frame: &mut Frame, area: Rect, app: &App, overlay: &Overlay) {
    match overlay {
        // The search prompt renders in its own row (see draw_search); its
        // live hints take over the status line while it is focused.
        Overlay::Search(_) => {}
        Overlay::Quality { index } => draw_quality(frame, area, app, *index),
        Overlay::Help => draw_help(frame, area, app),
        Overlay::Update(update) => draw_update(frame, area, app, update),
    }
}

/// The daily-release popup: current and latest version, with a link to the
/// release page. Deliberately tiny and styled like the quality picker.
fn draw_update(frame: &mut Frame, area: Rect, app: &App, update: &crate::update::Update) {
    if area.width < 20 || area.height < 4 {
        return;
    }
    let width = area.width.saturating_sub(8).clamp(30, 58).min(area.width);
    let rect = centered(area, width, 3);
    // Clear the whole row band, not just the narrow panel: on a first run the
    // empty-feed hints sit on the same rows and would otherwise show through
    // on either side of the notice.
    let band = Rect::new(area.x, rect.y, area.width, rect.height.min(area.height));
    frame.render_widget(Clear, band);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "update available",
            Style::default().fg(app.theme.muted),
        ))),
        sections[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(update.current.clone(), Style::default().fg(app.theme.muted)),
            Span::styled("  →  ", Style::default().fg(app.theme.muted)),
            Span::styled(
                update.latest.clone(),
                Style::default()
                    .fg(app.theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        sections[1],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "U open release · esc dismiss",
            Style::default().fg(app.theme.muted),
        ))),
        sections[2],
    );
}

/// The `d` quality picker: a centered panel listing the offered qualities;
/// Enter downloads the highlighted one.
fn draw_quality(frame: &mut Frame, area: Rect, app: &App, index: usize) {
    if area.width < 20 || area.height < 4 {
        return;
    }
    let width = (area.width / 4).clamp(22, 34);
    let height = (QUALITIES.len() as u16 + 3).min(area.height.saturating_sub(1));
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(rect);
    let title = app
        .selected_video()
        .map(|video| {
            format!(
                "quality · {}",
                truncate(&video.title, width.saturating_sub(10) as usize)
            )
        })
        .unwrap_or_else(|| "quality".to_string());
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            title,
            Style::default().fg(app.theme.muted),
        ))),
        sections[0],
    );

    let items: Vec<ListItem> = QUALITIES
        .iter()
        .enumerate()
        .map(|(i, &(label, _))| {
            ListItem::new(Line::from(Span::styled(
                label,
                if i == index {
                    Style::default()
                } else {
                    Style::default().fg(app.theme.text)
                },
            )))
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(index));
    let list = List::new(items).highlight_symbol("▌ ").highlight_style(
        Style::default()
            .fg(app.theme.selection_fg)
            .bg(app.theme.selection_bg)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_stateful_widget(list, sections[1], &mut state);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "enter download · esc",
            Style::default().fg(app.theme.muted),
        ))),
        sections[2],
    );
}

/// ytmtui-style decorative rule under the search input: one full copy of the
/// motif (or the row width, whichever is shorter) so ultra-wide terminals
/// keep its intended shape, painted in the same pywal color ytmtui uses for
/// its rule (color6 / accent2).
fn draw_rule(frame: &mut Frame, area: Rect, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let width = usize::from(area.width).min(TOP_RULE.chars().count());
    let rule: String = TOP_RULE.chars().take(width).collect();
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            rule,
            Style::default().fg(theme.accent2),
        ))),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

/// The user-provided decorative rule, flipped (reversed) and rendered flush
/// against the right edge above the status row — no trailing space.
fn draw_bottom_rule(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let flipped = flip_rule(BOTTOM_RULE);
    let chars: Vec<char> = flipped.chars().collect();
    // Keep the rule's tail so its last glyph lands on the screen edge.
    let width = usize::from(area.width).min(chars.len());
    let tail: String = chars[chars.len() - width..].iter().collect();
    let start_x = area
        .x
        .saturating_add(area.width.saturating_sub(width as u16));
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            tail,
            Style::default().fg(app.theme.accent2),
        ))),
        Rect::new(start_x, area.y, width as u16, 1),
    );
}

/// The search prompt is part of the screen, not a popup: it sits in its own
/// top row (ytmtui style). `/` focuses it and the cursor appears; otherwise a
/// muted placeholder shows what it accepts.
fn draw_search(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let input = match &app.overlay {
        Some(Overlay::Search(input)) => Some(input),
        _ => None,
    };
    let prefix = "/ ";
    let mut spans = vec![Span::styled(
        prefix,
        Style::default()
            .fg(app.theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    let row = Rect::new(area.x, area.y, area.width, 1);
    match input {
        Some(input) => {
            spans.push(Span::styled(
                input.value.clone(),
                Style::default().fg(app.theme.text),
            ));
            frame.render_widget(Paragraph::new(Line::from(spans)), row);
            let cursor_x = area
                .x
                .saturating_add(prefix.chars().count() as u16)
                .saturating_add(input.cursor_width() as u16)
                .min(row.right().saturating_sub(1));
            frame.set_cursor_position((cursor_x, row.y));
        }
        None => {
            spans.push(Span::styled(
                "search youtube · filters".to_string(),
                Style::default().fg(app.theme.muted),
            ));
            frame.render_widget(Paragraph::new(Line::from(spans)), row);
        }
    }
}

fn draw_help(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(6).clamp(36, 86).min(area.width);
    let height = area.height.saturating_sub(2).min(34).min(area.height);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);

    let inner = Block::default()
        .padding(Padding::new(2, 2, 0, 0))
        .inner(rect);

    let lines = vec![
        section("global", &app.theme),
        hint_line(&[("/", "search"), ("q", "quit")], &app.theme),
        Line::from(Span::styled(
            "search accepts queries, colon filters, and plain URLs",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("updates", &app.theme),
        Line::from(Span::styled(
            "U opens the release page from the update notice",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "GitHub is checked once a day when update_check = true",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("feeds", &app.theme),
        hint_line(
            &[
                ("f", "feeds"),
                ("w", "watch later"),
                ("l", "liked"),
                ("s", "saved"),
                ("h", "history"),
                ("u", "subscriptions"),
            ],
            &app.theme,
        ),
        Line::from(Span::styled(
            "lowercase bar letters jump to feeds on the home view",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "W L S save the highlighted video: watch later · liked · saved",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("list", &app.theme),
        hint_line(
            &[
                ("j/k", "move"),
                ("n/p", "next/previous page"),
                ("enter/space", "play"),
                ("S", "save/unsave"),
                ("r", "remove saved"),
                ("L", "like/unlike"),
                ("W", "watch later"),
                ("d", "pick quality"),
                ("c", "channel"),
                ("R", "refresh"),
                ("b/esc", "back"),
            ],
            &app.theme,
        ),
        Line::from(""),
        section("filters", &app.theme),
        Line::from(Span::styled(
            filter_names(0, 10),
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            filter_names(10, 21),
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "recall  !1  !2  !3",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("cookies", &app.theme),
        Line::from(Span::styled(
            "set cookies_browser in config.toml for subscriptions,",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "watch later, and liked videos",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("account", &app.theme),
        Line::from(Span::styled(
            "L and W write real likes / Watch Later to your YouTube",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "account when cookies_browser is set (account_sync = true);",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(Span::styled(
            "otherwise they toggle local mirrors only",
            Style::default().fg(app.theme.muted),
        )),
        Line::from(""),
        section("downloads", &app.theme),
        Line::from(Span::styled(
            "download_dir/video and download_dir/audio",
            Style::default().fg(app.theme.muted),
        )),
    ];
    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        inner,
    );
}

fn hint_line(hints: &[(&str, &str)], theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, (key_value, label)) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled("  ", Style::default().fg(theme.muted)));
        }
        spans.push(Span::styled(
            (*key_value).to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.muted),
        ));
    }
    Line::from(spans)
}

/// The right-side key guide: key picked out in the accent bold, label muted,
/// custom separator — returned with its rendered width so the status layout
/// can budget the message next to it.
fn guide_line(hints: &[(&str, &str)], separator: &str, theme: &Theme) -> (Line<'static>, usize) {
    let mut spans = Vec::new();
    let mut width = 0usize;
    for (index, (key_value, label)) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                separator.to_string(),
                Style::default().fg(theme.muted),
            ));
            width += separator.chars().count();
        }
        spans.push(Span::styled(
            (*key_value).to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        width += key_value.chars().count();
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.muted),
        ));
        width += 1 + label.chars().count();
    }
    (Line::from(spans), width)
}

fn section(label: &'static str, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        label,
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ))
}

fn filter_names(start: usize, end: usize) -> String {
    yt::FILTER_HELP
        .iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join("  ")
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Feed, FeedKind};
    use crate::config::{Config, Paths};
    use crate::store::Store;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app() -> App {
        let root = std::env::temp_dir().join(format!("utui-ui-test-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        App::new(paths, Config::default(), Store::default())
    }

    /// Every cell symbol on screen, in reading order.
    fn screen_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn quality_picker_opens_centered() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH  ·  1 RESULTS".into(),
            items: vec![Video {
                id: "abc".into(),
                title: "A video".into(),
                ..Video::default()
            }],
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));
        app.overlay = Some(Overlay::Quality { index: 0 });

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();

        // The "quality ·" title starts on the panel's left edge.
        let mut start = None;
        for y in 0..buffer.area.height {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            if let Some(index) = row.find("quality") {
                start = Some(index);
                break;
            }
        }
        let start = start.expect("quality picker not drawn");

        // The panel is centered, not flush against the right edge: its left
        // edge sits at (width - panel_width) / 2.
        let panel_width = ((buffer.area.width / 4).clamp(22, 34)) as i32;
        let expected = (buffer.area.width as i32 - panel_width) / 2;
        assert_eq!(
            start as i32, expected,
            "picker not centered: starts at {start}, expected {expected}"
        );
    }

    #[test]
    fn update_notice_shows_current_and_latest_versions() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.overlay = Some(Overlay::Update(crate::update::Update {
            current: "0.1.0".into(),
            latest: "0.2.0".into(),
            url: "https://github.com/Bell09/utui/releases".into(),
        }));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("update available"));
        assert!(text.contains("0.1.0"), "current version is shown");
        assert!(text.contains("0.2.0"), "latest version is shown");
        assert!(text.contains("U open release"));
    }

    #[test]
    fn update_notice_covers_first_run_hints_on_its_rows() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed.notice =
            Some("Welcome to Utui — press ? for keys · run `utui setup` for sign-in".into());
        app.overlay = Some(Overlay::Update(crate::update::Update {
            current: "0.1.0".into(),
            latest: "0.2.0".into(),
            url: "https://github.com/Bell09/utui/releases".into(),
        }));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("update available"));
        assert!(
            !text.contains("Welcome to Utui"),
            "the empty-feed hint must not show through the notice"
        );
    }

    #[test]
    fn renders_home_without_panicking() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
    }

    #[test]
    fn home_bar_letters_use_their_palette_colors() {
        let backend = TestBackend::new(150, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        let colors = [
            Color::Rgb(10, 0, 0),
            Color::Rgb(0, 10, 0),
            Color::Rgb(0, 0, 10),
            Color::Rgb(10, 10, 0),
            Color::Rgb(10, 0, 10),
        ];
        app.theme.bar_keys = colors;
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();

        let buffer = terminal.backend().buffer();
        let row: String = (0..buffer.area.width)
            .map(|x| buffer[(x, 2)].symbol())
            .collect();
        for (index, label) in [
            "f Feeds",
            "w Watch Later",
            "l Liked videos",
            "s Saved videos",
            "h History",
        ]
        .into_iter()
        .enumerate()
        {
            let at = row
                .find(label)
                .unwrap_or_else(|| panic!("missing {label} in home bar: {row:?}"));
            assert_eq!(
                buffer[(at as u16, 2)].fg,
                colors[index],
                "wrong color for {label}"
            );
        }
    }

    #[test]
    fn renders_browse_without_panicking() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH · 1 RESULTS".into(),
            items: vec![Video {
                id: "abc".into(),
                title: "A very long video title about Rust and terminals".into(),
                url: "https://www.youtube.com/watch?v=abc".into(),
                channel: "Example channel".into(),
                channel_url: Some("https://www.youtube.com/@example".into()),
                duration: Some(3_661),
                view_count: Some(1_200_000),
                timestamp: Some(1_760_000_000),
                upload_date: None,
                thumbnail: None,
                description: Some("A description".into()),
                live: false,
            }],
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
    }

    #[test]
    fn cards_draw_cover_art_with_the_title() {
        let backend = TestBackend::new(150, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH · 1 RESULTS".into(),
            items: vec![Video {
                id: "abc".into(),
                title: "Thumbnail".into(),
                url: "https://www.youtube.com/watch?v=abc".into(),
                channel: "Example channel".into(),
                channel_url: None,
                duration: Some(600),
                view_count: Some(42),
                timestamp: Some(1_760_000_000),
                upload_date: None,
                thumbnail: Some("https://example.com/thumb.jpg".into()),
                description: None,
                live: false,
            }],
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));

        // Left half red, right half blue, so the card must produce glyphs and
        // not just a solid run of spaces.
        let (canvas_w, canvas_h) = (CARD_ART_COLS * 2, CARD_ART_ROWS * 2);
        let mut image = image::RgbaImage::from_pixel(
            u32::from(canvas_w),
            u32::from(canvas_h),
            image::Rgba([200, 30, 30, 255]),
        );
        for x in u32::from(CARD_ART_COLS)..u32::from(canvas_w) {
            for y in 0..u32::from(canvas_h) {
                image.put_pixel(x, y, image::Rgba([30, 30, 200, 255]));
            }
        }
        app.covers.insert_ready("abc".into(), image);

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();

        let all = screen_text(&terminal);
        assert!(all.contains("Thumbnail"), "{all}");

        // Browse starts its content at the third row (search, rule, cards),
        // after the grid's top padding; the grid is centred horizontally.
        let buffer = terminal.backend().buffer();
        let grid = card_grid(Rect::new(0, 0, 150, 40));
        let art_y = 2 + GRID_PAD_TOP;
        let mut coloured = false;
        for y in art_y..art_y + grid.art_rows {
            for x in grid.x..grid.x + grid.art_cols {
                if buffer[(x, y)].bg == Color::Rgb(200, 30, 30) {
                    coloured = true;
                }
            }
        }
        assert!(coloured, "cover art cells were not painted: {all}");

        // The selected card's title wears the selection bar across the whole
        // art width, with the cursor mark in front.
        let title_y = art_y + grid.art_rows;
        let bar = app.theme.selection_bg;
        for x in grid.x..grid.x + grid.art_cols {
            assert_eq!(
                buffer[(x, title_y)].bg,
                bar,
                "selection bar missing at column {x}: {all}"
            );
        }
    }

    #[test]
    fn kitty_covers_are_sent_as_images_and_leave_no_block_glyphs() {
        let backend = TestBackend::new(150, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.kitty_art = true;
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH · 1 RESULTS".into(),
            items: vec![Video {
                id: "abc".into(),
                title: "Picture".into(),
                duration: Some(600),
                view_count: Some(42),
                thumbnail: Some("https://i.ytimg.com/vi/abc/hq720.jpg".into()),
                ..Video::default()
            }],
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));

        let id = app.kitty_covers.alloc_id();
        app.covers.insert_cover(
            "abc".into(),
            Cover::Kitty(crate::covers::KittyCover {
                png: std::sync::Arc::new(vec![1, 2, 3, 4]),
                id,
            }),
        );

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let sent = String::from_utf8_lossy(app.kitty_covers.output()).to_string();
        assert!(
            sent.contains(&format!("a=T,f=100,i={id},")),
            "cover was not transmitted: {sent}"
        );
        let grid = card_grid(Rect::new(0, 0, 150, 40));
        assert!(
            sent.contains(&format!("c={},r={}", grid.art_cols, grid.art_rows)),
            "wrong cover box: {sent}"
        );

        // The cells under the picture stay blank so no quadrant glyph can
        // peek out around it.
        let all = screen_text(&terminal);
        assert!(all.contains("Picture"), "{all}");
        let buffer = terminal.backend().buffer();
        let grid = card_grid(Rect::new(0, 0, 150, 40));
        let art_y = 2 + GRID_PAD_TOP;
        for y in art_y..art_y + grid.art_rows {
            for x in grid.x..grid.x + grid.art_cols {
                assert_eq!(
                    buffer[(x, y)].symbol(),
                    " ",
                    "block glyph under the picture at ({x}, {y})"
                );
            }
        }

        // A steady frame transfers and places nothing.
        std::mem::take(app.kitty_covers.output());
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        assert!(app.kitty_covers.output().is_empty());
    }

    #[test]
    fn an_overlay_takes_the_cover_pictures_off_screen() {
        let backend = TestBackend::new(150, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.kitty_art = true;
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH · 1 RESULTS".into(),
            items: vec![Video {
                id: "abc".into(),
                title: "A video".into(),
                thumbnail: Some("https://example.com/thumb.jpg".into()),
                ..Video::default()
            }],
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));
        let id = app.kitty_covers.alloc_id();
        app.covers.insert_cover(
            "abc".into(),
            Cover::Kitty(crate::covers::KittyCover {
                png: std::sync::Arc::new(vec![1, 2, 3, 4]),
                id,
            }),
        );
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        assert!(!app.kitty_covers.output().is_empty());

        // Opening the quality picker hides the grid, so the placement is
        // deleted while the image stays cached for when the panel closes.
        std::mem::take(app.kitty_covers.output());
        app.overlay = Some(Overlay::Quality { index: 0 });
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let sent = String::from_utf8_lossy(app.kitty_covers.output()).to_string();
        assert!(sent.contains(&format!("a=d,d=i,i={id}")), "{sent}");
        assert!(!sent.contains("f=100"), "image was re-sent: {sent}");
    }

    #[test]
    fn a_partly_visible_bottom_row_is_clipped_not_panicking() {
        // 150×39 leaves a card grid 35 rows tall: with 11-row cards the
        // fourth row starts at y=35 and runs past the buffer, which used to
        // panic in the Paragraph renderer.
        let backend = TestBackend::new(150, 39);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH · 50 RESULTS".into(),
            items: (0..50)
                .map(|i| Video {
                    id: format!("v{i}"),
                    title: format!("Video {i}"),
                    ..Video::default()
                })
                .collect(),
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        assert!(screen_text(&terminal).contains("Video 0"));
    }

    #[test]
    fn paged_feed_shows_page_banner() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH  ·  50 RESULTS  ·  PAGE 2".into(),
            items: (0..5)
                .map(|i| Video {
                    id: format!("v{i}"),
                    title: format!("Video {i}"),
                    ..Video::default()
                })
                .collect(),
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.feed_page = 2;
        app.table_state.select(Some(0));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains(" page 2"), "banner missing: {all}");

        // Page one carries no banner.
        app.feed_page = 1;
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(!all.contains(" page "), "page 1 must not banner: {all}");
    }

    #[test]
    fn numbering_continues_across_pages() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH  ·  3 RESULTS".into(),
            items: (0..3)
                .map(|i| Video {
                    id: format!("v{i}"),
                    title: format!("Video {i}"),
                    ..Video::default()
                })
                .collect(),
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));

        // Page 1 numbers 1..3 — nothing like 51 is on screen.
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(!all.contains("51"), "page 1 must not show 51: {all}");

        // Page 2 of the same list continues at 51 (offset 50 + index).
        app.feed_page = 2;
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("51"), "page 2 must start at 51: {all}");
        assert!(all.contains("53"), "page 2 ends at 53: {all}");
    }

    #[test]
    fn watch_later_and_liked_feeds_hide_view_counts() {
        // Wide enough that a normal feed's card shows its view count; the
        // hidden-count feeds must drop it even here.
        let backend = TestBackend::new(200, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.feed = Feed {
            title: "Watch Later".into(),
            source: "https://www.youtube.com/playlist?list=WL".into(),
            kind: FeedKind::Playlist,
            subtitle: "WATCH LATER".into(),
            items: vec![Video {
                id: "wl1".into(),
                title: "Watch later".into(),
                view_count: Some(123_456),
                ..Video::default()
            }],
            notice: None,
            auth: true,
            fetched_at: 0,
        };
        app.table_state.select(Some(0));

        // The view count column is hidden here — no "123.5K" on the row.
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        // The card is narrow, so the meta row may clip the count; the
        // visible prefix is what matters.
        assert!(!all.contains("123.5"), "watch later must hide views: {all}");
        assert!(all.contains("Watch later"), "{all}");

        // Liked videos hide it too.
        app.feed.source = "https://www.youtube.com/playlist?list=LL".into();
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(!all.contains("123.5"), "liked must hide views: {all}");

        // A normal feed keeps the column.
        app.feed.source = "https://www.youtube.com/feed/subscriptions".into();
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("123.5"), "other feeds keep views: {all}");
    }

    #[test]
    fn home_bar_shows_letter_keys_not_numbers() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Home;

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("f Feeds"), "{all}");
        assert!(all.contains("w Watch Later"), "{all}");
        assert!(all.contains("l Liked videos"), "{all}");
        assert!(all.contains("s Saved videos"), "{all}");
        assert!(all.contains("h History"), "{all}");
        // The marks between entries echo the decorative rules.
        assert!(
            all.contains(
                "f Feeds ,' w Watch Later `. l Liked videos ,` s Saved videos `, h History"
            ),
            "{all}"
        );
        assert!(!all.contains("1."), "numbers must be gone: {all}");
    }

    #[test]
    fn queue_page_renders_queued_videos_and_keys() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = app();
        app.view = View::Browse;
        app.store.queue = vec![
            Video {
                id: "a".into(),
                title: "First".into(),
                ..Video::default()
            },
            Video {
                id: "b".into(),
                title: "Second".into(),
                ..Video::default()
            },
        ];
        app.show_queue(false);
        app.table_state.select(Some(0));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("First"), "{all}");
        assert!(all.contains("Second"), "{all}");
        // The banner names the keys that edit and play the queue.
        assert!(all.contains("J/K"), "queue banner: {all}");
        assert!(all.contains("play from here"), "queue banner: {all}");

        // The empty queue explains how to fill it instead of a blank list.
        app.store.queue.clear();
        app.show_queue(false);
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("Nothing queued"), "empty notice: {all}");
    }
}
