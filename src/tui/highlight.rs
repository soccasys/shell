//! Pure $O(L)$ live command syntax highlighter backed by `lang::lexer` (`FR-17`).

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::exec::is_builtin;
use crate::lang::lexer::{TokenKind, lex, split_assignment};
use crate::tui::theme;

const KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "fi", "for", "in", "do", "done", "while", "!",
];

/// Highlight `src` into per-line styled `Span`s using `is_known_command` to color valid vs. unknown
/// command heads. Never panics on partial or malformed UTF-8 syntax.
pub fn highlight_lines<F>(src: &str, enabled: bool, is_known_command: F) -> Vec<Vec<Span<'static>>>
where
    F: Fn(&str) -> bool,
{
    if src.is_empty() {
        return vec![Vec::new()];
    }
    if !enabled {
        return src
            .split('\n')
            .map(|line| {
                vec![Span::styled(
                    line.to_string(),
                    Style::default().fg(theme::FG_PRIMARY),
                )]
            })
            .collect();
    }

    let tokens = lex(src);
    let mut flat_spans: Vec<(String, Style)> = Vec::new();
    let mut cursor = 0usize;
    let mut expect_cmd = true;

    for tok in &tokens {
        if tok.span.start > cursor {
            flat_spans.push((
                src[cursor..tok.span.start].to_string(),
                Style::default().fg(theme::FG_PRIMARY),
            ));
        }

        let slice = tok.slice(src);
        match tok.kind {
            TokenKind::Comment => {
                flat_spans.push((slice.to_string(), Style::default().fg(theme::FG_DIM)));
            }
            TokenKind::Pipe
            | TokenKind::PipeAnd
            | TokenKind::AndIf
            | TokenKind::OrIf
            | TokenKind::Semi
            | TokenKind::Amp
            | TokenKind::LParen
            | TokenKind::RParen
            | TokenKind::Newline => {
                flat_spans.push((
                    slice.to_string(),
                    Style::default()
                        .fg(theme::ACCENT_BLUE)
                        .add_modifier(Modifier::BOLD),
                ));
                if !matches!(tok.kind, TokenKind::RParen) {
                    expect_cmd = true;
                }
            }
            _ if tok.is_redir() => {
                flat_spans.push((slice.to_string(), Style::default().fg(theme::ACCENT_BLUE)));
            }
            TokenKind::IncompleteQuote(_)
            | TokenKind::IncompleteEscape
            | TokenKind::IncompleteSubst => {
                flat_spans.push((slice.to_string(), Style::default().fg(theme::ACCENT_YELLOW)));
            }
            TokenKind::Word => {
                if expect_cmd && KEYWORDS.contains(&slice) {
                    flat_spans.push((
                        slice.to_string(),
                        Style::default()
                            .fg(theme::ACCENT_HEADING)
                            .add_modifier(Modifier::BOLD),
                    ));
                    expect_cmd = matches!(
                        slice,
                        "if" | "then" | "elif" | "else" | "do" | "while" | "!"
                    );
                } else if expect_cmd && split_assignment(slice).is_some() {
                    if let Some(eq) = slice.find('=') {
                        flat_spans.push((
                            slice[..=eq].to_string(),
                            Style::default().fg(theme::ACCENT_HEADING),
                        ));
                        push_word_segments(&mut flat_spans, &slice[eq + 1..], false);
                    }
                    // Keep `expect_cmd = true` after prefix assignment (`FOO=1 cmd`).
                } else if expect_cmd {
                    let known = is_builtin(slice) || is_known_command(slice);
                    let color = if known {
                        theme::ACCENT_GREEN
                    } else {
                        theme::ACCENT_RED
                    };
                    flat_spans.push((
                        slice.to_string(),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ));
                    expect_cmd = false;
                } else {
                    push_word_segments(&mut flat_spans, slice, true);
                }
            }
            _ => {
                flat_spans.push((slice.to_string(), Style::default().fg(theme::FG_PRIMARY)));
            }
        }
        cursor = tok.span.end;
    }

    if cursor < src.len() {
        flat_spans.push((
            src[cursor..].to_string(),
            Style::default().fg(theme::FG_PRIMARY),
        ));
    }

    // Split styled segments across `\n` boundaries so each composer row renders independently.
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    for (text, style) in flat_spans {
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                lines
                    .last_mut()
                    .unwrap()
                    .push(Span::styled(part.to_string(), style));
            }
            if parts.peek().is_some() {
                lines.push(Vec::new());
            }
        }
    }
    lines
}

fn push_word_segments(out: &mut Vec<(String, Style)>, word: &str, allow_flag_color: bool) {
    if allow_flag_color && word.starts_with('-') && word.len() > 1 && !word.contains(['\'', '"', '$'])
    {
        out.push((word.to_string(), Style::default().fg(theme::FG_MUTED)));
        return;
    }
    if (word.starts_with('\'') && word.ends_with('\'') && word.len() >= 2)
        || (word.starts_with('"') && word.ends_with('"') && word.len() >= 2)
    {
        out.push((word.to_string(), Style::default().fg(theme::ACCENT_YELLOW)));
        return;
    }
    if word.starts_with('$') {
        out.push((word.to_string(), Style::default().fg(theme::ACCENT_HEADING)));
        return;
    }
    out.push((word.to_string(), Style::default().fg(theme::FG_PRIMARY)));
}
