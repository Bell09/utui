use crate::app::{
    visible_home_items, App, FeedKind, HomeItem, Overlay, ThumbnailState, ToastKind, View,
    QUALITIES,
};
use crate::theme::Theme;
use crate::util::{format_date, format_duration, format_views, relative_time, truncate};
use crate::yt::{self, Video};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Table, Wrap,
};
use ratatui::Frame;
use ratatui_image::StatefulImage;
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

fn draw_feed_content(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    // List plus preview only; chrome lives in the search, feed-bar, and
    // status rows.
    let selected = app.selected_video().cloned();

    if area.width >= 88 {
        let columns = Layout::horizontal([Constraint::Percentage(64), Constraint::Percentage(36)])
            .split(area);
        draw_list(frame, columns[0], app, now);
        if let Some(video) = selected {
            draw_details(frame, columns[1], app, &video);
        }
    } else {
        draw_list(frame, area, app, now);
    }
}

/// Width of the duration/views field, measured from its rendered spans.
fn duration_views_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| span.content.chars().count()).sum()
}

/// "19:56 ~ 964.9K" — duration and view count in one field, with the separator
/// tilde picked out in white. Feeds without view counts, and videos whose count
/// failed to resolve, show the duration alone.
fn duration_views_spans(
    video: &Video,
    with_views: bool,
    text: Style,
    tilde: Style,
) -> Vec<Span<'static>> {
    let duration = format_duration(video.duration);
    match (with_views, video.view_count) {
        (true, Some(_)) => vec![
            Span::styled(duration, text),
            Span::raw(" "),
            Span::styled("~", tilde),
            Span::raw(" "),
            Span::styled(format_views(video.view_count), text),
        ],
        _ => vec![Span::styled(duration, text)],
    }
}

fn draw_list(frame: &mut Frame, area: Rect, app: &mut App, now: Instant) {
    if app.feed.items.is_empty() {
        draw_empty(frame, area, app, now);
        return;
    }

    // A paged feed wears a one-row banner naming the window — which page is
    // open.
    // The play queue wears one naming the keys that edit and play it.
    let area = if app.feed_page > 1 {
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
    };

    // Numbering runs continuously across pages — page 1 ends at 50, page 2
    // starts at 51 — so the number column widens on its own once a window
    // passes 99 or 999.
    let page_offset = app.feed_page.saturating_sub(1) * app.config.results;
    let number_width = (page_offset + app.feed.items.len())
        .to_string()
        .len()
        .max(2);

    // Duration and views share one right-hand column, e.g. "19:56 ~ 964.9K".
    // Watch Later and Liked feeds have no view counts, so those rows show the
    // duration alone. The column is sized to the widest entry in the feed so
    // the title keeps as much room as possible.
    let show_views = area.width >= 58 && !app.feed_hides_view_counts();
    let selected = app.table_state.selected();
    let spans_for = |video: &Video, is_selected: bool| {
        // On the selected row the text inherits the highlight colours, as in
        // utmusix; other rows keep the key colour from the status guide.
        if is_selected {
            duration_views_spans(video, show_views, Style::default(), Style::default())
        } else {
            duration_views_spans(
                video,
                show_views,
                Style::default().fg(app.theme.accent),
                Style::default().fg(Color::White),
            )
        }
    };
    let meta_width = app
        .feed
        .items
        .iter()
        .map(|video| duration_views_width(&spans_for(video, false)))
        .max()
        .unwrap_or(7)
        .max(7) as u16;

    let widths = vec![
        Constraint::Length(number_width as u16),
        Constraint::Fill(1),
        Constraint::Length(meta_width),
    ];

    let title_width = area
        .width
        .saturating_sub(number_width as u16 + meta_width + 4) as usize;

    let rows: Vec<Row> = app
        .feed
        .items
        .iter()
        .enumerate()
        .map(|(index, video)| {
            let is_selected = selected == Some(index);
            // Everything on the highlighted row leaves its foreground unset
            // so it inherits the bar's text colour, utmusix-style.
            let plain = || {
                if is_selected {
                    Style::default()
                } else {
                    Style::default().fg(app.theme.accent2)
                }
            };
            let badge = |text: &'static str, color: Color| {
                Span::styled(
                    text,
                    if is_selected {
                        Style::default()
                    } else {
                        Style::default().fg(color)
                    },
                )
            };
            let mut title_spans = vec![Span::styled(
                truncate(&video.title, title_width.max(8)),
                plain(),
            )];
            if video.is_live() {
                title_spans.push(badge(" live", app.theme.error));
            }
            if app.store.is_liked(&video.id) {
                title_spans.push(badge(" ♥", app.theme.error));
            }
            if app.store.is_watch_later(&video.id) {
                title_spans.push(badge(" »", app.theme.warn));
            }
            if app.store.is_saved(&video.id) {
                title_spans.push(badge(" ·", app.theme.accent));
            }

            let cells = vec![
                Cell::from(Span::styled(
                    format!("{:width$}", page_offset + index + 1, width = number_width),
                    if is_selected {
                        Style::default()
                    } else {
                        Style::default().fg(Color::White)
                    },
                )),
                Cell::from(Line::from(title_spans)),
                Cell::from(
                    Text::from(Line::from(spans_for(video, is_selected)))
                        .alignment(Alignment::Right),
                ),
            ];
            Row::new(cells)
        })
        .collect();

    let table = Table::new(rows, widths)
        .column_spacing(1)
        .highlight_symbol("▌ ")
        .row_highlight_style(
            Style::default()
                .fg(app.theme.selection_fg)
                .bg(app.theme.selection_bg)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_empty(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    let message = if app.loading {
        format!("{} {}", app.spinner_frame(now), app.loading_label)
    } else if let Some(notice) = &app.feed.notice {
        notice.clone()
    } else {
        "no results · press / to search".to_string()
    };
    let lines = vec![Line::from(Span::styled(
        truncate(&message, area.width.saturating_sub(4) as usize),
        Style::default().fg(app.theme.muted),
    ))];
    let chunks = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(Text::from(lines)).alignment(Alignment::Center),
        chunks[1],
    );
}

fn draw_details(frame: &mut Frame, area: Rect, app: &mut App, video: &Video) {
    let inner = Block::default()
        .padding(Padding::new(2, 0, 0, 0))
        .inner(area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut body = inner;
    if video.thumbnail.is_some() {
        let rows = thumbnail_rows(inner);
        if rows > 0 {
            let thumb_area = Rect::new(inner.x, inner.y, inner.width, rows);
            if let ThumbnailState::Ready { id, protocol } = &mut app.thumbnail {
                if id == &video.id {
                    frame.render_stateful_widget(StatefulImage::new(), thumb_area, protocol);
                }
            }
            body = Rect::new(
                inner.x,
                inner.y + rows + 1,
                inner.width,
                inner.height.saturating_sub(rows + 1),
            );
        }
    }
    if body.height == 0 {
        return;
    }

    let mut lines = Vec::new();
    if video.is_live() {
        lines.push(Line::from(Span::styled(
            "live",
            Style::default()
                .fg(app.theme.error)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if app.store.is_liked(&video.id) {
        lines.push(Line::from(Span::styled(
            "liked",
            Style::default()
                .fg(app.theme.error)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if app.store.is_watch_later(&video.id) {
        lines.push(Line::from(Span::styled(
            "watch later",
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if app.store.is_saved(&video.id) {
        lines.push(Line::from(Span::styled(
            "saved",
            Style::default()
                .fg(app.theme.accent)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if !lines.is_empty() {
        lines.push(Line::from(""));
    }

    lines.push(Line::from(Span::styled(
        video.title.clone(),
        Style::default()
            .fg(app.theme.accent2)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        video.channel.clone(),
        Style::default().fg(Color::White),
    )));
    // Watch Later and Liked videos drop the view count from this line too.
    let meta = if app.feed_hides_view_counts() {
        let age = relative_time(video.timestamp);
        let text = if age == "unknown" {
            format_duration(video.duration)
        } else {
            format!("{} · {}", format_duration(video.duration), age)
        };
        vec![Span::styled(text, Style::default().fg(app.theme.accent2))]
    } else {
        duration_views_spans(
            video,
            true,
            Style::default().fg(app.theme.accent2),
            Style::default().fg(Color::White),
        )
    };
    lines.push(Line::from(meta));
    // The exact upload date when YouTube supplied one. A missing date is
    // omitted rather than printed as "unknown".
    let date = video
        .upload_date
        .clone()
        .unwrap_or_else(|| format_date(video.timestamp));
    if !date.is_empty() && date != "unknown" {
        lines.push(Line::from(Span::styled(
            date,
            Style::default().fg(app.theme.muted),
        )));
    }

    if let Some(description) = &video.description {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            truncate(description, 360),
            Style::default().fg(app.theme.muted),
        )));
    }

    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        body,
    );
}

/// Fixed number of rows reserved for a thumbnail — every thumbnail takes the
/// same vertical space regardless of aspect ratio.
fn thumbnail_rows(inner: Rect) -> u16 {
    let max_rows = inner.height.saturating_sub(6);
    if max_rows < 4 {
        return 0;
    }
    let fixed_rows = 17u16;
    fixed_rows.clamp(4, max_rows)
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    // Message on the left, keybind guide pinned to the right of the same row.
    let full: Vec<(&str, &str)> = vec![
        ("enter", "play"),
        ("W", "watch later"),
        ("d", "download"),
        ("c", "channel"),
        ("r", "refresh"),
        ("n", "next page"),
        ("p", "prev page"),
        ("esc", "back"),
        ("S", "save"),
        ("L", "like"),
        ("f", "feeds"),
        ("/", "search"),
        ("q", "quit"),
    ];
    let compact: Vec<(&str, &str)> = vec![
        ("enter", "play"),
        ("n", "next"),
        ("p", "prev"),
        ("/", "search"),
        ("q", "quit"),
    ];
    // Leave room for the status message before picking the guide.
    let available = usize::from(area.width).saturating_sub(24);
    let full_width = guide_line(&full, " · ", &app.theme).1;
    let (guide, guide_w) = if full_width <= available {
        guide_line(&full, " · ", &app.theme)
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
    }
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
    fn renders_details_with_thumbnail_without_panicking() {
        let backend = TestBackend::new(140, 44);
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
                title: "A video with a thumbnail".into(),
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

        let picker = crate::thumb::halfblocks_picker();
        let image = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
            320,
            180,
            image::Rgba([20u8, 40, 60, 255]),
        ));
        let protocol = picker.new_resize_protocol(image);
        app.set_picker(picker);
        app.thumbnail = ThumbnailState::Ready {
            id: "abc".into(),
            protocol,
        };

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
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
        let backend = TestBackend::new(120, 40);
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
                title: "A watch later video".into(),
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
        assert!(
            !all.contains("123.5K"),
            "watch later must hide views: {all}"
        );
        assert!(!all.contains("123K"), "watch later must hide views: {all}");
        assert!(all.contains("A watch later video"), "{all}");

        // Liked videos hide it too.
        app.feed.source = "https://www.youtube.com/playlist?list=LL".into();
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(!all.contains("123.5K"), "liked must hide views: {all}");

        // A normal feed keeps the column.
        app.feed.source = "https://www.youtube.com/feed/subscriptions".into();
        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("123.5K"), "other feeds keep views: {all}");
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
                title: "First queued video".into(),
                ..Video::default()
            },
            Video {
                id: "b".into(),
                title: "Second queued video".into(),
                ..Video::default()
            },
        ];
        app.show_queue(false);
        app.table_state.select(Some(0));

        terminal
            .draw(|frame| draw(frame, &mut app, Instant::now()))
            .unwrap();
        let all = screen_text(&terminal);
        assert!(all.contains("First queued video"), "{all}");
        assert!(all.contains("Second queued video"), "{all}");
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
placeholder
