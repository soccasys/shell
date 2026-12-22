//! Shared pure-Rust command language frontend: lexer, parser, AST, completeness checker,
//! and POSIX word expander.

pub mod ast;
pub mod expand;
pub mod lexer;
pub mod parser;

pub use ast::{AndOrList, AndOrOp, Command, ListItem, Pipeline, PipelineStage, Program, Redir, RedirKind, SimpleCommand};
pub use expand::{CommandCapture, ShellEnvView, expand_alias_prefix, expand_scalar, expand_words};
pub use lexer::{Token, TokenKind, lex, split_assignment};
pub use parser::{Completeness, ParseError, check_completeness, parse};
