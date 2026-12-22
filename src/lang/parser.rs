//! Recursive-descent parser and multiline completeness detector for `shell` (`FR-1`–`FR-3`).

use thiserror::Error;

use crate::lang::ast::{
    AndOrList, AndOrOp, Command, ListItem, Pipeline, PipelineStage, Program, Redir, RedirKind,
    SimpleCommand,
};
use crate::lang::lexer::{Token, TokenKind, lex, split_assignment};

/// Whether a command buffer is syntactically complete or awaits more lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Completeness {
    Complete,
    Incomplete(&'static str),
}

/// Syntax error returned by [`parse`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("incomplete input: {0}")]
    Incomplete(&'static str),
    #[error("syntax error near `{near}`: {message}")]
    Unexpected { near: String, message: String },
}

/// Parse `src` into a [`Program`].
pub fn parse(src: &str) -> Result<Program, ParseError> {
    let raw_tokens = lex(src);

    // Check for lexer-level incomplete tokens first.
    for tok in &raw_tokens {
        match tok.kind {
            TokenKind::IncompleteQuote('\'') => return Err(ParseError::Incomplete("unclosed '")),
            TokenKind::IncompleteQuote('"') => return Err(ParseError::Incomplete("unclosed \"")),
            TokenKind::IncompleteQuote(_) => return Err(ParseError::Incomplete("unclosed quote")),
            TokenKind::IncompleteEscape => {
                return Err(ParseError::Incomplete("trailing backslash"));
            }
            TokenKind::IncompleteSubst => {
                return Err(ParseError::Incomplete("unclosed substitution"));
            }
            _ => {}
        }
    }

    // Strip comments for parsing while keeping spans intact.
    let tokens: Vec<Token> = raw_tokens
        .into_iter()
        .filter(|t| t.kind != TokenKind::Comment)
        .collect();

    let mut parser = Parser {
        src,
        tokens: &tokens,
        pos: 0,
    };
    let prog = parser.parse_program(&[])?;
    if !parser.is_eof() {
        let near = parser.peek_slice().to_string();
        return Err(ParseError::Unexpected {
            near,
            message: "unexpected trailing token".into(),
        });
    }
    Ok(prog)
}

/// Determine whether interactive input is complete (ready to run) or needs another line.
pub fn check_completeness(src: &str) -> Completeness {
    // Explicit line continuation at end of buffer (`\` right before EOF or `\` + `\n` at EOF).
    if src.ends_with("\\\n") {
        return Completeness::Incomplete("line continuation");
    }
    match parse(src) {
        Ok(_) => Completeness::Complete,
        Err(ParseError::Incomplete(reason)) => Completeness::Incomplete(reason),
        // Genuine syntax errors are "complete" so Enter executes and reports the syntax error
        // rather than trapping the user in endless multiline prompts.
        Err(ParseError::Unexpected { .. }) => Completeness::Complete,
    }
}

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_kind(&self) -> Option<&TokenKind> {
        self.peek().map(|t| &t.kind)
    }

    fn peek_slice(&self) -> &'a str {
        self.peek().map_or("EOF", |t| t.slice(self.src))
    }

    fn peek_word(&self) -> Option<&'a str> {
        match self.peek() {
            Some(t) if t.kind == TokenKind::Word => Some(t.slice(self.src)),
            _ => None,
        }
    }

    fn advance(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek_kind(), Some(TokenKind::Newline)) {
            self.pos += 1;
        }
    }

    fn at_stop_word(&self, stop_words: &[&str]) -> bool {
        if let Some(w) = self.peek_word() {
            stop_words.contains(&w)
        } else {
            false
        }
    }

    fn parse_program(&mut self, stop_words: &[&str]) -> Result<Program, ParseError> {
        let mut items = Vec::new();
        loop {
            while matches!(self.peek_kind(), Some(TokenKind::Newline | TokenKind::Semi)) {
                self.pos += 1;
            }
            if self.is_eof()
                || matches!(self.peek_kind(), Some(TokenKind::RParen))
                || self.at_stop_word(stop_words)
            {
                break;
            }

            let start_byte = self.peek().map_or(self.src.len(), |t| t.span.start);
            let and_or = self.parse_and_or()?;
            let mut background = false;
            let end_byte = if self.pos > 0 {
                self.tokens[self.pos - 1].span.end
            } else {
                start_byte
            };

            match self.peek_kind() {
                Some(TokenKind::Amp) => {
                    background = true;
                    self.pos += 1;
                }
                Some(TokenKind::Semi | TokenKind::Newline) => {
                    self.pos += 1;
                }
                None | Some(TokenKind::RParen) => {}
                Some(_) if self.at_stop_word(stop_words) => {}
                Some(_) => {
                    return Err(ParseError::Unexpected {
                        near: self.peek_slice().to_string(),
                        message: "expected command separator".into(),
                    });
                }
            }

            items.push(ListItem {
                and_or,
                background,
                source: self.src[start_byte..end_byte].trim().to_string(),
            });
        }
        Ok(Program { items })
    }

    fn parse_and_or(&mut self) -> Result<AndOrList, ParseError> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            let op = match self.peek_kind() {
                Some(TokenKind::AndIf) => AndOrOp::And,
                Some(TokenKind::OrIf) => AndOrOp::Or,
                _ => break,
            };
            self.pos += 1;
            self.skip_newlines();
            if self.is_eof() {
                return Err(ParseError::Incomplete("expected command after && or ||"));
            }
            let next = self.parse_pipeline()?;
            rest.push((op, next));
        }
        Ok(AndOrList { first, rest })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, ParseError> {
        let mut negated = false;
        if self.peek_word() == Some("!") {
            negated = true;
            self.pos += 1;
            self.skip_newlines();
            if self.is_eof() {
                return Err(ParseError::Incomplete("expected command after !"));
            }
        }

        let mut stages = Vec::new();
        loop {
            let command = self.parse_command()?;
            let pipe = match self.peek_kind() {
                Some(TokenKind::Pipe) => Some(false),
                Some(TokenKind::PipeAnd) => Some(true),
                _ => None,
            };
            if let Some(pipe_stderr) = pipe {
                stages.push(PipelineStage {
                    command,
                    pipe_stderr,
                });
                self.pos += 1;
                self.skip_newlines();
                if self.is_eof() {
                    return Err(ParseError::Incomplete("expected command after pipe"));
                }
            } else {
                stages.push(PipelineStage {
                    command,
                    pipe_stderr: false,
                });
                break;
            }
        }

        Ok(Pipeline { negated, stages })
    }

    fn parse_command(&mut self) -> Result<Command, ParseError> {
        match self.peek_kind() {
            Some(TokenKind::LParen) => return self.parse_subshell(),
            Some(TokenKind::Word) => match self.peek_word() {
                Some("if") => return self.parse_if(),
                Some("for") => return self.parse_for(),
                Some("while") => return self.parse_while(),
                _ => {}
            },
            _ => {}
        }
        self.parse_simple_command()
    }

    fn parse_subshell(&mut self) -> Result<Command, ParseError> {
        self.pos += 1; // '('
        let body = self.parse_program(&[])?;
        match self.peek_kind() {
            Some(TokenKind::RParen) => {
                self.pos += 1;
            }
            None => return Err(ParseError::Incomplete("unclosed subshell '('")),
            Some(_) => {
                return Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "expected ')' to close subshell".into(),
                });
            }
        }
        let redirs = self.parse_trailing_redirs()?;
        Ok(Command::Subshell { body, redirs })
    }

    fn parse_if(&mut self) -> Result<Command, ParseError> {
        self.pos += 1; // 'if'
        let mut branches = Vec::new();
        loop {
            let cond = self.parse_program(&["then"])?;
            if self.peek_word() != Some("then") {
                return if self.is_eof() {
                    Err(ParseError::Incomplete("expected 'then' in if block"))
                } else {
                    Err(ParseError::Unexpected {
                        near: self.peek_slice().to_string(),
                        message: "expected 'then'".into(),
                    })
                };
            }
            self.pos += 1; // 'then'
            let body = self.parse_program(&["elif", "else", "fi"])?;
            branches.push((cond, body));

            match self.peek_word() {
                Some("elif") => {
                    self.pos += 1;
                    continue;
                }
                Some("else") => {
                    self.pos += 1;
                    let else_body = self.parse_program(&["fi"])?;
                    if self.peek_word() != Some("fi") {
                        return if self.is_eof() {
                            Err(ParseError::Incomplete("expected 'fi' to close if block"))
                        } else {
                            Err(ParseError::Unexpected {
                                near: self.peek_slice().to_string(),
                                message: "expected 'fi'".into(),
                            })
                        };
                    }
                    self.pos += 1; // 'fi'
                    let redirs = self.parse_trailing_redirs()?;
                    return Ok(Command::If {
                        branches,
                        else_branch: Some(else_body),
                        redirs,
                    });
                }
                Some("fi") => {
                    self.pos += 1;
                    let redirs = self.parse_trailing_redirs()?;
                    return Ok(Command::If {
                        branches,
                        else_branch: None,
                        redirs,
                    });
                }
                _ => {
                    return if self.is_eof() {
                        Err(ParseError::Incomplete("expected 'fi' to close if block"))
                    } else {
                        Err(ParseError::Unexpected {
                            near: self.peek_slice().to_string(),
                            message: "expected 'elif', 'else', or 'fi'".into(),
                        })
                    };
                }
            }
        }
    }

    fn parse_for(&mut self) -> Result<Command, ParseError> {
        self.pos += 1; // 'for'
        let var = match self.peek_word() {
            Some(w) if is_valid_ident(w) => {
                let s = w.to_string();
                self.pos += 1;
                s
            }
            None if self.is_eof() => {
                return Err(ParseError::Incomplete("expected variable name after 'for'"));
            }
            _ => {
                return Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "invalid variable name in 'for' loop".into(),
                });
            }
        };

        self.skip_newlines();
        let mut words = Vec::new();
        if self.peek_word() == Some("in") {
            self.pos += 1;
            while let Some(tok) = self.peek() {
                if tok.kind == TokenKind::Word {
                    words.push(tok.slice(self.src).to_string());
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if matches!(self.peek_kind(), Some(TokenKind::Semi | TokenKind::Newline)) {
                self.pos += 1;
            }
        } else if matches!(self.peek_kind(), Some(TokenKind::Semi | TokenKind::Newline)) {
            self.pos += 1;
            words.push("\"$@\"".to_string());
        }

        self.skip_newlines();
        if self.peek_word() != Some("do") {
            return if self.is_eof() {
                Err(ParseError::Incomplete("expected 'do' in for loop"))
            } else {
                Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "expected 'do'".into(),
                })
            };
        }
        self.pos += 1; // 'do'

        let body = self.parse_program(&["done"])?;
        if self.peek_word() != Some("done") {
            return if self.is_eof() {
                Err(ParseError::Incomplete("expected 'done' to close for loop"))
            } else {
                Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "expected 'done'".into(),
                })
            };
        }
        self.pos += 1; // 'done'
        let redirs = self.parse_trailing_redirs()?;
        Ok(Command::For {
            var,
            words,
            body,
            redirs,
        })
    }

    fn parse_while(&mut self) -> Result<Command, ParseError> {
        self.pos += 1; // 'while'
        let cond = self.parse_program(&["do"])?;
        if self.peek_word() != Some("do") {
            return if self.is_eof() {
                Err(ParseError::Incomplete("expected 'do' in while loop"))
            } else {
                Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "expected 'do'".into(),
                })
            };
        }
        self.pos += 1; // 'do'

        let body = self.parse_program(&["done"])?;
        if self.peek_word() != Some("done") {
            return if self.is_eof() {
                Err(ParseError::Incomplete("expected 'done' to close while loop"))
            } else {
                Err(ParseError::Unexpected {
                    near: self.peek_slice().to_string(),
                    message: "expected 'done'".into(),
                })
            };
        }
        self.pos += 1; // 'done'
        let redirs = self.parse_trailing_redirs()?;
        Ok(Command::While { cond, body, redirs })
    }

    fn parse_simple_command(&mut self) -> Result<Command, ParseError> {
        let mut assignments = Vec::new();
        let mut words = Vec::new();
        let mut redirs = Vec::new();

        while let Some(tok) = self.peek() {
            if tok.is_redir() {
                redirs.push(self.parse_one_redir()?);
                continue;
            }
            if tok.kind == TokenKind::Word {
                let s = tok.slice(self.src);
                if words.is_empty()
                    && let Some((name, val)) = split_assignment(s)
                {
                    assignments.push((name.to_string(), val.to_string()));
                    self.pos += 1;
                    continue;
                }
                words.push(s.to_string());
                self.pos += 1;
                continue;
            }
            break;
        }

        if assignments.is_empty() && words.is_empty() && redirs.is_empty() {
            return Err(ParseError::Unexpected {
                near: self.peek_slice().to_string(),
                message: "expected command".into(),
            });
        }

        Ok(Command::Simple(SimpleCommand {
            assignments,
            words,
            redirs,
        }))
    }

    fn parse_trailing_redirs(&mut self) -> Result<Vec<Redir>, ParseError> {
        let mut redirs = Vec::new();
        while self.peek().is_some_and(Token::is_redir) {
            redirs.push(self.parse_one_redir()?);
        }
        Ok(redirs)
    }

    fn parse_one_redir(&mut self) -> Result<Redir, ParseError> {
        let tok = self.advance().expect("checked redir token");
        let kind = match tok.kind {
            TokenKind::RedirIn => RedirKind::In,
            TokenKind::RedirOut => RedirKind::Out,
            TokenKind::RedirAppend => RedirKind::Append,
            TokenKind::RedirErr => RedirKind::ErrOut,
            TokenKind::RedirErrAppend => RedirKind::ErrAppend,
            TokenKind::RedirErrToOut => {
                return Ok(Redir {
                    kind: RedirKind::ErrToOut,
                    target: String::new(),
                });
            }
            TokenKind::RedirOutToErr => {
                return Ok(Redir {
                    kind: RedirKind::OutToErr,
                    target: String::new(),
                });
            }
            TokenKind::RedirBoth => RedirKind::BothOut,
            TokenKind::RedirBothAppend => RedirKind::BothAppend,
            TokenKind::HereString => RedirKind::HereString,
            _ => unreachable!(),
        };

        match self.peek() {
            Some(t) if t.kind == TokenKind::Word => {
                let target = t.slice(self.src).to_string();
                self.pos += 1;
                Ok(Redir { kind, target })
            }
            _ => Err(ParseError::Unexpected {
                near: self.peek_slice().to_string(),
                message: "expected redirection target".into(),
            }),
        }
    }
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pipeline_and_or_background_and_redirs() {
        let prog = parse("A=1 echo hi > out.txt 2>&1 | grep hi && echo ok &").unwrap();
        assert_eq!(prog.items.len(), 1);
        assert!(prog.items[0].background);
        assert_eq!(prog.items[0].and_or.first.stages.len(), 2);
        assert_eq!(prog.items[0].and_or.rest.len(), 1);
        assert_eq!(prog.items[0].and_or.rest[0].0, AndOrOp::And);
    }

    #[test]
    fn parses_if_for_while_and_subshell() {
        let prog = parse(
            "if test -f Cargo.toml; then for x in a b; do echo $x; done; else (echo none); fi",
        )
        .unwrap();
        assert_eq!(prog.items.len(), 1);
        assert!(matches!(
            prog.items[0].and_or.first.stages[0].command,
            Command::If { .. }
        ));

        let prog2 = parse("while false; do echo loop; done > /dev/null").unwrap();
        assert!(matches!(
            prog2.items[0].and_or.first.stages[0].command,
            Command::While { .. }
        ));
    }

    #[test]
    fn detects_multiline_completeness() {
        assert_eq!(check_completeness("echo hi"), Completeness::Complete);
        assert!(matches!(
            check_completeness("echo 'hello"),
            Completeness::Incomplete(_)
        ));
        assert!(matches!(
            check_completeness("if true; then\n  echo hi"),
            Completeness::Incomplete(_)
        ));
        assert!(matches!(
            check_completeness("ls |"),
            Completeness::Incomplete(_)
        ));
        assert_eq!(
            check_completeness("if true; then\n  echo hi\nfi"),
            Completeness::Complete
        );
    }
}
