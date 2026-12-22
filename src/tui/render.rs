//! Pure `ratatui` rendering for inline prompt, Up/Down/Tab drawers, and `Ctrl+R` / `F1` modals
//! following the zero-line obsidian/charcoal surface & left-rail aesthetic (`ARCHITECTURE.md` §7.3).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::history::ScopeKind;
use crate::tui::app::{PromptApp, UiMode};
use crate::tui::highlight::highlight_lines;
use crate::tui::layout::{
    COMPOSER_MAX_LINES, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH, PAD_RIGHT, RAIL_WIDTH, WidthTier,
    flatten_for_row, format_duration_ms, format_relative_age, truncate_to_width, width_tier,
};
use crate::tui::theme;

/// Render the inline viewport (prompt chrome + syntax-highlighted composer + optional drawer).
pub fn draw_inline<F>(frame: &mut Frame<'_>, app: &PromptApp, is_known_cmd: F)
where
    F: Fn(&str) -> bool,
{
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let composer_lines = app
        .buffer
        .split('\n')
        .count()
        .clamp(1, COMPOSER_MAX_LINES) as u16;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(composer_lines),
            Constraint::Min(0),
        ])
        .split(area);

    draw_prompt_header(frame, chunks[0], app);
    draw_composer(frame, chunks[1], app, is_known_cmd);

    if chunks[2].height > 0 && app.is_drawer_open() {
        draw_drawer(frame, chunks[2], app);
    }
}

/// Render full-screen floating modals (`Ctrl+R` fuzzy history search or `F1` help overlay).
pub fn draw_modal(frame: &mut Frame<'_>, app: &PromptApp) {
    let area = frame.area();
    fill_rect(frame, area, Style::default().bg(theme::BG_CANVAS));

    if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
        let msg = truncate_to_width("Resize terminal >= 40x10", area.width as usize);
        let y = area.y + area.height / 2;
        let p = Paragraph::new(Line::from(Span::styled(
            msg,
            Style::default().fg(theme::FG_MUTED),
        )));
        frame.render_widget(p, Rect::new(area.x, y, area.width, 1));
        return;
    }

    match app.mode {
        UiMode::FuzzySearchModal => draw_fuzzy_modal(frame, area, app),
        UiMode::HelpModal => draw_help_modal(frame, area, app),
        _ => {}
    }
}

fn draw_prompt_header(frame: &mut Frame<'_>, area: Rect, app: &PromptApp) {
    let tier = width_tier(area.width);
    let mut spans: Vec<Span<'static>> = Vec::new();

    spans.push(Span::styled(
        app.ctx.cwd_display.clone(),
        Style::default()
            .fg(theme::ACCENT_BLUE)
            .add_modifier(Modifier::BOLD),
    ));

    if let Some(git) = &app.ctx.git {
        spans.push(Span::raw(" "));
        let branch_color = if git.dirty {
            theme::ACCENT_YELLOW
        } else {
            theme::ACCENT_GREEN
        };
        let suffix = if git.dirty { "*" } else { "" };
        spans.push(Span::styled(
            format!("{}{}", git.branch, suffix),
            Style::default().fg(branch_color),
        ));
    }

    if app.ctx.has_project_playbook && !matches!(tier, WidthTier::Tiny) {
        spans.push(Span::styled(
            " · project",
            Style::default().fg(theme::FG_DIM),
        ));
    }

    if app.ctx.active_jobs > 0 {
        spans.push(Span::styled(
            format!(" · {} bg", app.ctx.active_jobs),
            Style::default().fg(theme::ACCENT_HEADING),
        ));
    }

    if let Some(ms) = app.ctx.last_duration_ms {
        spans.push(Span::styled(
            format!(" · {}", format_duration_ms(ms)),
            Style::default().fg(theme::FG_MUTED),
        ));
    }

    if app.ctx.last_status != 0 {
        spans.push(Span::styled(
            format!(" · exit {}", app.ctx.last_status),
            Style::default()
                .fg(theme::ACCENT_RED)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(notice) = &app.notice
        && !matches!(tier, WidthTier::Tiny | WidthTier::Narrow)
    {
        spans.push(Span::styled(
            format!(" · {notice}"),
            Style::default().fg(theme::FG_DIM),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_composer<F>(frame: &mut Frame<'_>, area: Rect, app: &PromptApp, is_known_cmd: F)
where
    F: Fn(&str) -> bool,
{
    let highlighted = highlight_lines(&app.buffer, app.ui_cfg.syntax_highlighting, is_known_cmd);
    let (cursor_line, cursor_col) = app.cursor_line_and_col();
    let visible_rows = area.height as usize;

    // Vertical scroll window for long multiline buffers.
    let start_line = if cursor_line >= visible_rows {
        cursor_line + 1 - visible_rows
    } else {
        0
    };

    let prompt_accent = match app.mode {
        UiMode::HistoryBrowse => theme::ACCENT_BLUE,
        UiMode::PredictionBrowse => theme::ACCENT_HEADING,
        UiMode::CompletionDrawer => theme::ACCENT_GREEN,
        _ if app.ctx.last_status != 0 => theme::ACCENT_RED,
        _ => theme::ACCENT_GREEN,
    };

    let sym = app.ctx.symbol();
    let sym_prefix = format!("{sym} ");
    let prefix_width = UnicodeWidthStr::width(sym_prefix.as_str());
    let cont_prefix = format!("{:>width$}", "· ", width = prefix_width);

    let mut rendered_lines: Vec<Line<'static>> = Vec::with_capacity(visible_rows);
    for row_idx in 0..visible_rows {
        let line_idx = start_line + row_idx;
        let Some(mut spans) = highlighted.get(line_idx).cloned() else {
            break;
        };
        let prefix = if line_idx == 0 {
            sym_prefix.clone()
        } else {
            cont_prefix.clone()
        };
        let mut row = Vec::with_capacity(spans.len() + 2);
        row.push(Span::styled(
            prefix,
            Style::default()
                .fg(prompt_accent)
                .add_modifier(Modifier::BOLD),
        ));
        row.append(&mut spans);

        // Append dimmed inline ghost suggestion on single-line Editing mode.
        if line_idx == 0
            && let Some(ghost) = app.visible_ghost_suffix()
        {
            let used_w = prefix_width + UnicodeWidthStr::width(app.buffer.as_str());
            let avail = (area.width as usize).saturating_sub(used_w);
            if avail > 0 {
                row.push(Span::styled(
                    truncate_to_width(ghost, avail),
                    Style::default().fg(theme::FG_DIM),
                ));
            }
        }
        rendered_lines.push(Line::from(row));
    }

    frame.render_widget(Paragraph::new(rendered_lines), area);

    // Position hardware cursor inside composer.
    let cx = area.x + (prefix_width + cursor_col).min(area.width.saturating_sub(1) as usize) as u16;
    let cy = area.y + (cursor_line.saturating_sub(start_line) as u16).min(area.height - 1);
    frame.set_cursor_position((cx, cy));
}

fn draw_drawer(frame: &mut Frame<'_>, area: Rect, app: &PromptApp) {
    fill_rect(frame, area, Style::default().bg(theme::BG_SURFACE));
    let tier = width_tier(area.width);
    let width = area.width as usize;

    let (rail_color, title, right_hint) = match app.mode {
        UiMode::HistoryBrowse => {
            let scope = app.scope_filter.label();
            let prefix_tag = if app.snapped_prefix.is_empty() {
                String::new()
            } else {
                format!(" · \"{}\"", truncate_to_width(&app.snapped_prefix, 18))
            };
            (
                theme::ACCENT_BLUE,
                format!("HISTORY · {scope}{prefix_tag}"),
                "↑/↓ nav · Ctrl+G scope · Esc cancel",
            )
        }
        UiMode::PredictionBrowse => {
            let scope = app.scope_filter.label();
            let prefix_tag = if app.snapped_prefix.is_empty() {
                String::new()
            } else {
                format!(" · \"{}\"", truncate_to_width(&app.snapped_prefix, 18))
            };
            (
                theme::ACCENT_HEADING,
                format!("NEXT · {scope}{prefix_tag}"),
                "↓/↑ nav · Ctrl+G scope · Esc cancel",
            )
        }
        UiMode::CompletionDrawer => (
            theme::ACCENT_GREEN,
            format!("COMPLETE ({})", app.completion_items.len()),
            "Tab/↑/↓ select · Enter accept · Esc cancel",
        ),
        _ => return,
    };

    // Row 0: aligned BG_SUBBAR header strip with ┃ accent rail.
    let header_rect = Rect::new(area.x, area.y, area.width, 1);
    fill_rect(frame, header_rect, Style::default().bg(theme::BG_SUBBAR));
    let hint_str = match tier {
        WidthTier::Wide => right_hint,
        WidthTier::Medium => "Ctrl+G scope · Esc",
        WidthTier::Narrow | WidthTier::Tiny => "",
    };
    let header_line = build_rail_row(
        "┃ ",
        rail_color,
        &title,
        Style::default()
            .fg(theme::FG_MUTED)
            .add_modifier(Modifier::BOLD),
        hint_str,
        Style::default().fg(theme::FG_DIM),
        theme::BG_SUBBAR,
        width,
    );
    frame.render_widget(Paragraph::new(header_line), header_rect);

    let list_rows = area.height.saturating_sub(1) as usize;
    if list_rows == 0 {
        return;
    }

    match app.mode {
        UiMode::HistoryBrowse => {
            if app.history_items.is_empty() {
                draw_empty_drawer_row(
                    frame,
                    Rect::new(area.x, area.y + 1, area.width, 1),
                    rail_color,
                    "No matching history in current scope (press Ctrl+G to widen)",
                    width,
                );
                return;
            }
            let start = window_start(app.history_idx, list_rows, app.history_items.len());
            for (offset, item) in app.history_items[start..].iter().take(list_rows).enumerate() {
                let idx = start + offset;
                let selected = idx == app.history_idx;
                let row_rect = Rect::new(area.x, area.y + 1 + offset as u16, area.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let (rail, rc) = if selected {
                    ("┃ ", rail_color)
                } else {
                    ("▎ ", theme::FG_DIM)
                };
                let meta = format_history_meta(item, app.ctx.now_ms, tier);
                let cmd_text = flatten_for_row(&item.cmd);
                let line = build_rail_row(
                    rail,
                    rc,
                    &cmd_text,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &meta,
                    Style::default().fg(PromptApp::scope_color(item.scope)),
                    bg,
                    width,
                );
                fill_rect(frame, row_rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), row_rect);
            }
        }
        UiMode::PredictionBrowse => {
            if app.prediction_items.is_empty() {
                draw_empty_drawer_row(
                    frame,
                    Rect::new(area.x, area.y + 1, area.width, 1),
                    rail_color,
                    "No next-command predictions yet — run a few commands or add .shell/commands.toml",
                    width,
                );
                return;
            }
            let start = window_start(app.prediction_idx, list_rows, app.prediction_items.len());
            for (offset, item) in app.prediction_items[start..]
                .iter()
                .take(list_rows)
                .enumerate()
            {
                let idx = start + offset;
                let selected = idx == app.prediction_idx;
                let row_rect = Rect::new(area.x, area.y + 1 + offset as u16, area.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let (rail, rc) = if selected {
                    ("┃ ", rail_color)
                } else {
                    ("▎ ", theme::FG_DIM)
                };
                let meta = if !app.ui_cfg.show_prediction_hints {
                    String::new()
                } else {
                    match tier {
                        WidthTier::Wide => item.reason.clone(),
                        WidthTier::Medium => {
                            let pct = (item.confidence * 100.0).round() as u32;
                            if item.is_fallback {
                                item.scope.badge().to_string()
                            } else {
                                format!("{pct}% · {}", item.scope.badge())
                            }
                        }
                        WidthTier::Narrow | WidthTier::Tiny => String::new(),
                    }
                };
                let cmd_text = flatten_for_row(&item.cmd);
                let line = build_rail_row(
                    rail,
                    rc,
                    &cmd_text,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &meta,
                    Style::default().fg(PromptApp::scope_color(item.scope)),
                    bg,
                    width,
                );
                fill_rect(frame, row_rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), row_rect);
            }
        }
        UiMode::CompletionDrawer => {
            let start = window_start(app.completion_idx, list_rows, app.completion_items.len());
            for (offset, item) in app.completion_items[start..]
                .iter()
                .take(list_rows)
                .enumerate()
            {
                let idx = start + offset;
                let selected = idx == app.completion_idx;
                let row_rect = Rect::new(area.x, area.y + 1 + offset as u16, area.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let (rail, rc) = if selected {
                    ("┃ ", rail_color)
                } else {
                    ("▎ ", theme::FG_DIM)
                };
                let meta = match tier {
                    WidthTier::Wide | WidthTier::Medium => item.kind.label(),
                    WidthTier::Narrow | WidthTier::Tiny => "",
                };
                let line = build_rail_row(
                    rail,
                    rc,
                    &item.display,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    meta,
                    Style::default().fg(theme::FG_MUTED),
                    bg,
                    width,
                );
                fill_rect(frame, row_rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), row_rect);
            }
        }
        _ => {}
    }
}

fn draw_fuzzy_modal(frame: &mut Frame<'_>, area: Rect, app: &PromptApp) {
    let card = centered_card(area, 96, 22);
    fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
    let width = card.width as usize;
    let tier = width_tier(card.width);

    // Header subbar.
    let header_rect = Rect::new(card.x, card.y, card.width, 1);
    fill_rect(frame, header_rect, Style::default().bg(theme::BG_SUBBAR));
    let title = format!("SEARCH HISTORY · {}", app.scope_filter.label());
    let header = build_rail_row(
        "┃ ",
        theme::ACCENT_BLUE,
        &title,
        Style::default()
            .fg(theme::FG_BRIGHT)
            .add_modifier(Modifier::BOLD),
        if matches!(tier, WidthTier::Wide | WidthTier::Medium) {
            "Ctrl+G scope · Enter select · Esc cancel"
        } else {
            "Esc"
        },
        Style::default().fg(theme::FG_DIM),
        theme::BG_SUBBAR,
        width,
    );
    frame.render_widget(Paragraph::new(header), header_rect);

    // Query input row.
    let query_rect = Rect::new(card.x, card.y + 1, card.width, 1);
    fill_rect(frame, query_rect, Style::default().bg(theme::BG_ROW_IDLE));
    let q_line = Line::from(vec![
        Span::styled("┃ ", Style::default().fg(theme::ACCENT_BLUE)),
        Span::styled("/ ", Style::default().fg(theme::ACCENT_HEADING)),
        Span::styled(
            truncate_to_width(&app.fuzzy_query, width.saturating_sub(6)),
            Style::default().fg(theme::FG_BRIGHT),
        ),
    ]);
    frame.render_widget(Paragraph::new(q_line), query_rect);
    let cx = query_rect.x
        + (4 + UnicodeWidthStr::width(app.fuzzy_query.as_str()))
            .min(query_rect.width.saturating_sub(1) as usize) as u16;
    frame.set_cursor_position((cx, query_rect.y));

    let list_height = card.height.saturating_sub(2) as usize;
    if list_height == 0 {
        return;
    }

    if app.fuzzy_items.is_empty() {
        draw_empty_drawer_row(
            frame,
            Rect::new(card.x, card.y + 2, card.width, 1),
            theme::ACCENT_BLUE,
            "No matching commands (press Ctrl+G to widen scope)",
            width,
        );
        return;
    }

    let start = window_start(app.fuzzy_idx, list_height, app.fuzzy_items.len());
    for (offset, item) in app.fuzzy_items[start..]
        .iter()
        .take(list_height)
        .enumerate()
    {
        let idx = start + offset;
        let selected = idx == app.fuzzy_idx;
        let row_rect = Rect::new(card.x, card.y + 2 + offset as u16, card.width, 1);
        let bg = if selected {
            theme::BG_ROW_FOCUS
        } else {
            theme::BG_SURFACE
        };
        let (rail, rc) = if selected {
            ("┃ ", theme::ACCENT_BLUE)
        } else {
            ("▎ ", theme::FG_DIM)
        };
        let meta = format_history_meta(item, app.ctx.now_ms, tier);
        let cmd_text = flatten_for_row(&item.cmd);
        let line = build_rail_row(
            rail,
            rc,
            &cmd_text,
            Style::default().fg(if selected {
                theme::FG_BRIGHT
            } else {
                theme::FG_PRIMARY
            }),
            &meta,
            Style::default().fg(PromptApp::scope_color(item.scope)),
            bg,
            width,
        );
        fill_rect(frame, row_rect, Style::default().bg(bg));
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}

fn draw_help_modal(frame: &mut Frame<'_>, area: Rect, app: &PromptApp) {
    let card = centered_card(area, 86, 24);
    fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
    let width = card.width as usize;

    let header_rect = Rect::new(card.x, card.y, card.width, 1);
    fill_rect(frame, header_rect, Style::default().bg(theme::BG_SUBBAR));
    let header = build_rail_row(
        "┃ ",
        theme::ACCENT_HEADING,
        "SHELL HELP · KEYBINDINGS & PLAYBOOKS",
        Style::default()
            .fg(theme::FG_BRIGHT)
            .add_modifier(Modifier::BOLD),
        "↑/↓ scroll · Esc close",
        Style::default().fg(theme::FG_DIM),
        theme::BG_SUBBAR,
        width,
    );
    frame.render_widget(Paragraph::new(header), header_rect);

    let entries: &[(&str, &str)] = &[
        ("NAVIGATION & PREDICTION", ""),
        ("Up", "Per-directory history (prefix-filtered, fallback: project → repo → global)"),
        ("Down (at prompt)", "Most likely next commands (Markov + project workflows, prefix-filtered)"),
        ("Ctrl+G", "Cycle active scope filter (auto → local → project → repo → global)"),
        ("Right / End", "Accept dimmed inline ghost autosuggestion"),
        ("Alt+Right / Alt+F", "Accept next word of ghost suggestion"),
        ("Esc", "Cancel drawer/modal and restore exact typed prefix"),
        ("EDITING & COMPLETION", ""),
        ("Tab / Shift+Tab", "Context-aware completion (commands, $VARS, paths)"),
        ("Ctrl+R", "Interactive fuzzy history & project playbook search"),
        ("Shift+Enter / Ctrl+J", "Insert literal newline for multiline commands"),
        ("Ctrl+A / Ctrl+E", "Jump to start / end of current line"),
        ("Ctrl+U / Ctrl+K / Ctrl+W", "Kill to start / end / previous word"),
        ("Ctrl+C / Ctrl+D", "Clear prompt / exit shell on empty prompt"),
        ("BUILT-IN PLAYBOOK & HISTORY COMMANDS", ""),
        ("history import --bash|--zsh|--seed", "Seed global history & transitions (or pipe via stdin `-`)"),
        ("history export --project|--seed", "Generate playbook or SSH seed (supports --dir <path>)"),
        ("history playbook [--global <name>]", "Interactive TUI playbook editor with history picker"),
        ("history stats / prune [--vacuum]", "Inspect DB size & prune old commands / decayed transitions"),
        ("jobs / fg / bg", "Manage background & Ctrl+Z suspended jobs"),
    ];

    let body_height = card.height.saturating_sub(2) as usize;
    let max_scroll = entries.len().saturating_sub(body_height);
    let scroll = app.help_scroll.min(max_scroll);

    for (offset, &(lhs, rhs)) in entries.iter().skip(scroll).take(body_height).enumerate() {
        let row_rect = Rect::new(card.x, card.y + 1 + offset as u16, card.width, 1);
        let line = if rhs.is_empty() {
            Line::from(vec![
                Span::styled("┃ ", Style::default().fg(theme::ACCENT_HEADING)),
                Span::styled(
                    lhs,
                    Style::default()
                        .fg(theme::ACCENT_HEADING)
                        .add_modifier(Modifier::BOLD),
                ),
            ])
        } else {
            let key_col = format!("{lhs:<28} ");
            let avail = width.saturating_sub(RAIL_WIDTH + key_col.len() + PAD_RIGHT);
            Line::from(vec![
                Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                Span::styled(key_col, Style::default().fg(theme::ACCENT_BLUE)),
                Span::styled(
                    truncate_to_width(rhs, avail),
                    Style::default().fg(theme::FG_PRIMARY),
                ),
            ])
        };
        frame.render_widget(Paragraph::new(line), row_rect);
    }
}

fn format_history_meta(
    item: &crate::history::HistoryCandidate,
    now_ms: i64,
    tier: WidthTier,
) -> String {
    match tier {
        WidthTier::Tiny | WidthTier::Narrow => String::new(),
        WidthTier::Medium => {
            let age = format_relative_age(item.ts_ms, now_ms);
            if age.is_empty() {
                item.scope.badge().to_string()
            } else {
                format!("{} · {age}", item.scope.badge())
            }
        }
        WidthTier::Wide => {
            if matches!(item.scope, ScopeKind::Project | ScopeKind::Playbook) {
                let badge = item.scope.badge();
                match &item.description {
                    Some(d) => format!("{} · {badge}", truncate_to_width(d, 30)),
                    None => badge.to_string(),
                }
            } else {
                let age = format_relative_age(item.ts_ms, now_ms);
                let mut parts = Vec::new();
                if let Some(d) = &item.description {
                    parts.push(truncate_to_width(d, 22));
                }
                parts.push(item.scope.badge().to_string());
                if !age.is_empty() {
                    parts.push(age);
                }
                parts.join(" · ")
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_rail_row(
    rail: &'static str,
    rail_color: Color,
    left: &str,
    left_style: Style,
    right: &str,
    right_style: Style,
    bg: Color,
    total_width: usize,
) -> Line<'static> {
    let inner = total_width.saturating_sub(RAIL_WIDTH + PAD_RIGHT);
    let right_w = UnicodeWidthStr::width(right);
    let show_right = !right.is_empty() && inner > right_w + 8;

    let mut spans = vec![Span::styled(
        rail,
        Style::default().fg(rail_color).bg(bg),
    )];

    if show_right {
        let left_budget = inner.saturating_sub(right_w + 2);
        let left_trunc = truncate_to_width(left, left_budget);
        let left_w = UnicodeWidthStr::width(left_trunc.as_str());
        let gap = inner.saturating_sub(left_w + right_w);
        spans.push(Span::styled(left_trunc, left_style.bg(bg)));
        spans.push(Span::styled(" ".repeat(gap), Style::default().bg(bg)));
        spans.push(Span::styled(right.to_string(), right_style.bg(bg)));
    } else {
        let left_trunc = truncate_to_width(left, inner);
        spans.push(Span::styled(left_trunc, left_style.bg(bg)));
    }

    Line::from(spans)
}

fn draw_empty_drawer_row(
    frame: &mut Frame<'_>,
    area: Rect,
    rail_color: Color,
    msg: &str,
    width: usize,
) {
    let line = Line::from(vec![
        Span::styled("▎ ", Style::default().fg(rail_color)),
        Span::styled(
            truncate_to_width(msg, width.saturating_sub(RAIL_WIDTH + PAD_RIGHT)),
            Style::default().fg(theme::FG_MUTED),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn centered_card(area: Rect, max_w: u16, max_h: u16) -> Rect {
    let w = area.width.saturating_sub(4).min(max_w).max(20);
    let h = area.height.saturating_sub(2).min(max_h).max(6);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn window_start(selected: usize, visible: usize, total: usize) -> usize {
    if total <= visible || selected < visible {
        0
    } else {
        (selected + 1).saturating_sub(visible)
    }
}

fn fill_rect(frame: &mut Frame<'_>, area: Rect, style: Style) {
    frame.render_widget(Block::default().style(style), area);
}
