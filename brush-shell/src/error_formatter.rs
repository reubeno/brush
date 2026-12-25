#[derive(Debug, Default, Clone)]
pub(crate) struct Formatter {
    pub use_color: bool,
}

impl brush_core::extensions::ErrorFormatter for Formatter {
    fn format_error_for_output(
        &self,
        err: &brush_core::error::Error,
        shell: &brush_core::Shell<impl brush_core::ShellExtensions>,
        is_terminal: bool,
    ) -> String {
        let use_color = self.use_color
            && is_terminal
            && shell
                .env_str("NO_COLOR")
                .is_none_or(|value| value.is_empty())
            && shell.env_str("TERM").as_deref() != Some("dumb");
        let prefix = if use_color {
            color_print::cstr!("<red>error:</red> ")
        } else {
            "error: "
        };

        std::format!("{prefix}{err:#}\n")
    }
}
