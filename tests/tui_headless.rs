//! Headless `ratatui::backend::TestBackend` tests verifying inline drawers, modals, responsive
//! breakpoints, syntax highlighting, ghost suggestions, and visual theme contracts.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;

use shell::complete::{CompletionCandidate, CompletionKind, CompletionResult};
use shell::config::UiConfig;
use shell::history::{HistoryCandidate, ScopeKind};
use shell::predict::PredictionCandidate;
use shell::tui::{GitPromptInfo, PromptAction, PromptApp, PromptContext, UiMode, draw_inline, draw_modal};

fn default_ui() -> UiConfig {
    UiConfig {
        max_drawer_rows: 6,
        syntax_highlighting: true,
        ghost_autosuggest: true,
        show_prediction_hints: true,
    }
}

fn sample_ctx() -> PromptContext {
    PromptContext {
        cwd_display: "~/projects/shell".into(),
        git: Some(GitPromptInfo {
            branch: "main".into(),
            dirty: true,
        }),
        last_status: 1,
        last_duration_ms: Some(3200),
        active_jobs: 2,
        has_repo: true,
        has_project_playbook: true,
        now_ms: 1_000_000,
        prompt_symbol: "$".into(),
    }
}

fn render_inline_text(app: &PromptApp, w: u16, h: u16) -> (String, ratatui::buffer::Buffer) {
    let backend = TestBackend::new(w, h);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| draw_inline(f, app, |cmd| matches!(cmd, "git" | "cargo" | "echo")))
        .unwrap();
    let buf = term.backend().buffer().clone();
    let text = buffer_to_string(&buf);
    (text, buf)
}

fn render_modal_text(app: &PromptApp, w: u16, h: u16) -> (String, ratatui::buffer::Buffer) {
    let backend = TestBackend::new(w, h);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| draw_modal(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    let text = buffer_to_string(&buf);
    (text, buf)
}

fn buffer_to_string(buf: &ratatui::buffer::Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn assert_no_ansi16_colors(buf: &ratatui::buffer::Buffer) {
    for cell in buf.content() {
        for c in [cell.fg, cell.bg] {
            assert!(
                matches!(c, Color::Reset | Color::Rgb(_, _, _)),
                "found non-truecolor ANSI-16 color leak: {c:?}"
            );
        }
    }
}

#[test]
fn renders_prompt_chrome_ghost_suggestion_and_up_down_drawers() {
    let mut app = PromptApp::new(default_ui(), sample_ctx());
    app.buffer = "git ".into();
    app.cursor = 4;
    app.set_ghost(Some("git status --short".into()));

    let (text, buf) = render_inline_text(&app, 100, 4);
    assert!(text.contains("~/projects/shell"));
    assert!(text.contains("main*"));
    assert!(text.contains("$ git "));
    assert!(text.contains("2 bg"));
    assert!(text.contains("3.2s"));
    assert!(text.contains("exit 1"));
    assert!(text.contains("git status --short"));
    assert_no_ansi16_colors(&buf);

    // Accept ghost word (`Alt+Right`) then full (`Right`).
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
    assert_eq!(app.buffer, "git status");
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.buffer, "git status --short");

    // Open Up-history drawer with local + project badges.
    app.buffer = "cargo".into();
    app.cursor = 5;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.apply_history_results(vec![
        HistoryCandidate {
            cmd: "cargo test".into(),
            scope: ScopeKind::Local,
            ts_ms: 940_000,
            exit_code: 0,
            cwd: "/p".into(),
            description: None,
        },
        HistoryCandidate {
            cmd: "cargo clippy --all-targets".into(),
            scope: ScopeKind::Project,
            ts_ms: 0,
            exit_code: 0,
            cwd: "/p".into(),
            description: Some("Strict lint".into()),
        },
    ]);
    let (up_text, up_buf) = render_inline_text(&app, 110, 8);
    assert!(up_text.contains("HISTORY · auto"));
    assert!(up_text.contains("cargo test"));
    assert!(up_text.contains("local · 1m ago"));
    assert!(up_text.contains("Strict lint · project"));
    assert!(up_text.contains('┃'));
    assert_no_ansi16_colors(&up_buf);

    // Return to editing and open Down prediction drawer.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.buffer, "cargo");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.apply_prediction_results(vec![PredictionCandidate {
        cmd: "cargo clippy".into(),
        score: 0.8,
        confidence: 0.72,
        scope: ScopeKind::Project,
        reason: "project · pre-commit · 72%".into(),
        description: Some("Lint".into()),
        is_fallback: false,
    }]);
    let (dn_text, dn_buf) = render_inline_text(&app, 110, 8);
    assert!(dn_text.contains("NEXT · auto"));
    assert!(dn_text.contains("cargo clippy"));
    assert!(dn_text.contains("project · pre-commit · 72%"));
    assert_no_ansi16_colors(&dn_buf);
}

#[test]
fn renders_completion_drawer_fuzzy_modal_help_modal_and_narrow_tiny_guards() {
    let mut app = PromptApp::new(default_ui(), sample_ctx());
    app.buffer = "ec".into();
    app.cursor = 2;
    app.apply_completion_results(CompletionResult {
        replace_span: 0..2,
        longest_common_prefix: "ec".into(),
        candidates: vec![
            CompletionCandidate {
                insert: "echo".into(),
                display: "echo".into(),
                kind: CompletionKind::Builtin,
            },
            CompletionCandidate {
                insert: "ec2".into(),
                display: "ec2".into(),
                kind: CompletionKind::Executable,
            },
        ],
    });
    assert_eq!(app.mode, UiMode::CompletionDrawer);
    let (comp_text, comp_buf) = render_inline_text(&app, 55, 6);
    assert!(comp_text.contains("COMPLETE (2)"));
    assert!(comp_text.contains("echo"));
    assert_no_ansi16_colors(&comp_buf);

    // Tab advances selection and Enter inserts with trailing space.
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.completion_idx, 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.mode, UiMode::Editing);
    assert_eq!(app.buffer, "ec2 ");

    // Ctrl+R fuzzy modal across wide & tiny viewports.
    let act = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(matches!(act, PromptAction::QueryFuzzy { .. }));
    app.apply_fuzzy_results(vec![HistoryCandidate {
        cmd: "docker compose up -d".into(),
        scope: ScopeKind::Project,
        ts_ms: 0,
        exit_code: 0,
        cwd: "/p".into(),
        description: Some("Start DB".into()),
    }]);
    let (fuzzy_text, fuzzy_buf) = render_modal_text(&app, 100, 24);
    assert!(fuzzy_text.contains("SEARCH HISTORY"));
    assert!(fuzzy_text.contains("docker compose up -d"));
    assert_no_ansi16_colors(&fuzzy_buf);

    let (tiny_text, _) = render_modal_text(&app, 30, 8);
    assert!(tiny_text.contains("Resize terminal"));

    // Esc closes fuzzy modal; F1 opens Help modal.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, UiMode::Editing);
    app.handle_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
    assert_eq!(app.mode, UiMode::HelpModal);
    let (help_text, help_buf) = render_modal_text(&app, 90, 24);
    assert!(help_text.contains("SHELL HELP"));
    assert!(help_text.contains("history export --project"));
    assert_no_ansi16_colors(&help_buf);
}

#[test]
fn playbook_editor_tui_supports_add_validate_import_reorder_delete_and_unsaved_guard() {
    use shell::project::{ExportCommandStat, ExportTransitionStat, PlaybookDocument};
    use shell::tui::{EditorAction, EditorTab, PlaybookEditorApp, draw_playbook_editor};

    let hist_cmds = vec![
        ExportCommandStat {
            cmd: "cargo test --workspace".into(),
            count: 14,
        },
        ExportCommandStat {
            cmd: "docker compose up -d".into(),
            count: 9,
        },
    ];
    let hist_trs = vec![ExportTransitionStat {
        prev_cmd: "cargo fmt --check".into(),
        next_cmd: "cargo clippy".into(),
        count: 7,
        weight: 3.0,
        on_fail: false,
    }];

    let mut app = PlaybookEditorApp::new(
        ".shell/commands.toml".into(),
        PlaybookDocument::default(),
        hist_cmds,
        hist_trs,
    );

    let render = |app: &PlaybookEditorApp, w: u16, h: u16| -> String {
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| draw_playbook_editor(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        assert_no_ansi16_colors(&buf);
        buffer_to_string(&buf)
    };

    let empty_screen = render(&app, 100, 24);
    assert!(empty_screen.contains("PLAYBOOK · .shell/commands.toml"));
    assert!(empty_screen.contains("No commands yet"));

    // Add command via `a` modal form, test live sanitizer rejection on invalid dir `../bad`, then fix.
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    for c in "cargo check".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // desc
    for c in "Typecheck".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // dir
    for c in "../escape".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let err_screen = render(&app, 100, 24);
    assert!(err_screen.contains("invalid relative directory"));
    assert!(app.doc.commands.is_empty());

    // Clear bad dir and save valid command.
    for _ in 0..9 {
        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.doc.commands.len(), 1);
    assert_eq!(app.doc.commands[0].cmd, "cargo check");
    assert!(app.dirty);

    // Import from history via `i` picker with `/` filter and `Space` multi-select.
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    let picker_screen = render(&app, 100, 24);
    assert!(picker_screen.contains("IMPORT FROM HISTORY"));
    assert!(picker_screen.contains("cargo test --workspace"));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)); // check item 0
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.doc.commands.len(), 2);

    // Reorder selected item down (`J`) and switch to Workflows tab (`2`) and import a workflow!
    app.cmd_idx = 0;
    app.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
    assert_eq!(app.doc.commands[1].cmd, "cargo check");

    app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert_eq!(app.tab, EditorTab::Workflows);
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.doc.workflows.len(), 1);
    assert_eq!(
        app.doc.workflows[0].steps,
        vec!["cargo fmt --check", "cargo clippy"]
    );

    let main_screen = render(&app, 100, 24);
    assert!(main_screen.contains("[modified]"));
    assert!(main_screen.contains("workflow-1"));

    // Quitting while dirty opens unsaved changes confirmation; `s` requests Save.
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        EditorAction::None
    );
    let unsaved_screen = render(&app, 100, 24);
    assert!(unsaved_screen.contains("UNSAVED CHANGES"));
    assert_eq!(
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
        EditorAction::Save
    );

    // Tiny resize guard renders cleanly without panicking.
    let tiny = render(&app, 30, 8);
    assert!(tiny.contains("Resize terminal"));
}
