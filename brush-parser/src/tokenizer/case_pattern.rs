//! Recognize the optional opening parenthesis of a case arm inside `$(...)`.
//!
//! The command grammar still validates the body. Here we only have to decide
//! whether to count an *implicit* opener. Do this on the first pattern word,
//! so an explicit `(` goes through ordinary parenthesis counting and an empty
//! list (`in esac`) adds nothing. The normal closing path then works at every
//! subshell depth, including when the last arm ends immediately before `esac`.

use super::is_blank;

/// Position within a command substitution. Each nested expansion has its own
/// frame. At a nested case's end the enclosing case is always in its arm body,
/// so there is no stack of suspended pattern lists.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum Position {
    #[default]
    Command,
    Arguments,
    Timed,
    FunctionName,
    FunctionBody,
    CommandName,
    FunctionParen,
    Subject,
    In,
    Arm,
    Pattern,
    Assignment,
    Array(usize),
    Test,
}

impl Position {
    /// Observe one token in source order, before here-document queuing. A
    /// pattern's terminating `)` can be adjacent to the word we're finishing.
    pub(super) fn observe(
        &mut self,
        token: &str,
        operator: bool,
        closers: &mut usize,
        sh_mode: bool,
    ) {
        use Position::{
            Arguments, Arm, Array, Assignment, Command, CommandName, FunctionBody, FunctionName,
            FunctionParen, In, Pattern, Subject, Test, Timed,
        };

        let text = token.trim_start_matches(is_blank);
        if text.is_empty() {
            // Blanks are preserved when collecting a substitution's source.
            if matches!(self, Assignment) {
                *self = Arguments;
            }
            return;
        }

        // A pipeline after time may omit -p. A function body after the
        // name may omit (). If a nonempty parenthesized body follows
        // the name, its first token starts a subshell command. In each
        // case process the first command token in command position.
        let position = match (*self, operator, text) {
            (Timed, false, "-p") | (FunctionBody, true, "(") | (FunctionParen, true, ")") => *self,
            (Timed | FunctionBody | FunctionParen, _, _) => Command,
            _ => *self,
        };

        *self = match (position, operator, text) {
            (Array(level), true, ")") if *closers < level => Arguments,
            (Array(_), _, _) => *self,
            (Test, false, "]]") => Arguments,
            (Test, _, _) => Test,
            (Assignment, true, "(") => Array(*closers),
            (Command, false, "time") if !sh_mode => Timed,
            (Timed, false, "-p") => Command,
            (Command, false, "function") if !sh_mode => FunctionName,
            (FunctionName, false, _) => FunctionBody,
            // Only an empty pair after a function name starts a body.
            // In particular, after <(cmd) or >(cmd) the enclosing command
            // can continue with ordinary arguments such as "case x in y".
            (CommandName | FunctionBody, true, "(") => FunctionParen,
            (FunctionParen, true, ")") => Command,
            (Command, false, "[[") => Test,
            (Command, false, "case") => Subject,
            (Subject, false, _) => In,
            (In, true, "\n") => In,
            (In, false, "in") | (_, true, ";;" | ";&" | ";;&") => Arm,
            (Arm, true, "\n") => Arm,
            (Arm, false, "esac") => Arguments,
            (Arm, true, "(") => Pattern,
            (Arm, false, _) => {
                // Balance a bare pattern's ')' exactly once, even with '|'.
                *closers += 1;
                Pattern
            }
            (Pattern, true, ")") => Command,
            (Pattern, _, _) => Pattern,
            (_, true, ";" | "&" | "\n" | "&&" | "||" | "|" | "|&" | "(")
            | (
                Command,
                false,
                "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "{" | "!" | "coproc",
            ) => Command,
            (_, false, word) if word.ends_with('=') => Assignment,
            (Command, false, _) => CommandName,
            _ => Arguments,
        };
    }
}
