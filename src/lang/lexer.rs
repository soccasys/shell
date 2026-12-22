//! Span-preserving, error-tolerant shell lexer shared by parsing, live TUI syntax highlighting,
//! and Tab completion.

use std::ops::Range;

/// Kind of token emitted by [`lex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    Pipe,           // |
    PipeAnd,        // |&
    AndIf,          // &&
    OrIf,           // ||
    Semi,           // ;
    Amp,            // &
    Newline,        // \n
    LParen,         // (
    RParen,         // )
    RedirIn,        // <
    RedirOut,       // >
    RedirAppend,    // >>
    RedirErr,       // 2>
    RedirErrAppend, // 2>>
    RedirErrToOut,  // 2>&1
    RedirOutToErr,  // 1>&2
    RedirBoth,      // &>
    RedirBothAppend,// &>>
    HereString,     // <<<
    Comment,        // # ...
    IncompleteQuote(char),
    IncompleteEscape,
    IncompleteSubst,
}

/// One lexed token with its exact UTF-8 byte span in the source input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Range<usize>,
}

impl Token {
    pub fn slice<'a>(&self, src: &'a str) -> &'a str {
        &src[self.span.clone()]
    }

    pub fn is_redir(&self) -> bool {
        matches!(
            self.kind,
            TokenKind::RedirIn
                | TokenKind::RedirOut
                | TokenKind::RedirAppend
                | TokenKind::RedirErr
                | TokenKind::RedirErrAppend
                | TokenKind::RedirErrToOut
                | TokenKind::RedirOutToErr
                | TokenKind::RedirBoth
                | TokenKind::RedirBothAppend
                | TokenKind::HereString
        )
    }
}

/// Lex `src` into tokens with exact byte spans. Never panics on any UTF-8 input.
pub fn lex(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];

        // Skip horizontal whitespace.
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }

        // Line continuation outside a word (`\<newline>`).
        if b == b'\\' && i + 1 < len && bytes[i + 1] == b'\n' {
            i += 2;
            continue;
        }

        // Newline token.
        if b == b'\n' {
            tokens.push(Token {
                kind: TokenKind::Newline,
                span: i..i + 1,
            });
            i += 1;
            continue;
        }

        // Comment (at token start).
        if b == b'#' {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Comment,
                span: start..i,
            });
            continue;
        }

        // FD-prefixed redirections at word boundary (`2>&1`, `1>&2`, `2>>`, `2>`).
        if (b == b'2' || b == b'1') && i + 1 < len && bytes[i + 1] == b'>' {
            if b == b'2' && src[i..].starts_with("2>&1") {
                tokens.push(Token {
                    kind: TokenKind::RedirErrToOut,
                    span: i..i + 4,
                });
                i += 4;
                continue;
            }
            if b == b'1' && src[i..].starts_with("1>&2") {
                tokens.push(Token {
                    kind: TokenKind::RedirOutToErr,
                    span: i..i + 4,
                });
                i += 4;
                continue;
            }
            if b == b'2' && src[i..].starts_with("2>>") {
                tokens.push(Token {
                    kind: TokenKind::RedirErrAppend,
                    span: i..i + 3,
                });
                i += 3;
                continue;
            }
            if b == b'2' {
                tokens.push(Token {
                    kind: TokenKind::RedirErr,
                    span: i..i + 2,
                });
                i += 2;
                continue;
            }
        }

        // Operators and redirections.
        match b {
            b'|' => {
                if i + 1 < len && bytes[i + 1] == b'|' {
                    tokens.push(Token {
                        kind: TokenKind::OrIf,
                        span: i..i + 2,
                    });
                    i += 2;
                } else if i + 1 < len && bytes[i + 1] == b'&' {
                    tokens.push(Token {
                        kind: TokenKind::PipeAnd,
                        span: i..i + 2,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Pipe,
                        span: i..i + 1,
                    });
                    i += 1;
                }
                continue;
            }
            b'&' => {
                if src[i..].starts_with("&>>") {
                    tokens.push(Token {
                        kind: TokenKind::RedirBothAppend,
                        span: i..i + 3,
                    });
                    i += 3;
                } else if i + 1 < len && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::RedirBoth,
                        span: i..i + 2,
                    });
                    i += 2;
                } else if i + 1 < len && bytes[i + 1] == b'&' {
                    tokens.push(Token {
                        kind: TokenKind::AndIf,
                        span: i..i + 2,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Amp,
                        span: i..i + 1,
                    });
                    i += 1;
                }
                continue;
            }
            b';' => {
                tokens.push(Token {
                    kind: TokenKind::Semi,
                    span: i..i + 1,
                });
                i += 1;
                continue;
            }
            b'(' => {
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    span: i..i + 1,
                });
                i += 1;
                continue;
            }
            b')' => {
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    span: i..i + 1,
                });
                i += 1;
                continue;
            }
            b'<' => {
                if src[i..].starts_with("<<<") {
                    tokens.push(Token {
                        kind: TokenKind::HereString,
                        span: i..i + 3,
                    });
                    i += 3;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::RedirIn,
                        span: i..i + 1,
                    });
                    i += 1;
                }
                continue;
            }
            b'>' => {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    tokens.push(Token {
                        kind: TokenKind::RedirAppend,
                        span: i..i + 2,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::RedirOut,
                        span: i..i + 1,
                    });
                    i += 1;
                }
                continue;
            }
            _ => {}
        }

        // Otherwise, scan a word (which may contain quotes, escapes, `$(...)`, `${...}`).
        let start = i;
        let kind = scan_word(src, &mut i);
        tokens.push(Token {
            kind,
            span: start..i,
        });
    }

    tokens
}

fn is_word_break(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')'
    )
}

fn scan_word(src: &str, i: &mut usize) -> TokenKind {
    let bytes = src.as_bytes();
    let len = bytes.len();

    while *i < len {
        let b = bytes[*i];
        if is_word_break(b) {
            break;
        }
        match b {
            b'\\' => {
                *i += 1;
                if *i >= len {
                    return TokenKind::IncompleteEscape;
                }
                // Advance past the escaped UTF-8 char.
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
            b'\'' => {
                *i += 1;
                let mut closed = false;
                while *i < len {
                    if bytes[*i] == b'\'' {
                        *i += 1;
                        closed = true;
                        break;
                    }
                    *i += 1;
                }
                if !closed {
                    return TokenKind::IncompleteQuote('\'');
                }
            }
            b'"' => {
                if !scan_double_quoted(src, i) {
                    return TokenKind::IncompleteQuote('"');
                }
            }
            b'$' if *i + 1 < len && bytes[*i + 1] == b'(' => {
                if !scan_cmd_subst(src, i) {
                    return TokenKind::IncompleteSubst;
                }
            }
            b'$' if *i + 1 < len && bytes[*i + 1] == b'{' => {
                if !scan_brace_param(src, i) {
                    return TokenKind::IncompleteSubst;
                }
            }
            _ => {
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
        }
    }

    TokenKind::Word
}

fn scan_double_quoted(src: &str, i: &mut usize) -> bool {
    let bytes = src.as_bytes();
    let len = bytes.len();
    *i += 1; // skip opening '"'
    while *i < len {
        match bytes[*i] {
            b'"' => {
                *i += 1;
                return true;
            }
            b'\\' => {
                *i += 1;
                if *i >= len {
                    return false;
                }
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
            b'$' if *i + 1 < len && bytes[*i + 1] == b'(' => {
                if !scan_cmd_subst(src, i) {
                    return false;
                }
            }
            b'$' if *i + 1 < len && bytes[*i + 1] == b'{' => {
                if !scan_brace_param(src, i) {
                    return false;
                }
            }
            _ => {
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
        }
    }
    false
}

fn scan_cmd_subst(src: &str, i: &mut usize) -> bool {
    let bytes = src.as_bytes();
    let len = bytes.len();
    *i += 2; // skip "$("
    let mut depth = 1usize;
    while *i < len && depth > 0 {
        match bytes[*i] {
            b'(' => {
                depth += 1;
                *i += 1;
            }
            b')' => {
                depth -= 1;
                *i += 1;
            }
            b'\\' => {
                *i += 1;
                if *i < len {
                    let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                    *i += ch_len;
                }
            }
            b'\'' => {
                *i += 1;
                while *i < len && bytes[*i] != b'\'' {
                    *i += 1;
                }
                if *i < len {
                    *i += 1;
                } else {
                    return false;
                }
            }
            b'"' => {
                if !scan_double_quoted(src, i) {
                    return false;
                }
            }
            b'#' if *i == 0 || matches!(bytes[*i - 1], b' ' | b'\t' | b'\n' | b';' | b'(') => {
                while *i < len && bytes[*i] != b'\n' {
                    *i += 1;
                }
            }
            _ => {
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
        }
    }
    depth == 0
}

fn scan_brace_param(src: &str, i: &mut usize) -> bool {
    let bytes = src.as_bytes();
    let len = bytes.len();
    *i += 2; // skip "${"
    let mut depth = 1usize;
    while *i < len && depth > 0 {
        match bytes[*i] {
            b'{' => {
                depth += 1;
                *i += 1;
            }
            b'}' => {
                depth -= 1;
                *i += 1;
            }
            b'\\' => {
                *i += 1;
                if *i < len {
                    let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                    *i += ch_len;
                }
            }
            b'\'' => {
                *i += 1;
                while *i < len && bytes[*i] != b'\'' {
                    *i += 1;
                }
                if *i < len {
                    *i += 1;
                } else {
                    return false;
                }
            }
            b'"' => {
                if !scan_double_quoted(src, i) {
                    return false;
                }
            }
            _ => {
                let ch_len = src[*i..].chars().next().map_or(1, char::len_utf8);
                *i += ch_len;
            }
        }
    }
    depth == 0
}

/// Returns `true` if `word` has the syntactic form `NAME=VALUE` where `NAME` is a valid
/// POSIX identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn split_assignment(word: &str) -> Option<(&str, &str)> {
    let eq = word.find('=')?;
    if eq == 0 {
        return None;
    }
    let name = &word[..eq];
    let mut chars = name.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((name, &word[eq + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_pipes_redirs_quotes_and_nested_substitutions() {
        let src = r#"FOO="a $(echo 'hi)')" cmd 2>&1 |& grep -E "foo" >>> out <<< "in" # note"#;
        let toks = lex(src);
        let kinds: Vec<&TokenKind> = toks.iter().map(|t| &t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                &TokenKind::Word,
                &TokenKind::Word,
                &TokenKind::RedirErrToOut,
                &TokenKind::PipeAnd,
                &TokenKind::Word,
                &TokenKind::Word,
                &TokenKind::Word,
                &TokenKind::RedirAppend,
                &TokenKind::RedirOut,
                &TokenKind::Word,
                &TokenKind::HereString,
                &TokenKind::Word,
                &TokenKind::Comment,
            ]
        );
        assert_eq!(toks[0].slice(src), r#"FOO="a $(echo 'hi)')""#);
    }

    #[test]
    fn flags_incomplete_quotes_and_substitutions_without_panicking() {
        let t1 = lex("echo 'unclosed");
        assert!(matches!(t1.last().unwrap().kind, TokenKind::IncompleteQuote('\'')));
        let t2 = lex("echo \"$(foo bar");
        assert!(matches!(t2.last().unwrap().kind, TokenKind::IncompleteQuote('"')));
        let t3 = lex("echo $(foo bar");
        assert!(matches!(t3.last().unwrap().kind, TokenKind::IncompleteSubst));
        let t4 = lex("echo trailing\\");
        assert!(matches!(t4.last().unwrap().kind, TokenKind::IncompleteEscape));
    }
}
