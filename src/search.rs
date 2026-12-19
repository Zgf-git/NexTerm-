use alacritty_terminal::Term;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;

use crate::session::EventProxy;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: Line,
    pub start_col: usize,
    pub end_col: usize, // inclusive
}

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub current: usize,
    pub focus_input: bool,
}

impl SearchState {
    pub fn open_and_focus(&mut self) {
        self.open = true;
        self.focus_input = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus_input = false;
    }

    pub fn update_matches(&mut self, term: &Term<EventProxy>) {
        self.matches.clear();
        if self.query.is_empty() {
            self.current = 0;
            return;
        }

        let needle = if self.case_sensitive {
            self.query.clone()
        } else {
            self.query.to_lowercase()
        };
        if needle.is_empty() {
            self.current = 0;
            return;
        }

        let grid = term.grid();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        let cols = grid.columns();

        for line_idx in top..=bottom {
            let line = Line(line_idx);
            let row = &grid[line];

            // Build row haystack while mapping each cell's byte span to its (start_col, end_col).
            let mut haystack = String::new();
            let mut byte_to_col: Vec<(usize, usize, usize)> = Vec::new(); // (byte_start, col_start, col_end)

            for col in 0..cols {
                let cell = &row[Column(col)];
                if cell.flags.intersects(
                    Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
                ) {
                    continue;
                }
                let col_end = if cell.flags.contains(Flags::WIDE_CHAR) && col + 1 < cols {
                    col + 1
                } else {
                    col
                };
                let byte_start = haystack.len();
                if self.case_sensitive {
                    haystack.push(cell.c);
                    if let Some(zw) = cell.zerowidth() {
                        for ch in zw {
                            haystack.push(*ch);
                        }
                    }
                } else {
                    for lc in cell.c.to_lowercase() {
                        haystack.push(lc);
                    }
                    if let Some(zw) = cell.zerowidth() {
                        for ch in zw {
                            for lc in ch.to_lowercase() {
                                haystack.push(lc);
                            }
                        }
                    }
                }
                byte_to_col.push((byte_start, col, col_end));
            }

            let mut search_from = 0;
            while search_from < haystack.len() {
                let Some(rel) = haystack[search_from..].find(&needle) else {
                    break;
                };
                let match_start = search_from + rel;
                let match_end = match_start + needle.len();

                if let (Some(start_col), Some(end_col)) = (
                    col_for_byte(&byte_to_col, match_start, false),
                    col_for_byte(&byte_to_col, match_end.saturating_sub(1), true),
                ) {
                    self.matches.push(SearchMatch {
                        line,
                        start_col,
                        end_col,
                    });
                }

                // Advance by at least one char to allow finding subsequent matches.
                let step = haystack[match_start..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
                search_from = match_start + step;
            }
        }

        if self.matches.is_empty() {
            self.current = 0;
        } else if self.current >= self.matches.len() {
            self.current = self.matches.len() - 1;
        }
    }

    pub fn jump_next(&mut self, term: &mut Term<EventProxy>) {
        if self.matches.is_empty() {
            return;
        }
        self.current = (self.current + 1) % self.matches.len();
        self.scroll_to_current(term);
    }

    pub fn jump_prev(&mut self, term: &mut Term<EventProxy>) {
        if self.matches.is_empty() {
            return;
        }
        if self.current == 0 {
            self.current = self.matches.len() - 1;
        } else {
            self.current -= 1;
        }
        self.scroll_to_current(term);
    }

    pub fn jump_nearest_to_bottom(&mut self, term: &mut Term<EventProxy>) {
        if self.matches.is_empty() {
            return;
        }
        self.current = self.matches.len() - 1;
        self.scroll_to_current(term);
    }

    pub fn scroll_to_current(&self, term: &mut Term<EventProxy>) {
        let Some(m) = self.matches.get(self.current) else {
            return;
        };
        let grid = term.grid();
        let screen_lines = grid.screen_lines() as i32;
        let history_size = grid.history_size() as i32;
        let current_offset = grid.display_offset() as i32;

        // Visible lines satisfy: -display_offset <= line < screen_lines - display_offset.
        // Center the match vertically when possible.
        let desired_offset = (screen_lines / 2 - m.line.0).clamp(0, history_size);
        let delta = desired_offset - current_offset;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// Returns `Some(true)` if `point` is inside the active match,
    /// `Some(false)` if inside another match, or `None`.
    pub fn match_kind_at(&self, point: Point) -> Option<bool> {
        if !self.open || self.matches.is_empty() {
            return None;
        }
        let col = point.column.0;
        let mut matched = false;
        for (idx, m) in self.matches.iter().enumerate() {
            if m.line == point.line && col >= m.start_col && col <= m.end_col {
                if idx == self.current {
                    return Some(true);
                }
                matched = true;
            }
        }
        if matched { Some(false) } else { None }
    }
}

fn col_for_byte(entries: &[(usize, usize, usize)], byte_pos: usize, want_end: bool) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let idx = match entries.binary_search_by_key(&byte_pos, |e| e.0) {
        Ok(i) => i,
        Err(0) => 0,
        Err(i) => i - 1,
    };
    let entry = entries.get(idx)?;
    Some(if want_end { entry.2 } else { entry.1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_for_byte_maps_ascii_and_wide() {
        // 'a' at byte 0 (col 0..0), '中' at byte 1..4 (col 1..2), 'b' at byte 4 (col 3..3)
        let entries = vec![(0, 0, 0), (1, 1, 2), (4, 3, 3)];
        assert_eq!(col_for_byte(&entries, 0, false), Some(0));
        assert_eq!(col_for_byte(&entries, 1, false), Some(1));
        assert_eq!(col_for_byte(&entries, 3, true), Some(2));
        assert_eq!(col_for_byte(&entries, 4, true), Some(3));
    }
}
