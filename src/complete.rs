//! Context-aware Tab completion for commands (`$PATH`/builtins/aliases), `$VARS`, and paths (`FR-18`).

use std::collections::BTreeSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::config::expand_tilde_str;
use crate::exec::BUILTIN_NAMES;
use crate::lang::lexer::{TokenKind, lex, split_assignment};

/// Semantic category of a completion candidate (displayed as muted badge in the drawer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Builtin,
    Alias,
    Executable,
    Variable,
    Directory,
    File,
}

impl CompletionKind {
    pub fn label(self) -> &'static str {
        match self {
            CompletionKind::Builtin => "builtin",
            CompletionKind::Alias => "alias",
            CompletionKind::Executable => "cmd",
            CompletionKind::Variable => "var",
            CompletionKind::Directory => "dir",
            CompletionKind::File => "file",
        }
    }
}

/// One candidate produced by [`complete_at_cursor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    /// Text inserted into the input buffer to replace `replace_span`.
    pub insert: String,
    /// Human-readable label shown in the inline completion drawer.
    pub display: String,
    pub kind: CompletionKind,
}

/// Full result of computing completions at a cursor byte offset.
#[derive(Debug, Clone)]
pub struct CompletionResult {
    pub replace_span: Range<usize>,
    pub longest_common_prefix: String,
    pub candidates: Vec<CompletionCandidate>,
}

/// Cached `$PATH` executable index so command completion & live syntax highlighting stay $O(1)$.
#[derive(Debug, Default)]
pub struct PathCommandIndex {
    cached_path_var: String,
    executables: BTreeSet<String>,
}

impl PathCommandIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn refresh(&mut self, path_var: &str) {
        if self.cached_path_var == path_var {
            return;
        }
        self.cached_path_var = path_var.to_string();
        self.executables.clear();

        use std::os::unix::fs::PermissionsExt;
        for dir in path_var.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.is_file() && (meta.permissions().mode() & 0o111) != 0
                    && let Ok(name) = entry.file_name().into_string()
                {
                    self.executables.insert(name);
                }
            }
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.executables.contains(name)
    }

    pub fn matching_prefix(&self, prefix: &str, limit: usize) -> Vec<String> {
        self.executables
            .range(prefix.to_string()..)
            .take_while(|name| name.starts_with(prefix))
            .take(limit)
            .cloned()
            .collect()
    }
}

/// Compute context-aware completions at `cursor_byte` inside `input`.
#[allow(clippy::too_many_arguments)]
pub fn complete_at_cursor(
    input: &str,
    cursor_byte: usize,
    cwd: &Path,
    home: Option<&Path>,
    var_names: &[String],
    alias_names: &[String],
    path_index: &PathCommandIndex,
) -> CompletionResult {
    let cursor = cursor_byte.min(input.len());
    let before = &input[..cursor];
    let tokens = lex(before);

    // Determine whether cursor sits inside the last token or on fresh whitespace after it.
    let (active_word, replace_span, token_idx_for_pos) = match tokens.last() {
        Some(tok) if tok.span.end == cursor && tok.kind == TokenKind::Word => {
            (tok.slice(before), tok.span.clone(), tokens.len() - 1)
        }
        Some(tok)
            if tok.span.end == cursor
                && matches!(
                    tok.kind,
                    TokenKind::IncompleteQuote(_) | TokenKind::IncompleteSubst
                ) =>
        {
            (tok.slice(before), tok.span.clone(), tokens.len() - 1)
        }
        _ => ("", cursor..cursor, tokens.len()),
    };

    // 1. Variable completion (`$VAR` or `${VAR}`).
    if let Some((var_span, var_prefix, braced)) = detect_var_prefix(active_word, &replace_span) {
        let mut cands: Vec<CompletionCandidate> = var_names
            .iter()
            .filter(|v| v.starts_with(var_prefix))
            .map(|v| {
                let insert = if braced {
                    format!("${{{v}}}")
                } else {
                    format!("${v}")
                };
                CompletionCandidate {
                    insert,
                    display: format!("${v}"),
                    kind: CompletionKind::Variable,
                }
            })
            .collect();
        cands.sort_by(|a, b| a.display.cmp(&b.display));
        cands.dedup_by(|a, b| a.display == b.display);
        cands.truncate(64);
        let lcp = compute_lcp(&cands);
        return CompletionResult {
            replace_span: var_span,
            longest_common_prefix: lcp,
            candidates: cands,
        };
    }

    // 2. Determine whether cursor is in command position.
    let in_cmd_pos = is_command_position(&tokens[..token_idx_for_pos], before)
        && !active_word.contains('/')
        && !active_word.starts_with('.')
        && !active_word.starts_with('~');

    if in_cmd_pos {
        let mut cands = Vec::new();
        let mut seen = BTreeSet::new();
        for &b in BUILTIN_NAMES {
            if b.starts_with(active_word) && seen.insert(b.to_string()) {
                cands.push(CompletionCandidate {
                    insert: b.to_string(),
                    display: b.to_string(),
                    kind: CompletionKind::Builtin,
                });
            }
        }
        for a in alias_names {
            if a.starts_with(active_word) && seen.insert(a.clone()) {
                cands.push(CompletionCandidate {
                    insert: a.clone(),
                    display: a.clone(),
                    kind: CompletionKind::Alias,
                });
            }
        }
        for exe in path_index.matching_prefix(active_word, 64) {
            if seen.insert(exe.clone()) {
                cands.push(CompletionCandidate {
                    insert: exe.clone(),
                    display: exe,
                    kind: CompletionKind::Executable,
                });
            }
        }
        cands.sort_by(|a, b| a.display.cmp(&b.display));
        cands.truncate(64);
        let lcp = compute_lcp(&cands);
        return CompletionResult {
            replace_span,
            longest_common_prefix: lcp,
            candidates: cands,
        };
    }

    // 3. Filesystem path completion (supports `~`, hidden dotfiles on `.`, trailing `/`, safe escaping).
    let cands = complete_paths(active_word, cwd, home);
    let lcp = compute_lcp(&cands);
    CompletionResult {
        replace_span,
        longest_common_prefix: lcp,
        candidates: cands,
    }
}

fn detect_var_prefix<'a>(
    word: &'a str,
    word_span: &Range<usize>,
) -> Option<(Range<usize>, &'a str, bool)> {
    let dollar_pos = word.rfind('$')?;
    let after = &word[dollar_pos + 1..];
    if let Some(braced_rest) = after.strip_prefix('{') {
        if braced_rest.contains('}') {
            return None;
        }
        if braced_rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Some((
                (word_span.start + dollar_pos)..word_span.end,
                braced_rest,
                true,
            ));
        }
    } else if after
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Some((
            (word_span.start + dollar_pos)..word_span.end,
            after,
            false,
        ));
    }
    None
}

fn is_command_position(prev_tokens: &[crate::lang::Token], src: &str) -> bool {
    // Walk backward skipping prefix assignments (`FOO=1 BAR=2 cmd`).
    let mut i = prev_tokens.len();
    while i > 0 {
        let tok = &prev_tokens[i - 1];
        match tok.kind {
            TokenKind::Pipe
            | TokenKind::PipeAnd
            | TokenKind::AndIf
            | TokenKind::OrIf
            | TokenKind::Semi
            | TokenKind::Amp
            | TokenKind::Newline
            | TokenKind::LParen => return true,
            TokenKind::Word => {
                let s = tok.slice(src);
                if matches!(s, "if" | "then" | "elif" | "else" | "do" | "while" | "!") {
                    return true;
                }
                if split_assignment(s).is_some() {
                    i -= 1;
                    continue;
                }
                return false;
            }
            _ => return false,
        }
    }
    true
}

fn complete_paths(raw_prefix: &str, cwd: &Path, home: Option<&Path>) -> Vec<CompletionCandidate> {
    // Unescape simple backslashes or leading quote for filesystem lookup.
    let unquoted = raw_prefix
        .trim_start_matches(['"', '\''])
        .replace("\\ ", " ");

    let (dir_display, file_prefix) = match unquoted.rfind('/') {
        Some(pos) => (&unquoted[..=pos], &unquoted[pos + 1..]),
        None => ("", unquoted.as_str()),
    };

    let search_dir: PathBuf = if dir_display.is_empty() {
        cwd.to_path_buf()
    } else {
        let expanded = expand_tilde_str(dir_display, home);
        if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        }
    };

    let show_hidden = file_prefix.starts_with('.');
    let Ok(entries) = fs::read_dir(&search_dir) else {
        return Vec::new();
    };

    let mut cands = Vec::new();
    for entry in entries.flatten() {
        let Ok(fname) = entry.file_name().into_string() else {
            continue;
        };
        if fname.starts_with('.') && !show_hidden {
            continue;
        }
        if !fname.starts_with(file_prefix) {
            continue;
        }
        let is_dir = entry.path().is_dir();
        let mut full = format!("{dir_display}{fname}");
        if is_dir {
            full.push('/');
        }
        let insert = escape_shell_path(&full);
        let display = if is_dir { format!("{fname}/") } else { fname };
        cands.push(CompletionCandidate {
            insert,
            display,
            kind: if is_dir {
                CompletionKind::Directory
            } else {
                CompletionKind::File
            },
        });
    }

    cands.sort_by(|a, b| {
        let a_dir = a.kind == CompletionKind::Directory;
        let b_dir = b.kind == CompletionKind::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.display.cmp(&b.display))
    });
    cands.truncate(64);
    cands
}

/// Escape spaces and shell metacharacters in completed paths so they round-trip safely.
pub fn escape_shell_path(path: &str) -> String {
    let needs_escape = path.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t' | '\'' | '"' | '\\' | '$' | '&' | '|' | ';' | '(' | ')' | '<' | '>' | '*' | '?' | '[' | ']'
        )
    });
    if !needs_escape {
        return path.to_string();
    }
    let mut out = String::with_capacity(path.len() + 4);
    for ch in path.chars() {
        if matches!(
            ch,
            ' ' | '\t' | '\'' | '"' | '\\' | '$' | '&' | '|' | ';' | '(' | ')' | '<' | '>' | '*' | '?' | '[' | ']'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn compute_lcp(cands: &[CompletionCandidate]) -> String {
    let Some(first) = cands.first() else {
        return String::new();
    };
    let mut lcp: Vec<char> = first.insert.chars().collect();
    for cand in &cands[1..] {
        let mut matched = 0;
        for (a, b) in lcp.iter().zip(cand.insert.chars()) {
            if *a == b {
                matched += 1;
            } else {
                break;
            }
        }
        lcp.truncate(matched);
        if lcp.is_empty() {
            break;
        }
    }
    lcp.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn completes_builtins_vars_and_paths_with_escaping() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("my file.txt"), "").unwrap();
        fs::write(tmp.path().join(".secret"), "").unwrap();

        let idx = PathCommandIndex::new();
        let vars = vec!["MY_VAR".into(), "MY_VALUE".into(), "OTHER".into()];
        let aliases = vec!["hi_alias".into()];

        // Command position completes builtin + alias.
        let r_cmd = complete_at_cursor("hi", 2, tmp.path(), None, &vars, &aliases, &idx);
        assert!(r_cmd.candidates.iter().any(|c| c.display == "history"));
        assert!(r_cmd.candidates.iter().any(|c| c.display == "hi_alias"));

        // Variable position completes `$MY_`.
        let r_var = complete_at_cursor("echo $MY_", 9, tmp.path(), None, &vars, &aliases, &idx);
        assert_eq!(r_var.candidates.len(), 2);
        assert_eq!(r_var.longest_common_prefix, "$MY_VA");

        // Path position escapes spaces and hides dotfiles unless prefixed with `.`.
        let r_path = complete_at_cursor("cat my", 6, tmp.path(), None, &vars, &aliases, &idx);
        assert_eq!(r_path.candidates.len(), 1);
        assert_eq!(r_path.candidates[0].insert, "my\\ file.txt");

        let r_all = complete_at_cursor("ls ", 3, tmp.path(), None, &vars, &aliases, &idx);
        assert!(r_all.candidates.iter().all(|c| !c.display.starts_with('.')));
        assert!(r_all.candidates.iter().any(|c| c.display == "src/"));
    }
}
