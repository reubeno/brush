use std::fmt::Write as _;

use winnow_args::color::Depth;

#[derive(Debug, Default, Clone)]
pub(crate) struct Formatter {
    pub use_color: bool,
}

impl Formatter {
    /// Returns whether to paint an error: only if color is on, `NO_COLOR` isn't
    /// set to a non-empty value, and the shell's standard error is a terminal.
    fn paints(&self, shell: &brush_core::Shell<impl brush_core::ShellExtensions>) -> bool {
        self.use_color
            && shell
                .env_str("NO_COLOR")
                .is_none_or(|value| value.is_empty())
            && shell
                .open_files()
                .try_stderr()
                .is_some_and(brush_core::openfiles::OpenFile::is_terminal)
    }
}

impl brush_core::extensions::ErrorFormatter for Formatter {
    fn format_error(
        &self,
        err: &brush_core::error::Error,
        shell: &brush_core::Shell<impl brush_core::ShellExtensions>,
    ) -> String {
        // Painted as winnow-args paints `error:` in brush's other errors.
        let depth = if self.paints(shell) {
            Depth::Ansi16
        } else {
            Depth::None
        };
        let mut message = String::new();
        brush_winnow_args_adapter::HELP_PALETTE
            .error
            .write(&mut message, depth, "error:");
        let _ = writeln!(message, " {err:#}");
        message
    }
}
