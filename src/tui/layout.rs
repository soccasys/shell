//! Single-source responsive geometry, breakpoints, and `unicode-width` text helpers (`ARCHITECTURE.md` §7.3).

use std::path::Path;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const MIN_TERMINAL_WIDTH: u16 = 40;
pub const MIN_TERMINAL_HEIGHT: u16 = 10;
pub const NARROW_BREAKPOINT: u16 = 60;
pub const WIDE_BREAKPOINT: u16 = 100;

/// Left rail width (`┃ ` / `▎ `).
pub const RAIL_WIDTH: usize = 2;
/// Symmetric right inner padding inside elevated drawers & modals.
pub const PAD_RIGHT: usize = 2;
/// Maximum visible composer rows before vertical clipping.
pub const COMPOSER_MAX_LINES: usize = 6;

/// Responsive metadata verbosity tier derived from terminal width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidthTier {
    Tiny,   // < 40 cols
    Narrow, // 40..60 cols
    Medium, // 60..100 cols
    Wide,   // >= 100 cols
}

pub fn width_tier(cols: u16) -> WidthTier {
    if cols < MIN_TERMINAL_WIDTH {
        WidthTier::Tiny
    } else if cols < NARROW_BREAKPOINT {
        WidthTier::Narrow
    } else if cols < WIDE_BREAKPOINT {
        WidthTier::Medium
    } else {
        WidthTier::Wide
    }
}

/// Truncate `s` strictly within `max_cols` terminal display cells using `unicode-width`,
/// appending `…` when truncated. Never panics on multi-byte UTF-8 or wide glyphs.
pub fn truncate_to_width(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

/// Compute single-line display text (replacing embedded newlines with ` ↵ ` for drawer rows).
pub fn flatten_for_row(s: &str) -> String {
    s.replace('\n', " ↵ ")
}

/// Format relative elapsed age (`just now`, `2m ago`, `3h ago`, `5d ago`).
pub fn format_relative_age(ts_ms: i64, now_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let delta_secs = ((now_ms - ts_ms).max(0) / 1000) as u64;
    if delta_secs < 45 {
        "now".to_string()
    } else if delta_secs < 3600 {
        format!("{}m ago", delta_secs / 60)
    } else if delta_secs < 86_400 {
        format!("{}h ago", delta_secs / 3600)
    } else if delta_secs < 86_400 * 30 {
        format!("{}d ago", delta_secs / 86_400)
    } else {
        format!("{}mo ago", delta_secs / (86_400 * 30))
    }
}

/// Format command execution duration concisely (`2.4s`, `1m 12s`).
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Shorten a directory path using `~` when inside `home`.
pub fn shorten_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(h) = home
        && let Ok(rel) = path.strip_prefix(h)
    {
        if rel.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_wide_unicode_cleanly_within_column_budget() {
        let s = "cargo test 日本語テスト --all";
        let t = truncate_to_width(s, 15);
        assert!(UnicodeWidthStr::width(t.as_str()) <= 15);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn formats_ages_and_durations() {
        assert_eq!(format_relative_age(100_000, 110_000), "now");
        assert_eq!(format_relative_age(0, 100_000), "");
        assert_eq!(format_relative_age(1_000, 181_000), "3m ago");
        assert_eq!(format_duration_ms(2450), "2.5s");
        assert_eq!(format_duration_ms(75_000), "1m 15s");
    }
}
