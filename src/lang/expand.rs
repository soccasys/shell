//! Pure POSIX word expansion: aliases, tilde, parameters (`$VAR`, `${VAR:-default}`, specials),
//! command substitution `$(...)`, unquoted field splitting, POSIX globbing, and quote removal.

use std::fs;
use std::path::{Path, PathBuf};

/// Read-only view of shell runtime state required during expansion.
pub trait ShellEnvView {
    fn get_var(&self, name: &str) -> Option<String>;
    fn get_alias(&self, name: &str) -> Option<&str>;
    fn last_status(&self) -> i32;
    fn shell_pid(&self) -> u32;
    fn last_bg_pid(&self) -> Option<u32>;
    fn arg0(&self) -> &str;
    fn positional_args(&self) -> &[String];
    fn home_dir(&self) -> Option<PathBuf>;
    fn cwd(&self) -> PathBuf;
}

/// Callback invoked for `$(...)` command substitutions, returning captured stdout.
pub type CommandCapture<'a> = &'a mut dyn FnMut(&str) -> String;

/// Expand a list of command words into final `argv` strings.
pub fn expand_words(
    words: &[String],
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
) -> Vec<String> {
    let mut out = Vec::new();
    for word in words {
        let mut expanded = expand_single_word(word, env, capture, true, true);
        out.append(&mut expanded);
    }
    out
}

/// Expand a single word without field splitting or globbing (used for assignment RHS,
/// redirection targets, and here-strings).
pub fn expand_scalar(
    word: &str,
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
) -> String {
    let parts = expand_single_word(word, env, capture, false, false);
    parts.into_iter().next().unwrap_or_default()
}

/// Expand leading command alias (single level with cycle guard).
pub fn expand_alias_prefix(src: &str, env: &dyn ShellEnvView) -> String {
    let trimmed = src.trim_start();
    if trimmed.is_empty() {
        return src.to_string();
    }
    let first_end = trimmed
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '|' | '&' | ';' | '<' | '>' | '('))
        .unwrap_or(trimmed.len());
    let first = &trimmed[..first_end];
    if let Some(replacement) = env.get_alias(first) {
        let leading_ws_len = src.len() - trimmed.len();
        let mut result = String::with_capacity(src.len() + replacement.len());
        result.push_str(&src[..leading_ws_len]);
        result.push_str(replacement);
        result.push_str(&trimmed[first_end..]);
        result
    } else {
        src.to_string()
    }
}

#[derive(Debug, Clone)]
struct Piece {
    text: String,
    quoted: bool,
}

fn expand_single_word(
    word: &str,
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
    do_split: bool,
    do_glob: bool,
) -> Vec<String> {
    // Tilde expansion applies only to an unquoted leading `~` or `~/...`.
    let tilde_word: String;
    let src = if word == "~" || word.starts_with("~/") {
        if let Some(home) = env.home_dir() {
            let mut s = home.display().to_string();
            if word.len() > 1 {
                s.push_str(&word[1..]);
            }
            tilde_word = s;
            // Treat expanded home prefix as quoted so spaces in $HOME aren't split.
            if word == "~" {
                return vec![tilde_word];
            }
            let rest = &word[1..];
            let mut pieces = vec![Piece {
                text: home.display().to_string(),
                quoted: true,
            }];
            pieces.extend(parse_pieces(rest, env, capture));
            return finalize_pieces(pieces, &env.cwd(), do_split, do_glob);
        } else {
            word
        }
    } else {
        word
    };

    // Special case: `"$@"` expands to one argument per positional arg (or zero if empty).
    if src == "\"$@\"" && do_split {
        return env.positional_args().to_vec();
    }

    let pieces = parse_pieces(src, env, capture);
    finalize_pieces(pieces, &env.cwd(), do_split, do_glob)
}

fn parse_pieces(
    src: &str,
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
) -> Vec<Piece> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut pieces = Vec::new();
    let mut cur = String::new();

    let flush = |pieces: &mut Vec<Piece>, cur: &mut String, quoted: bool| {
        if !cur.is_empty() {
            pieces.push(Piece {
                text: std::mem::take(cur),
                quoted,
            });
        }
    };

    while i < len {
        match bytes[i] {
            b'\\' => {
                flush(&mut pieces, &mut cur, false);
                i += 1;
                if i < len {
                    if bytes[i] == b'\n' {
                        i += 1;
                    } else {
                        let ch = src[i..].chars().next().unwrap();
                        pieces.push(Piece {
                            text: ch.to_string(),
                            quoted: true,
                        });
                        i += ch.len_utf8();
                    }
                }
            }
            b'\'' => {
                flush(&mut pieces, &mut cur, false);
                i += 1;
                let start = i;
                while i < len && bytes[i] != b'\'' {
                    i += 1;
                }
                pieces.push(Piece {
                    text: src[start..i].to_string(),
                    quoted: true,
                });
                if i < len {
                    i += 1;
                }
            }
            b'"' => {
                flush(&mut pieces, &mut cur, false);
                i += 1;
                let mut dq = String::new();
                while i < len && bytes[i] != b'"' {
                    match bytes[i] {
                        b'\\' => {
                            i += 1;
                            if i < len {
                                let next = bytes[i];
                                if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                                    dq.push(next as char);
                                    i += 1;
                                } else if next == b'\n' {
                                    i += 1;
                                } else {
                                    dq.push('\\');
                                    let ch = src[i..].chars().next().unwrap();
                                    dq.push(ch);
                                    i += ch.len_utf8();
                                }
                            }
                        }
                        b'$' => {
                            let val = expand_dollar(src, &mut i, env, capture);
                            dq.push_str(&val);
                        }
                        _ => {
                            let ch = src[i..].chars().next().unwrap();
                            dq.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
                if i < len {
                    i += 1;
                }
                pieces.push(Piece {
                    text: dq,
                    quoted: true,
                });
            }
            b'$' => {
                let val = expand_dollar(src, &mut i, env, capture);
                cur.push_str(&val);
            }
            _ => {
                let ch = src[i..].chars().next().unwrap();
                cur.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    flush(&mut pieces, &mut cur, false);
    pieces
}

fn expand_dollar(
    src: &str,
    i: &mut usize,
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    *i += 1; // skip '$'
    if *i >= len {
        return "$".to_string();
    }

    match bytes[*i] {
        b'(' => {
            // Command substitution $(...)
            *i += 1;
            let start = *i;
            let mut depth = 1usize;
            while *i < len && depth > 0 {
                match bytes[*i] {
                    b'(' => {
                        depth += 1;
                        *i += 1;
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            let inner = &src[start..*i];
                            *i += 1;
                            let raw = capture(inner);
                            return raw.trim_end_matches('\n').to_string();
                        }
                        *i += 1;
                    }
                    b'\'' => {
                        *i += 1;
                        while *i < len && bytes[*i] != b'\'' {
                            *i += 1;
                        }
                        if *i < len {
                            *i += 1;
                        }
                    }
                    b'"' => {
                        *i += 1;
                        while *i < len && bytes[*i] != b'"' {
                            if bytes[*i] == b'\\' && *i + 1 < len {
                                *i += 2;
                            } else {
                                *i += 1;
                            }
                        }
                        if *i < len {
                            *i += 1;
                        }
                    }
                    b'\\' if *i + 1 < len => {
                        *i += 2;
                    }
                    _ => {
                        *i += 1;
                    }
                }
            }
            let inner = &src[start..*i];
            capture(inner).trim_end_matches('\n').to_string()
        }
        b'{' => {
            // Braced parameter expansion ${VAR}, ${VAR:-default}, ${VAR:+alt}
            *i += 1;
            let start = *i;
            let mut depth = 1usize;
            while *i < len && depth > 0 {
                match bytes[*i] {
                    b'{' => {
                        depth += 1;
                        *i += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            let inner = &src[start..*i];
                            *i += 1;
                            return expand_braced(inner, env, capture);
                        }
                        *i += 1;
                    }
                    _ => {
                        *i += 1;
                    }
                }
            }
            expand_braced(&src[start..*i], env, capture)
        }
        b'?' => {
            *i += 1;
            env.last_status().to_string()
        }
        b'$' => {
            *i += 1;
            env.shell_pid().to_string()
        }
        b'!' => {
            *i += 1;
            env.last_bg_pid().map(|p| p.to_string()).unwrap_or_default()
        }
        b'#' => {
            *i += 1;
            env.positional_args().len().to_string()
        }
        b'@' | b'*' => {
            *i += 1;
            env.positional_args().join(" ")
        }
        b'0' => {
            *i += 1;
            env.arg0().to_string()
        }
        b'1'..=b'9' => {
            let idx = (bytes[*i] - b'1') as usize;
            *i += 1;
            env.positional_args()
                .get(idx)
                .cloned()
                .unwrap_or_default()
        }
        b if b.is_ascii_alphabetic() || b == b'_' => {
            let start = *i;
            while *i < len && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'_') {
                *i += 1;
            }
            let name = &src[start..*i];
            env.get_var(name).unwrap_or_default()
        }
        _ => "$".to_string(),
    }
}

fn expand_braced(
    inner: &str,
    env: &dyn ShellEnvView,
    capture: CommandCapture<'_>,
) -> String {
    if let Some((name, default)) = inner.split_once(":-") {
        let val = lookup_param(name, env);
        if val.as_deref().is_some_and(|v| !v.is_empty()) {
            val.unwrap_or_default()
        } else {
            expand_scalar(default, env, capture)
        }
    } else if let Some((name, alt)) = inner.split_once(":+") {
        let val = lookup_param(name, env);
        if val.as_deref().is_some_and(|v| !v.is_empty()) {
            expand_scalar(alt, env, capture)
        } else {
            String::new()
        }
    } else if let Some((name, default)) = inner.split_once('-') {
        match lookup_param(name, env) {
            Some(v) => v,
            None => expand_scalar(default, env, capture),
        }
    } else {
        lookup_param(inner, env).unwrap_or_default()
    }
}

fn lookup_param(name: &str, env: &dyn ShellEnvView) -> Option<String> {
    match name {
        "?" => Some(env.last_status().to_string()),
        "$" => Some(env.shell_pid().to_string()),
        "!" => env.last_bg_pid().map(|p| p.to_string()),
        "#" => Some(env.positional_args().len().to_string()),
        "@" | "*" => Some(env.positional_args().join(" ")),
        "0" => Some(env.arg0().to_string()),
        _ if name.len() == 1 && name.as_bytes()[0].is_ascii_digit() => {
            let idx = (name.as_bytes()[0] - b'1') as usize;
            env.positional_args().get(idx).cloned()
        }
        _ => env.get_var(name),
    }
}

fn finalize_pieces(
    pieces: Vec<Piece>,
    cwd: &Path,
    do_split: bool,
    do_glob: bool,
) -> Vec<String> {
    if pieces.is_empty() {
        return Vec::new();
    }
    let has_any_quoted = pieces.iter().any(|p| p.quoted);

    // Field splitting: only split unquoted pieces on ASCII whitespace.
    let mut words: Vec<Vec<Piece>> = Vec::new();
    if do_split {
        let mut current: Vec<Piece> = Vec::new();
        for p in pieces {
            if p.quoted {
                current.push(p);
            } else {
                let mut seg = String::new();
                for ch in p.text.chars() {
                    if ch.is_ascii_whitespace() {
                        if !seg.is_empty() {
                            current.push(Piece {
                                text: std::mem::take(&mut seg),
                                quoted: false,
                            });
                        }
                        if !current.is_empty() {
                            words.push(std::mem::take(&mut current));
                        }
                    } else {
                        seg.push(ch);
                    }
                }
                if !seg.is_empty() {
                    current.push(Piece {
                        text: seg,
                        quoted: false,
                    });
                }
            }
        }
        if !current.is_empty() {
            words.push(current);
        } else if words.is_empty() && has_any_quoted {
            words.push(vec![Piece {
                text: String::new(),
                quoted: true,
            }]);
        }
    } else {
        words.push(pieces);
    }

    let mut result = Vec::new();
    for word_pieces in words {
        let has_unquoted_glob = do_glob
            && word_pieces
                .iter()
                .any(|p| !p.quoted && p.text.chars().any(|c| matches!(c, '*' | '?' | '[')));
        if has_unquoted_glob {
            let matches = expand_glob_pieces(&word_pieces, cwd);
            if matches.is_empty() {
                let literal: String = word_pieces.iter().map(|p| p.text.as_str()).collect();
                result.push(literal);
            } else {
                result.extend(matches);
            }
        } else {
            let literal: String = word_pieces.iter().map(|p| p.text.as_str()).collect();
            result.push(literal);
        }
    }
    result
}

/// Segment-by-segment POSIX pathname globbing (`*`, `?`, `[abc]`, `[a-z]`, `[!a-z]`).
#[derive(Debug, Clone)]
enum GlobChar {
    Lit(char),
    Star,
    Question,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

fn expand_glob_pieces(pieces: &[Piece], cwd: &Path) -> Vec<String> {
    // Convert pieces into tagged characters (quoted chars are always literal).
    let mut tagged: Vec<(char, bool)> = Vec::new();
    for p in pieces {
        for ch in p.text.chars() {
            tagged.push((ch, p.quoted));
        }
    }

    let is_abs = tagged.first().is_some_and(|&(c, _)| c == '/');
    let trailing_slash = tagged.len() > 1 && tagged.last().is_some_and(|&(c, _)| c == '/');

    // Split on '/' into path segments.
    let mut segments: Vec<Vec<(char, bool)>> = Vec::new();
    let mut cur = Vec::new();
    for item in tagged {
        if item.0 == '/' {
            if !cur.is_empty() {
                segments.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(item);
        }
    }
    if !cur.is_empty() {
        segments.push(cur);
    }

    let mut candidates: Vec<(PathBuf, String)> = if is_abs {
        vec![(PathBuf::from("/"), "/".to_string())]
    } else {
        vec![(cwd.to_path_buf(), String::new())]
    };

    for seg in &segments {
        let seg_has_glob = seg
            .iter()
            .any(|&(c, q)| !q && matches!(c, '*' | '?' | '['));
        let mut next_candidates = Vec::new();

        if !seg_has_glob {
            let name: String = seg.iter().map(|&(c, _)| c).collect();
            for (fs_path, disp) in candidates {
                let child = fs_path.join(&name);
                if child.symlink_metadata().is_ok() {
                    let next_disp = join_display(&disp, &name, is_abs);
                    next_candidates.push((child, next_disp));
                }
            }
        } else {
            let pattern = compile_glob_segment(seg);
            let match_dotfiles = seg.first().is_some_and(|&(c, _)| c == '.');
            for (fs_path, disp) in candidates {
                let Ok(entries) = fs::read_dir(&fs_path) else {
                    continue;
                };
                let mut matched_names: Vec<(PathBuf, String)> = Vec::new();
                for entry in entries.flatten() {
                    let Ok(fname) = entry.file_name().into_string() else {
                        continue;
                    };
                    if fname.starts_with('.') && !match_dotfiles {
                        continue;
                    }
                    if glob_matches(&pattern, &fname) {
                        matched_names.push((entry.path(), fname));
                    }
                }
                matched_names.sort_by(|a, b| a.1.cmp(&b.1));
                for (child, fname) in matched_names {
                    let next_disp = join_display(&disp, &fname, is_abs);
                    next_candidates.push((child, next_disp));
                }
            }
        }

        candidates = next_candidates;
        if candidates.is_empty() {
            return Vec::new();
        }
    }

    let mut out = Vec::new();
    for (fs_path, mut disp) in candidates {
        if trailing_slash {
            if !fs_path.is_dir() {
                continue;
            }
            if !disp.ends_with('/') {
                disp.push('/');
            }
        }
        out.push(disp);
    }
    out.sort();
    out
}

fn join_display(base: &str, name: &str, is_abs: bool) -> String {
    if base.is_empty() {
        name.to_string()
    } else if base == "/" && is_abs {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    }
}

fn compile_glob_segment(seg: &[(char, bool)]) -> Vec<GlobChar> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < seg.len() {
        let (ch, quoted) = seg[i];
        if quoted {
            out.push(GlobChar::Lit(ch));
            i += 1;
            continue;
        }
        match ch {
            '*' => {
                out.push(GlobChar::Star);
                i += 1;
            }
            '?' => {
                out.push(GlobChar::Question);
                i += 1;
            }
            '[' => {
                if let Some((cls, next_i)) = parse_char_class(seg, i + 1) {
                    out.push(cls);
                    i = next_i;
                } else {
                    out.push(GlobChar::Lit('['));
                    i += 1;
                }
            }
            _ => {
                out.push(GlobChar::Lit(ch));
                i += 1;
            }
        }
    }
    out
}

fn parse_char_class(seg: &[(char, bool)], mut i: usize) -> Option<(GlobChar, usize)> {
    if i >= seg.len() {
        return None;
    }
    let mut negated = false;
    if matches!(seg[i].0, '!' | '^') && !seg[i].1 {
        negated = true;
        i += 1;
    }
    let mut ranges = Vec::new();
    let start_i = i;
    while i < seg.len() {
        let (ch, quoted) = seg[i];
        if ch == ']' && !quoted && i > start_i {
            return Some((GlobChar::Class { negated, ranges }, i + 1));
        }
        if i + 2 < seg.len() && seg[i + 1].0 == '-' && !seg[i + 1].1 && seg[i + 2].0 != ']' {
            ranges.push((ch, seg[i + 2].0));
            i += 3;
        } else {
            ranges.push((ch, ch));
            i += 1;
        }
    }
    None
}

fn glob_matches(pattern: &[GlobChar], text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < chars.len() {
        if pi < pattern.len() {
            match &pattern[pi] {
                GlobChar::Lit(c) if *c == chars[ti] => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                GlobChar::Question => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                GlobChar::Class { negated, ranges } => {
                    let hit = ranges
                        .iter()
                        .any(|&(lo, hi)| chars[ti] >= lo && chars[ti] <= hi);
                    if hit != *negated {
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                }
                GlobChar::Star => {
                    star_pi = Some(pi);
                    star_ti = ti;
                    pi += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pattern.len() && matches!(pattern[pi], GlobChar::Star) {
        pi += 1;
    }
    pi == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    struct MockEnv {
        vars: HashMap<String, String>,
        aliases: HashMap<String, String>,
        cwd: PathBuf,
        home: PathBuf,
        status: i32,
        args: Vec<String>,
    }

    impl ShellEnvView for MockEnv {
        fn get_var(&self, name: &str) -> Option<String> {
            self.vars.get(name).cloned()
        }
        fn get_alias(&self, name: &str) -> Option<&str> {
            self.aliases.get(name).map(String::as_str)
        }
        fn last_status(&self) -> i32 {
            self.status
        }
        fn shell_pid(&self) -> u32 {
            4242
        }
        fn last_bg_pid(&self) -> Option<u32> {
            Some(9999)
        }
        fn arg0(&self) -> &str {
            "shell"
        }
        fn positional_args(&self) -> &[String] {
            &self.args
        }
        fn home_dir(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn cwd(&self) -> PathBuf {
            self.cwd.clone()
        }
    }

    #[test]
    fn expands_vars_defaults_specials_tilde_and_command_subst() {
        let tmp = TempDir::new().unwrap();
        let mut vars = HashMap::new();
        vars.insert("FOO".into(), "bar".into());
        let env = MockEnv {
            vars,
            aliases: HashMap::new(),
            cwd: tmp.path().to_path_buf(),
            home: PathBuf::from("/home/tester"),
            status: 7,
            args: vec!["one".into(), "two".into()],
        };
        let mut cap = |cmd: &str| format!("OUT:{cmd}\n\n");
        let words = vec![
            "~/proj".into(),
            "$FOO".into(),
            "${MISSING:-fallback}".into(),
            "${FOO:+present}".into(),
            "$?".into(),
            "$(echo hi)".into(),
            "'$FOO'".into(),
        ];
        let got = expand_words(&words, &env, &mut cap);
        assert_eq!(
            got,
            vec![
                "/home/tester/proj",
                "bar",
                "fallback",
                "present",
                "7",
                "OUT:echo",
                "hi",
                "$FOO",
            ]
        );
    }

    #[test]
    fn expands_globs_respecting_quotes_and_dotfiles() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.rs"), "").unwrap();
        fs::write(tmp.path().join("b.rs"), "").unwrap();
        fs::write(tmp.path().join(".hidden.rs"), "").unwrap();

        let env = MockEnv {
            vars: HashMap::new(),
            aliases: HashMap::new(),
            cwd: tmp.path().to_path_buf(),
            home: tmp.path().to_path_buf(),
            status: 0,
            args: Vec::new(),
        };
        let mut cap = |_: &str| String::new();
        let got = expand_words(&["*.rs".into(), "'*.rs'".into(), "*.none".into()], &env, &mut cap);
        assert_eq!(got, vec!["a.rs", "b.rs", "*.rs", "*.none"]);
    }
}
