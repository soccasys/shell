//! Pure, zero-I/O TUI state machine (`PromptApp`) implementing the full navigation & editing
//! contract (`SPECIFICATION.md` §3.2, Core Invariants #1 & #2).

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::complete::{CompletionCandidate, CompletionResult};
use crate::config::UiConfig;
use crate::history::{HistoryCandidate, ScopeFilter, ScopeKind};
use crate::lang::{Completeness, check_completeness};
use crate::predict::PredictionCandidate;
use crate::tui::prompt_worker::GitPromptInfo;

/// Active interaction mode of the prompt (`SPECIFICATION.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    Editing,
    HistoryBrowse,
    PredictionBrowse,
    CompletionDrawer,
    FuzzySearchModal,
    HelpModal,
}

/// Side-effect intent emitted by [`PromptApp::handle_key`] for the host loop to fulfill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAction {
    None,
    QueryUp { prefix: String, scope: ScopeFilter },
    QueryDown { prefix: String, scope: ScopeFilter },
    QueryGhost { prefix: String },
    QueryComplete { input: String, cursor: usize },
    QueryFuzzy { query: String, scope: ScopeFilter },
    Submit(String),
    ExitShell,
}

/// Prompt status chrome context refreshed before each interactive prompt.
#[derive(Debug, Clone, Default)]
pub struct PromptContext {
    pub cwd_display: String,
    pub git: Option<GitPromptInfo>,
    pub last_status: i32,
    pub last_duration_ms: Option<u64>,
    pub active_jobs: usize,
    pub has_repo: bool,
    pub has_project_playbook: bool,
    pub now_ms: i64,
    pub prompt_symbol: String,
}

impl PromptContext {
    pub fn symbol(&self) -> &str {
        if self.prompt_symbol.is_empty() {
            "$"
        } else {
            &self.prompt_symbol
        }
    }
}

/// Pure, headless-testable state for the inline prompt, drawers, and modals.
#[derive(Debug, Clone)]
pub struct PromptApp {
    pub mode: UiMode,
    pub buffer: String,
    /// UTF-8 byte offset of the editing cursor inside `buffer`.
    pub cursor: usize,
    pub ui_cfg: UiConfig,
    pub ctx: PromptContext,

    /// Exact live buffer snapshotted when entering `HistoryBrowse` or `PredictionBrowse`.
    pub snapped_prefix: String,
    pub scope_filter: ScopeFilter,

    /// Dimmed inline ghost suffix (only displayed when cursor == buffer.len() in `Editing`).
    pub ghost_full: Option<String>,

    /// Candidates for `HistoryBrowse` (`Up`).
    pub history_items: Vec<HistoryCandidate>,
    pub history_idx: usize,

    /// Candidates for `PredictionBrowse` (`Down`).
    pub prediction_items: Vec<PredictionCandidate>,
    pub prediction_idx: usize,

    /// Active `Tab` completion drawer state.
    pub completion_span: Range<usize>,
    pub completion_items: Vec<CompletionCandidate>,
    pub completion_idx: usize,

    /// Active `Ctrl+R` fuzzy history search modal state.
    pub fuzzy_query: String,
    pub fuzzy_items: Vec<HistoryCandidate>,
    pub fuzzy_idx: usize,
    pub fuzzy_saved_buffer: String,
    pub fuzzy_saved_cursor: usize,

    /// Scroll offset for `F1` / `Alt+?` help modal.
    pub help_scroll: usize,

    /// Transient inline notice (e.g. "no matching history" or "multiline continuation").
    pub notice: Option<String>,
}

impl PromptApp {
    pub fn new(ui_cfg: UiConfig, ctx: PromptContext) -> Self {
        Self {
            mode: UiMode::Editing,
            buffer: String::new(),
            cursor: 0,
            ui_cfg,
            ctx,
            snapped_prefix: String::new(),
            scope_filter: ScopeFilter::Auto,
            ghost_full: None,
            history_items: Vec::new(),
            history_idx: 0,
            prediction_items: Vec::new(),
            prediction_idx: 0,
            completion_span: 0..0,
            completion_items: Vec::new(),
            completion_idx: 0,
            fuzzy_query: String::new(),
            fuzzy_items: Vec::new(),
            fuzzy_idx: 0,
            fuzzy_saved_buffer: String::new(),
            fuzzy_saved_cursor: 0,
            help_scroll: 0,
            notice: None,
        }
    }

    pub fn is_modal_open(&self) -> bool {
        matches!(self.mode, UiMode::FuzzySearchModal | UiMode::HelpModal)
    }

    pub fn is_drawer_open(&self) -> bool {
        matches!(
            self.mode,
            UiMode::HistoryBrowse | UiMode::PredictionBrowse | UiMode::CompletionDrawer
        )
    }

    /// Required inline viewport height in rows for the current state (excluding full-screen modals).
    pub fn desired_inline_height(&self, term_height: u16) -> u16 {
        let composer_lines = self
            .buffer
            .split('\n')
            .count()
            .clamp(1, crate::tui::layout::COMPOSER_MAX_LINES) as u16;
        // Row 0: prompt context strip; rows 1..=composer_lines: input composer.
        let base = 1 + composer_lines;
        let drawer_rows = match self.mode {
            UiMode::HistoryBrowse => {
                let n = self
                    .history_items
                    .len()
                    .clamp(1, self.ui_cfg.max_drawer_rows);
                1 + n as u16
            }
            UiMode::PredictionBrowse => {
                let n = self
                    .prediction_items
                    .len()
                    .clamp(1, self.ui_cfg.max_drawer_rows);
                1 + n as u16
            }
            UiMode::CompletionDrawer => {
                let n = self
                    .completion_items
                    .len()
                    .clamp(1, self.ui_cfg.max_drawer_rows);
                1 + n as u16
            }
            _ => 0,
        };
        let max_allowed = term_height.saturating_sub(1).max(2);
        (base + drawer_rows).min(max_allowed)
    }

    /// Return the visible dimmed ghost suffix when in `Editing` mode with cursor at end of buffer.
    pub fn visible_ghost_suffix(&self) -> Option<&str> {
        if !self.ui_cfg.ghost_autosuggest
            || self.mode != UiMode::Editing
            || self.cursor != self.buffer.len()
            || self.buffer.is_empty()
            || self.buffer.contains('\n')
        {
            return None;
        }
        let full = self.ghost_full.as_deref()?;
        if full.contains('\n') {
            return None;
        }
        full.strip_prefix(&self.buffer).filter(|s| !s.is_empty())
    }

    /// Handle bracketed paste without prematurely executing pasted newlines (`FR-16`).
    pub fn handle_paste(&mut self, text: &str) -> PromptAction {
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        match self.mode {
            UiMode::FuzzySearchModal => {
                let single = clean.replace('\n', " ");
                self.fuzzy_query.push_str(&single);
                return PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                };
            }
            UiMode::HelpModal => return PromptAction::None,
            UiMode::HistoryBrowse | UiMode::PredictionBrowse | UiMode::CompletionDrawer => {
                self.mode = UiMode::Editing;
            }
            UiMode::Editing => {}
        }
        self.insert_str(&clean);
        self.ghost_query_action()
    }

    /// Process a single key event and return the host action (if any).
    pub fn handle_key(&mut self, key: KeyEvent) -> PromptAction {
        self.notice = None;
        match self.mode {
            UiMode::HelpModal => self.handle_help_key(key),
            UiMode::FuzzySearchModal => self.handle_fuzzy_key(key),
            UiMode::CompletionDrawer => self.handle_completion_key(key),
            UiMode::HistoryBrowse => self.handle_history_key(key),
            UiMode::PredictionBrowse => self.handle_prediction_key(key),
            UiMode::Editing => self.handle_editing_key(key),
        }
    }

    /// Apply query results from `PromptAction::QueryUp`.
    pub fn apply_history_results(&mut self, items: Vec<HistoryCandidate>) {
        self.history_items = items;
        self.history_idx = 0;
        if let Some(first) = self.history_items.first() {
            self.buffer = first.cmd.clone();
            self.cursor = self.buffer.len();
            self.mode = UiMode::HistoryBrowse;
        } else {
            self.mode = UiMode::HistoryBrowse;
            self.buffer = self.snapped_prefix.clone();
            self.cursor = self.buffer.len();
            self.notice = Some("no matching history".to_string());
        }
    }

    /// Apply query results from `PromptAction::QueryDown`.
    pub fn apply_prediction_results(&mut self, items: Vec<PredictionCandidate>) {
        self.prediction_items = items;
        self.prediction_idx = 0;
        if let Some(first) = self.prediction_items.first() {
            self.buffer = first.cmd.clone();
            self.cursor = self.buffer.len();
            self.mode = UiMode::PredictionBrowse;
        } else {
            self.mode = UiMode::PredictionBrowse;
            self.buffer = self.snapped_prefix.clone();
            self.cursor = self.buffer.len();
            self.notice = Some("no predictions yet".to_string());
        }
    }

    /// Apply completion candidates from `PromptAction::QueryComplete`.
    pub fn apply_completion_results(&mut self, res: CompletionResult) {
        if res.candidates.is_empty() {
            self.mode = UiMode::Editing;
            return;
        }
        if res.candidates.len() == 1 {
            let mut insert = res.candidates[0].insert.clone();
            if !insert.ends_with('/') {
                insert.push(' ');
            }
            self.replace_span(res.replace_span, &insert);
            self.mode = UiMode::Editing;
            return;
        }
        // Multiple matches: insert longest common prefix if it extends current token, then open drawer.
        let current_slice = &self.buffer[res.replace_span.clone()];
        let new_span = if res.longest_common_prefix.len() > current_slice.len()
            && res.longest_common_prefix.starts_with(current_slice)
        {
            let start = res.replace_span.start;
            let lcp = res.longest_common_prefix.clone();
            self.replace_span(res.replace_span, &lcp);
            start..(start + lcp.len())
        } else {
            res.replace_span
        };
        self.completion_span = new_span;
        self.completion_items = res.candidates;
        self.completion_idx = 0;
        self.mode = UiMode::CompletionDrawer;
    }

    /// Apply fuzzy search candidates for `Ctrl+R`.
    pub fn apply_fuzzy_results(&mut self, items: Vec<HistoryCandidate>) {
        self.fuzzy_items = items;
        if self.fuzzy_idx >= self.fuzzy_items.len() {
            self.fuzzy_idx = 0;
        }
    }

    pub fn set_ghost(&mut self, candidate: Option<String>) {
        self.ghost_full = candidate;
    }

    // ---- Mode handlers ----

    fn handle_editing_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::F(1) => {
                self.help_scroll = 0;
                self.mode = UiMode::HelpModal;
                return PromptAction::None;
            }
            KeyCode::Char('?') if alt => {
                self.help_scroll = 0;
                self.mode = UiMode::HelpModal;
                return PromptAction::None;
            }
            KeyCode::Char('c') if ctrl => {
                self.buffer.clear();
                self.cursor = 0;
                self.ghost_full = None;
                return PromptAction::None;
            }
            KeyCode::Char('d') if ctrl => {
                if self.buffer.is_empty() {
                    return PromptAction::ExitShell;
                }
                self.delete_char_forward();
                return self.ghost_query_action();
            }
            KeyCode::Char('r') if ctrl => {
                self.fuzzy_saved_buffer = self.buffer.clone();
                self.fuzzy_saved_cursor = self.cursor;
                self.fuzzy_query = self.buffer.clone();
                self.fuzzy_idx = 0;
                self.mode = UiMode::FuzzySearchModal;
                return PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                };
            }
            KeyCode::Char('j') if ctrl => {
                self.insert_char('\n');
                return PromptAction::None;
            }
            KeyCode::Enter if shift || alt => {
                self.insert_char('\n');
                return PromptAction::None;
            }
            KeyCode::Enter => {
                if self.buffer.trim().is_empty() {
                    return PromptAction::Submit(String::new());
                }
                match check_completeness(&self.buffer) {
                    Completeness::Incomplete(reason) => {
                        self.insert_char('\n');
                        self.notice = Some(reason.to_string());
                        return PromptAction::None;
                    }
                    Completeness::Complete => {
                        let cmd = self.buffer.clone();
                        return PromptAction::Submit(cmd);
                    }
                }
            }
            KeyCode::Tab => {
                return PromptAction::QueryComplete {
                    input: self.buffer.clone(),
                    cursor: self.cursor,
                };
            }
            KeyCode::Up => {
                // Core Invariant #2: move cursor up inside multiline buffer before triggering HistoryBrowse.
                if self.move_cursor_up_line() {
                    return PromptAction::None;
                }
                self.snapped_prefix = self.buffer.clone();
                self.scope_filter = ScopeFilter::Auto;
                return PromptAction::QueryUp {
                    prefix: self.snapped_prefix.clone(),
                    scope: self.scope_filter,
                };
            }
            KeyCode::Down => {
                // Core Invariant #2: move cursor down inside multiline buffer before triggering PredictionBrowse.
                if self.move_cursor_down_line() {
                    return PromptAction::None;
                }
                self.snapped_prefix = self.buffer.clone();
                self.scope_filter = ScopeFilter::Auto;
                return PromptAction::QueryDown {
                    prefix: self.snapped_prefix.clone(),
                    scope: self.scope_filter,
                };
            }
            KeyCode::Right if alt => {
                if self.accept_ghost_word() {
                    return self.ghost_query_action();
                }
                self.move_word_right();
                return PromptAction::None;
            }
            KeyCode::Right if ctrl => {
                self.move_word_right();
                return PromptAction::None;
            }
            KeyCode::Right => {
                if self.accept_full_ghost() {
                    return PromptAction::None;
                }
                self.move_char_right();
                return PromptAction::None;
            }
            KeyCode::End => {
                if self.accept_full_ghost() {
                    return PromptAction::None;
                }
                self.move_line_end();
                return PromptAction::None;
            }
            KeyCode::Left if ctrl || alt => {
                self.move_word_left();
                return PromptAction::None;
            }
            KeyCode::Left => {
                self.move_char_left();
                return PromptAction::None;
            }
            KeyCode::Home => {
                self.move_line_start();
                return PromptAction::None;
            }
            KeyCode::Char('a') if ctrl => {
                self.move_line_start();
                return PromptAction::None;
            }
            KeyCode::Char('e') if ctrl => {
                if self.accept_full_ghost() {
                    return PromptAction::None;
                }
                self.move_line_end();
                return PromptAction::None;
            }
            KeyCode::Char('b') if alt => {
                self.move_word_left();
                return PromptAction::None;
            }
            KeyCode::Char('f') if alt => {
                if self.accept_ghost_word() {
                    return self.ghost_query_action();
                }
                self.move_word_right();
                return PromptAction::None;
            }
            KeyCode::Char('u') if ctrl => {
                self.buffer.drain(..self.cursor);
                self.cursor = 0;
                return self.ghost_query_action();
            }
            KeyCode::Char('k') if ctrl => {
                self.buffer.truncate(self.cursor);
                return self.ghost_query_action();
            }
            KeyCode::Char('w') if ctrl => {
                self.kill_word_left();
                return self.ghost_query_action();
            }
            KeyCode::Backspace => {
                self.delete_char_left();
                return self.ghost_query_action();
            }
            KeyCode::Delete => {
                self.delete_char_forward();
                return self.ghost_query_action();
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.insert_char(c);
                return self.ghost_query_action();
            }
            _ => {}
        }
        PromptAction::None
    }

    fn handle_history_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => {
                if !self.history_items.is_empty()
                    && self.history_idx + 1 < self.history_items.len()
                {
                    self.history_idx += 1;
                    self.buffer = self.history_items[self.history_idx].cmd.clone();
                    self.cursor = self.buffer.len();
                }
                PromptAction::None
            }
            KeyCode::Down => {
                if self.history_idx > 0 {
                    self.history_idx -= 1;
                    self.buffer = self.history_items[self.history_idx].cmd.clone();
                    self.cursor = self.buffer.len();
                } else {
                    // Core Invariant #1: stepping past index 0 restores snapped prefix verbatim.
                    self.buffer = self.snapped_prefix.clone();
                    self.cursor = self.buffer.len();
                    self.mode = UiMode::Editing;
                }
                PromptAction::None
            }
            KeyCode::Char('g') if ctrl => {
                self.scope_filter = self
                    .scope_filter
                    .next(self.ctx.has_project_playbook, self.ctx.has_repo);
                PromptAction::QueryUp {
                    prefix: self.snapped_prefix.clone(),
                    scope: self.scope_filter,
                }
            }
            KeyCode::Esc => {
                // Core Invariant #1: Esc restores exact snapped prefix.
                self.buffer = self.snapped_prefix.clone();
                self.cursor = self.buffer.len();
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Char('c') if ctrl => {
                self.buffer.clear();
                self.cursor = 0;
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Enter => {
                self.mode = UiMode::Editing;
                PromptAction::Submit(self.buffer.clone())
            }
            _ => {
                // FR-9: typing or editing commits preview immediately and dismisses drawer.
                self.mode = UiMode::Editing;
                self.handle_editing_key(key)
            }
        }
    }

    fn handle_prediction_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Down => {
                if !self.prediction_items.is_empty()
                    && self.prediction_idx + 1 < self.prediction_items.len()
                {
                    self.prediction_idx += 1;
                    self.buffer = self.prediction_items[self.prediction_idx].cmd.clone();
                    self.cursor = self.buffer.len();
                }
                PromptAction::None
            }
            KeyCode::Up => {
                if self.prediction_idx > 0 {
                    self.prediction_idx -= 1;
                    self.buffer = self.prediction_items[self.prediction_idx].cmd.clone();
                    self.cursor = self.buffer.len();
                } else {
                    // Core Invariant #1: Up past rank #1 restores snapped prefix verbatim.
                    self.buffer = self.snapped_prefix.clone();
                    self.cursor = self.buffer.len();
                    self.mode = UiMode::Editing;
                }
                PromptAction::None
            }
            KeyCode::Char('g') if ctrl => {
                self.scope_filter = self
                    .scope_filter
                    .next(self.ctx.has_project_playbook, self.ctx.has_repo);
                PromptAction::QueryDown {
                    prefix: self.snapped_prefix.clone(),
                    scope: self.scope_filter,
                }
            }
            KeyCode::Esc => {
                self.buffer = self.snapped_prefix.clone();
                self.cursor = self.buffer.len();
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Char('c') if ctrl => {
                self.buffer.clear();
                self.cursor = 0;
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Enter => {
                self.mode = UiMode::Editing;
                PromptAction::Submit(self.buffer.clone())
            }
            _ => {
                self.mode = UiMode::Editing;
                self.handle_editing_key(key)
            }
        }
    }

    fn handle_completion_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Tab | KeyCode::Down => {
                if !self.completion_items.is_empty() {
                    self.completion_idx = (self.completion_idx + 1) % self.completion_items.len();
                }
                PromptAction::None
            }
            KeyCode::BackTab | KeyCode::Up => {
                if !self.completion_items.is_empty() {
                    self.completion_idx = if self.completion_idx == 0 {
                        self.completion_items.len() - 1
                    } else {
                        self.completion_idx - 1
                    };
                }
                PromptAction::None
            }
            KeyCode::Enter => {
                if let Some(cand) = self.completion_items.get(self.completion_idx).cloned() {
                    let mut text = cand.insert;
                    if !text.ends_with('/') {
                        text.push(' ');
                    }
                    let span = self.completion_span.clone();
                    self.replace_span(span, &text);
                }
                self.mode = UiMode::Editing;
                self.ghost_query_action()
            }
            KeyCode::Esc => {
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Char('c') if ctrl => {
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            _ => {
                self.mode = UiMode::Editing;
                self.handle_editing_key(key)
            }
        }
    }

    fn handle_fuzzy_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.buffer = self.fuzzy_saved_buffer.clone();
                self.cursor = self.fuzzy_saved_cursor.min(self.buffer.len());
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Char('c') if ctrl => {
                self.buffer = self.fuzzy_saved_buffer.clone();
                self.cursor = self.fuzzy_saved_cursor.min(self.buffer.len());
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Up => {
                if self.fuzzy_idx > 0 {
                    self.fuzzy_idx -= 1;
                }
                PromptAction::None
            }
            KeyCode::Down => {
                if !self.fuzzy_items.is_empty() && self.fuzzy_idx + 1 < self.fuzzy_items.len() {
                    self.fuzzy_idx += 1;
                }
                PromptAction::None
            }
            KeyCode::Char('g') if ctrl => {
                self.scope_filter = self
                    .scope_filter
                    .next(self.ctx.has_project_playbook, self.ctx.has_repo);
                self.fuzzy_idx = 0;
                PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                }
            }
            KeyCode::Enter => {
                if let Some(item) = self.fuzzy_items.get(self.fuzzy_idx) {
                    self.buffer = item.cmd.clone();
                    self.cursor = self.buffer.len();
                }
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Tab => {
                if let Some(item) = self.fuzzy_items.get(self.fuzzy_idx) {
                    self.buffer = item.cmd.clone();
                    self.cursor = self.buffer.len();
                }
                self.mode = UiMode::Editing;
                PromptAction::None
            }
            KeyCode::Backspace => {
                self.fuzzy_query.pop();
                self.fuzzy_idx = 0;
                PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                }
            }
            KeyCode::Char('u') if ctrl => {
                self.fuzzy_query.clear();
                self.fuzzy_idx = 0;
                PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                }
            }
            KeyCode::Char(c) if !ctrl => {
                self.fuzzy_query.push(c);
                self.fuzzy_idx = 0;
                PromptAction::QueryFuzzy {
                    query: self.fuzzy_query.clone(),
                    scope: self.scope_filter,
                }
            }
            _ => PromptAction::None,
        }
    }

    fn handle_help_key(&mut self, key: KeyEvent) -> PromptAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::F(1) => {
                self.mode = UiMode::Editing;
            }
            KeyCode::Char('c') if ctrl => {
                self.mode = UiMode::Editing;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.help_scroll = self.help_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.help_scroll = self.help_scroll.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.help_scroll = self.help_scroll.saturating_sub(8);
            }
            KeyCode::PageDown => {
                self.help_scroll = self.help_scroll.saturating_add(8);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.help_scroll = 0;
            }
            _ => {}
        }
        PromptAction::None
    }

    // ---- Buffer editing helpers (strictly UTF-8 boundary safe) ----

    fn ghost_query_action(&mut self) -> PromptAction {
        if self.ui_cfg.ghost_autosuggest
            && !self.buffer.is_empty()
            && !self.buffer.contains('\n')
            && self.cursor == self.buffer.len()
        {
            PromptAction::QueryGhost {
                prefix: self.buffer.clone(),
            }
        } else {
            self.ghost_full = None;
            PromptAction::None
        }
    }

    fn accept_full_ghost(&mut self) -> bool {
        if let Some(suffix) = self.visible_ghost_suffix().map(str::to_string) {
            self.buffer.push_str(&suffix);
            self.cursor = self.buffer.len();
            self.ghost_full = None;
            true
        } else {
            false
        }
    }

    fn accept_ghost_word(&mut self) -> bool {
        let Some(suffix) = self.visible_ghost_suffix() else {
            return false;
        };
        let mut end = 0usize;
        let mut seen_non_ws = false;
        for (idx, ch) in suffix.char_indices() {
            if ch.is_ascii_whitespace() {
                if seen_non_ws {
                    break;
                }
            } else {
                seen_non_ws = true;
            }
            end = idx + ch.len_utf8();
        }
        if end == 0 {
            return false;
        }
        let chunk = suffix[..end].to_string();
        self.buffer.push_str(&chunk);
        self.cursor = self.buffer.len();
        true
    }

    fn insert_char(&mut self, c: char) {
        self.buffer.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn insert_str(&mut self, s: &str) {
        self.buffer.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn replace_span(&mut self, span: Range<usize>, replacement: &str) {
        let start = span.start.min(self.buffer.len());
        let end = span.end.min(self.buffer.len()).max(start);
        self.buffer.replace_range(start..end, replacement);
        self.cursor = start + replacement.len();
    }

    fn delete_char_left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.prev_char_boundary(self.cursor);
        self.buffer.drain(prev..self.cursor);
        self.cursor = prev;
    }

    fn delete_char_forward(&mut self) {
        if self.cursor >= self.buffer.len() {
            return;
        }
        let next = self.next_char_boundary(self.cursor);
        self.buffer.drain(self.cursor..next);
    }

    fn kill_word_left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut pos = self.cursor;
        while pos > 0 {
            let p = self.prev_char_boundary(pos);
            if self.buffer[p..pos].chars().all(char::is_whitespace) {
                pos = p;
            } else {
                break;
            }
        }
        while pos > 0 {
            let p = self.prev_char_boundary(pos);
            if !self.buffer[p..pos].chars().all(char::is_whitespace) {
                pos = p;
            } else {
                break;
            }
        }
        self.buffer.drain(pos..self.cursor);
        self.cursor = pos;
    }

    fn move_char_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.prev_char_boundary(self.cursor);
        }
    }

    fn move_char_right(&mut self) {
        if self.cursor < self.buffer.len() {
            self.cursor = self.next_char_boundary(self.cursor);
        }
    }

    fn move_word_left(&mut self) {
        let mut pos = self.cursor;
        while pos > 0 {
            let p = self.prev_char_boundary(pos);
            if self.buffer[p..pos].chars().all(char::is_whitespace) {
                pos = p;
            } else {
                break;
            }
        }
        while pos > 0 {
            let p = self.prev_char_boundary(pos);
            if !self.buffer[p..pos].chars().all(char::is_whitespace) {
                pos = p;
            } else {
                break;
            }
        }
        self.cursor = pos;
    }

    fn move_word_right(&mut self) {
        let mut pos = self.cursor;
        while pos < self.buffer.len() {
            let n = self.next_char_boundary(pos);
            if !self.buffer[pos..n].chars().all(char::is_whitespace) {
                pos = n;
            } else {
                break;
            }
        }
        while pos < self.buffer.len() {
            let n = self.next_char_boundary(pos);
            if self.buffer[pos..n].chars().all(char::is_whitespace) {
                pos = n;
            } else {
                break;
            }
        }
        self.cursor = pos;
    }

    fn move_line_start(&mut self) {
        self.cursor = self.buffer[..self.cursor]
            .rfind('\n')
            .map_or(0, |i| i + 1);
    }

    fn move_line_end(&mut self) {
        self.cursor = self.buffer[self.cursor..]
            .find('\n')
            .map_or(self.buffer.len(), |rel| self.cursor + rel);
    }

    /// Move cursor up one line inside `buffer`. Returns `false` if already on line 0.
    fn move_cursor_up_line(&mut self) -> bool {
        let before = &self.buffer[..self.cursor];
        let Some(cur_line_start_nl) = before.rfind('\n') else {
            return false;
        };
        let col_chars = self.buffer[cur_line_start_nl + 1..self.cursor].chars().count();
        let prev_line_start = self.buffer[..cur_line_start_nl]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        let prev_line = &self.buffer[prev_line_start..cur_line_start_nl];
        let byte_offset = prev_line
            .char_indices()
            .nth(col_chars)
            .map_or(prev_line.len(), |(i, _)| i);
        self.cursor = prev_line_start + byte_offset;
        true
    }

    /// Move cursor down one line inside `buffer`. Returns `false` if already on the last line.
    fn move_cursor_down_line(&mut self) -> bool {
        let Some(rel_nl) = self.buffer[self.cursor..].find('\n') else {
            return false;
        };
        let cur_line_start = self.buffer[..self.cursor]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        let col_chars = self.buffer[cur_line_start..self.cursor].chars().count();
        let next_line_start = self.cursor + rel_nl + 1;
        let next_line_end = self.buffer[next_line_start..]
            .find('\n')
            .map_or(self.buffer.len(), |r| next_line_start + r);
        let next_line = &self.buffer[next_line_start..next_line_end];
        let byte_offset = next_line
            .char_indices()
            .nth(col_chars)
            .map_or(next_line.len(), |(i, _)| i);
        self.cursor = next_line_start + byte_offset;
        true
    }

    fn prev_char_boundary(&self, pos: usize) -> usize {
        self.buffer[..pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_char_boundary(&self, pos: usize) -> usize {
        self.buffer[pos..]
            .chars()
            .next()
            .map_or(self.buffer.len(), |c| pos + c.len_utf8())
    }

    /// Compute `(line_idx, col_display_width)` of `self.cursor` for hardware cursor placement.
    pub fn cursor_line_and_col(&self) -> (usize, usize) {
        use unicode_width::UnicodeWidthStr;
        let before = &self.buffer[..self.cursor.min(self.buffer.len())];
        let line_idx = before.bytes().filter(|&b| b == b'\n').count();
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let col = UnicodeWidthStr::width(&before[line_start..]);
        (line_idx, col)
    }

    /// Active scope color for a [`ScopeKind`].
    pub fn scope_color(scope: ScopeKind) -> ratatui::style::Color {
        match scope {
            ScopeKind::Local => crate::tui::theme::ACCENT_GREEN,
            ScopeKind::Project => crate::tui::theme::ACCENT_BLUE,
            ScopeKind::Playbook => crate::tui::theme::ACCENT_HEADING,
            ScopeKind::Repo => crate::tui::theme::ACCENT_YELLOW,
            ScopeKind::Global => crate::tui::theme::FG_MUTED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_app() -> PromptApp {
        PromptApp::new(
            UiConfig {
                max_drawer_rows: 6,
                syntax_highlighting: true,
                ghost_autosuggest: true,
                show_prediction_hints: true,
            },
            PromptContext {
                cwd_display: "~/proj".into(),
                has_repo: true,
                has_project_playbook: true,
                ..Default::default()
            },
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn up_down_symmetry_preserves_exact_snapped_prefix() {
        let mut app = mk_app();
        app.buffer = "git ".into();
        app.cursor = 4;

        let a1 = app.handle_key(key(KeyCode::Up));
        assert_eq!(
            a1,
            PromptAction::QueryUp {
                prefix: "git ".into(),
                scope: ScopeFilter::Auto
            }
        );
        app.apply_history_results(vec![
            HistoryCandidate {
                cmd: "git status".into(),
                scope: ScopeKind::Local,
                ts_ms: 1000,
                exit_code: 0,
                cwd: "/p".into(),
                description: None,
            },
            HistoryCandidate {
                cmd: "git diff".into(),
                scope: ScopeKind::Repo,
                ts_ms: 900,
                exit_code: 0,
                cwd: "/p".into(),
                description: None,
            },
        ]);
        assert_eq!(app.buffer, "git status");
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.buffer, "git diff");
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.buffer, "git status");
        // Stepping Down past idx 0 restores snapped prefix verbatim!
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.mode, UiMode::Editing);
        assert_eq!(app.buffer, "git ");

        // Now Down from Editing enters PredictionBrowse with same prefix!
        let a2 = app.handle_key(key(KeyCode::Down));
        assert_eq!(
            a2,
            PromptAction::QueryDown {
                prefix: "git ".into(),
                scope: ScopeFilter::Auto
            }
        );
        app.apply_prediction_results(vec![PredictionCandidate {
            cmd: "git commit -m 'ok'".into(),
            score: 0.9,
            confidence: 0.9,
            scope: ScopeKind::Project,
            reason: "project · pre-commit".into(),
            description: None,
            is_fallback: false,
        }]);
        assert_eq!(app.buffer, "git commit -m 'ok'");
        // Esc restores exact snapped prefix!
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, UiMode::Editing);
        assert_eq!(app.buffer, "git ");
    }

    #[test]
    fn multiline_up_down_moves_cursor_before_history_or_prediction() {
        let mut app = mk_app();
        app.buffer = "if true; then\n  echo hi\nfi".into();
        app.cursor = app.buffer.len(); // On line 2 ("fi")

        // Up moves from line 2 -> line 1 without entering HistoryBrowse.
        assert_eq!(app.handle_key(key(KeyCode::Up)), PromptAction::None);
        assert_eq!(app.mode, UiMode::Editing);
        assert_eq!(app.cursor_line_and_col().0, 1);

        // Up moves from line 1 -> line 0 without entering HistoryBrowse.
        assert_eq!(app.handle_key(key(KeyCode::Up)), PromptAction::None);
        assert_eq!(app.mode, UiMode::Editing);
        assert_eq!(app.cursor_line_and_col().0, 0);

        // Up on line 0 triggers HistoryBrowse!
        assert!(matches!(
            app.handle_key(key(KeyCode::Up)),
            PromptAction::QueryUp { .. }
        ));
    }

    #[test]
    fn ctrl_g_cycles_scopes_including_project() {
        let mut app = mk_app();
        app.handle_key(key(KeyCode::Up));
        app.apply_history_results(Vec::new());
        let g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert_eq!(
            app.handle_key(g),
            PromptAction::QueryUp {
                prefix: String::new(),
                scope: ScopeFilter::Local
            }
        );
        assert_eq!(
            app.handle_key(g),
            PromptAction::QueryUp {
                prefix: String::new(),
                scope: ScopeFilter::Project
            }
        );
        assert_eq!(
            app.handle_key(g),
            PromptAction::QueryUp {
                prefix: String::new(),
                scope: ScopeFilter::Repo
            }
        );
        assert_eq!(
            app.handle_key(g),
            PromptAction::QueryUp {
                prefix: String::new(),
                scope: ScopeFilter::Global
            }
        );
        assert_eq!(
            app.handle_key(g),
            PromptAction::QueryUp {
                prefix: String::new(),
                scope: ScopeFilter::Auto
            }
        );
    }
}
