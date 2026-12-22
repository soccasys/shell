//! Dedicated interactive Playbook TUI Editor (`history playbook [path | --global <name>]`),
//! following the zero-line obsidian/charcoal surface-layered aesthetic and pure-state pattern
//! of sibling tools `../agent` and `../source`.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::history::fuzzy_match_score;
use crate::project::{
    EditableCommand, EditableTransition, EditableWorkflow, ExportCommandStat, ExportTransitionStat,
    PlaybookDocument,
};
use crate::tui::install_terminal_panic_hook;
use crate::tui::layout::{
    MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH, PAD_RIGHT, RAIL_WIDTH, flatten_for_row,
    truncate_to_width,
};
use crate::tui::theme;

const TOAST_TTL: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTab {
    Commands,
    Workflows,
    Transitions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAction {
    None,
    Save,
    Quit,
}

/// Active modal dialog layered over a dimmed backdrop scrim.
#[derive(Debug, Clone)]
pub enum EditorModal {
    CommandForm(CommandFormState),
    WorkflowForm(WorkflowFormState),
    TransitionForm(TransitionFormState),
    HistoryPicker(HistoryPickerState),
    ConfirmDelete { label: String },
    ConfirmUnsavedQuit,
    Help { scroll: usize },
}

#[derive(Debug, Clone)]
pub struct CommandFormState {
    pub editing_idx: Option<usize>,
    pub field: usize, // 0=cmd, 1=desc, 2=dir, 3=tags
    pub cmd: String,
    pub desc: String,
    pub dir: String,
    pub tags: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowFormState {
    pub editing_idx: Option<usize>,
    pub field: usize, // 0=name, 1=steps (multiline), 2=on_fail (multiline), 3=dir
    pub name: String,
    pub steps_text: String,
    pub on_fail_text: String,
    pub dir: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TransitionFormState {
    pub editing_idx: Option<usize>,
    pub field: usize, // 0=prev, 1=next, 2=weight, 3=on_fail (toggle)
    pub prev: String,
    pub next: String,
    pub weight: String,
    pub on_fail: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PickerKind {
    Commands(Vec<ExportCommandStat>),
    Workflows(Vec<ExportTransitionStat>),
    Transitions(Vec<ExportTransitionStat>),
}

#[derive(Debug, Clone)]
pub struct HistoryPickerState {
    pub kind: PickerKind,
    pub query: String,
    pub filtering: bool,
    pub selected_idx: usize,
    pub checked: HashSet<usize>,
}

/// Pure, zero-I/O state machine for the interactive Playbook Editor TUI.
#[derive(Debug, Clone)]
pub struct PlaybookEditorApp {
    pub path_display: String,
    pub doc: PlaybookDocument,
    pub tab: EditorTab,
    pub cmd_idx: usize,
    pub wf_idx: usize,
    pub tr_idx: usize,
    pub dirty: bool,
    pub modal: Option<EditorModal>,
    pub toast: Option<(String, ToastKind, Instant)>,
    pub history_cmds: Vec<ExportCommandStat>,
    pub history_trs: Vec<ExportTransitionStat>,
}

impl PlaybookEditorApp {
    pub fn new(
        path_display: String,
        doc: PlaybookDocument,
        history_cmds: Vec<ExportCommandStat>,
        history_trs: Vec<ExportTransitionStat>,
    ) -> Self {
        Self {
            path_display,
            doc,
            tab: EditorTab::Commands,
            cmd_idx: 0,
            wf_idx: 0,
            tr_idx: 0,
            dirty: false,
            modal: None,
            toast: None,
            history_cmds,
            history_trs,
        }
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        self.toast = Some((msg.into(), kind, Instant::now()));
    }

    pub fn expire_toast_if_needed(&mut self) -> bool {
        if let Some((_, _, at)) = self.toast
            && at.elapsed() >= TOAST_TTL
        {
            self.toast = None;
            return true;
        }
        false
    }

    pub fn toast_remaining(&self) -> Option<Duration> {
        self.toast
            .as_ref()
            .map(|(_, _, at)| TOAST_TTL.saturating_sub(at.elapsed()))
    }

    pub fn handle_paste(&mut self, text: &str) {
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        let single = clean.replace('\n', " ");
        match &mut self.modal {
            Some(EditorModal::CommandForm(f)) => match f.field {
                0 => f.cmd.push_str(&single),
                1 => f.desc.push_str(&single),
                2 => f.dir.push_str(&single),
                _ => f.tags.push_str(&single),
            },
            Some(EditorModal::WorkflowForm(f)) => match f.field {
                0 => f.name.push_str(&single),
                1 => f.steps_text.push_str(&clean),
                2 => f.on_fail_text.push_str(&clean),
                _ => f.dir.push_str(&single),
            },
            Some(EditorModal::TransitionForm(f)) => match f.field {
                0 => f.prev.push_str(&single),
                1 => f.next.push_str(&single),
                2 => f.weight.push_str(&single),
                _ => {}
            },
            Some(EditorModal::HistoryPicker(p)) if p.filtering => {
                p.query.push_str(&single);
                p.selected_idx = 0;
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> EditorAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return EditorAction::Quit;
        }
        if ctrl && key.code == KeyCode::Char('s') {
            if self.modal.is_none() {
                return EditorAction::Save;
            }
            return self.handle_modal_key(key);
        }

        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.dirty {
                    self.modal = Some(EditorModal::ConfirmUnsavedQuit);
                    EditorAction::None
                } else {
                    EditorAction::Quit
                }
            }
            KeyCode::Char('s') => EditorAction::Save,
            KeyCode::Char('1') => {
                self.tab = EditorTab::Commands;
                EditorAction::None
            }
            KeyCode::Char('2') => {
                self.tab = EditorTab::Workflows;
                EditorAction::None
            }
            KeyCode::Char('3') => {
                self.tab = EditorTab::Transitions;
                EditorAction::None
            }
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.modal = Some(EditorModal::Help { scroll: 0 });
                EditorAction::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_selection(-1);
                EditorAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_selection(1);
                EditorAction::None
            }
            KeyCode::Char('K') => {
                self.reorder_selected(-1);
                EditorAction::None
            }
            KeyCode::Char('J') => {
                self.reorder_selected(1);
                EditorAction::None
            }
            KeyCode::Char('a') => {
                self.open_add_modal();
                EditorAction::None
            }
            KeyCode::Char('e') | KeyCode::Enter => {
                self.open_edit_modal();
                EditorAction::None
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                self.open_delete_modal();
                EditorAction::None
            }
            KeyCode::Char('i') => {
                self.open_history_picker();
                EditorAction::None
            }
            _ => EditorAction::None,
        }
    }

    fn current_len(&self) -> usize {
        match self.tab {
            EditorTab::Commands => self.doc.commands.len(),
            EditorTab::Workflows => self.doc.workflows.len(),
            EditorTab::Transitions => self.doc.transitions.len(),
        }
    }

    fn current_idx_mut(&mut self) -> &mut usize {
        match self.tab {
            EditorTab::Commands => &mut self.cmd_idx,
            EditorTab::Workflows => &mut self.wf_idx,
            EditorTab::Transitions => &mut self.tr_idx,
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.current_len();
        if len == 0 {
            return;
        }
        let idx = self.current_idx_mut();
        let next = (*idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        *idx = next;
    }

    fn reorder_selected(&mut self, delta: isize) {
        let len = self.current_len();
        if len < 2 {
            return;
        }
        match self.tab {
            EditorTab::Commands => {
                let target = (self.cmd_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                if target != self.cmd_idx {
                    self.doc.commands.swap(self.cmd_idx, target);
                    self.cmd_idx = target;
                    self.dirty = true;
                }
            }
            EditorTab::Workflows => {
                let target = (self.wf_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                if target != self.wf_idx {
                    self.doc.workflows.swap(self.wf_idx, target);
                    self.wf_idx = target;
                    self.dirty = true;
                }
            }
            EditorTab::Transitions => {
                let target = (self.tr_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
                if target != self.tr_idx {
                    self.doc.transitions.swap(self.tr_idx, target);
                    self.tr_idx = target;
                    self.dirty = true;
                }
            }
        }
    }

    fn open_add_modal(&mut self) {
        self.modal = Some(match self.tab {
            EditorTab::Commands => EditorModal::CommandForm(CommandFormState {
                editing_idx: None,
                field: 0,
                cmd: String::new(),
                desc: String::new(),
                dir: String::new(),
                tags: String::new(),
                error: None,
            }),
            EditorTab::Workflows => EditorModal::WorkflowForm(WorkflowFormState {
                editing_idx: None,
                field: 0,
                name: String::new(),
                steps_text: String::new(),
                on_fail_text: String::new(),
                dir: String::new(),
                error: None,
            }),
            EditorTab::Transitions => EditorModal::TransitionForm(TransitionFormState {
                editing_idx: None,
                field: 0,
                prev: String::new(),
                next: String::new(),
                weight: "1.5".to_string(),
                on_fail: false,
                error: None,
            }),
        });
    }

    fn open_edit_modal(&mut self) {
        match self.tab {
            EditorTab::Commands => {
                let Some(item) = self.doc.commands.get(self.cmd_idx) else {
                    return;
                };
                self.modal = Some(EditorModal::CommandForm(CommandFormState {
                    editing_idx: Some(self.cmd_idx),
                    field: 0,
                    cmd: item.cmd.clone(),
                    desc: item.desc.clone(),
                    dir: item.dir.clone(),
                    tags: item.tags.join(", "),
                    error: None,
                }));
            }
            EditorTab::Workflows => {
                let Some(item) = self.doc.workflows.get(self.wf_idx) else {
                    return;
                };
                self.modal = Some(EditorModal::WorkflowForm(WorkflowFormState {
                    editing_idx: Some(self.wf_idx),
                    field: 0,
                    name: item.name.clone(),
                    steps_text: item.steps.join("\n"),
                    on_fail_text: item.on_fail.join("\n"),
                    dir: item.dir.clone(),
                    error: None,
                }));
            }
            EditorTab::Transitions => {
                let Some(item) = self.doc.transitions.get(self.tr_idx) else {
                    return;
                };
                self.modal = Some(EditorModal::TransitionForm(TransitionFormState {
                    editing_idx: Some(self.tr_idx),
                    field: 0,
                    prev: item.prev.clone(),
                    next: item.next.clone(),
                    weight: format!("{:.2}", item.weight),
                    on_fail: item.on_fail,
                    error: None,
                }));
            }
        }
    }

    fn open_delete_modal(&mut self) {
        let label = match self.tab {
            EditorTab::Commands => self.doc.commands.get(self.cmd_idx).map(|c| c.cmd.clone()),
            EditorTab::Workflows => self
                .doc
                .workflows
                .get(self.wf_idx)
                .map(|w| format!("workflow '{}'", w.name)),
            EditorTab::Transitions => self
                .doc
                .transitions
                .get(self.tr_idx)
                .map(|t| format!("{} -> {}", t.prev, t.next)),
        };
        if let Some(label) = label {
            self.modal = Some(EditorModal::ConfirmDelete { label });
        }
    }

    fn open_history_picker(&mut self) {
        match self.tab {
            EditorTab::Commands => {
                let existing: HashSet<&str> =
                    self.doc.commands.iter().map(|c| c.cmd.as_str()).collect();
                let candidates: Vec<ExportCommandStat> = self
                    .history_cmds
                    .iter()
                    .filter(|c| !existing.contains(c.cmd.as_str()))
                    .cloned()
                    .collect();
                if candidates.is_empty() {
                    self.set_toast("No new frequent commands in history to import", ToastKind::Info);
                    return;
                }
                self.modal = Some(EditorModal::HistoryPicker(HistoryPickerState {
                    kind: PickerKind::Commands(candidates),
                    query: String::new(),
                    filtering: false,
                    selected_idx: 0,
                    checked: HashSet::new(),
                }));
            }
            EditorTab::Workflows => {
                if self.history_trs.is_empty() {
                    self.set_toast("No frequent command sequences in history yet", ToastKind::Info);
                    return;
                }
                self.modal = Some(EditorModal::HistoryPicker(HistoryPickerState {
                    kind: PickerKind::Workflows(self.history_trs.clone()),
                    query: String::new(),
                    filtering: false,
                    selected_idx: 0,
                    checked: HashSet::new(),
                }));
            }
            EditorTab::Transitions => {
                if self.history_trs.is_empty() {
                    self.set_toast("No frequent transitions in history yet", ToastKind::Info);
                    return;
                }
                self.modal = Some(EditorModal::HistoryPicker(HistoryPickerState {
                    kind: PickerKind::Transitions(self.history_trs.clone()),
                    query: String::new(),
                    filtering: false,
                    selected_idx: 0,
                    checked: HashSet::new(),
                }));
            }
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> EditorAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(mut modal) = self.modal.take() else {
            return EditorAction::None;
        };

        let mut action = EditorAction::None;
        let mut keep_modal = true;

        match &mut modal {
            EditorModal::Help { scroll } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::F(1) => {
                    keep_modal = false;
                }
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                _ => {}
            },
            EditorModal::ConfirmDelete { .. } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') => keep_modal = false,
                KeyCode::Enter | KeyCode::Char('y') => {
                    self.delete_selected();
                    keep_modal = false;
                }
                _ => {}
            },
            EditorModal::ConfirmUnsavedQuit => match key.code {
                KeyCode::Esc => keep_modal = false,
                KeyCode::Char('s') | KeyCode::Enter => {
                    keep_modal = false;
                    action = EditorAction::Save;
                }
                KeyCode::Char('d') => {
                    keep_modal = false;
                    action = EditorAction::Quit;
                }
                _ => {}
            },
            EditorModal::CommandForm(f) => {
                f.error = None;
                match key.code {
                    KeyCode::Esc => keep_modal = false,
                    KeyCode::Tab | KeyCode::Down => f.field = (f.field + 1) % 4,
                    KeyCode::BackTab | KeyCode::Up => f.field = (f.field + 3) % 4,
                    KeyCode::Char('s') if ctrl => {
                        if let Err(err) = self.commit_command_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Enter => {
                        if let Err(err) = self.commit_command_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Backspace => {
                        let target = match f.field {
                            0 => &mut f.cmd,
                            1 => &mut f.desc,
                            2 => &mut f.dir,
                            _ => &mut f.tags,
                        };
                        target.pop();
                    }
                    KeyCode::Char(c) if !ctrl => {
                        let target = match f.field {
                            0 => &mut f.cmd,
                            1 => &mut f.desc,
                            2 => &mut f.dir,
                            _ => &mut f.tags,
                        };
                        target.push(c);
                    }
                    _ => {}
                }
            }
            EditorModal::WorkflowForm(f) => {
                f.error = None;
                match key.code {
                    KeyCode::Esc => keep_modal = false,
                    KeyCode::Tab => f.field = (f.field + 1) % 4,
                    KeyCode::BackTab => f.field = (f.field + 3) % 4,
                    KeyCode::Char('s') if ctrl => {
                        if let Err(err) = self.commit_workflow_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Enter => {
                        // In Steps (1) or On Fail (2), Enter adds a new step line; in single-line fields, submit.
                        if f.field == 1 {
                            f.steps_text.push('\n');
                        } else if f.field == 2 {
                            f.on_fail_text.push('\n');
                        } else if let Err(err) = self.commit_workflow_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Backspace => {
                        let target = match f.field {
                            0 => &mut f.name,
                            1 => &mut f.steps_text,
                            2 => &mut f.on_fail_text,
                            _ => &mut f.dir,
                        };
                        target.pop();
                    }
                    KeyCode::Char(c) if !ctrl => {
                        let target = match f.field {
                            0 => &mut f.name,
                            1 => &mut f.steps_text,
                            2 => &mut f.on_fail_text,
                            _ => &mut f.dir,
                        };
                        target.push(c);
                    }
                    _ => {}
                }
            }
            EditorModal::TransitionForm(f) => {
                f.error = None;
                match key.code {
                    KeyCode::Esc => keep_modal = false,
                    KeyCode::Tab | KeyCode::Down => f.field = (f.field + 1) % 4,
                    KeyCode::BackTab | KeyCode::Up => f.field = (f.field + 3) % 4,
                    KeyCode::Char('s') if ctrl => {
                        if let Err(err) = self.commit_transition_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Enter => {
                        if let Err(err) = self.commit_transition_form(f) {
                            f.error = Some(err);
                        } else {
                            keep_modal = false;
                        }
                    }
                    KeyCode::Char(' ') if f.field == 3 => {
                        f.on_fail = !f.on_fail;
                    }
                    KeyCode::Backspace if f.field < 3 => {
                        let target = match f.field {
                            0 => &mut f.prev,
                            1 => &mut f.next,
                            _ => &mut f.weight,
                        };
                        target.pop();
                    }
                    KeyCode::Char(c) if !ctrl && f.field < 3 => {
                        let target = match f.field {
                            0 => &mut f.prev,
                            1 => &mut f.next,
                            _ => &mut f.weight,
                        };
                        target.push(c);
                    }
                    _ => {}
                }
            }
            EditorModal::HistoryPicker(p) => {
                let filtered = picker_filtered_indices(p);
                if p.filtering {
                    match key.code {
                        KeyCode::Esc => p.filtering = false,
                        KeyCode::Enter => p.filtering = false,
                        KeyCode::Backspace => {
                            p.query.pop();
                            p.selected_idx = 0;
                        }
                        KeyCode::Char(c) if !ctrl => {
                            p.query.push(c);
                            p.selected_idx = 0;
                        }
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => keep_modal = false,
                        KeyCode::Char('/') => p.filtering = true,
                        KeyCode::Up | KeyCode::Char('k') => {
                            p.selected_idx = p.selected_idx.saturating_sub(1);
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !filtered.is_empty() && p.selected_idx + 1 < filtered.len() {
                                p.selected_idx += 1;
                            }
                        }
                        KeyCode::Char(' ') => {
                            if let Some(&orig_idx) = filtered.get(p.selected_idx)
                                && !p.checked.remove(&orig_idx)
                            {
                                p.checked.insert(orig_idx);
                            }
                        }
                        KeyCode::Enter => {
                            let to_import: Vec<usize> = if !p.checked.is_empty() {
                                let mut v: Vec<usize> = p.checked.iter().copied().collect();
                                v.sort();
                                v
                            } else if let Some(&orig_idx) = filtered.get(p.selected_idx) {
                                vec![orig_idx]
                            } else {
                                Vec::new()
                            };
                            let added = self.import_from_picker(&p.kind, &to_import);
                            if added > 0 {
                                self.dirty = true;
                                self.set_toast(
                                    format!("Imported {added} item(s) from history"),
                                    ToastKind::Success,
                                );
                            }
                            keep_modal = false;
                        }
                        _ => {}
                    }
                }
            }
        }

        if keep_modal {
            self.modal = Some(modal);
        }
        action
    }

    fn delete_selected(&mut self) {
        match self.tab {
            EditorTab::Commands if !self.doc.commands.is_empty() => {
                self.doc.commands.remove(self.cmd_idx);
                if self.cmd_idx >= self.doc.commands.len() && self.cmd_idx > 0 {
                    self.cmd_idx -= 1;
                }
                self.dirty = true;
                self.set_toast("Removed command", ToastKind::Info);
            }
            EditorTab::Workflows if !self.doc.workflows.is_empty() => {
                self.doc.workflows.remove(self.wf_idx);
                if self.wf_idx >= self.doc.workflows.len() && self.wf_idx > 0 {
                    self.wf_idx -= 1;
                }
                self.dirty = true;
                self.set_toast("Removed workflow", ToastKind::Info);
            }
            EditorTab::Transitions if !self.doc.transitions.is_empty() => {
                self.doc.transitions.remove(self.tr_idx);
                if self.tr_idx >= self.doc.transitions.len() && self.tr_idx > 0 {
                    self.tr_idx -= 1;
                }
                self.dirty = true;
                self.set_toast("Removed transition", ToastKind::Info);
            }
            _ => {}
        }
    }

    fn commit_command_form(&mut self, f: &CommandFormState) -> Result<(), String> {
        let tags: Vec<String> = f
            .tags
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let validated = EditableCommand {
            cmd: f.cmd.clone(),
            desc: f.desc.clone(),
            dir: f.dir.clone(),
            tags,
        }
        .validate()?;

        if let Some(idx) = f.editing_idx {
            if let Some(slot) = self.doc.commands.get_mut(idx) {
                *slot = validated;
            }
            self.set_toast("Updated command", ToastKind::Success);
        } else {
            self.doc.commands.push(validated);
            self.cmd_idx = self.doc.commands.len() - 1;
            self.set_toast("Added command", ToastKind::Success);
        }
        self.dirty = true;
        Ok(())
    }

    fn commit_workflow_form(&mut self, f: &WorkflowFormState) -> Result<(), String> {
        let steps: Vec<String> = f
            .steps_text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let on_fail: Vec<String> = f
            .on_fail_text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let validated = EditableWorkflow {
            name: f.name.clone(),
            steps,
            on_fail,
            dir: f.dir.clone(),
        }
        .validate()?;

        if let Some(idx) = f.editing_idx {
            if let Some(slot) = self.doc.workflows.get_mut(idx) {
                *slot = validated;
            }
            self.set_toast("Updated workflow", ToastKind::Success);
        } else {
            self.doc.workflows.push(validated);
            self.wf_idx = self.doc.workflows.len() - 1;
            self.set_toast("Added workflow", ToastKind::Success);
        }
        self.dirty = true;
        Ok(())
    }

    fn commit_transition_form(&mut self, f: &TransitionFormState) -> Result<(), String> {
        let weight = f
            .weight
            .trim()
            .parse::<f64>()
            .map_err(|_| "weight must be a number between 0.1 and 5.0".to_string())?;
        let validated = EditableTransition {
            prev: f.prev.clone(),
            next: f.next.clone(),
            weight,
            on_fail: f.on_fail,
        }
        .validate()?;

        if let Some(idx) = f.editing_idx {
            if let Some(slot) = self.doc.transitions.get_mut(idx) {
                *slot = validated;
            }
            self.set_toast("Updated transition", ToastKind::Success);
        } else {
            self.doc.transitions.push(validated);
            self.tr_idx = self.doc.transitions.len() - 1;
            self.set_toast("Added transition", ToastKind::Success);
        }
        self.dirty = true;
        Ok(())
    }

    fn import_from_picker(&mut self, kind: &PickerKind, indices: &[usize]) -> usize {
        let mut added = 0usize;
        match kind {
            PickerKind::Commands(list) => {
                for &i in indices {
                    let Some(stat) = list.get(i) else { continue };
                    let cand = EditableCommand {
                        cmd: stat.cmd.clone(),
                        desc: String::new(),
                        dir: String::new(),
                        tags: Vec::new(),
                    };
                    if let Ok(valid) = cand.validate()
                        && !self.doc.commands.iter().any(|c| c.cmd == valid.cmd)
                    {
                        self.doc.commands.push(valid);
                        added += 1;
                    }
                }
            }
            PickerKind::Workflows(list) => {
                for &i in indices {
                    let Some(tr) = list.get(i) else { continue };
                    let name = format!("workflow-{}", self.doc.workflows.len() + 1);
                    let cand = EditableWorkflow {
                        name,
                        steps: vec![tr.prev_cmd.clone(), tr.next_cmd.clone()],
                        on_fail: Vec::new(),
                        dir: String::new(),
                    };
                    if let Ok(valid) = cand.validate() {
                        self.doc.workflows.push(valid);
                        added += 1;
                    }
                }
            }
            PickerKind::Transitions(list) => {
                for &i in indices {
                    let Some(tr) = list.get(i) else { continue };
                    let cand = EditableTransition {
                        prev: tr.prev_cmd.clone(),
                        next: tr.next_cmd.clone(),
                        weight: tr.weight.clamp(0.5, 5.0),
                        on_fail: tr.on_fail,
                    };
                    if let Ok(valid) = cand.validate() {
                        self.doc.transitions.push(valid);
                        added += 1;
                    }
                }
            }
        }
        added
    }
}

fn picker_filtered_indices(p: &HistoryPickerState) -> Vec<usize> {
    let q = p.query.trim();
    match &p.kind {
        PickerKind::Commands(list) => list
            .iter()
            .enumerate()
            .filter(|(_, c)| q.is_empty() || fuzzy_match_score(q, &c.cmd).is_some())
            .map(|(i, _)| i)
            .collect(),
        PickerKind::Workflows(list) | PickerKind::Transitions(list) => list
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                q.is_empty()
                    || fuzzy_match_score(q, &format!("{} {}", t.prev_cmd, t.next_cmd)).is_some()
            })
            .map(|(i, _)| i)
            .collect(),
    }
}

// ---- Pure ratatui rendering ----

/// Render the full-screen Playbook Editor TUI (headless-testable via `TestBackend`).
pub fn draw_playbook_editor(frame: &mut Frame<'_>, app: &PlaybookEditorApp) {
    let area = frame.area();
    fill_rect(frame, area, Style::default().bg(theme::BG_CANVAS));

    if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
        let msg = truncate_to_width("Resize terminal >= 40x10", area.width as usize);
        let y = area.y + area.height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                msg,
                Style::default().fg(theme::FG_MUTED),
            ))),
            Rect::new(area.x, y, area.width, 1),
        );
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Top identity bar
            Constraint::Length(1), // Aligned tab subbar
            Constraint::Min(4),    // Main list
            Constraint::Length(4), // Selected item detail card
            Constraint::Length(1), // Bottom status / toast bar
        ])
        .split(area);

    draw_top_bar(frame, chunks[0], app);
    draw_tab_bar(frame, chunks[1], app);
    draw_main_list(frame, chunks[2], app);
    draw_detail_card(frame, chunks[3], app);
    draw_bottom_bar(frame, chunks[4], app);

    if let Some(modal) = &app.modal {
        dim_backdrop(frame, area);
        draw_editor_modal(frame, area, modal);
    }
}

fn draw_top_bar(frame: &mut Frame<'_>, area: Rect, app: &PlaybookEditorApp) {
    fill_rect(frame, area, Style::default().bg(theme::BG_STATUS));
    let mut left = format!("PLAYBOOK · {}", app.path_display);
    if app.dirty {
        left.push_str("  [modified]");
    }
    let right = "Ctrl+S save · ? help · q quit";
    let line = rail_row(
        "┃ ",
        theme::ACCENT_BLUE,
        &left,
        Style::default()
            .fg(if app.dirty {
                theme::ACCENT_YELLOW
            } else {
                theme::FG_BRIGHT
            })
            .add_modifier(Modifier::BOLD),
        right,
        Style::default().fg(theme::FG_DIM),
        theme::BG_STATUS,
        area.width as usize,
    );
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_tab_bar(frame: &mut Frame<'_>, area: Rect, app: &PlaybookEditorApp) {
    fill_rect(frame, area, Style::default().bg(theme::BG_SUBBAR));
    let tab_span = |label: String, active: bool| {
        if active {
            Span::styled(
                format!(" {label} "),
                Style::default()
                    .fg(theme::FG_BRIGHT)
                    .bg(theme::BG_ROW_FOCUS)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                format!(" {label} "),
                Style::default().fg(theme::FG_MUTED).bg(theme::BG_SUBBAR),
            )
        }
    };
    let line = Line::from(vec![
        Span::styled(
            "┃ ",
            Style::default().fg(theme::ACCENT_HEADING).bg(theme::BG_SUBBAR),
        ),
        tab_span(
            format!("1 Commands ({})", app.doc.commands.len()),
            app.tab == EditorTab::Commands,
        ),
        Span::styled("  ", Style::default().bg(theme::BG_SUBBAR)),
        tab_span(
            format!("2 Workflows ({})", app.doc.workflows.len()),
            app.tab == EditorTab::Workflows,
        ),
        Span::styled("  ", Style::default().bg(theme::BG_SUBBAR)),
        tab_span(
            format!("3 Transitions ({})", app.doc.transitions.len()),
            app.tab == EditorTab::Transitions,
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_main_list(frame: &mut Frame<'_>, area: Rect, app: &PlaybookEditorApp) {
    let margin_x: u16 = if area.width >= 100 { 3 } else { 2 };
    let inner = Rect::new(
        area.x + margin_x,
        area.y + 1,
        area.width.saturating_sub(margin_x * 2),
        area.height.saturating_sub(2),
    );
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    fill_rect(frame, inner, Style::default().bg(theme::BG_SURFACE));
    let visible = inner.height as usize;
    let width = inner.width as usize;

    match app.tab {
        EditorTab::Commands => {
            if app.doc.commands.is_empty() {
                draw_empty_state(
                    frame,
                    inner,
                    "No commands yet — press `a` to add or `i` to import from history",
                );
                return;
            }
            let start = list_window_start(app.cmd_idx, visible, app.doc.commands.len());
            for (row, item) in app.doc.commands[start..].iter().take(visible).enumerate() {
                let idx = start + row;
                let selected = idx == app.cmd_idx;
                let rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let mut meta_parts = Vec::new();
                if !item.desc.is_empty() {
                    meta_parts.push(truncate_to_width(&item.desc, 28));
                }
                if !item.dir.is_empty() {
                    meta_parts.push(format!("dir:{}", item.dir));
                }
                let line = rail_row(
                    if selected { "┃ " } else { "▎ " },
                    if selected {
                        theme::ACCENT_BLUE
                    } else {
                        theme::FG_DIM
                    },
                    &flatten_for_row(&item.cmd),
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &meta_parts.join(" · "),
                    Style::default().fg(theme::FG_MUTED),
                    bg,
                    width,
                );
                fill_rect(frame, rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), rect);
            }
        }
        EditorTab::Workflows => {
            if app.doc.workflows.is_empty() {
                draw_empty_state(
                    frame,
                    inner,
                    "No workflows yet — press `a` to add or `i` to import frequent sequences",
                );
                return;
            }
            let start = list_window_start(app.wf_idx, visible, app.doc.workflows.len());
            for (row, item) in app.doc.workflows[start..].iter().take(visible).enumerate() {
                let idx = start + row;
                let selected = idx == app.wf_idx;
                let rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let left = format!("{}  ({})", item.name, item.steps.join(" → "));
                let right = format!("{} steps", item.steps.len());
                let line = rail_row(
                    if selected { "┃ " } else { "▎ " },
                    if selected {
                        theme::ACCENT_HEADING
                    } else {
                        theme::FG_DIM
                    },
                    &left,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &right,
                    Style::default().fg(theme::ACCENT_HEADING),
                    bg,
                    width,
                );
                fill_rect(frame, rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), rect);
            }
        }
        EditorTab::Transitions => {
            if app.doc.transitions.is_empty() {
                draw_empty_state(
                    frame,
                    inner,
                    "No transitions yet — press `a` to add or `i` to import from history",
                );
                return;
            }
            let start = list_window_start(app.tr_idx, visible, app.doc.transitions.len());
            for (row, item) in app.doc.transitions[start..].iter().take(visible).enumerate() {
                let idx = start + row;
                let selected = idx == app.tr_idx;
                let rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let left = format!(
                    "{}  →  {}",
                    flatten_for_row(&item.prev),
                    flatten_for_row(&item.next)
                );
                let right = if item.on_fail {
                    format!("on_fail · w={:.1}", item.weight)
                } else {
                    format!("w={:.1}", item.weight)
                };
                let line = rail_row(
                    if selected { "┃ " } else { "▎ " },
                    if selected {
                        theme::ACCENT_GREEN
                    } else {
                        theme::FG_DIM
                    },
                    &left,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &right,
                    Style::default().fg(if item.on_fail {
                        theme::ACCENT_RED
                    } else {
                        theme::FG_MUTED
                    }),
                    bg,
                    width,
                );
                fill_rect(frame, rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), rect);
            }
        }
    }
}

fn draw_detail_card(frame: &mut Frame<'_>, area: Rect, app: &PlaybookEditorApp) {
    let margin_x: u16 = if area.width >= 100 { 3 } else { 2 };
    let card = Rect::new(
        area.x + margin_x,
        area.y,
        area.width.saturating_sub(margin_x * 2),
        area.height.saturating_sub(1),
    );
    if card.height == 0 || card.width == 0 {
        return;
    }
    fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
    let w = card.width.saturating_sub(4) as usize;

    let lines: Vec<Line<'static>> = match app.tab {
        EditorTab::Commands => match app.doc.commands.get(app.cmd_idx) {
            Some(c) => {
                let tags_disp = if c.tags.is_empty() {
                    "-".to_string()
                } else {
                    c.tags.join(", ")
                };
                vec![
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::ACCENT_BLUE)),
                        Span::styled(
                            truncate_to_width(&c.cmd, w),
                            Style::default().fg(theme::FG_BRIGHT),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                        Span::styled(
                            truncate_to_width(
                                if c.desc.is_empty() {
                                    "(no description)"
                                } else {
                                    &c.desc
                                },
                                w,
                            ),
                            Style::default().fg(theme::FG_MUTED),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                        Span::styled(
                            truncate_to_width(
                                &format!(
                                    "dir: {}   tags: {}",
                                    if c.dir.is_empty() { "." } else { &c.dir },
                                    tags_disp
                                ),
                                w,
                            ),
                            Style::default().fg(theme::FG_DIM),
                        ),
                    ]),
                ]
            }
            None => Vec::new(),
        },
        EditorTab::Workflows => match app.doc.workflows.get(app.wf_idx) {
            Some(wf) => {
                let on_fail_disp = if wf.on_fail.is_empty() {
                    "-".to_string()
                } else {
                    wf.on_fail.join(", ")
                };
                vec![
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::ACCENT_HEADING)),
                        Span::styled(
                            truncate_to_width(&format!("workflow: {}", wf.name), w),
                            Style::default().fg(theme::FG_BRIGHT),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                        Span::styled(
                            truncate_to_width(&format!("steps: {}", wf.steps.join("  →  ")), w),
                            Style::default().fg(theme::FG_PRIMARY),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                        Span::styled(
                            truncate_to_width(
                                &format!(
                                    "on_fail: {}   dir: {}",
                                    on_fail_disp,
                                    if wf.dir.is_empty() { "." } else { &wf.dir }
                                ),
                                w,
                            ),
                            Style::default().fg(theme::FG_MUTED),
                        ),
                    ]),
                ]
            }
            None => Vec::new(),
        },
        EditorTab::Transitions => match app.doc.transitions.get(app.tr_idx) {
            Some(t) => vec![
                Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(theme::ACCENT_GREEN)),
                    Span::styled(
                        truncate_to_width(&format!("prev: {}", t.prev), w),
                        Style::default().fg(theme::FG_BRIGHT),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                    Span::styled(
                        truncate_to_width(&format!("next: {}", t.next), w),
                        Style::default().fg(theme::FG_PRIMARY),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                    Span::styled(
                        format!("weight: {:.2}   on_fail: {}", t.weight, t.on_fail),
                        Style::default().fg(theme::FG_MUTED),
                    ),
                ]),
            ],
            None => Vec::new(),
        },
    };
    frame.render_widget(Paragraph::new(lines), card);
}

fn draw_bottom_bar(frame: &mut Frame<'_>, area: Rect, app: &PlaybookEditorApp) {
    fill_rect(frame, area, Style::default().bg(theme::BG_STATUS));
    let (left, left_color) = match &app.toast {
        Some((msg, ToastKind::Success, _)) => (msg.as_str(), theme::ACCENT_GREEN),
        Some((msg, ToastKind::Error, _)) => (msg.as_str(), theme::ACCENT_RED),
        Some((msg, ToastKind::Info, _)) => (msg.as_str(), theme::ACCENT_BLUE),
        None => (
            "a add · e edit · d del · i import history · J/K move",
            theme::FG_MUTED,
        ),
    };
    let line = rail_row(
        "  ",
        theme::FG_DIM,
        left,
        Style::default().fg(left_color),
        "1-3 tabs · Ctrl+S save",
        Style::default().fg(theme::FG_DIM),
        theme::BG_STATUS,
        area.width as usize,
    );
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_editor_modal(frame: &mut Frame<'_>, area: Rect, modal: &EditorModal) {
    match modal {
        EditorModal::CommandForm(f) => {
            let card = centered_rect(area, 76, 13);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            let title = if f.editing_idx.is_some() {
                "EDIT COMMAND"
            } else {
                "ADD COMMAND"
            };
            draw_modal_header(frame, card, theme::ACCENT_BLUE, title, "Tab next · Enter save · Esc cancel");
            draw_form_field(frame, card, 2, "Command *", &f.cmd, f.field == 0);
            draw_form_field(frame, card, 4, "Description", &f.desc, f.field == 1);
            draw_form_field(frame, card, 6, "Subdir (rel)", &f.dir, f.field == 2);
            draw_form_field(frame, card, 8, "Tags (comma)", &f.tags, f.field == 3);
            if let Some(err) = &f.error {
                draw_modal_error(frame, card, 10, err);
            }
        }
        EditorModal::WorkflowForm(f) => {
            let card = centered_rect(area, 80, 17);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            let title = if f.editing_idx.is_some() {
                "EDIT WORKFLOW"
            } else {
                "ADD WORKFLOW"
            };
            draw_modal_header(
                frame,
                card,
                theme::ACCENT_HEADING,
                title,
                "Tab field · Enter newline in steps · Ctrl+S save",
            );
            draw_form_field(frame, card, 2, "Name *", &f.name, f.field == 0);
            draw_multiline_field(frame, card, 4, 4, "Steps * (1/line)", &f.steps_text, f.field == 1);
            draw_multiline_field(frame, card, 9, 2, "On Fail (1/line)", &f.on_fail_text, f.field == 2);
            draw_form_field(frame, card, 12, "Subdir (rel)", &f.dir, f.field == 3);
            if let Some(err) = &f.error {
                draw_modal_error(frame, card, 14, err);
            }
        }
        EditorModal::TransitionForm(f) => {
            let card = centered_rect(area, 76, 13);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            let title = if f.editing_idx.is_some() {
                "EDIT TRANSITION"
            } else {
                "ADD TRANSITION"
            };
            draw_modal_header(
                frame,
                card,
                theme::ACCENT_GREEN,
                title,
                "Tab field · Space toggle · Enter save",
            );
            draw_form_field(frame, card, 2, "Prev Command *", &f.prev, f.field == 0);
            draw_form_field(frame, card, 4, "Next Command *", &f.next, f.field == 1);
            draw_form_field(frame, card, 6, "Weight (0.1-5)", &f.weight, f.field == 2);
            let toggle_str = if f.on_fail { "[x] on_fail" } else { "[ ] on_fail" };
            draw_form_field(frame, card, 8, "On Failure?", toggle_str, f.field == 3);
            if let Some(err) = &f.error {
                draw_modal_error(frame, card, 10, err);
            }
        }
        EditorModal::HistoryPicker(p) => {
            let card = centered_rect(area, 86, 18);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            draw_modal_header(
                frame,
                card,
                theme::ACCENT_BLUE,
                "IMPORT FROM HISTORY",
                "/ filter · Space select · Enter import · Esc close",
            );
            let q_rect = Rect::new(card.x, card.y + 1, card.width, 1);
            fill_rect(frame, q_rect, Style::default().bg(theme::BG_ROW_IDLE));
            let q_text = if p.filtering {
                format!("/ {}_", p.query)
            } else if p.query.is_empty() {
                "Press / to filter…".to_string()
            } else {
                format!("filter: {}", p.query)
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("┃ ", Style::default().fg(theme::ACCENT_BLUE)),
                    Span::styled(q_text, Style::default().fg(theme::FG_PRIMARY)),
                ])),
                q_rect,
            );

            let filtered = picker_filtered_indices(p);
            let list_h = card.height.saturating_sub(3) as usize;
            let start = list_window_start(p.selected_idx, list_h, filtered.len());
            for (row, &orig_idx) in filtered[start..].iter().take(list_h).enumerate() {
                let vis_idx = start + row;
                let selected = vis_idx == p.selected_idx;
                let checked = p.checked.contains(&orig_idx);
                let mark = if checked { "[x] " } else { "[ ] " };
                let (label, meta) = match &p.kind {
                    PickerKind::Commands(list) => {
                        let c = &list[orig_idx];
                        (format!("{mark}{}", flatten_for_row(&c.cmd)), format!("{}x", c.count))
                    }
                    PickerKind::Workflows(list) | PickerKind::Transitions(list) => {
                        let t = &list[orig_idx];
                        (
                            format!(
                                "{mark}{} → {}",
                                flatten_for_row(&t.prev_cmd),
                                flatten_for_row(&t.next_cmd)
                            ),
                            format!("{}x", t.count),
                        )
                    }
                };
                let rect = Rect::new(card.x, card.y + 2 + row as u16, card.width, 1);
                let bg = if selected {
                    theme::BG_ROW_FOCUS
                } else {
                    theme::BG_SURFACE
                };
                let line = rail_row(
                    if selected { "┃ " } else { "▎ " },
                    if selected {
                        theme::ACCENT_BLUE
                    } else {
                        theme::FG_DIM
                    },
                    &label,
                    Style::default().fg(if selected {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    }),
                    &meta,
                    Style::default().fg(theme::FG_MUTED),
                    bg,
                    card.width as usize,
                );
                fill_rect(frame, rect, Style::default().bg(bg));
                frame.render_widget(Paragraph::new(line), rect);
            }
        }
        EditorModal::ConfirmDelete { label } => {
            let card = centered_rect(area, 64, 6);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            draw_modal_header(frame, card, theme::ACCENT_RED, "DELETE ENTRY", "y/Enter confirm · n/Esc cancel");
            let msg = truncate_to_width(&format!("Remove `{label}`?"), card.width.saturating_sub(4) as usize);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("┃ ", Style::default().fg(theme::ACCENT_RED)),
                    Span::styled(msg, Style::default().fg(theme::FG_PRIMARY)),
                ])),
                Rect::new(card.x, card.y + 2, card.width, 1),
            );
        }
        EditorModal::ConfirmUnsavedQuit => {
            let card = centered_rect(area, 64, 6);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            draw_modal_header(
                frame,
                card,
                theme::ACCENT_YELLOW,
                "UNSAVED CHANGES",
                "s save · d discard · Esc cancel",
            );
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("┃ ", Style::default().fg(theme::ACCENT_YELLOW)),
                    Span::styled(
                        "You have unsaved playbook edits. Save before exiting?",
                        Style::default().fg(theme::FG_PRIMARY),
                    ),
                ])),
                Rect::new(card.x, card.y + 2, card.width, 1),
            );
        }
        EditorModal::Help { scroll } => {
            let card = centered_rect(area, 76, 16);
            fill_rect(frame, card, Style::default().bg(theme::BG_SURFACE));
            draw_modal_header(frame, card, theme::ACCENT_HEADING, "PLAYBOOK EDITOR HELP", "Esc close");
            let rows: &[(&str, &str)] = &[
                ("1 / 2 / 3", "Switch between Commands, Workflows, and Transitions"),
                ("↑ / ↓ / j / k", "Move selection"),
                ("J / K", "Reorder selected item down / up"),
                ("a", "Add a new entry in the active tab"),
                ("e / Enter", "Edit the selected entry"),
                ("d / Delete", "Delete the selected entry (with confirmation)"),
                ("i", "Import frequent commands or sequences directly from SQLite history"),
                ("s / Ctrl+S", "Validate and atomically save the playbook file"),
                ("q / Esc", "Exit editor (prompts if unsaved changes exist)"),
            ];
            let body_h = card.height.saturating_sub(2) as usize;
            let start = (*scroll).min(rows.len().saturating_sub(body_h));
            for (idx, &(k, desc)) in rows.iter().skip(start).take(body_h).enumerate() {
                let rect = Rect::new(card.x, card.y + 1 + idx as u16, card.width, 1);
                let line = Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
                    Span::styled(format!("{k:<16} "), Style::default().fg(theme::ACCENT_BLUE)),
                    Span::styled(
                        truncate_to_width(desc, card.width.saturating_sub(21) as usize),
                        Style::default().fg(theme::FG_PRIMARY),
                    ),
                ]);
                frame.render_widget(Paragraph::new(line), rect);
            }
        }
    }
}

fn draw_modal_header(frame: &mut Frame<'_>, card: Rect, accent: Color, title: &str, hint: &str) {
    let rect = Rect::new(card.x, card.y, card.width, 1);
    fill_rect(frame, rect, Style::default().bg(theme::BG_SUBBAR));
    let line = rail_row(
        "┃ ",
        accent,
        title,
        Style::default()
            .fg(theme::FG_BRIGHT)
            .add_modifier(Modifier::BOLD),
        hint,
        Style::default().fg(theme::FG_DIM),
        theme::BG_SUBBAR,
        card.width as usize,
    );
    frame.render_widget(Paragraph::new(line), rect);
}

fn draw_form_field(
    frame: &mut Frame<'_>,
    card: Rect,
    y_off: u16,
    label: &str,
    value: &str,
    focused: bool,
) {
    if card.y + y_off + 1 >= card.y + card.height {
        return;
    }
    let rect = Rect::new(card.x, card.y + y_off, card.width, 1);
    let bg = if focused {
        theme::BG_ROW_FOCUS
    } else {
        theme::BG_SURFACE
    };
    fill_rect(frame, rect, Style::default().bg(bg));
    let val_disp = if focused {
        format!("{value}_")
    } else {
        value.to_string()
    };
    let avail = card.width.saturating_sub(20) as usize;
    let line = Line::from(vec![
        Span::styled(
            if focused { "┃ " } else { "▎ " },
            Style::default()
                .fg(if focused {
                    theme::ACCENT_BLUE
                } else {
                    theme::FG_DIM
                })
                .bg(bg),
        ),
        Span::styled(
            format!("{label:<14} "),
            Style::default().fg(theme::FG_MUTED).bg(bg),
        ),
        Span::styled(
            truncate_to_width(&val_disp, avail),
            Style::default()
                .fg(if focused {
                    theme::FG_BRIGHT
                } else {
                    theme::FG_PRIMARY
                })
                .bg(bg),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), rect);
}

fn draw_multiline_field(
    frame: &mut Frame<'_>,
    card: Rect,
    y_off: u16,
    rows: u16,
    label: &str,
    value: &str,
    focused: bool,
) {
    let bg = if focused {
        theme::BG_ROW_FOCUS
    } else {
        theme::BG_SURFACE
    };
    let lines: Vec<&str> = if value.is_empty() {
        vec![""]
    } else {
        value.split('\n').collect()
    };
    let avail = card.width.saturating_sub(21) as usize;
    for r in 0..rows {
        let y = card.y + y_off + r;
        if y >= card.y + card.height {
            break;
        }
        let rect = Rect::new(card.x, y, card.width, 1);
        fill_rect(frame, rect, Style::default().bg(bg));
        let lbl = if r == 0 {
            format!("{label:<16} ")
        } else {
            " ".repeat(17)
        };
        let text = lines.get(r as usize).copied().unwrap_or("");
        let with_cursor = if focused && r as usize + 1 == lines.len().min(rows as usize) {
            format!("{text}_")
        } else {
            text.to_string()
        };
        let line = Line::from(vec![
            Span::styled(
                if focused { "┃ " } else { "▎ " },
                Style::default()
                    .fg(if focused {
                        theme::ACCENT_HEADING
                    } else {
                        theme::FG_DIM
                    })
                    .bg(bg),
            ),
            Span::styled(lbl, Style::default().fg(theme::FG_MUTED).bg(bg)),
            Span::styled(
                truncate_to_width(&with_cursor, avail),
                Style::default()
                    .fg(if focused {
                        theme::FG_BRIGHT
                    } else {
                        theme::FG_PRIMARY
                    })
                    .bg(bg),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), rect);
    }
}

fn draw_modal_error(frame: &mut Frame<'_>, card: Rect, y_off: u16, err: &str) {
    if card.y + y_off >= card.y + card.height {
        return;
    }
    let rect = Rect::new(card.x, card.y + y_off, card.width, 1);
    let line = Line::from(vec![
        Span::styled("┃ ", Style::default().fg(theme::ACCENT_RED)),
        Span::styled(
            truncate_to_width(err, card.width.saturating_sub(4) as usize),
            Style::default()
                .fg(theme::ACCENT_RED)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), rect);
}

fn draw_empty_state(frame: &mut Frame<'_>, area: Rect, msg: &str) {
    let y = area.y + area.height / 2;
    let rect = Rect::new(area.x, y, area.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("▎ ", Style::default().fg(theme::FG_DIM)),
            Span::styled(
                truncate_to_width(msg, area.width.saturating_sub(4) as usize),
                Style::default().fg(theme::FG_MUTED),
            ),
        ])),
        rect,
    );
}

fn dim_backdrop(frame: &mut Frame<'_>, area: Rect) {
    let buf = frame.buffer_mut();
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_fg(theme::FG_DIM).set_bg(theme::BG_CANVAS);
        }
    }
}

fn centered_rect(area: Rect, max_w: u16, max_h: u16) -> Rect {
    let w = area.width.saturating_sub(4).min(max_w).max(24);
    let h = area.height.saturating_sub(2).min(max_h).max(6);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn list_window_start(selected: usize, visible: usize, total: usize) -> usize {
    if total <= visible || selected < visible {
        0
    } else {
        (selected + 1).saturating_sub(visible)
    }
}

fn fill_rect(frame: &mut Frame<'_>, area: Rect, style: Style) {
    frame.render_widget(Block::default().style(style), area);
}

#[allow(clippy::too_many_arguments)]
fn rail_row(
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

    let mut spans = vec![Span::styled(rail, Style::default().fg(rail_color).bg(bg))];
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

// ---- Interactive terminal runner ----

struct AltScreenGuard;

impl AltScreenGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
        Ok(Self)
    }
}

impl Drop for AltScreenGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen, Show);
        let _ = disable_raw_mode();
        let _ = stdout.flush();
    }
}

/// Launch the interactive full-screen Playbook Editor TUI against `target_path`.
pub fn run_playbook_editor_tui(
    target_path: &Path,
    history_cmds: Vec<ExportCommandStat>,
    history_trs: Vec<ExportTransitionStat>,
) -> Result<(), String> {
    install_terminal_panic_hook();
    let (doc, warnings) = PlaybookDocument::load_or_empty(target_path)?;
    let mut app = PlaybookEditorApp::new(
        target_path.display().to_string(),
        doc,
        history_cmds,
        history_trs,
    );
    if !warnings.is_empty() {
        app.set_toast(
            format!("Loaded with {} sanitized warning(s)", warnings.len()),
            ToastKind::Info,
        );
    }

    let _guard = AltScreenGuard::enter().map_err(|e| format!("terminal setup failed: {e}"))?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| format!("ratatui init failed: {e}"))?;

    let mut save_and_quit = false;
    loop {
        term.draw(|f| draw_playbook_editor(f, &app))
            .map_err(|e| format!("draw failed: {e}"))?;

        if crate::exec::pending_termination_signal().is_some() {
            break;
        }

        let poll_dur = app
            .toast_remaining()
            .map(|rem| rem.min(Duration::from_millis(80)))
            .unwrap_or_else(|| Duration::from_millis(80));
        match event::poll(poll_dur) {
            Ok(false) => {
                app.expire_toast_if_needed();
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("event poll failed: {e}")),
            Ok(true) => {}
        }

        let ev = match event::read() {
            Ok(ev) => ev,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("event read failed: {e}")),
        };
        let action = match ev {
            Event::Key(key) => {
                let was_unsaved_confirm = matches!(app.modal, Some(EditorModal::ConfirmUnsavedQuit));
                let act = app.handle_key(key);
                if was_unsaved_confirm && act == EditorAction::Save {
                    save_and_quit = true;
                }
                act
            }
            Event::Paste(text) => {
                app.handle_paste(&text);
                EditorAction::None
            }
            Event::Resize(_, _) => EditorAction::None,
            _ => EditorAction::None,
        };

        match action {
            EditorAction::None => {}
            EditorAction::Save => match app.doc.save_atomic(target_path) {
                Ok(()) => {
                    app.dirty = false;
                    app.set_toast(
                        format!("Saved {}", target_path.display()),
                        ToastKind::Success,
                    );
                    if save_and_quit {
                        break;
                    }
                }
                Err(e) => {
                    save_and_quit = false;
                    app.set_toast(e, ToastKind::Error);
                }
            },
            EditorAction::Quit => break,
        }
    }

    let _ = PathBuf::from(target_path);
    Ok(())
}
