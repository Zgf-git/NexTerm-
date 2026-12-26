//! Stress / soak tests: deterministic pseudo-random workloads that push the pure logic and
//! headless UI paths through many adversarial scenarios. Kept reasonably fast so they run in
//! the normal `cargo test` suite, while still exercising state far beyond unit-test inputs.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::vte::ansi::Processor;
use eframe::egui::{self, Event, Key, Modifiers, Pos2, RawInput, Rect, vec2};

use crate::editor::{EditorSession, SyntaxCache};
use crate::highlight::{find_url_at_col, scan_log_highlights};
use crate::layout::{PaneNode, SplitDir, find_neighbor};
use crate::profiles;
use crate::search::SearchState;
use crate::session::Session;
use crate::settings::{
    MAX_FONT_SIZE, MAX_LINE_HEIGHT, MAX_SCROLLBACK_LINES, MIN_FONT_SIZE, MIN_LINE_HEIGHT,
    Settings,
};
use crate::sftp::{RemoteEntry, SftpEvent, SftpPanel};
use crate::theme;
use crate::transcript::{self, TranscriptFormat, TranscriptRecord};
use crate::ui_style::UiPalette;

/// Tiny deterministic xorshift64 PRNG so failures are reproducible.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        assert!(n > 0);
        (self.next() % n as u64) as usize
    }
}

fn test_shell() -> Option<&'static str> {
    if cfg!(windows) {
        Some("cmd.exe")
    } else {
        Some("/bin/sh")
    }
}

fn fresh_editor(path: &str) -> EditorSession {
    let session = EditorSession::new_loading(path.to_owned());
    let _ = std::fs::remove_file(&session.draft_path);
    session
}

fn editor_frame(
    ctx: &egui::Context,
    session: &mut EditorSession,
    cache: &mut SyntaxCache,
    palette: &UiPalette,
    events: Vec<Event>,
) {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        session.ui(ui, cache, palette);
    });
    out.textures_delta.clear();
}

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

#[test]
fn stress_layout_random_tree_operations() {
    let mut rng = Rng::new(0x51A7_7E55);
    let mut tree = PaneNode::Leaf(1);
    let mut panes = vec![1u64];
    let mut splits = Vec::new();
    let mut next_id = 2u64;
    let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1280.0, 720.0));

    for step in 0..1500 {
        match rng.below(10) {
            0..=4 if panes.len() < 48 => {
                let target = panes[rng.below(panes.len())];
                let (new_pane, split_id) = (next_id, next_id + 1);
                next_id += 2;
                let dir = if rng.next() & 1 == 0 {
                    SplitDir::Horizontal
                } else {
                    SplitDir::Vertical
                };
                assert!(tree.split_leaf(target, new_pane, split_id, dir));
                panes.push(new_pane);
                splits.push(split_id);
            }
            5..=7 if panes.len() > 1 => {
                let idx = rng.below(panes.len());
                let target = panes.swap_remove(idx);
                let old = std::mem::replace(&mut tree, PaneNode::Leaf(0));
                tree = old
                    .remove_leaf(target)
                    .expect("removing one of several panes must keep the tree");
            }
            8 => {
                // Removing an unknown pane id must leave the tree intact.
                let ghost = next_id + 10_000;
                let kept = tree.clone().remove_leaf(ghost).expect("tree untouched");
                assert_eq!(kept.leaf_count(), panes.len());
                tree = kept;
            }
            _ => {
                if !splits.is_empty() {
                    let split_id = splits[rng.below(splits.len())];
                    let ratio = [
                        0.0f32,
                        1.0,
                        -3.0,
                        1234.0,
                        0.5,
                        0.15,
                        0.85,
                        f32::NAN,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                    ][rng.below(10)];
                    tree.set_ratio(split_id, ratio);
                }
            }
        }

        assert_eq!(
            tree.leaf_count(),
            panes.len(),
            "leaf count drifted at step {step}"
        );
        let mut leaves = Vec::new();
        let mut dividers = Vec::new();
        tree.compute_rects(full, 4.0, &mut leaves, &mut dividers);
        assert_eq!(leaves.len(), panes.len());
        assert_eq!(
            dividers.len(),
            panes.len().saturating_sub(1),
            "binary tree with n leaves must have n-1 dividers (step {step})"
        );
        for (id, rect) in &leaves {
            assert!(panes.contains(id), "unknown leaf {id} at step {step}");
            assert!(
                rect.min.x.is_finite()
                    && rect.min.y.is_finite()
                    && rect.max.x.is_finite()
                    && rect.max.y.is_finite(),
                "non-finite leaf rect at step {step}: {rect:?}"
            );
            assert!(
                rect.width() >= 0.0 && rect.height() >= 0.0,
                "negative rect size at step {step}: {rect:?}"
            );
            assert!(
                rect.min.x >= full.min.x - 0.01
                    && rect.max.x <= full.max.x + 0.01
                    && rect.min.y >= full.min.y - 0.01
                    && rect.max.y <= full.max.y + 0.01,
                "leaf rect escaped container at step {step}: {rect:?}"
            );
        }
        for divider in &dividers {
            assert!(
                divider.rect.min.x.is_finite()
                    && divider.rect.min.y.is_finite()
                    && divider.rect.max.x.is_finite()
                    && divider.rect.max.y.is_finite(),
                "non-finite divider rect at step {step}: {:?}",
                divider.rect
            );
        }
        let active = panes[rng.below(panes.len())];
        for (dx, dy) in [(-1i8, 0i8), (1, 0), (0, -1), (0, 1)] {
            let neighbor = find_neighbor(&leaves, active, dx, dy);
            assert!(neighbor.is_none_or(|id| panes.contains(&id) && id != active));
        }
    }

    // A maximally skewed tree (every split targets the last created pane) is still handled
    // iteratively without breaking geometry, and can be dismantled leaf by leaf.
    let mut chain = PaneNode::Leaf(1);
    let mut current = 1u64;
    let mut sid = 10_000u64;
    for _ in 0..300 {
        let new_leaf = sid + 1;
        assert!(chain.split_leaf(current, new_leaf, sid, SplitDir::Vertical));
        current = new_leaf;
        sid += 2;
    }
    assert_eq!(chain.leaf_count(), 301);
    let mut leaves = Vec::new();
    let mut dividers = Vec::new();
    chain.compute_rects(full, 4.0, &mut leaves, &mut dividers);
    assert_eq!(leaves.len(), 301);
    assert!(leaves.iter().all(|(_, r)| r.min.y.is_finite() && r.height() >= 0.0));
    assert_eq!(dividers.len(), 300);

    // Remove the leftmost leaf repeatedly: 300 removals must succeed, the final one empties.
    for _ in 0..300 {
        let leftmost = chain.first_leaf();
        chain = chain
            .remove_leaf(leftmost)
            .expect("chain should still have leaves");
    }
    assert_eq!(chain.leaf_count(), 1);
    assert_eq!(chain.first_leaf(), current);
    assert!(chain.remove_leaf(current).is_none());
}

#[test]
fn stress_editor_large_document_search_and_replace() {
    let mut session = fresh_editor("/tmp/nexterm-stress-large.txt");
    let mut text = String::with_capacity(1_200_000);
    for i in 0..12_000 {
        text.push_str(&format!(
            "line {i:05}: 中文内容 Error error ERROR 🚀 café\tstatus={}\n",
            i * 7919 % 1000
        ));
    }
    let bytes = text.len();
    session.apply_loaded(text.clone(), bytes as u64, false, bytes as u64, Some(1_700_000_000));
    assert!(!session.is_dirty());
    assert_eq!(session.content, text);
    let char_byte_offsets: Vec<usize> = session.content.char_indices().map(|(b, _)| b).collect();
    let char_count = char_byte_offsets.len();

    // Validate every reported match range against the actual content (UTF-8 + mapping).
    for (query, case_sensitive) in [
        ("Error", false),
        ("Error", true),
        ("中文", false),
        ("🚀", false),
        ("line 11999", false),
        ("status=999", false),
    ] {
        session.search_query = query.to_owned();
        session.case_sensitive = case_sensitive;
        session.update_search();
        assert_eq!(session.match_byte_ranges.len(), session.match_char_ranges.len());
        assert!(!session.match_byte_ranges.is_empty(), "expected matches for {query:?}");
        let mut prev_end = 0usize;
        for (idx, &(bs, be)) in session.match_byte_ranges.iter().enumerate() {
            assert!(bs >= prev_end && bs < be && be <= session.content.len());
            assert!(session.content.is_char_boundary(bs));
            assert!(session.content.is_char_boundary(be));
            let sub = &session.content[bs..be];
            if case_sensitive {
                assert_eq!(sub, query, "case-sensitive match mismatch for {query:?}");
            } else {
                assert!(
                    sub.to_lowercase().contains(&query.to_lowercase()),
                    "match {sub:?} does not contain query {query:?}"
                );
            }
            let (cs, ce) = session.match_char_ranges[idx];
            assert_eq!(char_byte_offsets[cs], bs, "char range start maps to wrong byte");
            let expected_end = if ce < char_count {
                char_byte_offsets[ce]
            } else {
                session.content.len()
            };
            assert_eq!(expected_end, be, "char range end maps to wrong byte");
            prev_end = be;
        }
        if !session.match_char_ranges.is_empty() {
            let last = session.match_char_ranges.len() - 1;
            session.select_match_for_scroll(last * 7 + 3);
            assert!(session.current_match < session.match_char_ranges.len());
        }
        session.jump_to_line(12_000);
        assert!(session.scroll_to_char.is_some());
    }

    // Dense matches are capped so memory/time stay bounded on huge, repetitive files.
    session.search_query = "error".to_owned();
    session.case_sensitive = true;
    session.update_search();
    assert_eq!(session.match_byte_ranges.len(), 5_000, "dense matches must be capped");

    // Replace-all with a literal replacement that looks like a regex capture reference.
    session.search_query = "status=999".to_owned();
    session.case_sensitive = true;
    session.replace_query = "$1 \\n 替换".to_owned();
    session.update_search();
    let expected = session.match_byte_ranges.len();
    assert!(expected > 0 && expected < 100);
    let replaced = session.replace_all();
    assert_eq!(replaced, expected);
    assert!(session.is_dirty());
    assert!(session.content.contains("$1 \\n 替换"));
    assert!(
        session.match_byte_ranges.is_empty(),
        "replaced text must not leave stale matches"
    );

    // Repeated replace-current with replacement == query must terminate (bounded loop).
    let mut tiny = fresh_editor("/tmp/nexterm-stress-tiny.txt");
    let tiny_text = "中文中文中文 a 中文".to_owned();
    tiny.apply_loaded(
        tiny_text.clone(),
        tiny_text.len() as u64,
        false,
        tiny_text.len() as u64,
        None,
    );
    tiny.search_query = "中文".to_owned();
    tiny.replace_query = "中文".to_owned();
    tiny.update_search();
    let mut iterations = 0;
    for _ in 0..100 {
        if !tiny.replace_current() {
            break;
        }
        iterations += 1;
    }
    assert!(iterations > 0);
    assert_eq!(tiny.content, tiny_text);
    let _ = std::fs::remove_file(&tiny.draft_path);

    // Incremental loading with many chunks stays consistent and clean.
    let mut more = fresh_editor("/tmp/nexterm-stress-more.txt");
    let head = "开头一行\n".to_owned();
    more.apply_loaded(head.clone(), head.len() as u64, true, 1_000_000, None);
    let mut expected = head;
    for chunk in 0..200 {
        let piece = format!("追加 {chunk} 行 🚀\n");
        expected.push_str(&piece);
        let offset = expected.len() as u64;
        more.apply_loaded_more(piece, offset, chunk < 199, 1_000_000);
    }
    assert_eq!(more.content, expected);
    assert!(!more.truncated);
    assert!(!more.is_dirty());
    let _ = std::fs::remove_file(&more.draft_path);
    let _ = std::fs::remove_file(&session.draft_path);
}

#[test]
fn stress_editor_adversarial_search_pattern() {
    let mut session = fresh_editor("/tmp/nexterm-stress-adversarial.txt");
    let n = 100_000usize;
    let content = format!("{}b", "a".repeat(n - 1));
    session.apply_loaded(
        content.clone(),
        content.len() as u64,
        false,
        content.len() as u64,
        None,
    );

    // Pattern of 499 'a's + 'b': present exactly once at the very end. A naive scanning
    // implementation compares ~n*m characters here; this must stay fast.
    session.search_query = format!("{}b", "a".repeat(499));
    session.case_sensitive = true;
    let started = Instant::now();
    session.update_search();
    let elapsed = started.elapsed();
    eprintln!("adversarial search elapsed: {elapsed:?}");
    assert_eq!(session.match_byte_ranges, vec![(n - 500, n)]);
    assert_eq!(session.match_char_ranges, vec![(n - 500, n)]);
    assert!(
        elapsed < Duration::from_millis(800),
        "adversarial search took {elapsed:?}"
    );

    // Case-insensitive path uses the same matcher and must agree.
    session.case_sensitive = false;
    let started = Instant::now();
    session.update_search();
    let elapsed = started.elapsed();
    assert_eq!(session.match_byte_ranges, vec![(n - 500, n)]);
    assert!(
        elapsed < Duration::from_millis(800),
        "adversarial case-insensitive search took {elapsed:?}"
    );

    // Near-miss everywhere: 'a'*499 + 'c' never matches -> zero matches.
    session.search_query = format!("{}c", "a".repeat(499));
    session.case_sensitive = true;
    let started = Instant::now();
    session.update_search();
    let elapsed = started.elapsed();
    assert!(session.match_byte_ranges.is_empty());
    assert!(
        elapsed < Duration::from_millis(800),
        "adversarial no-match search took {elapsed:?}"
    );

    // Single-char dense matches still respect the cap and fill the maximum allowed matches.
    let content = "x".repeat(20_000);
    session.apply_loaded(
        content.clone(),
        content.len() as u64,
        false,
        content.len() as u64,
        None,
    );
    session.search_query = "x".to_owned();
    session.update_search();
    assert!(!session.match_byte_ranges.is_empty());
    assert!(session.match_byte_ranges.len() <= 5_000);
    let _ = std::fs::remove_file(&session.draft_path);
}

#[test]
fn stress_editor_headless_ui_event_flood() {
    let ctx = egui::Context::default();
    let palette = UiPalette::from_theme(theme::by_id(""));
    let mut cache = SyntaxCache::new();
    let mut session = fresh_editor("/tmp/nexterm-stress-ui.py");
    let mut origin = String::new();
    for i in 0..30 {
        origin.push_str(&format!(
            "{indent}def handler_{i}(value):  # 注释 {i}\n{indent}    return \"中文 🚀\" + str(value)\n",
            indent = if i % 5 == 0 { "" } else { "    " }
        ));
    }
    session.apply_loaded(
        origin.clone(),
        origin.len() as u64,
        false,
        origin.len() as u64,
        None,
    );

    // First frame grants focus to the code editor.
    editor_frame(&ctx, &mut session, &mut cache, &palette, vec![]);
    assert!(ctx.memory(|m| m.has_focus(session.text_edit_id())));

    let mut rng = Rng::new(0xED17_0F1A);
    for frame in 0..90 {
        let mut events = Vec::new();
        for _ in 0..rng.below(4) {
            match rng.below(13) {
                0..=4 => {
                    let text = ["a", "中", "🚀", " ", "\t", "\"", "(", "{"][rng.below(8)];
                    events.push(Event::Text(text.to_owned()));
                }
                5 => events.push(key_event(Key::Enter, Modifiers::NONE)),
                6 => events.push(key_event(Key::Backspace, Modifiers::NONE)),
                7 => {
                    let k = [
                        Key::ArrowLeft,
                        Key::ArrowRight,
                        Key::ArrowUp,
                        Key::ArrowDown,
                        Key::Home,
                        Key::End,
                    ][rng.below(6)];
                    events.push(key_event(k, Modifiers::NONE));
                }
                8 => events.push(key_event(Key::Tab, Modifiers::SHIFT)),
                9 => events.push(Event::Paste("粘贴 🚀\n第二行".to_owned())),
                10 => events.push(key_event(Key::Z, Modifiers::CTRL)),
                11 => events.push(key_event(Key::A, Modifiers::CTRL)),
                _ => events.push(key_event(Key::Delete, Modifiers::NONE)),
            }
        }
        editor_frame(&ctx, &mut session, &mut cache, &palette, events);

        if frame % 30 == 0 {
            session.search_query = ["a", "中", "def", "zzz"][rng.below(4)].to_owned();
            session.replace_query = "R".to_owned();
            session.case_sensitive = rng.next() & 1 == 0;
            session.update_search();
            let _ = session.replace_current();
            session.open_search();
            editor_frame(&ctx, &mut session, &mut cache, &palette, vec![]);
            session.close_search();
            session.jump_to_line(1 + rng.below(600));
            let _ = session.replace_all();
        }
        let chars = session.content.chars().count();
        assert!(
            chars < 200_000,
            "editor content exploded to {chars} chars at frame {frame}"
        );
        assert!(
            session.content.is_char_boundary(session.content.len()),
            "content must remain valid UTF-8"
        );
    }
    // Editing controls never silently corrupt the buffer into CRLF.
    assert!(!session.content.contains('\r'));
    let _ = std::fs::remove_file(&session.draft_path);
}

#[test]
fn stress_terminal_ansi_flood_search_and_transcript() {
    let ctx = egui::Context::default();
    let session = Session::spawn_local(&ctx, 80, 24, 1_500, test_shell()).expect("spawn pty");
    let mut rng = Rng::new(0xA115_0F0A);

    // Feed adversarial ANSI/VT traffic directly into the emulator grid.
    {
        let mut term = session.term.lock().expect("term lock");
        let mut processor: Processor = Processor::new();
        let mut chunk: Vec<u8> = Vec::new();
        for i in 0..4_000 {
            match i % 8 {
                0 => chunk.extend_from_slice(
                    format!(
                        "\x1b[38;5;{}mline {i} ERROR 中文 🚀 \x1b[0m\r\n",
                        i % 256
                    )
                    .as_bytes(),
                ),
                1 => chunk.extend_from_slice(
                    format!("line {i}: e\u{301} combining \t tab \u{200B} zw 世界\r\n").as_bytes(),
                ),
                2 => chunk.extend_from_slice(
                    b"\x1b[1;1H\x1b[2J\x1b[3;70r\x1b[5;5Hscroll region test\r\n\x1b[r",
                ),
                3 => chunk.extend_from_slice(
                    format!(
                        "\x1b]0;title {i}\x07\x1b[?1049h alt {i} \x1b[?1049l\x1b[?1000h\x1b[?1006h\x1b[?1007h\r\n"
                    )
                    .as_bytes(),
                ),
                4 => chunk.extend_from_slice(
                    format!("LONG {i} {}\r\n", "abcdefghij".repeat(12)).as_bytes(),
                ),
                5 => {
                    for _ in 0..64 {
                        chunk.push((rng.next() & 0xFF) as u8);
                    }
                    chunk.extend_from_slice(b"\x1b[0m\r\n");
                }
                6 => chunk.extend_from_slice(
                    b"\x1b[?1049h\x1b[2J\x1b[Halt screen \xe4\xb8\xad\xe6\x96\x87 \x1b[?1049l",
                ),
                _ => chunk.extend_from_slice(
                    format!(
                        "\x1b[{}G\x1b[{}A\x1b[{}B\x1b[{}C\x1b[{}D over\r\n",
                        1 + i % 80,
                        i % 5,
                        i % 3,
                        i % 10,
                        i % 7
                    )
                    .as_bytes(),
                ),
            }
            if chunk.len() > 16 * 1024 {
                processor.advance(&mut *term, &chunk);
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            processor.advance(&mut *term, &chunk);
        }
        // Reset parser/grid state (RIS) then write recognizable, well-formed content.
        processor.advance(&mut *term, b"\x18\x1bc\x1b[?1049l\x1b[?1000l\x1b[?1006l\x1b[?1007l\x1b[0m");
        for i in 0..300 {
            let line = format!("\x1b[32mstress line {i} 中文搜索 Error ERROR\x1b[0m\r\n");
            processor.advance(&mut *term, line.as_bytes());
        }
        let cols = term.grid().columns();
        let rows = term.grid().screen_lines();
        let hist = term.grid().history_size();
        assert_eq!(cols, 80);
        assert_eq!(rows, 24);
        assert!(hist <= 1_500, "history {hist} exceeded configured scrollback 1500");
    }

    // Search over the filled grid with tricky unicode / case / long queries.
    {
        let mut term = session.term.lock().expect("term lock");
        let cols = term.grid().columns();
        let top = term.grid().topmost_line().0;
        let bottom = term.grid().bottommost_line().0;
        let history = term.grid().history_size();
        let mut search = SearchState {
            open: true,
            ..Default::default()
        };
        for (query, case_sensitive) in [
            ("stress line 299", false),
            ("STRESS LINE", false),
            ("STRESS LINE", true),
            ("中文搜索", false),
            ("Error", false),
            ("error", true),
            ("不存在的查询词", false),
            ("中文 搜索", false),
            ("a", false),
            ("", false),
        ] {
            search.query = query.to_owned();
            search.case_sensitive = case_sensitive;
            search.matches.clear();
            search.update_matches(&term);
            for m in &search.matches {
                assert!(m.line.0 >= top && m.line.0 <= bottom, "match line out of grid");
                assert!(m.start_col <= m.end_col && m.end_col < cols, "match cols out of grid");
            }
            if !search.matches.is_empty() {
                assert!(search.current < search.matches.len());
                for _ in 0..30 {
                    search.jump_next(&mut term);
                    assert!(search.current < search.matches.len());
                }
                for _ in 0..30 {
                    search.jump_prev(&mut term);
                    assert!(search.current < search.matches.len());
                }
                search.jump_nearest_to_bottom(&mut term);
                assert_eq!(search.current, search.matches.len() - 1);
                assert!(term.grid().display_offset() <= history);
            }
        }
    }

    // Transcript extraction / formatting on a real grid never panics and stays consistent.
    let lines = {
        let term = session.term.lock().expect("term lock");
        transcript::extract_lines(&term)
    };
    assert!(!lines.is_empty());
    let record = TranscriptRecord {
        title: "stress".to_owned(),
        exported_at: "2026-12-25 00:00:00 UTC".to_owned(),
        source: "本地终端".to_owned(),
        line_count: lines.len(),
        lines,
    };
    for format in [TranscriptFormat::Markdown, TranscriptFormat::Text, TranscriptFormat::Json] {
        let out = transcript::format_transcript(&record, format).expect("format transcript");
        assert!(!out.is_empty());
        if format == TranscriptFormat::Json {
            let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid json");
            assert_eq!(parsed["title"], "stress");
        }
    }

    // Resize to extremes while the PTY is live: must not panic or wedge the lock.
    session.resize(2, 1, 8.0, 16.0, 1.0);
    {
        let mut term = session.term.lock().expect("term lock");
        let mut processor: Processor = Processor::new();
        processor.advance(&mut *term, b"tiny\x1b[31mred\x1b[0m\r\n");
        assert_eq!(term.grid().columns(), 2);
        assert_eq!(term.grid().screen_lines(), 1);
    }
    session.resize(400, 140, 8.0, 16.0, 1.0);
    {
        let mut term = session.term.lock().expect("term lock");
        let mut processor: Processor = Processor::new();
        processor.advance(&mut *term, b"large window content \xe4\xb8\xad\xe6\x96\x87\r\n");
        assert_eq!(term.grid().columns(), 400);
        assert_eq!(term.grid().screen_lines(), 140);
    }
}

#[test]
fn stress_pty_high_volume_output_with_resize() {
    let ctx = egui::Context::default();
    let session = Session::spawn_local(&ctx, 80, 24, 1_000, test_shell()).expect("spawn pty");
    std::thread::sleep(Duration::from_millis(250));
    let command = if cfg!(windows) {
        "for /L %i in (1,1,8000) do @echo STRESS-%i-abcdefghijklmnopqrstuvwxyz-0123456789\r\nexit\r\n"
    } else {
        "i=1; while [ $i -le 8000 ]; do echo STRESS-$i-abcdefghijklmnopqrstuvwxyz-0123456789; i=$((i+1)); done\nexit\n"
    };
    session.write(command.as_bytes());

    let deadline = Instant::now() + Duration::from_secs(40);
    let mut resizes = 0u32;
    while !session.exited.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        let cols = 40 + (resizes as usize * 7) % 80;
        let rows = 12 + (resizes as usize * 3) % 30;
        session.resize(cols, rows, 8.0, 16.0, 1.0);
        resizes += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.exited.load(std::sync::atomic::Ordering::SeqCst),
        "shell did not finish within timeout"
    );

    // Wait for the reader thread to drain the tail of the output.
    let tail_deadline = Instant::now() + Duration::from_secs(8);
    let mut found_tail = false;
    while Instant::now() < tail_deadline {
        let lines = {
            let term = session.term.lock().expect("term lock");
            transcript::extract_lines(&term)
        };
        if lines.iter().any(|l| l.contains("STRESS-8000")) {
            found_tail = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    assert!(found_tail, "tail of the flood output was never rendered");
    {
        let term = session.term.lock().expect("term lock");
        let hist = term.grid().history_size();
        assert!(hist <= 1_000, "history {hist} exceeded configured scrollback 1000");
        assert!(term.grid().columns() >= 2);
        assert!(term.grid().screen_lines() >= 1);
    }
}

#[test]
fn stress_pty_session_churn() {
    let ctx = egui::Context::default();
    for i in 0..10 {
        let session = Session::spawn_local(&ctx, 80, 24, 1_000, test_shell()).expect("spawn pty");
        if i % 3 == 0 {
            session.write(b"exit\r\n");
        }
        drop(session);
    }
    let sessions: Vec<Session> = (0..6)
        .map(|_| Session::spawn_local(&ctx, 60, 20, 1_000, test_shell()).expect("spawn pty"))
        .collect();
    std::thread::sleep(Duration::from_millis(80));
    drop(sessions);
    std::thread::sleep(Duration::from_millis(150));
}

#[test]
fn stress_sftp_panel_event_flood_and_headless_ui() {
    let ctx = egui::Context::default();
    let palette = UiPalette::from_theme(theme::by_id(""));
    let mut panel = SftpPanel::new();
    let (tx, _rx) = mpsc::channel();
    let mut rng = Rng::new(0x5F70_9A11);

    for step in 0..300usize {
        match rng.below(9) {
            0 => panel.handle_event(SftpEvent::Connected(Err(format!(
                "连接失败 {} 🚀\n{}",
                step,
                "x".repeat(step * 8)
            )))),
            1 => panel.handle_event(SftpEvent::Status {
                message: if step % 3 == 0 {
                    format!("传输失败：远端路径不可写 {}", "长".repeat(step % 30))
                } else {
                    format!("已上传到 /remote/dir/file-{step}.bin")
                },
                refresh: step % 2 == 0,
                transfer_done: true,
            }),
            2 => panel.handle_event(SftpEvent::Progress {
                done: rng.next(),
                total: rng.next() % 3,
            }),
            3 => {
                let entries: Vec<RemoteEntry> = (0..(step % 12))
                    .map(|k| RemoteEntry {
                        name: format!("文件-{step}-{k}-{}", "长".repeat((step + k) % 25)),
                        is_dir: k % 2 == 0,
                        size: rng.next(),
                    })
                    .collect();
                panel.handle_event(SftpEvent::Listed {
                    path: format!("/very/deep/{}", "目录/".repeat(step % 5)),
                    result: Ok(entries),
                });
            }
            4 => panel.handle_event(SftpEvent::Listed {
                path: "/x".to_owned(),
                result: Err("permission denied".to_owned()),
            }),
            5 => panel.handle_event(SftpEvent::Connected(Err(String::new()))),
            6 => panel.handle_event(SftpEvent::Status {
                message: String::new(),
                refresh: false,
                transfer_done: false,
            }),
            7 => panel.open = !panel.open,
            _ => panel.start_upload_file(
                Path::new(&format!(
                    "/definitely/missing/{}-{}.txt",
                    step,
                    "深".repeat(step % 20)
                )),
                step as u64,
                &tx,
                &ctx,
            ),
        }

        if step % 10 == 0 {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360.0, 760.0))),
                ..Default::default()
            };
            let ui_ctx = ctx.clone();
            let ui_tx = tx.clone();
            let palette_ref = &palette;
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = panel.ui(ui, &ui_ctx, 7, &ui_tx, None, palette_ref);
            });
            out.textures_delta.clear();
        }
    }
}

#[test]
fn stress_parsers_settings_and_highlight_fuzz() {
    let fragments = [
        "Host ",
        "HostName ",
        "Port ",
        "User ",
        "IdentityFile ",
        "LocalForward ",
        "ProxyJump ",
        "Host *",
        "Host !bad",
        "    ",
        "abcdef",
        "=",
        ":",
        "@",
        ",",
        "# comment",
        "127.0.0.1",
        "::1",
        "[::1]:2222",
        "host:0",
        "host:65535",
        "host:99999",
        "65536",
        "中文主机",
        "🚀",
        "\0",
        "\t",
        "\r\n",
        "用户@主机:2222",
        "~/.ssh/id_ed25519",
    ];
    let mut rng = Rng::new(0xF022_7E57);
    for _ in 0..600 {
        let mut text = String::new();
        for _ in 0..rng.below(12) {
            text.push_str(fragments[rng.below(fragments.len())]);
            if rng.next() & 1 == 0 {
                text.push('\n');
            }
        }
        let profiles = profiles::parse_ssh_config_str(&text);
        for p in &profiles {
            assert!(!p.name.is_empty());
            if let profiles::SessionKind::Ssh { host, port, username, .. } = &p.kind {
                assert!(!host.trim().is_empty());
                assert!(*port > 0);
                assert!(!username.is_empty());
            }
        }
        match profiles::parse_jump_hosts(&text) {
            Ok(jumps) => {
                for j in &jumps {
                    assert!(!j.host.trim().is_empty());
                    assert!(j.port > 0);
                }
                let formatted = profiles::format_jump_hosts(&jumps);
                let reparsed = profiles::parse_jump_hosts(&formatted);
                assert!(reparsed.is_ok(), "formatted jump hosts must reparse: {formatted:?}");
            }
            Err(err) => assert!(!err.is_empty()),
        }
        match profiles::parse_port_forwards(&text) {
            Ok(forwards) => {
                for f in &forwards {
                    assert!(f.local_port > 0 && f.remote_port > 0);
                    assert!(!f.remote_host.trim().is_empty());
                }
                let formatted = profiles::format_port_forwards(&forwards);
                let reparsed = profiles::parse_port_forwards(&formatted);
                assert!(reparsed.is_ok(), "formatted forwards must reparse: {formatted:?}");
            }
            Err(err) => assert!(!err.is_empty()),
        }
    }

    // Settings survive every extreme finite / non-finite combination after sanitize.
    let floats = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -1.0e30,
        0.0,
        -0.0,
        1.0e30,
        14.0,
        1.2,
    ];
    let langs = ["", "zh", "en", "EN", "fr", "中文", "e n"];
    for &font in &floats {
        for &lh in &floats {
            for lang in langs {
                for &scrollback in &[0usize, 1, 999, 1_000, 10_000, 50_000, 50_001, usize::MAX] {
                    let mut s = Settings {
                        theme_id: "no-such-theme-\u{0}".to_owned(),
                        font_size: font,
                        line_height: lh,
                        mono_font: Some("   ".to_owned()),
                        cjk_font: Some(String::new()),
                        default_shell: Some("\t".to_owned()),
                        transcript_dir: Some(" ".to_owned()),
                        sidebar_open: true,
                        language: lang.to_owned(),
                        auto_record: true,
                        log_highlight: false,
                        ssh_auto_reconnect: true,
                        scrollback_lines: scrollback,
                    };
                    s.sanitize();
                    assert!(s.font_size.is_finite());
                    assert!((MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&s.font_size));
                    assert!(s.line_height.is_finite());
                    assert!((MIN_LINE_HEIGHT..=MAX_LINE_HEIGHT).contains(&s.line_height));
                    assert!((1_000..=MAX_SCROLLBACK_LINES).contains(&s.scrollback_lines));
                    assert!(s.language == "zh" || s.language == "en");
                    assert!(s.mono_font.is_none() && s.cjk_font.is_none());
                    assert!(s.default_shell.is_none() && s.transcript_dir.is_none());
                    let json = serde_json::to_string(&s).expect("serialize sanitized settings");
                    let decoded: Settings = serde_json::from_str(&json).expect("deserialize");
                    assert_eq!(decoded, s);
                }
            }
        }
    }

    // Highlight scanners on adversarial rows (long words, URLs and unicode at boundaries).
    let mut hl_rng = Rng::new(0x4017_1E57);
    let alphabet: Vec<char> = "abcXYZ0123 _-:/.?=()[]{}<>\"'`\\\t中文🚀\u{301}"
        .chars()
        .collect();
    for _ in 0..400 {
        let len = hl_rng.below(400);
        let mut row: Vec<char> = (0..len)
            .map(|_| alphabet[hl_rng.below(alphabet.len())])
            .collect();
        if hl_rng.next() & 1 == 0 && len > 12 {
            let pos = hl_rng.below(len - 8);
            for (k, ch) in "https://".chars().enumerate() {
                row[pos + k] = ch;
            }
        }
        let colors = scan_log_highlights(&row);
        assert_eq!(colors.len(), row.len());
        for col in [0usize, len / 2, len.saturating_sub(1), len, len + 5] {
            if let Some((start, end, url)) = find_url_at_col(&row, col) {
                assert!(start < end && end <= row.len());
                assert!(col >= start && col < end);
                assert!(url.starts_with("http://") || url.starts_with("https://"));
                assert!(url.len() > 8);
            }
        }
    }
}

#[test]
fn stress_transcript_fences_and_large_records() {
    // Output containing BOTH ``` and ~~~~ must not be able to break out of a Markdown fence.
    let lines: Vec<String> = (0..5_000)
        .map(|i| match i {
            10 => "```rust".to_owned(),
            42 => "~~~~".to_owned(),
            3_000 => "fn main() { println!(\"``` and ~~~~\"); }".to_owned(),
            _ => format!("line {i} 中文输出 🚀 {}", "x".repeat(i % 120)),
        })
        .collect();
    let record = TranscriptRecord {
        title: "fence stress".to_owned(),
        exported_at: "2026-12-25 00:00:00 UTC".to_owned(),
        source: "本地终端".to_owned(),
        line_count: lines.len(),
        lines: lines.clone(),
    };
    let md = transcript::format_transcript(&record, TranscriptFormat::Markdown).unwrap();
    let body = md.split("## 终端输出记录\n\n").nth(1).expect("markdown body");
    let opening = body.lines().next().expect("opening fence line");
    let fence_len = opening.chars().take_while(|c| *c == '`').count();
    assert!(fence_len >= 3, "expected a backtick fence, got {opening:?}");
    assert!(opening[fence_len..].starts_with("text"));
    let max_run = lines
        .iter()
        .flat_map(|l| l.split(|c| c != '`'))
        .map(str::len)
        .max()
        .unwrap_or(0);
    assert!(
        fence_len > max_run,
        "fence of {fence_len} backticks can be closed by content containing a run of {max_run}"
    );

    // build_debug_prompt fences have the same requirement for selected text and context.
    let selected = "```\n~~~~\nsome error output 中文 🚀";
    let recent: Vec<String> = (0..60)
        .map(|i| if i == 59 { "~~~~ context".to_owned() } else { format!("ctx {i}") })
        .collect();
    let prompt = transcript::build_debug_prompt("t", "s", selected, &recent);
    for section_marker in ["### 选中的关键输出 / 报错\n", "### 最近终端上下文\n"] {
        let section = prompt.split(section_marker).nth(1).expect("section present");
        let opening = section.lines().next().expect("fence line");
        let fence_len = opening.chars().take_while(|c| *c == '`').count();
        assert!(fence_len >= 3, "expected backtick fence, got {opening:?}");
    }

    // Huge JSON roundtrip.
    let json = transcript::format_transcript(&record, TranscriptFormat::Json).unwrap();
    let parsed: TranscriptRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.lines.len(), lines.len());
    assert_eq!(parsed.lines[42], "~~~~");

    // Auto transcript filename sanitization keeps the path inside the requested directory.
    let dir = std::env::temp_dir().join(format!("nexterm-stress-transcript-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for title in ["", "   ", "a/b\\c:d*e?f\"g<h>i|j", "🚀🚀🚀", &"长标题".repeat(50), "..", "."] {
        let path = transcript::make_auto_transcript_path(&dir, title);
        assert_eq!(path.parent(), Some(dir.as_path()));
        let name = path.file_name().and_then(|n| n.to_str()).expect("utf8 name");
        assert!(name.starts_with("auto_") && name.ends_with(".md"));
        assert!(!name.contains('/') && !name.contains('\\') && !name.contains(".."));
    }
    let sample_path = transcript::make_auto_transcript_path(&dir, "agent: session");
    transcript::write_auto_transcript(&sample_path, "agent: session", "本地终端", vec!["$ ls".to_owned()])
        .expect("write auto transcript");
    let preview = transcript::read_preview(&sample_path, 10_000).expect("read preview");
    assert!(preview.contains("$ ls"));
    let resume = transcript::build_agent_resume_prompt(&sample_path);
    assert!(resume.contains("agent"));
    let _ = std::fs::remove_dir_all(&dir);
}
