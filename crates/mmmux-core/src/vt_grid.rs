//! Lightweight VT100/ANSI/OSC-7501 cell buffer engine with dirty-row bitmask
//! tracking and incremental `DirtyRowPatch` serialization for the NSH `<Canvas>`
//! terminal escape hatch.

use crate::session_kernel::{Osc7501Event, parse_osc7501_events};
use mmmux_proto::pty_attach::PTY_MAX_RESIZE_DIM;
use serde::{Deserialize, Serialize};

const MAX_CSI_BYTES: usize = 256;
const MAX_OSC_BYTES: usize = 4096;
const TAB_WIDTH: u16 = 8;

/// Terminal cell color representation supporting default, 16/256-color indexed,
/// and 24-bit truecolor RGB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VtColor {
    #[default]
    Default,
    Indexed {
        index: u8,
    },
    Rgb {
        r: u8,
        g: u8,
        b: u8,
    },
}

/// Visual attributes attached to a terminal cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtCellAttrs {
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    #[serde(default)]
    pub fg: VtColor,
    #[serde(default)]
    pub bg: VtColor,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl VtCellAttrs {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Single character cell inside [`VtGrid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtCell {
    pub ch: char,
    pub attrs: VtCellAttrs,
}

impl Default for VtCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            attrs: VtCellAttrs::default(),
        }
    }
}

/// Contiguous run of cells on one row sharing identical [`VtCellAttrs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtStyleRun {
    pub col: u16,
    pub text: String,
    pub attrs: VtCellAttrs,
}

/// Serialized representation of a single dirty row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyRow {
    pub row: u16,
    pub runs: Vec<VtStyleRun>,
}

/// Incremental row patch emitted by [`VtGrid::take_dirty_patch`] and consumed
/// by the NSH `<Canvas>` terminal renderer over `mmmux-bridge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyRowPatch {
    pub cols: u16,
    pub rows: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub full_redraw: bool,
    pub revision: u64,
    pub dirty_rows: Vec<DirtyRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub osc7501: Option<Osc7501Event>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEsc,
    Charset,
}

/// Lightweight VT100/ANSI/OSC-7501 cell grid buffer.
#[derive(Debug, Clone)]
pub struct VtGrid {
    cols: u16,
    rows: u16,
    cells: Vec<VtCell>,
    cursor_row: u16,
    cursor_col: u16,
    cursor_visible: bool,
    pending_wrap: bool,
    attrs: VtCellAttrs,
    saved_cursor: Option<(u16, u16, VtCellAttrs)>,
    scroll_top: u16,
    scroll_bottom: u16,
    dirty_rows: Vec<u64>,
    full_redraw: bool,
    cursor_dirty: bool,
    revision: u64,
    state: ParseState,
    csi_buf: Vec<u8>,
    osc_buf: Vec<u8>,
    utf8_buf: [u8; 4],
    utf8_len: u8,
    utf8_expected: u8,
    osc7501_queue: Vec<Osc7501Event>,
    last_osc7501: Option<Osc7501Event>,
    osc7501_dirty: bool,
}

impl VtGrid {
    /// Create a blank terminal grid clamped to `1..=PTY_MAX_RESIZE_DIM`.
    pub fn new(cols: u16, rows: u16) -> Self {
        let cols = clamp_dim(cols);
        let rows = clamp_dim(rows);
        let cell_count = usize::from(cols) * usize::from(rows);
        let bitmap_words = usize::from(rows).div_ceil(64);
        let mut grid = Self {
            cols,
            rows,
            cells: vec![VtCell::default(); cell_count],
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            pending_wrap: false,
            attrs: VtCellAttrs::default(),
            saved_cursor: None,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            dirty_rows: vec![0; bitmap_words],
            full_redraw: true,
            cursor_dirty: true,
            revision: 0,
            state: ParseState::Ground,
            csi_buf: Vec::with_capacity(64),
            osc_buf: Vec::with_capacity(128),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            osc7501_queue: Vec::new(),
            last_osc7501: None,
            osc7501_dirty: false,
        };
        grid.mark_all_dirty();
        grid
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// Returns `(row, col)` zero-based cursor coordinates.
    pub fn cursor(&self) -> (u16, u16) {
        (self.cursor_row, self.cursor_col)
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Returns inclusive `(top, bottom)` zero-based scrolling region rows.
    pub fn scroll_region(&self) -> (u16, u16) {
        (self.scroll_top, self.scroll_bottom)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn cell(&self, row: u16, col: u16) -> Option<&VtCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells.get(self.cell_index(row, col))
    }

    /// Return the right-trimmed text of `row`.
    pub fn row_text(&self, row: u16) -> String {
        if row >= self.rows {
            return String::new();
        }
        let start = self.cell_index(row, 0);
        let end = start + usize::from(self.cols);
        let mut line: String = self.cells[start..end].iter().map(|c| c.ch).collect();
        let trimmed_len = line.trim_end_matches(' ').len();
        line.truncate(trimmed_len);
        line
    }

    pub fn is_row_dirty(&self, row: u16) -> bool {
        if row >= self.rows {
            return false;
        }
        let word = usize::from(row) / 64;
        let bit = usize::from(row) % 64;
        self.dirty_rows
            .get(word)
            .is_some_and(|w| (w & (1u64 << bit)) != 0)
    }

    pub fn dirty_row_bitmap(&self) -> &[u64] {
        &self.dirty_rows
    }

    pub fn dirty_row_indices(&self) -> Vec<u16> {
        let mut out = Vec::new();
        for row in 0..self.rows {
            if self.is_row_dirty(row) {
                out.push(row);
            }
        }
        out
    }

    pub fn mark_row_dirty(&mut self, row: u16) {
        if row >= self.rows {
            return;
        }
        let word = usize::from(row) / 64;
        let bit = usize::from(row) % 64;
        if let Some(entry) = self.dirty_rows.get_mut(word) {
            *entry |= 1u64 << bit;
        }
    }

    pub fn mark_all_dirty(&mut self) {
        for row in 0..self.rows {
            self.mark_row_dirty(row);
        }
    }

    pub fn clear_dirty(&mut self) {
        self.dirty_rows.fill(0);
        self.full_redraw = false;
        self.cursor_dirty = false;
        self.osc7501_dirty = false;
    }

    pub fn last_osc7501(&self) -> Option<&Osc7501Event> {
        self.last_osc7501.as_ref()
    }

    pub fn take_osc7501_events(&mut self) -> Vec<Osc7501Event> {
        std::mem::take(&mut self.osc7501_queue)
    }

    /// Feed raw PTY output bytes through the incremental VT100/ANSI/OSC-7501 parser.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let prev_cursor = (self.cursor_row, self.cursor_col, self.cursor_visible);
        for &byte in bytes {
            self.process_byte(byte);
        }
        if prev_cursor != (self.cursor_row, self.cursor_col, self.cursor_visible) {
            self.cursor_dirty = true;
            self.bump_revision();
        }
    }

    /// Resize the grid, preserving top-left overlapping cells and marking all rows dirty.
    pub fn resize(&mut self, new_cols: u16, new_rows: u16) {
        let new_cols = clamp_dim(new_cols);
        let new_rows = clamp_dim(new_rows);
        if new_cols == self.cols && new_rows == self.rows {
            self.full_redraw = true;
            self.mark_all_dirty();
            self.cursor_dirty = true;
            self.bump_revision();
            return;
        }
        let mut next = vec![VtCell::default(); usize::from(new_cols) * usize::from(new_rows)];
        let copy_rows = self.rows.min(new_rows);
        let copy_cols = self.cols.min(new_cols);
        for r in 0..copy_rows {
            let src_start = usize::from(r) * usize::from(self.cols);
            let dst_start = usize::from(r) * usize::from(new_cols);
            let count = usize::from(copy_cols);
            next[dst_start..dst_start + count]
                .copy_from_slice(&self.cells[src_start..src_start + count]);
        }
        self.cols = new_cols;
        self.rows = new_rows;
        self.cells = next;
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.pending_wrap = false;
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        if let Some((sr, sc, sa)) = self.saved_cursor {
            self.saved_cursor = Some((sr.min(new_rows - 1), sc.min(new_cols - 1), sa));
        }
        self.dirty_rows = vec![0; usize::from(new_rows).div_ceil(64)];
        self.full_redraw = true;
        self.cursor_dirty = true;
        self.mark_all_dirty();
        self.bump_revision();
    }

    /// Build a full-grid patch without mutating dirty state.
    pub fn snapshot_patch(&self) -> DirtyRowPatch {
        let dirty_rows = (0..self.rows).map(|r| self.encode_row(r)).collect();
        DirtyRowPatch {
            cols: self.cols,
            rows: self.rows,
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
            cursor_visible: self.cursor_visible,
            full_redraw: true,
            revision: self.revision,
            dirty_rows,
            osc7501: self.last_osc7501.clone(),
        }
    }

    /// Return an incremental patch containing only dirty rows (or all rows if
    /// `full_redraw` is set), then clear dirty state. Returns `None` when no
    /// rows, cursor position, or OSC 7501 status changed since the last drain.
    pub fn take_dirty_patch(&mut self) -> Option<DirtyRowPatch> {
        let has_dirty_rows = self.dirty_rows.iter().any(|&w| w != 0);
        if !self.full_redraw && !has_dirty_rows && !self.cursor_dirty && !self.osc7501_dirty {
            return None;
        }
        let full = self.full_redraw;
        let rows_to_emit = if full {
            (0..self.rows).collect::<Vec<u16>>()
        } else {
            self.dirty_row_indices()
        };
        let dirty_rows = rows_to_emit
            .into_iter()
            .map(|r| self.encode_row(r))
            .collect();
        let osc7501 = if self.osc7501_dirty {
            self.last_osc7501.clone()
        } else {
            None
        };
        let patch = DirtyRowPatch {
            cols: self.cols,
            rows: self.rows,
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
            cursor_visible: self.cursor_visible,
            full_redraw: full,
            revision: self.revision,
            dirty_rows,
            osc7501,
        };
        self.clear_dirty();
        Some(patch)
    }

    fn cell_index(&self, row: u16, col: u16) -> usize {
        usize::from(row) * usize::from(self.cols) + usize::from(col)
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    fn encode_row(&self, row: u16) -> DirtyRow {
        let start = self.cell_index(row, 0);
        let slice = &self.cells[start..start + usize::from(self.cols)];
        let default_attrs = VtCellAttrs::default();

        // Trim trailing blank cells that carry default attributes.
        let mut active_len = slice.len();
        while active_len > 0 {
            let cell = &slice[active_len - 1];
            if cell.ch == ' ' && cell.attrs == default_attrs {
                active_len -= 1;
            } else {
                break;
            }
        }

        let mut runs = Vec::new();
        let mut col = 0usize;
        while col < active_len {
            let attrs = slice[col].attrs;
            let run_start = col;
            let mut text = String::new();
            while col < active_len && slice[col].attrs == attrs {
                text.push(slice[col].ch);
                col += 1;
            }
            runs.push(VtStyleRun {
                col: run_start as u16,
                text,
                attrs,
            });
        }

        DirtyRow { row, runs }
    }

    fn process_byte(&mut self, byte: u8) {
        match self.state {
            ParseState::Ground => self.process_ground(byte),
            ParseState::Escape => self.process_escape(byte),
            ParseState::Csi => self.process_csi(byte),
            ParseState::Osc => self.process_osc(byte),
            ParseState::OscEsc => self.process_osc_esc(byte),
            ParseState::Charset => {
                self.state = ParseState::Ground;
            }
        }
    }

    fn process_ground(&mut self, byte: u8) {
        if self.utf8_expected > 0 {
            if (byte & 0xC0) == 0x80 {
                let idx = usize::from(self.utf8_len);
                if idx < 4 {
                    self.utf8_buf[idx] = byte;
                    self.utf8_len += 1;
                }
                if self.utf8_len == self.utf8_expected {
                    let slice = &self.utf8_buf[..usize::from(self.utf8_len)];
                    if let Ok(s) = std::str::from_utf8(slice)
                        && let Some(ch) = s.chars().next()
                    {
                        self.put_char(ch);
                    }
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                }
                return;
            }
            // Malformed continuation: drop partial sequence and re-process byte.
            self.utf8_len = 0;
            self.utf8_expected = 0;
        }

        match byte {
            0x07 => {} // BEL
            0x08 => {
                self.pending_wrap = false;
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                }
            }
            0x09 => {
                self.pending_wrap = false;
                let next_tab = ((self.cursor_col / TAB_WIDTH) + 1) * TAB_WIDTH;
                self.cursor_col = next_tab.min(self.cols - 1);
            }
            0x0A..=0x0C => {
                self.pending_wrap = false;
                self.line_feed();
            }
            0x0D => {
                self.pending_wrap = false;
                self.cursor_col = 0;
            }
            0x1B => {
                self.state = ParseState::Escape;
            }
            0x00..=0x1F | 0x7F => {}
            0x20..=0x7E => {
                self.put_char(byte as char);
            }
            0xC2..=0xDF => {
                self.utf8_buf[0] = byte;
                self.utf8_len = 1;
                self.utf8_expected = 2;
            }
            0xE0..=0xEF => {
                self.utf8_buf[0] = byte;
                self.utf8_len = 1;
                self.utf8_expected = 3;
            }
            0xF0..=0xF4 => {
                self.utf8_buf[0] = byte;
                self.utf8_len = 1;
                self.utf8_expected = 4;
            }
            _ => {}
        }
    }

    fn process_escape(&mut self, byte: u8) {
        match byte {
            b'[' => {
                self.csi_buf.clear();
                self.state = ParseState::Csi;
            }
            b']' => {
                self.osc_buf.clear();
                self.state = ParseState::Osc;
            }
            b'(' | b')' | b'*' | b'+' => {
                self.state = ParseState::Charset;
            }
            b'7' => {
                self.saved_cursor = Some((self.cursor_row, self.cursor_col, self.attrs));
                self.state = ParseState::Ground;
            }
            b'8' => {
                if let Some((r, c, a)) = self.saved_cursor {
                    self.cursor_row = r.min(self.rows - 1);
                    self.cursor_col = c.min(self.cols - 1);
                    self.attrs = a;
                    self.pending_wrap = false;
                }
                self.state = ParseState::Ground;
            }
            b'D' => {
                self.pending_wrap = false;
                self.line_feed();
                self.state = ParseState::Ground;
            }
            b'E' => {
                self.pending_wrap = false;
                self.cursor_col = 0;
                self.line_feed();
                self.state = ParseState::Ground;
            }
            b'M' => {
                self.pending_wrap = false;
                self.reverse_index();
                self.state = ParseState::Ground;
            }
            b'c' => {
                self.full_reset();
                self.state = ParseState::Ground;
            }
            0x1B => {
                // Stay in Escape state.
            }
            _ => {
                self.state = ParseState::Ground;
            }
        }
    }

    fn process_csi(&mut self, byte: u8) {
        if byte == 0x1B {
            self.csi_buf.clear();
            self.state = ParseState::Escape;
            return;
        }
        if (0x40..=0x7E).contains(&byte) {
            let params = std::mem::take(&mut self.csi_buf);
            self.state = ParseState::Ground;
            self.dispatch_csi(&params, byte);
            return;
        }
        if self.csi_buf.len() < MAX_CSI_BYTES {
            self.csi_buf.push(byte);
        } else {
            // Abort runaway CSI sequence cleanly.
            self.csi_buf.clear();
            self.state = ParseState::Ground;
        }
    }

    fn process_osc(&mut self, byte: u8) {
        match byte {
            0x07 => {
                let raw = std::mem::take(&mut self.osc_buf);
                self.state = ParseState::Ground;
                self.dispatch_osc(&raw);
            }
            0x1B => {
                self.state = ParseState::OscEsc;
            }
            _ => {
                if self.osc_buf.len() < MAX_OSC_BYTES {
                    self.osc_buf.push(byte);
                }
            }
        }
    }

    fn process_osc_esc(&mut self, byte: u8) {
        if byte == b'\\' {
            let raw = std::mem::take(&mut self.osc_buf);
            self.state = ParseState::Ground;
            self.dispatch_osc(&raw);
        } else {
            // Not ST: keep going or re-dispatch ESC.
            self.osc_buf.clear();
            self.state = ParseState::Escape;
            self.process_escape(byte);
        }
    }

    fn dispatch_osc(&mut self, raw: &[u8]) {
        if !raw.starts_with(b"7501;") {
            return;
        }
        let framed = format!("\x1b]{}\x07", String::from_utf8_lossy(raw));
        let parsed = parse_osc7501_events(&framed);
        if !parsed.is_empty() {
            for ev in parsed {
                self.last_osc7501 = Some(ev.clone());
                self.osc7501_queue.push(ev);
            }
            self.osc7501_dirty = true;
            self.bump_revision();
        }
    }

    fn dispatch_csi(&mut self, raw_params: &[u8], final_byte: u8) {
        let param_str = String::from_utf8_lossy(raw_params);
        let private = param_str.starts_with('?');
        let cleaned = if private { &param_str[1..] } else { &param_str };

        if private {
            if matches!(final_byte, b'h' | b'l') {
                let show = final_byte == b'h';
                for part in cleaned.split(';').filter(|p| !p.is_empty()) {
                    if part == "25" && self.cursor_visible != show {
                        self.cursor_visible = show;
                        self.cursor_dirty = true;
                        self.bump_revision();
                    }
                }
            }
            return;
        }

        let num_at = |idx: usize, default: u16| -> u16 {
            cleaned
                .split(';')
                .nth(idx)
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(default)
        };
        let raw_num_at = |idx: usize, default: u16| -> u16 {
            cleaned
                .split(';')
                .nth(idx)
                .and_then(|s| {
                    if s.is_empty() {
                        None
                    } else {
                        s.parse::<u16>().ok()
                    }
                })
                .unwrap_or(default)
        };

        match final_byte {
            b'A' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                let top = if self.cursor_row >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.cursor_row = self.cursor_row.saturating_sub(n).max(top);
            }
            b'B' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                let bottom = if self.cursor_row <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows - 1
                };
                self.cursor_row = self.cursor_row.saturating_add(n).min(bottom);
            }
            b'C' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.cursor_col = self.cursor_col.saturating_add(n).min(self.cols - 1);
            }
            b'D' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            b'E' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.cursor_row = self.cursor_row.saturating_add(n).min(self.rows - 1);
                self.cursor_col = 0;
            }
            b'F' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.cursor_row = self.cursor_row.saturating_sub(n);
                self.cursor_col = 0;
            }
            b'G' => {
                self.pending_wrap = false;
                self.cursor_col = num_at(0, 1).saturating_sub(1).min(self.cols - 1);
            }
            b'H' | b'f' => {
                self.pending_wrap = false;
                let row = num_at(0, 1).saturating_sub(1).min(self.rows - 1);
                let col = num_at(1, 1).saturating_sub(1).min(self.cols - 1);
                self.cursor_row = row;
                self.cursor_col = col;
            }
            b'd' => {
                self.pending_wrap = false;
                self.cursor_row = num_at(0, 1).saturating_sub(1).min(self.rows - 1);
            }
            b'J' => {
                self.pending_wrap = false;
                match raw_num_at(0, 0) {
                    0 => self.erase_below(),
                    1 => self.erase_above(),
                    2 | 3 => self.erase_all(),
                    _ => {}
                }
            }
            b'K' => {
                self.pending_wrap = false;
                match raw_num_at(0, 0) {
                    0 => self.erase_line_range(self.cursor_row, self.cursor_col, self.cols),
                    1 => self.erase_line_range(
                        self.cursor_row,
                        0,
                        self.cursor_col.saturating_add(1).min(self.cols),
                    ),
                    2 => self.erase_line_range(self.cursor_row, 0, self.cols),
                    _ => {}
                }
            }
            b'L' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_down_region(self.cursor_row, self.scroll_bottom, n);
                }
            }
            b'M' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_up_region(self.cursor_row, self.scroll_bottom, n);
                }
            }
            b'P' => {
                self.pending_wrap = false;
                self.delete_chars(num_at(0, 1));
            }
            b'@' => {
                self.pending_wrap = false;
                self.insert_chars(num_at(0, 1));
            }
            b'X' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                let end = self.cursor_col.saturating_add(n).min(self.cols);
                self.erase_line_range(self.cursor_row, self.cursor_col, end);
            }
            b'S' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.scroll_up_region(self.scroll_top, self.scroll_bottom, n);
            }
            b'T' => {
                self.pending_wrap = false;
                let n = num_at(0, 1);
                self.scroll_down_region(self.scroll_top, self.scroll_bottom, n);
            }
            b'r' => {
                self.pending_wrap = false;
                let top = num_at(0, 1).saturating_sub(1).min(self.rows - 1);
                let bottom = num_at(1, self.rows).saturating_sub(1).min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
            b's' => {
                self.saved_cursor = Some((self.cursor_row, self.cursor_col, self.attrs));
            }
            b'u' => {
                if let Some((r, c, a)) = self.saved_cursor {
                    self.cursor_row = r.min(self.rows - 1);
                    self.cursor_col = c.min(self.cols - 1);
                    self.attrs = a;
                    self.pending_wrap = false;
                }
            }
            b'm' => self.apply_sgr(cleaned),
            _ => {}
        }
    }

    fn apply_sgr(&mut self, cleaned: &str) {
        if cleaned.is_empty() {
            self.attrs.reset();
            return;
        }
        let params: Vec<u16> = cleaned
            .split([';', ':'])
            .map(|p| {
                if p.is_empty() {
                    0
                } else {
                    p.parse::<u16>().unwrap_or(0)
                }
            })
            .collect();
        let mut i = 0usize;
        while i < params.len() {
            match params[i] {
                0 => self.attrs.reset(),
                1 => self.attrs.bold = true,
                4 => self.attrs.underline = true,
                7 => self.attrs.inverse = true,
                22 => self.attrs.bold = false,
                24 => self.attrs.underline = false,
                27 => self.attrs.inverse = false,
                30..=37 => {
                    self.attrs.fg = VtColor::Indexed {
                        index: (params[i] - 30) as u8,
                    };
                }
                38 => {
                    if let Some((color, consumed)) = parse_extended_sgr_color(&params[i + 1..]) {
                        self.attrs.fg = color;
                        i += consumed;
                    }
                }
                39 => self.attrs.fg = VtColor::Default,
                40..=47 => {
                    self.attrs.bg = VtColor::Indexed {
                        index: (params[i] - 40) as u8,
                    };
                }
                48 => {
                    if let Some((color, consumed)) = parse_extended_sgr_color(&params[i + 1..]) {
                        self.attrs.bg = color;
                        i += consumed;
                    }
                }
                49 => self.attrs.bg = VtColor::Default,
                90..=97 => {
                    self.attrs.fg = VtColor::Indexed {
                        index: (params[i] - 90 + 8) as u8,
                    };
                }
                100..=107 => {
                    self.attrs.bg = VtColor::Indexed {
                        index: (params[i] - 100 + 8) as u8,
                    };
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn put_char(&mut self, ch: char) {
        if self.pending_wrap {
            self.pending_wrap = false;
            self.cursor_col = 0;
            self.line_feed();
        }
        let row = self.cursor_row;
        let col = self.cursor_col;
        let idx = self.cell_index(row, col);
        let cell = VtCell {
            ch,
            attrs: self.attrs,
        };
        if self.cells[idx] != cell {
            self.cells[idx] = cell;
            self.mark_row_dirty(row);
            self.bump_revision();
        }
        if self.cursor_col + 1 >= self.cols {
            self.pending_wrap = true;
        } else {
            self.cursor_col += 1;
        }
    }

    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up_region(self.scroll_top, self.scroll_bottom, 1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cursor_row == self.scroll_top {
            self.scroll_down_region(self.scroll_top, self.scroll_bottom, 1);
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
        }
    }

    fn scroll_up_region(&mut self, top: u16, bottom: u16, lines: u16) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let shift = lines.min(height);
        let cols = usize::from(self.cols);
        for r in top..=(bottom - shift) {
            let src = usize::from(r + shift) * cols;
            let dst = usize::from(r) * cols;
            self.cells.copy_within(src..src + cols, dst);
            self.mark_row_dirty(r);
        }
        for r in (bottom - shift + 1)..=bottom {
            let start = usize::from(r) * cols;
            self.cells[start..start + cols].fill(VtCell::default());
            self.mark_row_dirty(r);
        }
        self.bump_revision();
    }

    fn scroll_down_region(&mut self, top: u16, bottom: u16, lines: u16) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let shift = lines.min(height);
        let cols = usize::from(self.cols);
        for r in ((top + shift)..=bottom).rev() {
            let src = usize::from(r - shift) * cols;
            let dst = usize::from(r) * cols;
            self.cells.copy_within(src..src + cols, dst);
            self.mark_row_dirty(r);
        }
        for r in top..(top + shift) {
            let start = usize::from(r) * cols;
            self.cells[start..start + cols].fill(VtCell::default());
            self.mark_row_dirty(r);
        }
        self.bump_revision();
    }

    fn erase_line_range(&mut self, row: u16, col_start: u16, col_end: u16) {
        if row >= self.rows || col_start >= col_end {
            return;
        }
        let end = col_end.min(self.cols);
        let row_base = self.cell_index(row, 0);
        let blank = VtCell::default();
        let mut changed = false;
        for c in col_start..end {
            let idx = row_base + usize::from(c);
            if self.cells[idx] != blank {
                self.cells[idx] = blank;
                changed = true;
            }
        }
        if changed {
            self.mark_row_dirty(row);
            self.bump_revision();
        }
    }

    fn erase_below(&mut self) {
        self.erase_line_range(self.cursor_row, self.cursor_col, self.cols);
        for r in (self.cursor_row + 1)..self.rows {
            self.erase_line_range(r, 0, self.cols);
        }
    }

    fn erase_above(&mut self) {
        for r in 0..self.cursor_row {
            self.erase_line_range(r, 0, self.cols);
        }
        self.erase_line_range(
            self.cursor_row,
            0,
            self.cursor_col.saturating_add(1).min(self.cols),
        );
    }

    fn erase_all(&mut self) {
        let blank = VtCell::default();
        self.cells.fill(blank);
        self.mark_all_dirty();
        self.bump_revision();
    }

    fn delete_chars(&mut self, count: u16) {
        let row = self.cursor_row;
        let col = self.cursor_col;
        let avail = self.cols.saturating_sub(col);
        let shift = count.min(avail);
        if shift == 0 {
            return;
        }
        let base = self.cell_index(row, 0);
        let src_start = base + usize::from(col + shift);
        let src_end = base + usize::from(self.cols);
        let dst_start = base + usize::from(col);
        if src_start < src_end {
            self.cells.copy_within(src_start..src_end, dst_start);
        }
        let clear_start = base + usize::from(self.cols - shift);
        self.cells[clear_start..src_end].fill(VtCell::default());
        self.mark_row_dirty(row);
        self.bump_revision();
    }

    fn insert_chars(&mut self, count: u16) {
        let row = self.cursor_row;
        let col = self.cursor_col;
        let avail = self.cols.saturating_sub(col);
        let shift = count.min(avail);
        if shift == 0 {
            return;
        }
        let base = self.cell_index(row, 0);
        let src_start = base + usize::from(col);
        let src_end = base + usize::from(self.cols - shift);
        let dst_start = base + usize::from(col + shift);
        if src_start < src_end {
            self.cells.copy_within(src_start..src_end, dst_start);
        }
        self.cells[src_start..dst_start].fill(VtCell::default());
        self.mark_row_dirty(row);
        self.bump_revision();
    }

    fn full_reset(&mut self) {
        self.cells.fill(VtCell::default());
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.cursor_visible = true;
        self.pending_wrap = false;
        self.attrs.reset();
        self.saved_cursor = None;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.csi_buf.clear();
        self.osc_buf.clear();
        self.utf8_len = 0;
        self.utf8_expected = 0;
        self.full_redraw = true;
        self.cursor_dirty = true;
        self.mark_all_dirty();
        self.bump_revision();
    }
}

fn clamp_dim(dim: u16) -> u16 {
    dim.clamp(1, PTY_MAX_RESIZE_DIM)
}

fn parse_extended_sgr_color(rest: &[u16]) -> Option<(VtColor, usize)> {
    match rest.first().copied() {
        Some(5) => {
            let index = *rest.get(1)?;
            Some((
                VtColor::Indexed {
                    index: index.min(255) as u8,
                },
                2,
            ))
        }
        Some(2) => {
            let r = *rest.get(1)?;
            let g = *rest.get(2)?;
            let b = *rest.get(3)?;
            Some((
                VtColor::Rgb {
                    r: r.min(255) as u8,
                    g: g.min(255) as u8,
                    b: b.min(255) as u8,
                },
                4,
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_colors_and_attributes_roundtrip_and_reset() {
        let mut grid = VtGrid::new(40, 6);
        grid.feed(
            b"\x1b[1;4;7;31;44mAB\x1b[22;24;27;38;5;196;48;5;235mCD\x1b[38;2;12;34;56;48;2;200;100;50mEF\x1b[0mG",
        );

        assert_eq!(grid.row_text(0), "ABCDEFG");
        let a = grid.cell(0, 0).unwrap();
        assert_eq!(a.ch, 'A');
        assert!(a.attrs.bold);
        assert!(a.attrs.underline);
        assert!(a.attrs.inverse);
        assert_eq!(a.attrs.fg, VtColor::Indexed { index: 1 });
        assert_eq!(a.attrs.bg, VtColor::Indexed { index: 4 });

        let c = grid.cell(0, 2).unwrap();
        assert_eq!(c.ch, 'C');
        assert!(!c.attrs.bold);
        assert!(!c.attrs.underline);
        assert!(!c.attrs.inverse);
        assert_eq!(c.attrs.fg, VtColor::Indexed { index: 196 });
        assert_eq!(c.attrs.bg, VtColor::Indexed { index: 235 });

        let e = grid.cell(0, 4).unwrap();
        assert_eq!(e.ch, 'E');
        assert_eq!(
            e.attrs.fg,
            VtColor::Rgb {
                r: 12,
                g: 34,
                b: 56
            }
        );
        assert_eq!(
            e.attrs.bg,
            VtColor::Rgb {
                r: 200,
                g: 100,
                b: 50
            }
        );

        let g = grid.cell(0, 6).unwrap();
        assert_eq!(g.ch, 'G');
        assert_eq!(g.attrs, VtCellAttrs::default());

        // Bright colors + colon subparameters + selective fg/bg reset
        grid.feed(b"\x1b[92;103mH\x1b[39;49mI\x1b[38:2:9:8:7mJ");
        let h = grid.cell(0, 7).unwrap();
        assert_eq!(h.attrs.fg, VtColor::Indexed { index: 10 });
        assert_eq!(h.attrs.bg, VtColor::Indexed { index: 11 });
        let i_cell = grid.cell(0, 8).unwrap();
        assert_eq!(i_cell.attrs.fg, VtColor::Default);
        assert_eq!(i_cell.attrs.bg, VtColor::Default);
        let j = grid.cell(0, 9).unwrap();
        assert_eq!(j.attrs.fg, VtColor::Rgb { r: 9, g: 8, b: 7 });
    }

    #[test]
    fn cursor_movement_erase_and_visibility() {
        let mut grid = VtGrid::new(20, 6);
        grid.feed(b"hello world\r\x1b[6C!\x1b[2B\x1b[2D@\x1b[?25l");
        assert_eq!(grid.row_text(0), "hello !orld");
        assert_eq!(grid.row_text(2), "     @");
        assert!(!grid.cursor_visible());
        assert_eq!(grid.cursor(), (2, 6));

        // Save/restore + tab + backspace + erase line/screen
        grid.feed(b"\x1b7\x1b[1;1H\tX\x08Y\x1b[K\x1b8\x1b[?25h");
        assert!(grid.cursor_visible());
        assert_eq!(grid.cursor(), (2, 6));
        assert_eq!(grid.row_text(0), "hello !oY");

        grid.feed(b"\x1b[2J\x1b[1;1Hclean");
        assert_eq!(grid.row_text(0), "clean");
        assert_eq!(grid.row_text(2), "");
    }

    #[test]
    fn autowrap_newline_scroll_and_scroll_region() {
        let mut grid = VtGrid::new(5, 4);
        grid.feed(b"1234567");
        assert_eq!(grid.row_text(0), "12345");
        assert_eq!(grid.row_text(1), "67");

        // Full-screen scrolling
        grid.feed(b"\r\nR2\r\nR3\r\nR4");
        assert_eq!(grid.row_text(0), "67");
        assert_eq!(grid.row_text(1), "R2");
        assert_eq!(grid.row_text(2), "R3");
        assert_eq!(grid.row_text(3), "R4");

        // Partial scroll region (rows 2..=3 1-indexed => 1..=2 0-indexed)
        grid.feed(b"\x1b[2;3r");
        assert_eq!(grid.scroll_region(), (1, 2));
        grid.feed(b"\x1b[3;1HNEW");
        grid.feed(b"\r\nBOT");
        // Header (row 0) and footer (row 3) stay untouched.
        assert_eq!(grid.row_text(0), "67");
        assert_eq!(grid.row_text(1), "NEW");
        assert_eq!(grid.row_text(2), "BOT");
        assert_eq!(grid.row_text(3), "R4");

        // Reverse index at scroll_top scrolls region down
        grid.feed(b"\x1b[2;1H\x1bMTOP");
        assert_eq!(grid.row_text(0), "67");
        assert_eq!(grid.row_text(1), "TOP");
        assert_eq!(grid.row_text(2), "NEW");
        assert_eq!(grid.row_text(3), "R4");
    }

    #[test]
    fn osc_7501_extraction_chunked_and_never_leaks_to_grid() {
        let mut grid = VtGrid::new(30, 4);
        grid.feed(b"ok \x1b]7501;{\"state\":\"blocked\",\"msg\":\"Approve ");
        grid.feed(b"deploy\"}\x07done");
        assert_eq!(grid.row_text(0), "ok done");
        let events = grid.take_osc7501_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "blocked");
        assert_eq!(events[0].summary.as_deref(), Some("Approve deploy"));

        // ST terminator + key=value + bare word
        grid.feed(b"\x1b]7501;state=working;msg=building\x1b\\\x1b]7501;done\x07");
        let events = grid.take_osc7501_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].status, "working");
        assert_eq!(events[0].summary.as_deref(), Some("building"));
        assert_eq!(events[1].status, "done");
        assert_eq!(grid.last_osc7501().map(|e| e.status.as_str()), Some("done"));
        assert_eq!(grid.row_text(0), "ok done");
    }

    #[test]
    fn dirty_rows_patch_serialization_clear_and_resize() {
        let mut grid = VtGrid::new(20, 5);
        // Initial patch is a full redraw.
        let initial = grid.take_dirty_patch().expect("initial patch");
        assert!(initial.full_redraw);
        assert_eq!(initial.dirty_rows.len(), 5);
        // Second call with no changes yields None.
        assert!(grid.take_dirty_patch().is_none());

        // Modify only row 2 with UTF-8 + OSC 7501.
        grid.feed(b"\x1b[3;1H\x1b[1;32m\xe4\xbd\xa0\xe5\xa5\xbd\x1b[0m\x1b]7501;working\x07");
        assert!(grid.is_row_dirty(2));
        assert!(!grid.is_row_dirty(0));
        assert_eq!(grid.dirty_row_indices(), vec![2]);

        let patch = grid.take_dirty_patch().expect("row 2 patch");
        assert!(!patch.full_redraw);
        assert_eq!(patch.dirty_rows.len(), 1);
        assert_eq!(patch.dirty_rows[0].row, 2);
        assert_eq!(patch.dirty_rows[0].runs[0].text, "你好");
        assert!(patch.dirty_rows[0].runs[0].attrs.bold);
        assert_eq!(
            patch.osc7501.as_ref().map(|e| e.status.as_str()),
            Some("working")
        );

        // JSON round-trip
        let json = serde_json::to_string(&patch).unwrap();
        let decoded: DirtyRowPatch = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, patch);

        // Cleared after take
        assert!(grid.dirty_row_indices().is_empty());
        assert!(grid.take_dirty_patch().is_none());

        // Resize preserves content and marks all rows dirty for full redraw.
        grid.resize(12, 3);
        assert_eq!(grid.cols(), 12);
        assert_eq!(grid.rows(), 3);
        assert_eq!(grid.row_text(2), "你好");
        let resized = grid.take_dirty_patch().expect("resize patch");
        assert!(resized.full_redraw);
        assert_eq!(resized.dirty_rows.len(), 3);
    }
}
