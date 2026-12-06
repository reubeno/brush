use std::fmt::Write as _;

use winnow_args::color::Depth;

#[derive(Debug, Default, Clone)]
pub(crate) struct Formatter {
    pub use_color: bool,
}

impl brush_core::extensions::ErrorFormatter for Formatter {
    fn format_error(
        &self,
        err: &brush_core::error::Error,
        _shell: &brush_core::Shell<impl brush_core::ShellExtensions>,
    ) -> String {
        // Painted as winnow-args paints `error:` in brush's other errors.
        let depth = if self.use_color {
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
