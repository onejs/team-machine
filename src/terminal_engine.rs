//! Safe wrapper around the vendored libghostty-vt terminal model.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write;
use std::os::raw::c_int;
use std::sync::LazyLock;

pub(crate) const OFFLINE_RENDER_SCROLLBACK_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_RENDER_COLS: u16 = 200;
const DEFAULT_RENDER_ROWS: u16 = 50;
const MIN_INFER_ROWS: u16 = 24;
const MAX_INFER_ROWS: u16 = 400;
const MAX_INFER_COLS: u16 = 600;

#[derive(Debug, Clone, Default)]
pub struct RenderedTerminal {
    pub scrollback: Vec<String>,
    pub screen: Vec<String>,
}

impl RenderedTerminal {
    pub fn all_rows(&self) -> Vec<String> {
        let mut rows = self.scrollback.clone();
        rows.extend(self.screen.iter().cloned());
        while rows.last().is_some_and(|row| row.trim().is_empty()) {
            rows.pop();
        }
        rows
    }
}

#[derive(Debug, Clone)]
pub struct TerminalEngineSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub ansi: Vec<u8>,
    pub screen_text: String,
    pub screen_rows: Vec<String>,
    // written for snapshot consumers; the HTTP terminal snapshot does not
    // project them yet.
    #[allow(dead_code)]
    pub cursor: (u16, u16),
    #[allow(dead_code)]
    pub cursor_visible: bool,
}

#[derive(Debug, Clone)]
pub struct TerminalEngineRehydrate {
    pub cols: u16,
    pub rows: u16,
    pub scrollback_rows: usize,
    pub ansi: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TerminalEngineScrollbackChunk {
    /// Oldest retained history row included in this chunk.
    pub start_row: usize,
    /// Exclusive history row bound.
    pub end_row: usize,
    /// VT-formatted rows in display order (oldest to newest within the chunk).
    pub ansi: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalEngineScrollbackState {
    pub screen: i32,
    pub rows: usize,
    /// Monotonic number of rows moved into scrollback. This lets a caller
    /// keep stable row identities while the byte budget evicts old rows.
    pub generation: u64,
}

pub struct TerminalEngine {
    terminal: GhosttyTerminal,
    render_state: GhosttyRenderState,
    cols: u16,
    rows: u16,
    scrollback: usize,
}

unsafe impl Send for TerminalEngine {}

impl TerminalEngine {
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Result<Self, String> {
        let mut terminal = std::ptr::null_mut();
        let options = GhosttyTerminalOptions {
            cols,
            rows,
            max_scrollback: scrollback,
        };
        let rc = unsafe { ghostty_terminal_new(std::ptr::null(), &mut terminal, options) };
        if rc != GHOSTTY_SUCCESS || terminal.is_null() {
            return Err(format!("ghostty_terminal_new failed with {rc}"));
        }

        let mut render_state = std::ptr::null_mut();
        let rc = unsafe { ghostty_render_state_new(std::ptr::null(), &mut render_state) };
        if rc != GHOSTTY_SUCCESS || render_state.is_null() {
            unsafe {
                ghostty_terminal_free(terminal);
            }
            return Err(format!("ghostty_render_state_new failed with {rc}"));
        }

        Ok(Self {
            terminal,
            render_state,
            cols,
            rows,
            scrollback,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    pub fn reset(&mut self, rows: u16, cols: u16) -> bool {
        match Self::new(rows, cols, self.scrollback) {
            Ok(next) => {
                *self = next;
                true
            }
            Err(err) => {
                tracing::warn!("failed to reset terminal engine: {err}");
                false
            }
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> bool {
        let rc = unsafe { ghostty_terminal_resize(self.terminal, cols, rows, 0, 0) };
        if rc == GHOSTTY_SUCCESS {
            self.cols = cols;
            self.rows = rows;
            true
        } else {
            tracing::warn!("ghostty terminal resize failed with {rc}");
            false
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        unsafe {
            ghostty_terminal_vt_write(self.terminal, bytes.as_ptr(), bytes.len());
        }
        true
    }

    pub fn rendered(&mut self) -> RenderedTerminal {
        let scrollback = self.scrollback_text_rows().unwrap_or_default();
        let screen = self.screen_text_rows().unwrap_or_default();
        RenderedTerminal { scrollback, screen }
    }

    pub fn scroll_viewport(&mut self, rows: isize) {
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_SCROLL_VIEWPORT_DELTA,
            value: GhosttyTerminalScrollViewportValue { delta: rows },
        };
        unsafe { ghostty_terminal_scroll_viewport(self.terminal, behavior) };
    }

    /// Emit both initialized screen buffers and the terminal state required to
    /// resume a raw VT stream. History is deliberately excluded so attach
    /// latency is O(screen); callers page it separately with
    /// [`Self::scrollback_chunk`].
    pub fn rehydrate(&mut self) -> Option<TerminalEngineRehydrate> {
        let scrollback_rows = self.scrollback_state().ok()?.rows;
        let active_screen = self.active_screen()?;
        let mut current_palette = [GhosttyColorRgb::default(); 256];
        let mut default_palette = [GhosttyColorRgb::default(); 256];
        let current_rc = unsafe {
            ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_COLOR_PALETTE,
                (&mut current_palette as *mut [GhosttyColorRgb; 256]).cast(),
            )
        };
        let default_rc = unsafe {
            ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT,
                (&mut default_palette as *mut [GhosttyColorRgb; 256]).cast(),
            )
        };
        if current_rc != GHOSTTY_SUCCESS || default_rc != GHOSTTY_SUCCESS {
            tracing::warn!(
                "ghostty palette query failed with current={current_rc}, default={default_rc}"
            );
            return None;
        }
        let terminal_modes =
            self.format_terminal_state(GhosttyFormatterTerminalExtra::terminal_before())?;
        let mut terminal_before = Vec::with_capacity(terminal_modes.len().saturating_add(64));
        // Terminal palettes are global rather than alternate-screen state. Only
        // replay application overrides so an attach cannot replace the outer
        // terminal's theme with Ghostty's engine defaults.
        for (index, (current, default)) in current_palette
            .iter()
            .zip(default_palette.iter())
            .enumerate()
        {
            if current != default {
                write!(
                    terminal_before,
                    "\x1b]4;{index};rgb:{:02x}/{:02x}/{:02x}\x1b\\",
                    current.r, current.g, current.b
                )
                .ok()?;
            }
        }
        terminal_before.extend(terminal_modes);
        let terminal_after =
            self.format_terminal_state(GhosttyFormatterTerminalExtra::terminal_after())?;
        let origin_mode = self.mode_enabled(6, false)?;
        let scrolling_region = self.scrolling_region()?;
        let active = match self.format_screen(active_screen) {
            Ok(Some(ansi)) => ansi,
            Ok(None) | Err(()) => return None,
        };

        // RIS makes reconnect idempotent. Both buffers are O(screen), and
        // restoring the inactive one prevents a later alternate-screen switch
        // in the raw PTY stream from revealing a blank client-only buffer.
        let mut ansi = Vec::with_capacity(
            terminal_before
                .len()
                .saturating_add(terminal_after.len())
                .saturating_add(active.len())
                .saturating_add(48),
        );
        ansi.extend_from_slice(b"\x1bc");
        match active_screen {
            GHOSTTY_TERMINAL_SCREEN_ALTERNATE => {
                ansi.extend_from_slice(b"\x1b[H");
                let primary = match self.format_screen(GHOSTTY_TERMINAL_SCREEN_PRIMARY) {
                    Ok(Some(ansi)) => ansi,
                    Ok(None) | Err(()) => return None,
                };
                ansi.extend(primary);
                // Keep the primary formatter's final cursor CUP immediately
                // before terminal modes. DECSET 1049 then saves the same
                // primary cursor that the authoritative terminal saved.
            }
            GHOSTTY_TERMINAL_SCREEN_PRIMARY => {
                let alternate = match self.format_screen(GHOSTTY_TERMINAL_SCREEN_ALTERNATE) {
                    Ok(ansi) => ansi,
                    Err(()) => return None,
                };
                if let Some(alternate) = alternate {
                    ansi.extend_from_slice(b"\x1b[?47h");
                    ansi.extend_from_slice(b"\x1b[H");
                    ansi.extend(alternate);
                    ansi.extend_from_slice(b"\x1b[?47l");
                }
            }
            _ => return None,
        }
        ansi.extend(terminal_before);
        // DECOM makes CUP coordinates relative to the scrolling region. The
        // screen formatter emits viewport coordinates, so restore content
        // with origin mode temporarily reset and put the source mode back
        // after DECSTBM/DECSLRM have established its margins.
        if origin_mode {
            ansi.extend_from_slice(b"\x1b[?6l");
        }
        ansi.extend_from_slice(b"\x1b[H");
        ansi.extend(active);
        ansi.extend(terminal_after);
        if origin_mode {
            ansi.extend_from_slice(b"\x1b[?6h");
        }

        // Ghostty's formatter restores cursor position, visibility and active
        // SGR state. Terminal-level extras move the cursor afterward, and
        // visual shape lives only in render state, so write the final cursor
        // last. Under DECOM, CUP is relative to both active margins.
        let meta = self.update_render_state()?;
        let cursor = if origin_mode {
            CursorState {
                x: meta.cursor.x.saturating_sub(scrolling_region.left),
                y: meta.cursor.y.saturating_sub(scrolling_region.top),
                ..meta.cursor
            }
        } else {
            meta.cursor
        };
        push_cursor_state(&mut ansi, cursor);

        Some(TerminalEngineRehydrate {
            cols: self.cols,
            rows: self.rows,
            scrollback_rows,
            ansi,
        })
    }

    pub fn scrollback_state(&self) -> Result<TerminalEngineScrollbackState, String> {
        let mut rows = 0usize;
        let mut generation = 0u64;
        let mut screen = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        let keys = [
            GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
            GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
            GHOSTTY_TERMINAL_DATA_SCROLLBACK_GENERATION,
        ];
        let mut values = [
            &mut screen as *mut c_int as *mut c_void,
            &mut rows as *mut usize as *mut c_void,
            &mut generation as *mut u64 as *mut c_void,
        ];
        let mut written = 0usize;
        let rc = unsafe {
            ghostty_terminal_get_multi(
                self.terminal,
                keys.len(),
                keys.as_ptr(),
                values.as_mut_ptr(),
                &mut written,
            )
        };
        if rc == GHOSTTY_SUCCESS && written == keys.len() {
            Ok(TerminalEngineScrollbackState {
                screen,
                rows,
                generation,
            })
        } else {
            Err(format!("ghostty scrollback state failed with {rc}"))
        }
    }

    fn active_screen(&self) -> Option<c_int> {
        let mut screen = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        let rc = unsafe {
            ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                &mut screen as *mut c_int as *mut c_void,
            )
        };
        if rc == GHOSTTY_SUCCESS {
            Some(screen)
        } else {
            tracing::warn!("ghostty active screen read failed with {rc}");
            None
        }
    }

    fn mode_enabled(&self, value: u16, ansi: bool) -> Option<bool> {
        let mode = value | ((ansi as u16) << 15);
        let mut enabled = false;
        let rc = unsafe { ghostty_terminal_mode_get(self.terminal, mode, &mut enabled) };
        if rc == GHOSTTY_SUCCESS {
            Some(enabled)
        } else {
            tracing::warn!("ghostty terminal mode {value} read failed with {rc}");
            None
        }
    }

    fn scrolling_region(&self) -> Option<ScrollingRegion> {
        let mut region = ScrollingRegion::default();
        let keys = [
            GHOSTTY_TERMINAL_DATA_SCROLLING_REGION_TOP,
            GHOSTTY_TERMINAL_DATA_SCROLLING_REGION_LEFT,
        ];
        let mut values = [
            &mut region.top as *mut u16 as *mut c_void,
            &mut region.left as *mut u16 as *mut c_void,
        ];
        let mut written = 0usize;
        let rc = unsafe {
            ghostty_terminal_get_multi(
                self.terminal,
                keys.len(),
                keys.as_ptr(),
                values.as_mut_ptr(),
                &mut written,
            )
        };
        if rc == GHOSTTY_SUCCESS && written == keys.len() {
            Some(region)
        } else {
            tracing::warn!("ghostty scrolling region read failed with {rc}");
            None
        }
    }

    /// Export at most `max_rows` ending before `end_row`, suitable for
    /// newest-to-oldest background paging. The payload itself remains in
    /// display order so a terminal client can prepend it as one coherent page.
    ///
    /// Grid references are resolved and consumed entirely within this call;
    /// Ghostty invalidates them after any subsequent terminal mutation.
    pub fn scrollback_chunk(
        &self,
        end_row: usize,
        max_rows: usize,
    ) -> Result<Option<TerminalEngineScrollbackChunk>, String> {
        if max_rows == 0 {
            return Ok(None);
        }
        let retained = self.scrollback_state()?.rows;
        let end_row = end_row.min(retained);
        if end_row == 0 {
            return Ok(None);
        }
        let start_row = end_row.saturating_sub(max_rows);
        let mut end = GhosttyGridRef::default();
        let point = GhosttyPoint::new(
            GHOSTTY_POINT_TAG_HISTORY,
            self.cols.saturating_sub(1),
            end_row.saturating_sub(1) as u32,
        );
        let rc = unsafe { ghostty_terminal_grid_ref(self.terminal, point, &mut end) };
        if rc != GHOSTTY_SUCCESS {
            return Err(format!("ghostty scrollback end failed with {rc}"));
        }
        let mut start = end;
        if end_row.saturating_sub(start_row) > 1 {
            let row_delta = isize::try_from(end_row - start_row - 1)
                .map_err(|_| "ghostty scrollback row delta exceeds isize".to_string())?;
            let rc = unsafe { ghostty_grid_ref_offset_rows(&end, -row_delta, &mut start) };
            if rc != GHOSTTY_SUCCESS {
                return Err(format!("ghostty scrollback start offset failed with {rc}"));
            }
        }
        start.x = 0;
        let selection = GhosttySelection {
            size: std::mem::size_of::<GhosttySelection>(),
            start,
            end,
            rectangle: false,
        };
        let mut ansi = self.format_selection(
            &selection,
            GHOSTTY_FORMATTER_FORMAT_VT,
            false,
            GhosttyFormatterTerminalExtra::none(),
        )?;
        let emitted_rows = ansi.iter().filter(|byte| **byte == b'\n').count();
        for _ in emitted_rows..end_row.saturating_sub(start_row) {
            ansi.extend_from_slice(b"\r\n");
        }
        Ok(Some(TerminalEngineScrollbackChunk {
            start_row,
            end_row,
            ansi,
        }))
    }

    fn format_selection(
        &self,
        selection: &GhosttySelection,
        emit: c_int,
        trim: bool,
        extra: GhosttyFormatterTerminalExtra,
    ) -> Result<Vec<u8>, String> {
        let mut formatter = std::ptr::null_mut();
        let options = GhosttyFormatterTerminalOptions {
            size: std::mem::size_of::<GhosttyFormatterTerminalOptions>(),
            emit,
            unwrap: false,
            trim,
            extra,
            selection,
        };
        let rc = unsafe {
            ghostty_formatter_terminal_new(std::ptr::null(), &mut formatter, self.terminal, options)
        };
        if rc != GHOSTTY_SUCCESS || formatter.is_null() {
            return Err(format!("ghostty formatter create failed with {rc}"));
        }

        let result =
            format_formatter(formatter).ok_or_else(|| "ghostty formatter failed".to_string());
        unsafe {
            ghostty_formatter_free(formatter);
        }
        result
    }

    pub fn scrollback_text_rows(&self) -> Result<Vec<String>, String> {
        self.scrollback_text_rows_since(0)
    }

    pub fn scrollback_text_rows_since(&self, start_row: usize) -> Result<Vec<String>, String> {
        let retained = self.scrollback_state()?.rows;
        if retained == 0 || start_row >= retained {
            return Ok(Vec::new());
        }
        let count = retained - start_row;
        let mut end = GhosttyGridRef::default();
        let point = GhosttyPoint::new(
            GHOSTTY_POINT_TAG_HISTORY,
            self.cols.saturating_sub(1),
            retained.saturating_sub(1) as u32,
        );
        let rc = unsafe { ghostty_terminal_grid_ref(self.terminal, point, &mut end) };
        if rc != GHOSTTY_SUCCESS {
            return Err(format!("ghostty scrollback end failed with {rc}"));
        }
        let mut start = end;
        if count > 1 {
            let row_delta = isize::try_from(count - 1)
                .map_err(|_| "ghostty scrollback row delta exceeds isize".to_string())?;
            let rc = unsafe { ghostty_grid_ref_offset_rows(&end, -row_delta, &mut start) };
            if rc != GHOSTTY_SUCCESS {
                return Err(format!("ghostty scrollback start offset failed with {rc}"));
            }
        }
        start.x = 0;
        let selection = GhosttySelection {
            size: std::mem::size_of::<GhosttySelection>(),
            start,
            end,
            rectangle: false,
        };
        let text = self.format_selection(
            &selection,
            GHOSTTY_FORMATTER_FORMAT_PLAIN,
            true,
            GhosttyFormatterTerminalExtra::none(),
        )?;
        Ok(String::from_utf8_lossy(&text)
            .split('\n')
            .map(|row| row.trim_end_matches(['\r', ' ']).to_string())
            .filter(|row| !row.is_empty())
            .collect())
    }

    /// Format one initialized screen buffer without switching or otherwise
    /// mutating the authoritative terminal. `Ok(None)` means the alternate
    /// screen has never been initialized. Screen-local kitty-keyboard and
    /// charset state are included for both buffers; the active payload is
    /// emitted last, so emulators with global state still finish correctly.
    fn format_screen(&self, screen: c_int) -> Result<Option<Vec<u8>>, ()> {
        let mut formatter = std::ptr::null_mut();
        let options = GhosttyFormatterTerminalOptions {
            size: std::mem::size_of::<GhosttyFormatterTerminalOptions>(),
            emit: GHOSTTY_FORMATTER_FORMAT_VT,
            unwrap: false,
            trim: false,
            extra: GhosttyFormatterTerminalExtra::screen_all(),
            selection: std::ptr::null(),
        };
        let rc = unsafe {
            ghostty_formatter_terminal_screen_new(
                std::ptr::null(),
                &mut formatter,
                self.terminal,
                screen,
                options,
            )
        };
        if rc == GHOSTTY_INVALID_VALUE {
            return Ok(None);
        }
        if rc != GHOSTTY_SUCCESS || formatter.is_null() {
            tracing::warn!("ghostty screen formatter create failed with {rc}");
            return Err(());
        }
        let result = format_formatter(formatter).ok_or(());
        unsafe {
            ghostty_formatter_free(formatter);
        }
        result.map(Some)
    }

    fn format_terminal_state(&self, extra: GhosttyFormatterTerminalExtra) -> Option<Vec<u8>> {
        let mut formatter = std::ptr::null_mut();
        let options = GhosttyFormatterTerminalOptions {
            size: std::mem::size_of::<GhosttyFormatterTerminalOptions>(),
            emit: GHOSTTY_FORMATTER_FORMAT_VT,
            unwrap: false,
            trim: false,
            extra,
            selection: std::ptr::null(),
        };
        let rc = unsafe {
            ghostty_formatter_terminal_state_new(
                std::ptr::null(),
                &mut formatter,
                self.terminal,
                options,
            )
        };
        if rc != GHOSTTY_SUCCESS || formatter.is_null() {
            tracing::warn!("ghostty terminal state formatter create failed with {rc}");
            return None;
        }
        let result = format_formatter(formatter);
        unsafe {
            ghostty_formatter_free(formatter);
        }
        result
    }

    /// Restore the active screen state after an outer-terminal overlay painted
    /// outside the child viewport. This deliberately avoids DECSC/DECRC: their
    /// one saved-cursor slot belongs to the child application. The overlay
    /// temporarily clears origin mode so row 1 is the physical top row; restore
    /// it before placing the cursor back with origin-relative coordinates.
    pub fn overlay_restore_state(&mut self) -> Option<Vec<u8>> {
        let origin_mode = self.mode_enabled(6, false)?;
        let scrolling_region = self.scrolling_region()?;
        let meta = self.update_render_state()?;
        let mut cursor_style = GhosttyStyle::default();
        let rc = unsafe {
            ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_CURSOR_STYLE,
                (&mut cursor_style as *mut GhosttyStyle).cast(),
            )
        };
        if rc != GHOSTTY_SUCCESS {
            tracing::warn!("ghostty cursor style query failed with {rc}");
            return None;
        }
        let mut state = Vec::with_capacity(96);
        unsafe { AnsiCellStyle::from_cursor_style(cursor_style) }.write_sgr(&mut state);
        let cursor = if origin_mode {
            state.extend_from_slice(b"\x1b[?6h");
            CursorState {
                x: meta.cursor.x.saturating_sub(scrolling_region.left),
                y: meta.cursor.y.saturating_sub(scrolling_region.top),
                ..meta.cursor
            }
        } else {
            meta.cursor
        };
        push_cursor_state(&mut state, cursor);
        Some(state)
    }

    pub fn snapshot(&mut self) -> Option<TerminalEngineSnapshot> {
        let meta = self.update_render_state()?;
        let mut ansi = Vec::with_capacity(meta.rows as usize * meta.cols as usize);
        push_frame_start(&mut ansi, true);
        let screen_rows = self.collect_screen_rows(meta, Some(&mut ansi))?;
        push_frame_end(&mut ansi, meta.cursor);
        Some(TerminalEngineSnapshot {
            cols: meta.cols,
            rows: meta.rows,
            ansi,
            screen_text: screen_rows.join("\n"),
            screen_rows,
            cursor: (meta.cursor.x, meta.cursor.y),
            cursor_visible: meta.cursor.visible,
        })
    }

    pub(crate) fn screen_text_rows(&mut self) -> Option<Vec<String>> {
        let meta = self.update_render_state()?;
        self.collect_screen_rows(meta, None)
    }

    fn collect_screen_rows(
        &mut self,
        meta: RenderStateMeta,
        mut ansi: Option<&mut Vec<u8>>,
    ) -> Option<Vec<String>> {
        let mut row_iter = std::ptr::null_mut();
        let rc = unsafe { ghostty_render_state_row_iterator_new(std::ptr::null(), &mut row_iter) };
        if rc != GHOSTTY_SUCCESS || row_iter.is_null() {
            tracing::warn!("ghostty row iterator create failed with {rc}");
            return None;
        }
        let mut cells = std::ptr::null_mut();
        let rc = unsafe { ghostty_render_state_row_cells_new(std::ptr::null(), &mut cells) };
        if rc != GHOSTTY_SUCCESS || cells.is_null() {
            unsafe {
                ghostty_render_state_row_iterator_free(row_iter);
            }
            tracing::warn!("ghostty row cells create failed with {rc}");
            return None;
        }

        let mut screen_rows = Vec::with_capacity(meta.rows as usize);
        let iter_result = unsafe {
            ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                &mut row_iter as *mut GhosttyRenderStateRowIterator as *mut c_void,
            )
        };
        if iter_result != GHOSTTY_SUCCESS {
            unsafe {
                ghostty_render_state_row_cells_free(cells);
                ghostty_render_state_row_iterator_free(row_iter);
            }
            tracing::warn!("ghostty row iterator populate failed with {iter_result}");
            return None;
        }

        let mut y = 0u16;
        while unsafe { ghostty_render_state_row_iterator_next(row_iter) } && y < meta.rows {
            if let Some(ansi) = ansi.as_deref_mut() {
                push_row_start(ansi, y);
            }
            let row =
                unsafe { extract_row_text(row_iter, &mut cells, meta.cols, ansi.as_deref_mut()) };
            screen_rows.push(row.trim_end().to_string());
            y += 1;
        }
        while y < meta.rows {
            if let Some(ansi) = ansi.as_deref_mut() {
                push_row_start(ansi, y);
            }
            screen_rows.push(String::new());
            y += 1;
        }
        unsafe {
            ghostty_render_state_row_cells_free(cells);
            ghostty_render_state_row_iterator_free(row_iter);
        }

        Some(screen_rows)
    }

    fn update_render_state(&mut self) -> Option<RenderStateMeta> {
        let rc = unsafe { ghostty_render_state_update(self.render_state, self.terminal) };
        if rc != GHOSTTY_SUCCESS {
            tracing::warn!("ghostty render state update failed with {rc}");
            return None;
        }

        let mut cols = self.cols;
        let mut rows = self.rows;
        let keys = [
            GHOSTTY_RENDER_STATE_DATA_COLS,
            GHOSTTY_RENDER_STATE_DATA_ROWS,
        ];
        let mut values = [
            &mut cols as *mut u16 as *mut c_void,
            &mut rows as *mut u16 as *mut c_void,
        ];
        let mut written = 0usize;
        let rc = unsafe {
            ghostty_render_state_get_multi(
                self.render_state,
                keys.len(),
                keys.as_ptr(),
                values.as_mut_ptr(),
                &mut written,
            )
        };
        if rc != GHOSTTY_SUCCESS || written != keys.len() {
            tracing::warn!("ghostty render state metadata read failed with {rc}");
            cols = self.cols;
            rows = self.rows;
        }
        self.cols = cols;
        self.rows = rows;

        Some(RenderStateMeta {
            cols,
            rows,
            cursor: self.read_cursor(),
        })
    }

    fn read_cursor(&self) -> CursorState {
        let mut cursor = CursorState::default();
        let mut style = GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BLOCK;
        if unsafe {
            ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE,
                &mut style as *mut c_int as *mut c_void,
            )
        } == GHOSTTY_SUCCESS
        {
            cursor.shape = CursorShape::from_ghostty(style);
        }

        let mut visible = true;
        if unsafe {
            ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE,
                &mut visible as *mut bool as *mut c_void,
            )
        } == GHOSTTY_SUCCESS
        {
            cursor.visible = visible;
        }

        let mut has_viewport = false;
        if unsafe {
            ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE,
                &mut has_viewport as *mut bool as *mut c_void,
            )
        } == GHOSTTY_SUCCESS
            && has_viewport
        {
            let mut x = 0u16;
            let mut y = 0u16;
            if unsafe {
                ghostty_render_state_get(
                    self.render_state,
                    GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X,
                    &mut x as *mut u16 as *mut c_void,
                )
            } == GHOSTTY_SUCCESS
                && unsafe {
                    ghostty_render_state_get(
                        self.render_state,
                        GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y,
                        &mut y as *mut u16 as *mut c_void,
                    )
                } == GHOSTTY_SUCCESS
            {
                cursor.x = x;
                cursor.y = y;
            }
        }
        cursor
    }
}

pub fn render(bytes: &[u8], cols: u16, rows: u16) -> RenderedTerminal {
    let cols = if cols == 0 { DEFAULT_RENDER_COLS } else { cols };
    let rows = if rows == 0 { DEFAULT_RENDER_ROWS } else { rows };
    let Ok(mut engine) = TerminalEngine::new(rows, cols, OFFLINE_RENDER_SCROLLBACK_BYTES) else {
        return RenderedTerminal::default();
    };
    engine.feed(bytes);
    engine.rendered()
}

pub fn render_inferred(bytes: &[u8]) -> RenderedTerminal {
    let (cols, rows) = infer_geometry(bytes).unwrap_or((DEFAULT_RENDER_COLS, DEFAULT_RENDER_ROWS));
    render(bytes, cols, rows)
}

pub fn infer_geometry(bytes: &[u8]) -> Option<(u16, u16)> {
    static CSI_POS: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"\x1b\[([0-9;]*)([Hfr])").unwrap());

    let mut max_row: u32 = 0;
    let mut max_col: u32 = 0;
    for captures in CSI_POS.captures_iter(bytes) {
        let params = std::str::from_utf8(&captures[1]).unwrap_or("");
        let final_byte = captures[2][0];
        let mut parts = params.split(';');
        match final_byte {
            b'H' | b'f' => {
                let row = parse_geometry_param(parts.next(), 1);
                let col = parse_geometry_param(parts.next(), 1);
                max_row = max_row.max(row);
                max_col = max_col.max(col);
            }
            b'r' => {
                let _top = parts.next();
                max_row = max_row.max(parse_geometry_param(parts.next(), 0));
            }
            _ => {}
        }
    }
    if max_row == 0 {
        return None;
    }
    Some((
        (max_col as u16).clamp(DEFAULT_RENDER_COLS, MAX_INFER_COLS),
        (max_row as u16).clamp(MIN_INFER_ROWS, MAX_INFER_ROWS),
    ))
}

fn parse_geometry_param(part: Option<&str>, default: u32) -> u32 {
    match part {
        Some(value) if !value.is_empty() => value.parse().unwrap_or(default),
        _ => default,
    }
}

pub fn dedupe(rows: &[String]) -> Vec<String> {
    use std::collections::HashSet;
    const CONTENT_THRESHOLD: usize = 12;
    const SHORT_WINDOW: usize = 4;
    let mut out = Vec::with_capacity(rows.len());
    let mut seen_content = HashSet::new();
    let mut recent_short = VecDeque::with_capacity(SHORT_WINDOW);
    for row in rows {
        let hash = fnv1a(row.as_bytes());
        if row.trim().chars().count() >= CONTENT_THRESHOLD {
            if !seen_content.insert(hash) {
                continue;
            }
        } else if recent_short.contains(&hash) {
            continue;
        } else {
            if recent_short.len() == SHORT_WINDOW {
                recent_short.pop_front();
            }
            recent_short.push_back(hash);
        }
        out.push(row.clone());
    }
    out
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl Drop for TerminalEngine {
    fn drop(&mut self) {
        unsafe {
            ghostty_render_state_free(self.render_state);
            ghostty_terminal_free(self.terminal);
        }
    }
}

fn format_formatter(formatter: GhosttyFormatter) -> Option<Vec<u8>> {
    let mut required = 0usize;
    let rc =
        unsafe { ghostty_formatter_format_buf(formatter, std::ptr::null_mut(), 0, &mut required) };
    if rc != GHOSTTY_OUT_OF_SPACE && !(rc == GHOSTTY_SUCCESS && required == 0) {
        tracing::warn!("ghostty formatter size query failed with {rc}");
        return None;
    }
    if required == 0 {
        return Some(Vec::new());
    }

    let mut ansi = vec![0u8; required];
    let mut written = 0usize;
    let rc = unsafe {
        ghostty_formatter_format_buf(formatter, ansi.as_mut_ptr(), ansi.len(), &mut written)
    };
    if rc != GHOSTTY_SUCCESS {
        tracing::warn!("ghostty formatter write failed with {rc}");
        return None;
    }
    ansi.truncate(written);
    Some(ansi)
}

#[derive(Clone, Copy)]
struct RenderStateMeta {
    cols: u16,
    rows: u16,
    cursor: CursorState,
}

#[derive(Clone, Copy, Default)]
struct ScrollingRegion {
    top: u16,
    left: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CursorState {
    x: u16,
    y: u16,
    visible: bool,
    shape: CursorShape,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: true,
            shape: CursorShape::Block,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorShape {
    Block,
    Underline,
    Bar,
}

impl CursorShape {
    fn from_ghostty(value: c_int) -> Self {
        match value {
            GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BAR => Self::Bar,
            GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_UNDERLINE => Self::Underline,
            _ => Self::Block,
        }
    }

    fn decscusr(self) -> &'static [u8] {
        match self {
            Self::Block => b"\x1b[2 q",
            Self::Underline => b"\x1b[4 q",
            Self::Bar => b"\x1b[6 q",
        }
    }
}

fn push_frame_start(out: &mut Vec<u8>, clear: bool) {
    out.extend_from_slice(b"\x1b[?2026h\x1b[?25l\x1b[0m");
    if clear {
        out.extend_from_slice(b"\x1b[H\x1b[2J");
    }
}

fn push_row_start(out: &mut Vec<u8>, y: u16) {
    let _ = write!(out, "\x1b[{};1H\x1b[0m\x1b[K", y.saturating_add(1));
}

fn push_frame_end(out: &mut Vec<u8>, cursor: CursorState) {
    out.extend_from_slice(b"\x1b[0m");
    push_cursor_state(out, cursor);
    out.extend_from_slice(b"\x1b[?2026l");
}

fn push_cursor_state(out: &mut Vec<u8>, cursor: CursorState) {
    out.extend_from_slice(cursor.shape.decscusr());
    let _ = write!(
        out,
        "\x1b[{};{}H",
        cursor.y.saturating_add(1),
        cursor.x.saturating_add(1)
    );
    if cursor.visible {
        out.extend_from_slice(b"\x1b[?25h");
    } else {
        out.extend_from_slice(b"\x1b[?25l");
    }
}

unsafe fn extract_row_text(
    row_iter: GhosttyRenderStateRowIterator,
    cells: &mut GhosttyRenderStateRowCells,
    cols: u16,
    mut ansi: Option<&mut Vec<u8>>,
) -> String {
    let rc = unsafe {
        ghostty_render_state_row_get(
            row_iter,
            GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
            cells as *mut GhosttyRenderStateRowCells as *mut c_void,
        )
    };
    if rc != GHOSTTY_SUCCESS {
        return String::new();
    }

    let mut row = String::with_capacity(cols as usize);
    let mut style = AnsiCellStyle::default();
    let mut x = 0u16;
    while unsafe { ghostty_render_state_row_cells_next(*cells) } && x < cols {
        let text = unsafe { read_cell_text(*cells) };
        let text = if text.is_empty() { " " } else { &text };
        row.push_str(text);
        if let Some(ansi) = ansi.as_deref_mut() {
            let next_style = unsafe { read_cell_style(*cells) };
            if next_style != style {
                next_style.write_sgr(ansi);
                style = next_style;
            }
            ansi.extend_from_slice(text.as_bytes());
        }
        x = x.saturating_add(1);
    }
    if let Some(ansi) = ansi.filter(|_| style != AnsiCellStyle::default()) {
        ansi.extend_from_slice(b"\x1b[0m");
    }
    row
}

unsafe fn read_cell_text(cells: GhosttyRenderStateRowCells) -> String {
    let mut len = 0u32;
    let rc = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_LEN,
            &mut len as *mut u32 as *mut c_void,
        )
    };
    if rc != GHOSTTY_SUCCESS || len == 0 {
        return String::new();
    }

    let mut codepoints = vec![0u32; len as usize];
    let rc = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF,
            codepoints.as_mut_ptr() as *mut c_void,
        )
    };
    if rc != GHOSTTY_SUCCESS {
        return String::new();
    }

    codepoints.into_iter().filter_map(char::from_u32).collect()
}

unsafe fn read_cell_style(cells: GhosttyRenderStateRowCells) -> AnsiCellStyle {
    let mut style = AnsiCellStyle::default();
    let mut cell_style = GhosttyStyle::default();
    let rc = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
            &mut cell_style as *mut GhosttyStyle as *mut c_void,
        )
    };
    if rc == GHOSTTY_SUCCESS {
        style.apply_ghostty_attributes(cell_style);
    }

    let mut fg = GhosttyColorRgb::default();
    let rc = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
            &mut fg as *mut GhosttyColorRgb as *mut c_void,
        )
    };
    if rc == GHOSTTY_SUCCESS {
        style.fg = Some(AnsiColor::Rgb(fg));
    }

    let mut bg = GhosttyColorRgb::default();
    let rc = unsafe {
        ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
            &mut bg as *mut GhosttyColorRgb as *mut c_void,
        )
    };
    if rc == GHOSTTY_SUCCESS {
        style.bg = Some(AnsiColor::Rgb(bg));
    }
    style
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct AnsiCellStyle {
    fg: Option<AnsiColor>,
    bg: Option<AnsiColor>,
    underline_color: Option<AnsiColor>,
    bold: bool,
    italic: bool,
    faint: bool,
    blink: bool,
    inverse: bool,
    invisible: bool,
    strikethrough: bool,
    overline: bool,
    underline: UnderlineStyle,
}

impl AnsiCellStyle {
    unsafe fn from_cursor_style(cursor_style: GhosttyStyle) -> Self {
        let mut style = Self {
            fg: unsafe { AnsiColor::from_style_color(cursor_style.fg_color) },
            bg: unsafe { AnsiColor::from_style_color(cursor_style.bg_color) },
            ..Self::default()
        };
        style.apply_ghostty_attributes(cursor_style);
        style
    }

    fn apply_ghostty_attributes(&mut self, style: GhosttyStyle) {
        self.bold = style.bold;
        self.italic = style.italic;
        self.faint = style.faint;
        self.blink = style.blink;
        self.inverse = style.inverse;
        self.invisible = style.invisible;
        self.strikethrough = style.strikethrough;
        self.overline = style.overline;
        self.underline = UnderlineStyle::from_ghostty(style.underline);
        self.underline_color = unsafe { AnsiColor::from_style_color(style.underline_color) };
    }

    fn write_sgr(self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        if self.bold {
            out.extend_from_slice(b";1");
        }
        if self.faint {
            out.extend_from_slice(b";2");
        }
        if self.italic {
            out.extend_from_slice(b";3");
        }
        match self.underline {
            UnderlineStyle::None => {}
            UnderlineStyle::Single => out.extend_from_slice(b";4"),
            UnderlineStyle::Double => out.extend_from_slice(b";21"),
            UnderlineStyle::Curly => out.extend_from_slice(b";4:3"),
            UnderlineStyle::Dotted => out.extend_from_slice(b";4:4"),
            UnderlineStyle::Dashed => out.extend_from_slice(b";4:5"),
        }
        if self.blink {
            out.extend_from_slice(b";5");
        }
        if self.inverse {
            out.extend_from_slice(b";7");
        }
        if self.invisible {
            out.extend_from_slice(b";8");
        }
        if self.strikethrough {
            out.extend_from_slice(b";9");
        }
        if self.overline {
            out.extend_from_slice(b";53");
        }
        if let Some(fg) = self.fg {
            fg.write_sgr(out, 38);
        }
        if let Some(bg) = self.bg {
            bg.write_sgr(out, 48);
        }
        if let Some(underline_color) = self.underline_color {
            underline_color.write_sgr(out, 58);
        }
        out.push(b'm');
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl UnderlineStyle {
    fn from_ghostty(value: c_int) -> Self {
        match value {
            1 => Self::Single,
            2 => Self::Double,
            3 => Self::Curly,
            4 => Self::Dotted,
            5 => Self::Dashed,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnsiColor {
    Palette(u8),
    Rgb(GhosttyColorRgb),
}

impl AnsiColor {
    unsafe fn from_style_color(color: GhosttyStyleColor) -> Option<Self> {
        match color.tag {
            GHOSTTY_STYLE_COLOR_PALETTE => Some(Self::Palette(unsafe { color.value.palette })),
            GHOSTTY_STYLE_COLOR_RGB => Some(Self::Rgb(unsafe { color.value.rgb })),
            _ => None,
        }
    }

    fn write_sgr(self, out: &mut Vec<u8>, prefix: u8) {
        match self {
            Self::Palette(index) => {
                let _ = write!(out, ";{prefix};5;{index}");
            }
            Self::Rgb(color) => push_rgb_sgr(out, prefix, color),
        }
    }
}

fn push_rgb_sgr(out: &mut Vec<u8>, prefix: u8, color: GhosttyColorRgb) {
    let _ = write!(out, ";{prefix};2;{};{};{}", color.r, color.g, color.b);
}

type GhosttyTerminal = *mut c_void;
type GhosttyRenderState = *mut c_void;
type GhosttyRenderStateRowIterator = *mut c_void;
type GhosttyRenderStateRowCells = *mut c_void;
type GhosttyFormatter = *mut c_void;

const GHOSTTY_SUCCESS: c_int = 0;
const GHOSTTY_INVALID_VALUE: c_int = -2;
const GHOSTTY_OUT_OF_SPACE: c_int = -3;

const GHOSTTY_POINT_TAG_HISTORY: c_int = 3;

const GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN: c_int = 6;
const GHOSTTY_TERMINAL_DATA_CURSOR_STYLE: c_int = 10;
const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: c_int = 15;
const GHOSTTY_TERMINAL_DATA_COLOR_PALETTE: c_int = 21;
const GHOSTTY_TERMINAL_DATA_COLOR_PALETTE_DEFAULT: c_int = 25;
const GHOSTTY_TERMINAL_DATA_SCROLLBACK_GENERATION: c_int = 34;
const GHOSTTY_TERMINAL_DATA_SCROLLING_REGION_TOP: c_int = 35;
const GHOSTTY_TERMINAL_DATA_SCROLLING_REGION_LEFT: c_int = 37;

const GHOSTTY_TERMINAL_SCREEN_PRIMARY: c_int = 0;
const GHOSTTY_TERMINAL_SCREEN_ALTERNATE: c_int = 1;
const GHOSTTY_SCROLL_VIEWPORT_DELTA: c_int = 2;

const GHOSTTY_FORMATTER_FORMAT_PLAIN: c_int = 0;
const GHOSTTY_FORMATTER_FORMAT_VT: c_int = 1;

const GHOSTTY_RENDER_STATE_DATA_COLS: c_int = 1;
const GHOSTTY_RENDER_STATE_DATA_ROWS: c_int = 2;
const GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR: c_int = 4;
const GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE: c_int = 10;
const GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE: c_int = 11;
const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE: c_int = 14;
const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X: c_int = 15;
const GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y: c_int = 16;

const GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BAR: c_int = 0;
const GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BLOCK: c_int = 1;
const GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_UNDERLINE: c_int = 2;

const GHOSTTY_RENDER_STATE_ROW_DATA_CELLS: c_int = 3;

const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE: c_int = 2;
const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_LEN: c_int = 3;
const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF: c_int = 4;
const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR: c_int = 5;
const GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR: c_int = 6;

const GHOSTTY_STYLE_COLOR_PALETTE: c_int = 1;
const GHOSTTY_STYLE_COLOR_RGB: c_int = 2;

#[repr(C)]
struct GhosttyTerminalOptions {
    cols: u16,
    rows: u16,
    max_scrollback: usize,
}

#[repr(C)]
union GhosttyTerminalScrollViewportValue {
    delta: isize,
    _padding: [u64; 2],
}

#[repr(C)]
struct GhosttyTerminalScrollViewport {
    tag: c_int,
    value: GhosttyTerminalScrollViewportValue,
}

#[repr(C)]
#[derive(Clone, Copy)]
union GhosttyPointValue {
    coordinate: GhosttyPointCoordinate,
    _padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyPointCoordinate {
    x: u16,
    y: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyPoint {
    tag: c_int,
    value: GhosttyPointValue,
}

impl GhosttyPoint {
    fn new(tag: c_int, x: u16, y: u32) -> Self {
        let mut value = GhosttyPointValue { _padding: [0; 2] };
        value.coordinate = GhosttyPointCoordinate { x, y };
        Self { tag, value }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyGridRef {
    size: usize,
    node: *mut c_void,
    x: u16,
    y: u16,
}

impl Default for GhosttyGridRef {
    fn default() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            node: std::ptr::null_mut(),
            x: 0,
            y: 0,
        }
    }
}

#[repr(C)]
struct GhosttySelection {
    size: usize,
    start: GhosttyGridRef,
    end: GhosttyGridRef,
    rectangle: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyFormatterScreenExtra {
    size: usize,
    cursor: bool,
    style: bool,
    hyperlink: bool,
    protection: bool,
    kitty_keyboard: bool,
    charsets: bool,
}

impl GhosttyFormatterScreenExtra {
    fn all() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            cursor: true,
            style: true,
            hyperlink: true,
            protection: true,
            kitty_keyboard: true,
            charsets: true,
        }
    }

    fn none() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            cursor: false,
            style: false,
            hyperlink: false,
            protection: false,
            kitty_keyboard: false,
            charsets: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyFormatterTerminalExtra {
    size: usize,
    palette: bool,
    modes: bool,
    scrolling_region: bool,
    tabstops: bool,
    pwd: bool,
    keyboard: bool,
    screen: GhosttyFormatterScreenExtra,
}

impl GhosttyFormatterTerminalExtra {
    fn terminal_before() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            palette: false,
            modes: true,
            scrolling_region: false,
            tabstops: false,
            pwd: false,
            keyboard: false,
            screen: GhosttyFormatterScreenExtra::none(),
        }
    }

    fn terminal_after() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            palette: false,
            modes: false,
            scrolling_region: true,
            tabstops: true,
            pwd: true,
            keyboard: true,
            screen: GhosttyFormatterScreenExtra::none(),
        }
    }

    fn none() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            palette: false,
            modes: false,
            scrolling_region: false,
            tabstops: false,
            pwd: false,
            keyboard: false,
            screen: GhosttyFormatterScreenExtra::none(),
        }
    }

    fn screen_all() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            palette: false,
            modes: false,
            scrolling_region: false,
            tabstops: false,
            pwd: false,
            keyboard: false,
            screen: GhosttyFormatterScreenExtra::all(),
        }
    }
}

#[repr(C)]
struct GhosttyFormatterTerminalOptions {
    size: usize,
    emit: c_int,
    unwrap: bool,
    trim: bool,
    extra: GhosttyFormatterTerminalExtra,
    selection: *const GhosttySelection,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct GhosttyColorRgb {
    r: u8,
    g: u8,
    b: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
union GhosttyStyleColorValue {
    palette: u8,
    rgb: GhosttyColorRgb,
    _padding: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyStyleColor {
    tag: c_int,
    value: GhosttyStyleColorValue,
}

impl Default for GhosttyStyleColor {
    fn default() -> Self {
        Self {
            tag: 0,
            value: GhosttyStyleColorValue { _padding: 0 },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GhosttyStyle {
    size: usize,
    fg_color: GhosttyStyleColor,
    bg_color: GhosttyStyleColor,
    underline_color: GhosttyStyleColor,
    bold: bool,
    italic: bool,
    faint: bool,
    blink: bool,
    inverse: bool,
    invisible: bool,
    strikethrough: bool,
    overline: bool,
    underline: c_int,
}

impl Default for GhosttyStyle {
    fn default() -> Self {
        Self {
            size: std::mem::size_of::<Self>(),
            fg_color: GhosttyStyleColor::default(),
            bg_color: GhosttyStyleColor::default(),
            underline_color: GhosttyStyleColor::default(),
            bold: false,
            italic: false,
            faint: false,
            blink: false,
            inverse: false,
            invisible: false,
            strikethrough: false,
            overline: false,
            underline: 0,
        }
    }
}

unsafe extern "C" {
    fn ghostty_terminal_new(
        alloc: *const c_void,
        term: *mut GhosttyTerminal,
        opts: GhosttyTerminalOptions,
    ) -> c_int;
    fn ghostty_terminal_free(term: GhosttyTerminal);
    fn ghostty_terminal_resize(
        term: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> c_int;
    fn ghostty_terminal_vt_write(term: GhosttyTerminal, data: *const u8, len: usize);
    fn ghostty_terminal_scroll_viewport(
        term: GhosttyTerminal,
        behavior: GhosttyTerminalScrollViewport,
    );
    fn ghostty_terminal_get(term: GhosttyTerminal, data: c_int, out: *mut c_void) -> c_int;
    fn ghostty_terminal_get_multi(
        term: GhosttyTerminal,
        count: usize,
        keys: *const c_int,
        values: *mut *mut c_void,
        out_written: *mut usize,
    ) -> c_int;
    fn ghostty_terminal_grid_ref(
        term: GhosttyTerminal,
        point: GhosttyPoint,
        out: *mut GhosttyGridRef,
    ) -> c_int;
    fn ghostty_grid_ref_offset_rows(
        grid_ref: *const GhosttyGridRef,
        delta: isize,
        out: *mut GhosttyGridRef,
    ) -> c_int;
    fn ghostty_terminal_mode_get(term: GhosttyTerminal, mode: u16, out_value: *mut bool) -> c_int;

    fn ghostty_formatter_terminal_new(
        alloc: *const c_void,
        formatter: *mut GhosttyFormatter,
        term: GhosttyTerminal,
        options: GhosttyFormatterTerminalOptions,
    ) -> c_int;
    fn ghostty_formatter_terminal_state_new(
        alloc: *const c_void,
        formatter: *mut GhosttyFormatter,
        term: GhosttyTerminal,
        options: GhosttyFormatterTerminalOptions,
    ) -> c_int;
    fn ghostty_formatter_terminal_screen_new(
        alloc: *const c_void,
        formatter: *mut GhosttyFormatter,
        term: GhosttyTerminal,
        screen: c_int,
        options: GhosttyFormatterTerminalOptions,
    ) -> c_int;
    fn ghostty_formatter_format_buf(
        formatter: GhosttyFormatter,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> c_int;
    fn ghostty_formatter_free(formatter: GhosttyFormatter);

    fn ghostty_render_state_new(alloc: *const c_void, state: *mut GhosttyRenderState) -> c_int;
    fn ghostty_render_state_free(state: GhosttyRenderState);
    fn ghostty_render_state_update(state: GhosttyRenderState, term: GhosttyTerminal) -> c_int;
    fn ghostty_render_state_get(state: GhosttyRenderState, data: c_int, out: *mut c_void) -> c_int;
    fn ghostty_render_state_get_multi(
        state: GhosttyRenderState,
        count: usize,
        keys: *const c_int,
        values: *mut *mut c_void,
        out_written: *mut usize,
    ) -> c_int;
    fn ghostty_render_state_row_iterator_new(
        alloc: *const c_void,
        out: *mut GhosttyRenderStateRowIterator,
    ) -> c_int;
    fn ghostty_render_state_row_iterator_free(iter: GhosttyRenderStateRowIterator);
    fn ghostty_render_state_row_iterator_next(iter: GhosttyRenderStateRowIterator) -> bool;
    fn ghostty_render_state_row_get(
        iter: GhosttyRenderStateRowIterator,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
    fn ghostty_render_state_row_cells_new(
        alloc: *const c_void,
        out: *mut GhosttyRenderStateRowCells,
    ) -> c_int;
    fn ghostty_render_state_row_cells_free(cells: GhosttyRenderStateRowCells);
    fn ghostty_render_state_row_cells_next(cells: GhosttyRenderStateRowCells) -> bool;
    fn ghostty_render_state_row_cells_get(
        cells: GhosttyRenderStateRowCells,
        data: c_int,
        out: *mut c_void,
    ) -> c_int;
}

#[cfg(test)]
mod tests {
    fn mode_enabled(engine: &super::TerminalEngine, value: u16, ansi: bool) -> bool {
        let mode = value | ((ansi as u16) << 15);
        let mut enabled = false;
        assert_eq!(
            unsafe { super::ghostty_terminal_mode_get(engine.terminal, mode, &mut enabled) },
            super::GHOSTTY_SUCCESS
        );
        enabled
    }

    // count final-screen cells that carry a non-default fg or bg, via the vt100
    // reference parser.
    fn vt100_colored_cells(raw: &[u8], rows: u16, cols: u16) -> (usize, usize) {
        let mut p = vt100::Parser::new(rows, cols, 0);
        p.process(raw);
        let screen = p.screen();
        let (mut fg, mut bg) = (0usize, 0usize);
        for y in 0..rows {
            for x in 0..cols {
                if let Some(cell) = screen.cell(y, x) {
                    if cell.fgcolor() != vt100::Color::Default {
                        fg += 1;
                    }
                    if cell.bgcolor() != vt100::Color::Default {
                        bg += 1;
                    }
                }
            }
        }
        (fg, bg)
    }

    // the synthesized terminal snapshot must carry
    // the same per-cell colors as the agent's raw output. this guards the color
    // path through the ghostty cell extraction + SGR synthesis: feed a real
    // session fixture, render the daemon's synthesized frame back through the
    // reference parser, and assert every colored cell survived.

    #[test]
    fn terminal_replay_preserves_modes_bounds_and_redraws() {
        {
            let (rows, cols) = (4u16, 24u16);
            let mut source = super::TerminalEngine::new(rows, cols, 100).unwrap();
            source.feed(
                b"primary\x1b[?1049h\x1b[?2004h\x1b[?1000h\
              \x1b[31malt screen\r\nsecond row\x1b[5 q\x1b[?25l",
            );

            let payload = source.rehydrate().expect("rehydration payload");
            assert_eq!((payload.rows, payload.cols), (rows, cols));
            assert_eq!(payload.scrollback_rows, 0);

            let mut restored = super::TerminalEngine::new(rows, cols, 100).unwrap();
            restored.feed(&payload.ansi);

            let source_snapshot = source.snapshot().expect("source snapshot");
            let restored_snapshot = restored.snapshot().expect("restored snapshot");
            assert!(!source_snapshot.cursor_visible);
            assert!(
                source_snapshot.ansi.ends_with(b"\x1b[?25l\x1b[?2026l"),
                "synthesized frames must preserve an application's hidden cursor"
            );
            assert_eq!(restored_snapshot.screen_rows, source_snapshot.screen_rows);
            assert_eq!(
                restored.update_render_state().unwrap().cursor,
                source.update_render_state().unwrap().cursor
            );
            assert!(mode_enabled(&restored, 2004, false));
            assert!(mode_enabled(&restored, 1000, false));
            assert!(mode_enabled(&restored, 1049, false));

            source.feed(b"\x1b[?1049l");
            restored.feed(b"\x1b[?1049l");
            assert_eq!(
                restored.snapshot().expect("restored primary").screen_rows,
                source.snapshot().expect("source primary").screen_rows,
                "rehydration must preserve the hidden primary screen for a later alternate-screen exit"
            );
        }

        {
            let mut engine = super::TerminalEngine::new(3, 16, 100).unwrap();
            for index in 0..10 {
                engine.feed(format!("history-{index}\r\n").as_bytes());
            }
            let retained = engine.scrollback_state().expect("scrollback state").rows;
            assert!(retained >= 7);

            let newest = engine
                .scrollback_chunk(retained, 2)
                .expect("export newest history chunk")
                .expect("newest history chunk");
            assert_eq!(newest.end_row, retained);
            assert_eq!(newest.start_row, retained - 2);

            let mut cursor = retained;
            let mut chunks = Vec::new();
            while let Some(chunk) = engine
                .scrollback_chunk(cursor, 2)
                .expect("export history chunk")
            {
                assert_eq!(chunk.end_row, cursor);
                cursor = chunk.start_row;
                chunks.push(chunk);
            }
            assert_eq!(cursor, 0);

            chunks.reverse();
            let formatted = chunks
                .into_iter()
                .map(|chunk| String::from_utf8_lossy(&chunk.ansi).into_owned())
                .collect::<String>();
            let plain = crate::ansi::strip(&formatted);
            assert!(plain.contains("history-0"));
            assert!(plain.contains("history-6"));
            assert!(!plain.contains("history-9"));
            assert_eq!(
                plain.lines().count(),
                retained,
                "one advertised row must remain one payload row"
            );
        }

        {
            let mut engine = super::TerminalEngine::new(3, 16, 3).unwrap();
            for index in 0..25_000 {
                engine.feed(format!("bounded-{index}\r\n").as_bytes());
            }
            // Ghostty bounds by allocated bytes and rounds to whole pages, so a
            // tiny non-zero limit still retains several thousand narrow rows.
            assert!(
                engine
                    .scrollback_state()
                    .expect("bounded scrollback state")
                    .rows
                    < 10_000
            );
        }

        {
            let (rows, cols) = (6u16, 20u16);
            let setup = b"\x1b[2;5r\x1b[?6h\x1b[2;4H\x1b[31m";
            let mut source = super::TerminalEngine::new(rows, cols, 100).unwrap();
            source.feed(setup);
            let restore = source
                .overlay_restore_state()
                .expect("overlay restoration state");
            assert!(
                !restore.windows(2).any(|window| window == b"\x1b7")
                    && !restore.windows(2).any(|window| window == b"\x1b8"),
                "the overlay must not consume the application's saved-cursor slot"
            );

            let mut outer = super::TerminalEngine::new(rows, cols, 100).unwrap();
            outer.feed(setup);
            outer.feed(b"\x1b[?6l\x1b[1;1H\x1b[2K\x1b[0mTeam Machine");
            outer.feed(&restore);
            assert!(mode_enabled(&outer, 6, false), "origin mode restored");

            source.feed(b"X");
            outer.feed(b"X");
            let source = source.snapshot().expect("source snapshot");
            let outer = outer.snapshot().expect("outer snapshot");
            assert_eq!(outer.cursor, source.cursor, "cursor restored before output");
            assert_eq!(
                outer.screen_rows[2], source.screen_rows[2],
                "the next byte lands at the child's authoritative cursor"
            );
            assert_eq!(
                vt100_colored_cells(&outer.ansi, rows, cols),
                vt100_colored_cells(&source.ansi, rows, cols),
                "the next byte keeps the child's active SGR style"
            );
        }

        {
            let rows = vec![
                "substantial repeated content".to_string(),
                "other content".to_string(),
                "substantial repeated content".to_string(),
            ];
            assert_eq!(
                super::dedupe(&rows),
                vec![
                    "substantial repeated content".to_string(),
                    "other content".to_string(),
                ]
            );
        }
    }
}
