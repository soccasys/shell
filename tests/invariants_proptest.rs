//! Property-based tests proving Core Invariants #1, #3, #9, and #10 (`TESTING.md` §4).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;

use shell::config::UiConfig;
use shell::history::{HistoryCandidate, ScopeKind};
use shell::lang::{check_completeness, lex, parse};
use shell::predict::{PredictionCandidate, normalize_command};
use shell::project::sanitize_command;
use shell::tui::highlight::highlight_lines;
use shell::tui::{PromptApp, PromptContext, UiMode};

proptest! {
    /// Core Invariant #9: arbitrary UTF-8 input never panics lexer, parser, completeness check,
    /// normalizer, sanitizer, or syntax highlighter.
    #[test]
    fn arbitrary_input_never_panics_language_or_highlight(s in "\\PC{0,256}") {
        let _ = lex(&s);
        let _ = parse(&s);
        let _ = check_completeness(&s);
        let _ = normalize_command(&s);
        let _ = sanitize_command(&s);
        let _ = highlight_lines(&s, true, |_| true);
    }

    /// Core Invariant #10: any string containing ESC, CR, NUL, or BiDi override is unconditionally rejected.
    #[test]
    fn sanitizer_always_rejects_control_ansi_and_bidi(
        prefix in "[a-zA-Z0-9 _-]{0,30}",
        bad in prop_oneof![
            Just("\x1b[31m"),
            Just("\r"),
            Just("\0"),
            Just("\u{202E}"),
            Just("\u{2066}"),
        ],
        suffix in "[a-zA-Z0-9 _-]{0,30}",
    ) {
        let payload = format!("{prefix}{bad}{suffix}");
        prop_assert!(sanitize_command(&payload).is_err());
    }

    /// Core Invariant #1: entering Up or Down navigation with any single-line prefix `P`
    /// and exiting via Esc always restores `P` verbatim.
    #[test]
    fn up_down_esc_always_restores_exact_prefix(
        prefix in "[a-zA-Z0-9_ ./-]{0,40}",
        steps in 1usize..6,
        go_up in any::<bool>(),
    ) {
        let mut app = PromptApp::new(
            UiConfig {
                max_drawer_rows: 6,
                syntax_highlighting: true,
                ghost_autosuggest: true,
                show_prediction_hints: true,
            },
            PromptContext::default(),
        );
        app.buffer = prefix.clone();
        app.cursor = prefix.len();

        if go_up {
            app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            app.apply_history_results((0..steps).map(|i| HistoryCandidate {
                cmd: format!("{prefix}hist_{i}"),
                scope: ScopeKind::Local,
                ts_ms: 1000 + i as i64,
                exit_code: 0,
                cwd: "/p".into(),
                description: None,
            }).collect());
            for _ in 0..steps {
                app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            }
        } else {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            app.apply_prediction_results((0..steps).map(|i| PredictionCandidate {
                cmd: format!("{prefix}pred_{i}"),
                score: 0.5,
                confidence: 0.5,
                scope: ScopeKind::Local,
                reason: "local".into(),
                description: None,
                is_fallback: false,
            }).collect());
            for _ in 0..steps {
                app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            }
        }

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        prop_assert_eq!(app.mode, UiMode::Editing);
        prop_assert_eq!(app.buffer, prefix);
    }
}
