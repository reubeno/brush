//! Core implementation of the brush shell. Implements the shell's abstraction, its interpreter, and
//! various facilities used internally by the shell.
//!
//! See [`docs::migrations`] for guidance on migrating between crate versions.

pub mod arithmetic;
mod braceexpansion;
pub mod builtins;
pub mod callstack;
pub mod commands;
pub mod completion;
/// Guides for users of this crate.
pub mod docs {
    #[doc = include_str!("../migrations/0.6.0.md")]
    pub mod migrations {}
}
pub mod env;
pub mod error;
pub mod escape;
pub mod expansion;
mod extendedtests;
pub mod extensions;
pub mod functions;
pub mod history;
pub mod int_utils;
pub mod interfaces;
mod interp;
mod ioutils;
pub mod jobs;
mod keywords;
pub mod namedoptions;
pub mod openfiles;
pub mod options;
pub mod pathcache;
pub mod pathsearch;
pub mod patterns;
pub mod processes;
mod prompt;
mod regex;
pub mod results;
mod shell;
pub mod sourceinfo;
pub mod sys;
pub mod tasks;
pub mod terminal;
pub mod tests;
pub mod timing;
pub mod trace_categories;
pub mod traps;
pub mod variables;
mod wellknownvars;

/// Re-export parser types used in core definitions.
pub mod parser {
    pub use brush_parser::{
        BindingParseError, ParseError, ParserImpl, SourcePosition, SourcePositionOffset,
        SourceSpan, TestCommandParseError, WordParseError, ast,
    };
}

pub use commands::{CommandArg, ExecutionContext};
pub use error::{BuiltinError, Error, ErrorKind};
pub use extensions::ShellExtensions;
pub use interp::{ExecutionParameters, ProcessGroupPolicy};
pub use parser::{SourcePosition, SourcePositionOffset, SourceSpan};
pub use results::{ExecutionControlFlow, ExecutionExitCode, ExecutionResult, ExecutionSpawnResult};
pub use shell::{
    CreateOptions, ProfileLoadBehavior, RcLoadBehavior, SavedCommandStatus, Shell, ShellBuilder,
    ShellBuilderState, ShellFd, ShellState,
};
pub use sourceinfo::SourceInfo;
pub use variables::{ShellValue, ShellVariable};

/// Re-export of [`bstr::BString`] for downstream use.
pub use bstr::{BString, ByteSlice};

/// Converts an [`OsString`] to a [`BString`], keeping raw bytes where the
/// platform has them so non-UTF-8 values are not corrupted.
pub fn os_string_to_bstring(value: std::ffi::OsString) -> BString {
    sys::env::os_string_into_bytes(value).into()
}

/// Converts a [`Path`](std::path::Path) to a [`BString`], keeping raw bytes
/// where the platform has them.
pub fn path_to_bstring(path: impl AsRef<std::path::Path>) -> BString {
    sys::fs::path_into_bytes(path.as_ref()).into()
}
