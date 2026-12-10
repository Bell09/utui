use std::collections::HashSet;
use std::io::Write;
use std::sync::Mutex;

static EMERGENCY_CLEANUP: Mutex<Vec<u8>> = Mutex::new(Vec::new());

const FIRST_COVER_ID: u32 = 1000;

pub fn cards_enabled() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let supported = std::env::var_os("KITTY_WINDOW_ID").is_some()
        || term.contains("kitty")
        || std::env::var_os("WEZTERM_PANE").is_some()
        || std::env::var_os("WEZTERM_EXECUTABLE").is_some()
        || program.contains("WezTerm")
        || std::env::var_os("GHOSTTY").is_some()
        || program.contains("Ghostty")
        || std::env::var_os("KONSOLE_VERSION").is_some()
        || term.contains("konsole");
    supported && !multiplexed(&term) && !blocks_forced()
}

fn multiplexed(term: &str) -> bool {
    std::env::var_os("TMUX").is_some()
        || std::env::var_os("STY").is_some()
        || term.starts_with("screen")
        || term.starts_with("tmux")
}

fn blocks_forced() -> bool {
    std::env::var("UTUI_BLOCK_ART").is_ok_and(|value| value == "1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub id: u32,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

impl Placement {
    fn pid(&self) -> u32 {
        ((u32::from(self.y) << 16) | u32::from(self.x)).saturating_add(1)
    }

    fn same_slot(&self, other: &Placement) -> bool {
        self.id == other.id && self.x == other.x && self.y == other.y
    }
}

pub struct CoverPlacer {
    next_id: u32,
    sent: HashSet<u32>,
    ever_sent: bool,
    placed: Vec<Placement>,
    wanted: Vec<Placement>,
    screen: Option<(u16, u16)>,
    out: Vec<u8>,
}

impl CoverPlacer {
    pub fn new() -> Self {
        Self {
            next_id: FIRST_COVER_ID,
            sent: HashSet::new(),
            ever_sent: false,
            placed: Vec::new(),
            wanted: Vec::new(),
            screen: None,
            out: Vec::new(),
        }
    }

    pub fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(FIRST_COVER_ID);
        id
    }

    pub fn begin_frame(&mut self, screen: (u16, u16)) {
        self.wanted.clear();
        if self.screen.is_some_and(|last| last != screen) {
            let had_images = !self.sent.is_empty();
            for id in self.sent.drain() {
                delete_image(&mut self.out, id);
            }
            self.placed.clear();
            if had_images {
                self.publish_cleanup();
            }
        }
        self.screen = Some(screen);
    }

    pub fn want(&mut self, id: u32, png: &[u8], x: u16, y: u16, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || png.is_empty() {
            return;
        }
        let placement = Placement {
            id,
            x,
            y,
            cols,
            rows,
        };
        self.wanted.push(placement);
        if self.placed.contains(&placement) {
            return;
        }
        self.out.extend_from_slice(b"\x1b7");
        let _ = write!(self.out, "\x1b[{};{}H", y + 1, x + 1);
        if self.sent.insert(id) {
            self.ever_sent = true;
            transmit_and_place(&mut self.out, &placement, png);
            self.publish_cleanup();
        } else {
            place(&mut self.out, &placement);
        }
        self.out.extend_from_slice(b"\x1b8");
    }

    pub fn finish_frame(&mut self) {
        for old in &self.placed {
            if !self.wanted.iter().any(|new| new.same_slot(old)) {
                delete_placement(&mut self.out, old);
            }
        }
        std::mem::swap(&mut self.placed, &mut self.wanted);
    }

    pub fn forget(&mut self, id: u32) {
        if self.sent.remove(&id) {
            delete_image(&mut self.out, id);
            self.placed.retain(|placement| placement.id != id);
            self.publish_cleanup();
        }
    }

    pub fn reset(&mut self) {
        let had_images = !self.sent.is_empty();
        self.sent.clear();
        self.placed.clear();
        self.wanted.clear();
        self.screen = None;
        if had_images {
            self.publish_cleanup();
        }
    }

    pub fn ever_sent(&self) -> bool {
        self.ever_sent
    }

    pub fn cleanup(&mut self) -> Vec<u8> {
        self.wanted.clear();
        self.placed.clear();
        let mut out = std::mem::take(&mut self.out);
        for id in self.sent.drain() {
            delete_image(&mut out, id);
        }
        self.publish_cleanup();
        out
    }

    fn publish_cleanup(&self) {
        let mut bytes = Vec::new();
        for &id in &self.sent {
            delete_image(&mut bytes, id);
        }
        if let Ok(mut slot) = EMERGENCY_CLEANUP.lock() {
            *slot = bytes;
        }
    }

    pub fn output(&mut self) -> &mut Vec<u8> {
        &mut self.out
    }
}

pub fn emergency_cleanup() -> Vec<u8> {
    EMERGENCY_CLEANUP
        .try_lock()
        .map(|bytes| bytes.clone())
        .unwrap_or_default()
}

fn transmit_and_place(out: &mut Vec<u8>, p: &Placement, png: &[u8]) {
    let payload = base64(png);
    let mut chunks = payload.as_bytes().chunks(4096).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        let more = u8::from(chunks.peek().is_some());
        if first {
            let _ = write!(
                out,
                "\x1b_Ga=T,f=100,i={},p={},c={},r={},C=1,q=2,m={more};",
                p.id,
                p.pid(),
                p.cols,
                p.rows
            );
            first = false;
        } else {
            let _ = write!(out, "\x1b_Gq=2,m={more};");
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

fn place(out: &mut Vec<u8>, p: &Placement) {
    let _ = write!(
        out,
        "\x1b_Ga=p,i={},p={},c={},r={},C=1,q=2\x1b\\",
        p.id,
        p.pid(),
        p.cols,
        p.rows
    );
}

fn delete_placement(out: &mut Vec<u8>, p: &Placement) {
    let _ = write!(out, "\x1b_Ga=d,d=i,i={},p={},q=2\x1b\\", p.id, p.pid());
}

fn delete_image(out: &mut Vec<u8>, id: u32) {
    let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
}

pub(crate) fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((chunk.get(1).copied().unwrap_or(0) as u32) << 8)
            | chunk.get(2).copied().unwrap_or(0) as u32;
        out.push(TABLE[(n >> 18 & 63) as usize] as char);
        out.push(TABLE[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(out: &[u8]) -> Vec<(String, String)> {
        let text = String::from_utf8_lossy(out);
        text.split("\x1b_G")
            .skip(1)
            .map(|command| {
                let body = command.split("\x1b\\").next().unwrap_or("");
                match body.split_once(';') {
                    Some((control, payload)) => (control.to_string(), payload.to_string()),
                    None => (body.to_string(), String::new()),
                }
            })
            .collect()
    }

    fn controls(out: &[u8]) -> Vec<String> {
        commands(out)
            .into_iter()
            .map(|(control, _)| control)
            .collect()
    }

    fn take(placer: &mut CoverPlacer) -> Vec<u8> {
        std::mem::take(placer.output())
    }

    fn png(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn frame(placer: &mut CoverPlacer, screen: (u16, u16), covers: &[(u32, u16, u16)]) -> Vec<u8> {
        placer.begin_frame(screen);
        for &(id, x, y) in covers {
            placer.want(id, &png(300), x, y, 28, 8);
        }
        placer.finish_frame();
        take(placer)
    }

    #[test]
    fn ids_start_above_the_other_inline_images_and_never_repeat() {
        let mut placer = CoverPlacer::new();
        let ids: Vec<u32> = (0..5).map(|_| placer.alloc_id()).collect();
        assert_eq!(ids, [1000, 1001, 1002, 1003, 1004]);
    }

    #[test]
    fn a_new_cover_is_sent_once_and_placed_in_the_same_command() {
        let mut placer = CoverPlacer::new();
        let out = frame(&mut placer, (100, 40), &[(1000, 3, 5)]);
        let commands = commands(&out);
        assert_eq!(commands.len(), 1);
        let (control, payload) = &commands[0];
        assert_eq!(
            control,
            &format!(
                "a=T,f=100,i=1000,p={},c=28,r=8,C=1,q=2,m=0",
                (5u32 << 16 | 3) + 1
            )
        );
        assert_eq!(payload, &base64(&png(300)));
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("\x1b7\x1b[6;4H\x1b_Ga=T"), "{text:?}");
        assert!(text.ends_with("\x1b\\\x1b8"), "{text:?}");
        assert!(placer.ever_sent());
    }

    #[test]
    fn every_command_suppresses_terminal_replies() {
        let mut placer = CoverPlacer::new();
        let mut written = frame(&mut placer, (100, 40), &[(1000, 0, 0), (1001, 20, 0)]);
        written.extend(frame(&mut placer, (100, 40), &[(1000, 5, 0)]));
        placer.forget(1000);
        written.extend(take(&mut placer));
        written.extend(frame(&mut placer, (50, 20), &[]));
        for control in controls(&written) {
            assert!(control.contains("q=2"), "{control}");
        }
        assert!(controls(&written).len() >= 5);
    }

    #[test]
    fn a_steady_frame_writes_nothing() {
        let mut placer = CoverPlacer::new();
        let covers = [(1000, 0, 1), (1001, 20, 1), (1002, 40, 1)];
        assert!(!frame(&mut placer, (100, 40), &covers).is_empty());
        for _ in 0..5 {
            assert!(frame(&mut placer, (100, 40), &covers).is_empty());
        }
    }

    #[test]
    fn a_moved_cover_is_placed_again_without_resending_its_pixels() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        let out = frame(&mut placer, (100, 40), &[(1000, 20, 1)]);
        let controls = controls(&out);
        assert_eq!(controls.len(), 2, "{controls:?}");
        assert_eq!(
            controls[0],
            format!("a=p,i=1000,p={},c=28,r=8,C=1,q=2", (1u32 << 16 | 20) + 1)
        );
        assert_eq!(
            controls[1],
            format!("a=d,d=i,i=1000,p={},q=2", (1u32 << 16) + 1)
        );
        assert!(!String::from_utf8_lossy(&out).contains("f=100"));
    }

    #[test]
    fn a_cover_that_changes_size_in_place_is_replaced_not_deleted() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        placer.begin_frame((100, 40));
        placer.want(1000, &png(300), 0, 1, 20, 6);
        placer.finish_frame();
        let controls = controls(&take(&mut placer));
        assert_eq!(controls.len(), 1, "{controls:?}");
        assert!(controls[0].starts_with("a=p,i=1000,") && controls[0].contains("c=20,r=6"));
    }

    #[test]
    fn leaving_the_page_removes_placements_but_keeps_the_images() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1), (1001, 20, 1)]);
        let left = controls(&frame(&mut placer, (100, 40), &[]));
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|c| c.starts_with("a=d,d=i,")), "{left:?}");
        assert!(frame(&mut placer, (100, 40), &[]).is_empty());
        let back = frame(&mut placer, (100, 40), &[(1000, 0, 1), (1001, 20, 1)]);
        let returned = controls(&back);
        assert_eq!(returned.len(), 2);
        assert!(
            returned.iter().all(|c| c.starts_with("a=p,")),
            "{returned:?}"
        );
        assert!(!String::from_utf8_lossy(&back).contains("f=100"));
    }

    #[test]
    fn the_same_cover_twice_on_a_page_gets_two_placements_and_one_transfer() {
        let mut placer = CoverPlacer::new();
        let out = frame(&mut placer, (100, 40), &[(1000, 0, 1), (1000, 20, 1)]);
        let controls = controls(&out);
        assert_eq!(controls.len(), 2);
        assert!(controls[0].starts_with("a=T,f=100,i=1000,"));
        assert!(controls[1].starts_with("a=p,i=1000,"));
        let pids: Vec<&str> = controls
            .iter()
            .filter_map(|c| c.split(',').find(|k| k.starts_with("p=")))
            .collect();
        assert_eq!(pids.len(), 2);
        assert_ne!(pids[0], pids[1]);
    }

    #[test]
    fn a_resize_forgets_the_terminal_state_and_covers_are_sent_again() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1), (1001, 20, 1)]);
        let out = frame(&mut placer, (120, 50), &[(1000, 0, 1)]);
        let controls = controls(&out);
        let deletes = controls
            .iter()
            .filter(|c| c.starts_with("a=d,d=I,"))
            .count();
        assert_eq!(deletes, 2, "{controls:?}");
        assert!(controls.iter().any(|c| c.starts_with("a=T,f=100,i=1000,")));
        assert!(frame(&mut placer, (120, 50), &[(1000, 0, 1)]).is_empty());
    }

    #[test]
    fn the_first_frame_is_not_mistaken_for_a_resize() {
        let mut placer = CoverPlacer::new();
        let out = frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        assert!(!String::from_utf8_lossy(&out).contains("d=I"));
    }

    #[test]
    fn forgetting_a_cover_frees_its_image_and_placements() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1), (1001, 20, 1)]);
        placer.forget(1000);
        let controls = controls(&take(&mut placer));
        assert_eq!(controls, ["a=d,d=I,i=1000,q=2"]);
        assert!(frame(&mut placer, (100, 40), &[(1001, 20, 1)]).is_empty());
        placer.forget(1000);
        placer.forget(4242);
        assert!(take(&mut placer).is_empty());
    }

    #[test]
    fn a_forgotten_cover_is_sent_afresh_if_it_returns() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        placer.forget(1000);
        take(&mut placer);
        let out = frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        assert!(controls(&out)[0].starts_with("a=T,f=100,i=1000,"));
    }

    #[test]
    fn reset_forgets_the_terminal_without_writing_commands() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        take(&mut placer);
        placer.reset();
        assert!(take(&mut placer).is_empty());
        let out = frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        assert!(controls(&out)[0].starts_with("a=T,f=100,"));
    }

    #[test]
    fn exit_cleanup_deletes_only_the_cover_images_it_sent() {
        let mut placer = CoverPlacer::new();
        let unsent = placer.alloc_id();
        frame(
            &mut placer,
            (100, 40),
            &[(unsent + 1, 0, 1), (unsent + 2, 20, 1)],
        );
        let out = placer.cleanup();
        let mut controls = controls(&out);
        controls.sort();
        assert_eq!(
            controls,
            vec![
                format!("a=d,d=I,i={},q=2", unsent + 1),
                format!("a=d,d=I,i={},q=2", unsent + 2),
            ]
        );
        assert!(!String::from_utf8_lossy(&out).contains("d=A"));
        assert!(!String::from_utf8_lossy(&out).contains(&format!("i={unsent},")));
        assert!(placer.cleanup().is_empty());
    }

    #[test]
    fn exit_cleanup_keeps_a_removal_that_was_queued_but_not_written() {
        let mut placer = CoverPlacer::new();
        frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        placer.forget(1000);
        let out = placer.cleanup();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "\x1b_Ga=d,d=I,i=1000,q=2\x1b\\"
        );
    }

    #[test]
    fn long_pictures_are_chunked_as_the_protocol_requires() {
        let mut placer = CoverPlacer::new();
        placer.begin_frame((100, 40));
        placer.want(1000, &png(20_000), 0, 0, 28, 8);
        placer.finish_frame();
        let commands = commands(&take(&mut placer));
        assert!(commands.len() > 3, "{}", commands.len());
        let last = commands.len() - 1;
        let mut payload = String::new();
        for (index, (control, chunk)) in commands.iter().enumerate() {
            assert!(chunk.len() <= 4096);
            payload.push_str(chunk);
            let more = if index == last { "m=0" } else { "m=1" };
            assert!(control.ends_with(more), "{control}");
            if index > 0 {
                assert_eq!(control, &format!("q=2,{more}"));
            }
        }
        assert_eq!(payload, base64(&png(20_000)));
    }

    #[test]
    fn empty_pictures_and_empty_boxes_are_ignored() {
        let mut placer = CoverPlacer::new();
        placer.begin_frame((100, 40));
        placer.want(1000, &[], 0, 0, 28, 8);
        placer.want(1001, &png(10), 0, 0, 0, 8);
        placer.want(1002, &png(10), 0, 0, 28, 0);
        placer.finish_frame();
        assert!(take(&mut placer).is_empty());
        assert!(!placer.ever_sent());
    }

    #[test]
    fn a_cover_scrolled_off_and_back_is_not_sent_twice() {
        let mut placer = CoverPlacer::new();
        let mut written = frame(&mut placer, (100, 40), &[(1000, 0, 1)]);
        written.extend(frame(&mut placer, (100, 40), &[]));
        written.extend(frame(&mut placer, (100, 40), &[(1000, 0, 1)]));
        let text = String::from_utf8_lossy(&written);
        assert_eq!(text.matches("f=100").count(), 1);
    }
}
