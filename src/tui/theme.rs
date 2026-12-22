//! Calm obsidian/charcoal true-color palette shared across all inline drawers and modals,
//! aligned with sibling tools `../agent` and `../source` (`ARCHITECTURE.md` §7.3).
//!
//! Zero raw ANSI 16-color constants are used; native scrollback output always uses `Color::Reset`.

use ratatui::style::Color;

pub const BG_CANVAS: Color = Color::Rgb(12, 12, 14);
pub const BG_SURFACE: Color = Color::Rgb(24, 24, 28);
pub const BG_SUBBAR: Color = Color::Rgb(18, 18, 22);
pub const BG_STATUS: Color = Color::Rgb(16, 16, 20);
pub const BG_ROW_FOCUS: Color = Color::Rgb(34, 38, 52);
pub const BG_ROW_IDLE: Color = Color::Rgb(26, 28, 36);

pub const FG_PRIMARY: Color = Color::Rgb(226, 226, 232);
pub const FG_BRIGHT: Color = Color::Rgb(245, 245, 250);
pub const FG_MUTED: Color = Color::Rgb(142, 144, 156);
pub const FG_DIM: Color = Color::Rgb(84, 86, 98);

pub const ACCENT_HEADING: Color = Color::Rgb(167, 139, 250); // Violet: Down prediction rail & $VAR
pub const ACCENT_CODE: Color = Color::Rgb(110, 215, 130); // Mint green: valid command & local badge
pub const ACCENT_BLUE: Color = Color::Rgb(110, 168, 254); // Blue: Up rail, project badge, cwd, ops
pub const ACCENT_GREEN: Color = Color::Rgb(110, 215, 130);
pub const ACCENT_YELLOW: Color = Color::Rgb(240, 180, 90); // Amber: strings, dirty git, repo badge
pub const ACCENT_RED: Color = Color::Rgb(240, 108, 118); // Red: invalid command, non-zero exit
