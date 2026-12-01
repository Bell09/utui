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

// NOTE: Full file content is large. Loading from local edit...
