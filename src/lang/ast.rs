//! AST types for the POSIX-like interactive command language (`FR-1`–`FR-3`).

/// Top-level parsed program consisting of sequential/background list items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub items: Vec<ListItem>,
}

/// One `and-or` list optionally launched in the background (`&`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub and_or: AndOrList,
    pub background: bool,
    /// Raw source slice (useful for displaying background job commands).
    pub source: String,
}

/// Boolean short-circuit operator between pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndOrOp {
    And, // &&
    Or,  // ||
}

/// `pipeline ( (&& | ||) pipeline )*`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndOrList {
    pub first: Pipeline,
    pub rest: Vec<(AndOrOp, Pipeline)>,
}

/// `[!] stage ( (| | |&) stage )*`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub negated: bool,
    pub stages: Vec<PipelineStage>,
}

/// One stage in a pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineStage {
    pub command: Command,
    /// True if connected to the *next* stage with `|&` (pipe stdout and stderr).
    pub pipe_stderr: bool,
}

/// Supported redirection forms (`FR-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirKind {
    In,         // <
    Out,        // >
    Append,     // >>
    ErrOut,     // 2>
    ErrAppend,  // 2>>
    ErrToOut,   // 2>&1
    OutToErr,   // 1>&2
    BothOut,    // &>
    BothAppend, // &>>
    HereString, // <<<
}

/// One redirection attached to a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redir {
    pub kind: RedirKind,
    /// Raw unexpanded target word (empty for `2>&1` and `1>&2`).
    pub target: String,
}

/// Simple command: `[NAME=VAL ...] word ... [redir ...]`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub assignments: Vec<(String, String)>,
    pub words: Vec<String>,
    pub redirs: Vec<Redir>,
}

/// Executable command node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Simple(SimpleCommand),
    Subshell {
        body: Program,
        redirs: Vec<Redir>,
    },
    If {
        branches: Vec<(Program, Program)>,
        else_branch: Option<Program>,
        redirs: Vec<Redir>,
    },
    For {
        var: String,
        words: Vec<String>,
        body: Program,
        redirs: Vec<Redir>,
    },
    While {
        cond: Program,
        body: Program,
        redirs: Vec<Redir>,
    },
}
