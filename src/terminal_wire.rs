//! Terminal render products shared by the daemon and clients.
//!
//! These are data contracts only. Lane 2/3/4 wire them into live fanout.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// RGB color encoded as `0xRRGGBB`.
pub type TerminalColor = u32;

/// Bit flags for cell attributes.
pub mod attrs {
    pub const BOLD: u32 = 1 << 0;
    pub const DIM: u32 = 1 << 1;
    pub const ITALIC: u32 = 1 << 2;
    pub const UNDERLINE: u32 = 1 << 3;
    pub const DOUBLE_UNDERLINE: u32 = 1 << 4;
    pub const CURLY_UNDERLINE: u32 = 1 << 5;
    pub const DOTTED_UNDERLINE: u32 = 1 << 6;
    pub const DASHED_UNDERLINE: u32 = 1 << 7;
    pub const BLINK: u32 = 1 << 8;
    pub const INVERSE: u32 = 1 << 9;
    pub const HIDDEN: u32 = 1 << 10;
    pub const STRIKE: u32 = 1 << 11;
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalCursor {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<TerminalCursorShape>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<TerminalColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalCell {
    pub text: String,
    /// Cell width in terminal columns: 0 for continuation cells, 1 or 2 for
    /// printable leading cells.
    pub width: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<TerminalColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<TerminalColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline_color: Option<TerminalColor>,
    pub attrs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyperlink: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalRowPatch {
    pub y: u16,
    pub cells: Vec<TerminalCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalScrollbackMeta {
    /// Total logical rows retained by the daemon engine, including visible rows.
    pub total_rows: u64,
    /// Logical row index of the first visible row.
    pub visible_start: u64,
    /// Optional cursor into the older byte/history source for paged scrollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_start_offset: Option<u64>,
    /// Optional cursor at the newest byte/history source included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_end_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalPatch {
    pub seq: u64,
    pub full: bool,
    pub cols: u16,
    pub rows: u16,
    pub cursor: TerminalCursor,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub hyperlinks: HashMap<u32, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_rows: Vec<TerminalRowPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<TerminalScrollbackMeta>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalAnsiFrameKind {
    Full,
    Delta,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TerminalAnsiFrame {
    pub seq: u64,
    pub session_id: String,
    pub kind: TerminalAnsiFrameKind,
    pub cols: u16,
    pub rows: u16,
    /// Base64-encoded ANSI bytes for the frame.
    pub bytes_b64: String,
    /// Delta frames apply only when the client baseline equals this seq. If a
    /// client baseline differs, the daemon sends a fresh full frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_offset: Option<u64>,
}
