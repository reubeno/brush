//! Types for brush command-line parsing.

use std::io::IsTerminal;
use std::path::PathBuf;

use brush_core::namedoptions::ShellOptionKind;

use crate::{events, productinfo};

pub(crate) const VERSION: &str = const_format::concatcp!(
    productinfo::PRODUCT_VERSION,
    " (",
    productinfo::PRODUCT_GIT_VERSION,
    ")"
);

/// Identifies the input backend to use for the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, winnow_args::ValueEnum)]
#[arg(rename_all = "lowercase")]
pub enum InputBackendType {
    /// Richest input backend, based on reedline. Not available on WASI or other
    /// wasm targets.
    Reedline,
    /// The `vt` backend's line editing, drawn with backspaces alone and listing
    /// ambiguous completions straight away: output that test harnesses can follow.
    /// Available only on Unix.
    Basic,
    /// Most minimal input backend.
    Minimal,
    /// Line editing with completion and history, drawn with VT100-style escape
    /// sequences; needs no terminal library. Available only on Unix.
    Vt,
}

/// Parsed command-line arguments for the brush shell.
#[derive(Clone, winnow_args::Args)]
#[arg(
    name = "brush",
    about = "Bo[u]rn[e] RUsty SHell 🦀 (https://brush.sh)",
    long_about = r"brush is a bash-compatible, Rust-implemented, POSIX-style shell.

brush is distributed under the terms of the MIT license. If you encounter any issues or discrepancies in behavior from bash, please report them at https://github.com/reubeno/brush.

For more information, visit https://brush.sh.",
    usage = "brush [OPTIONS]... [SCRIPT_PATH [SCRIPT_ARGS]...]
brush [OPTIONS]... -c COMMAND_STRING [NAME [ARGS]...]",
    plus_options,
    disable_help_short,
    brief_help,
    disable_version_flag,
    disable_help_subcommand
)]
pub struct CommandLineArgs {
    /// Display shell version.
    #[arg(long = "version")]
    pub version: bool,

    /// Path to TOML-based `brush` config file (overrides default location).
    #[arg(
        long = "config",
        value_name = "FILE",
        help_heading = "Configuration options"
    )]
    pub config_file: Option<PathBuf>,

    /// Disable loading of TOML-based `brush` config file.
    #[arg(long = "no-config", help_heading = "Configuration options")]
    pub no_config: bool,

    #[arg(sequence)]
    pub(crate) startup_options: Vec<StartupOption>,

    /// Execute the command given as the first operand and then exit.
    // Only an input to parsing: `parse_shell_args` moves the command string into
    // `command`, which is what everything else consults.
    #[arg(short = 'c', help_heading = "Standard shell options")]
    pub(crate) command_string_mode: bool,

    /// The command string to run, taken from the first operand when `-c` is
    /// given. Not an argument itself (hence `skip`): bash parses options first
    /// and only then takes the command from the first operand, so options may
    /// sit between the two, as in `bash -c -l 'echo hi'`.
    #[arg(skip)]
    pub command: Option<String>,

    /// Run in interactive mode.
    #[arg(short = 'i', help_heading = "Standard shell options")]
    pub interactive: bool,

    /// Inherit the specified file descriptors injected by the parent process.
    #[arg(
        long = "inherit-fd",
        value_name = "FD",
        help_heading = "Standard shell options"
    )]
    pub inherited_fds: Vec<i32>,

    /// Make shell act as if it had been invoked as a login shell.
    #[arg(short = 'l', long = "login", help_heading = "Standard shell options")]
    pub login: bool,

    /// Don't use readline for input.
    #[arg(long = "noediting", help_heading = "Standard shell options")]
    pub no_editing: bool,

    /// Don't process any profile/login files (`/etc/profile`, `~/.bash_profile`, `~/.bash_login`,
    /// `~/.profile`).
    #[arg(long = "noprofile", help_heading = "Standard shell options")]
    pub no_profile: bool,

    /// Don't process "rc" files if the shell is interactive (e.g., `~/.bashrc`, `~/.brushrc`).
    #[arg(long = "norc", help_heading = "Standard shell options")]
    pub no_rc: bool,

    /// Don't inherit environment variables from the calling process.
    #[arg(long = "noenv", help_heading = "Standard shell options")]
    pub do_not_inherit_env: bool,

    /// Path to the rc file to load in interactive shells (instead of `bash.bashrc` and
    /// `~/.bashrc`).
    #[arg(
        long = "rcfile",
        alias = "init-file",
        value_name = "FILE",
        help_heading = "Standard shell options"
    )]
    pub rc_file: Option<PathBuf>,

    /// Read commands from standard input.
    #[arg(short = 's', help_heading = "Standard shell options")]
    pub read_commands_from_stdin: bool,

    /// Enable xtrace and configure for the given output file.
    #[arg(
        long = "xtrace-file",
        value_name = "FILE",
        help_heading = "User interface options"
    )]
    pub xtrace_file_path: Option<PathBuf>,

    /// Disable bracketed paste.
    #[arg(
        long = "disable-bracketed-paste",
        help_heading = "User interface options"
    )]
    pub disable_bracketed_paste: bool,

    /// Disable colorized output.
    #[arg(long = "disable-color", help_heading = "User interface options")]
    pub disable_color: bool,

    /// Enable syntax highlighting in input (always on in `experimental` builds).
    #[arg(long = "enable-highlighting", help_heading = "User interface options")]
    pub enable_highlighting: bool,

    /// Enable experimental parser (not ready for use).
    #[cfg(feature = "experimental-parser")]
    #[arg(
        long = "experimental-parser",
        help_heading = "*Experimental* options (unstable)"
    )]
    pub experimental_parser: bool,

    /// Enable terminal integration (**experimental**).
    #[arg(
        long = "enable-terminal-integration",
        help_heading = "*Experimental* options (unstable)"
    )]
    pub terminal_shell_integration: bool,

    /// Enable zsh-style preexec/precmd hooks (**experimental**).
    #[arg(
        long = "enable-zsh-hooks",
        help_heading = "*Experimental* options (unstable)"
    )]
    pub zsh_style_hooks: bool,

    /// Input backend.
    #[arg(
        long = "input-backend",
        value_name = "BACKEND",
        help_heading = "User interface options"
    )]
    pub input_backend: Option<InputBackendType>,

    /// Load state from the given file; the saved state should be in JSON format
    /// and overrides any non-UI command-line options provided.
    #[cfg(feature = "experimental-load")]
    #[arg(
        long = "load",
        value_name = "FILE",
        help_heading = "*Experimental* options (unstable)"
    )]
    pub load_file: Option<PathBuf>,

    /// Enable debug logging for classes of tracing events.
    #[arg(
        long = "debug",
        alias = "log-enable",
        value_name = "EVENT",
        help_heading = "User interface options"
    )]
    pub enabled_debug_events: Vec<events::TraceEvent>,

    /// Disable logging for classes of tracing events (takes same event types as `--debug`).
    #[arg(
        long = "disable-event",
        alias = "log-disable",
        value_name = "EVENT",
        hide_choices,
        help_heading = "User interface options"
    )]
    pub disabled_events: Vec<events::TraceEvent>,

    /// Path and arguments for script to execute (optional).
    // Once the first operand is read, even "--" is a literal argument.
    #[arg(positional, stop_flags, value_name = "SCRIPT_PATH [SCRIPT_ARGS]...")]
    pub script_args: Vec<String>,
}

/// One startup setting in command-line order. Short flags and named options
/// share the sequence so either spelling can override the other.
#[derive(Clone, winnow_args::Occurrence)]
pub(crate) enum StartupOption {
    /// Export variables as they are assigned.
    #[arg(short = 'a', plus = 'a')]
    Allexport(bool),
    /// Report completed jobs immediately.
    #[arg(short = 'b', plus = 'b')]
    Notify(bool),
    /// Cache command locations.
    #[arg(short = 'h', plus = 'h')]
    Hashall(bool),
    /// Export all assignment arguments for a command.
    #[arg(short = 'k', plus = 'k')]
    Keyword(bool),
    /// Enable job control.
    #[arg(short = 'm', plus = 'm')]
    Monitor(bool),
    /// Run in privileged mode.
    #[arg(short = 'p', plus = 'p')]
    Privileged(bool),
    /// Enable brace expansion.
    #[arg(short = 'B', plus = 'B')]
    Braceexpand(bool),
    /// Inherit ERR traps.
    #[arg(short = 'E', plus = 'E')]
    Errtrace(bool),
    /// Enable history expansion.
    #[arg(short = 'H', plus = 'H')]
    Histexpand(bool),
    /// Use physical directories.
    #[arg(short = 'P', plus = 'P')]
    Physical(bool),
    /// Inherit DEBUG and RETURN traps.
    #[arg(short = 'T', plus = 'T')]
    Functrace(bool),
    /// Enable or disable the noclobber option.
    #[arg(short = 'C', plus = 'C')]
    Noclobber(bool),
    /// Exit on nonzero command status.
    #[arg(short = 'e', plus = 'e')]
    Errexit(bool),
    /// Disable pathname expansion.
    #[arg(short = 'f', plus = 'f')]
    Noglob(bool),
    /// Parse commands without executing them.
    #[arg(short = 'n', plus = 'n')]
    Noexec(bool),
    /// Run one command and then exit.
    #[arg(short = 't', plus = 't')]
    Onecmd(bool),
    /// Treat expansions of unset variables as errors.
    #[arg(short = 'u', plus = 'u')]
    Nounset(bool),
    /// Print input when it is read.
    #[arg(short = 'v', plus = 'v', long = "verbose")]
    Verbose(bool),
    /// Print commands as they execute.
    #[arg(short = 'x', plus = 'x')]
    Xtrace(bool),
    /// Set a named shell option, or list them if no name is supplied.
    #[arg(short = 'o', plus = 'o', value_name = "OPTION", allow_hyphen_values)]
    Named(bool, String),
    /// Set a shopt option, or list them if no name is supplied.
    #[arg(
        short = 'O',
        plus = 'O',
        value_name = "SHOPT_OPTION",
        allow_hyphen_values
    )]
    Shopt(bool, String),
    /// Disable non-POSIX extensions.
    #[arg(long = "posix")]
    Posix,
    /// Run in `sh` compatibility mode and enable POSIX mode.
    #[arg(long = "sh")]
    Sh,
}

impl StartupOption {
    pub(crate) fn setting(&self) -> (ShellOptionKind, &str, bool) {
        use ShellOptionKind::{Set, SetO, Shopt};

        match self {
            Self::Allexport(on) => (Set, "a", *on),
            Self::Notify(on) => (Set, "b", *on),
            Self::Hashall(on) => (Set, "h", *on),
            Self::Keyword(on) => (Set, "k", *on),
            Self::Monitor(on) => (Set, "m", *on),
            Self::Privileged(on) => (Set, "p", *on),
            Self::Braceexpand(on) => (Set, "B", *on),
            Self::Errtrace(on) => (Set, "E", *on),
            Self::Histexpand(on) => (Set, "H", *on),
            Self::Physical(on) => (Set, "P", *on),
            Self::Functrace(on) => (Set, "T", *on),
            Self::Noclobber(on) => (Set, "C", *on),
            Self::Errexit(on) => (Set, "e", *on),
            Self::Noglob(on) => (Set, "f", *on),
            Self::Noexec(on) => (Set, "n", *on),
            Self::Onecmd(on) => (Set, "t", *on),
            Self::Nounset(on) => (Set, "u", *on),
            Self::Verbose(on) => (Set, "v", *on),
            Self::Xtrace(on) => (Set, "x", *on),
            Self::Named(on, name) => (SetO, name, *on),
            Self::Shopt(on, name) => (Shopt, name, *on),
            Self::Posix | Self::Sh => (SetO, "posix", true),
        }
    }
}

impl CommandLineArgs {
    pub(crate) fn sh_mode(&self) -> bool {
        self.startup_options
            .iter()
            .any(|option| matches!(option, StartupOption::Sh))
    }

    /// Returns a `CommandLineArgs` with all of its declared default values.
    ///
    /// This is useful for detecting which CLI arguments were explicitly provided
    /// vs. which retained their default values (e.g., for config file merging).
    #[must_use]
    #[allow(
        clippy::missing_panics_doc,
        reason = "parsing defaults should not panic"
    )]
    pub fn default_values() -> Self {
        // Parse with just the program name to get all defaults.
        // This won't fail because all arguments have defaults or are optional.
        #[allow(clippy::expect_used)]
        Self::parse_shell_args([String::from("brush")]).expect("parsing defaults should never fail")
    }

    /// Returns whether the shell will read its commands from standard input, as opposed to
    /// running a command given with `-c` or a script named on the command line.
    ///
    /// This is the single source of truth for that question; it decides which shell mode
    /// `entry::run_in_shell` enters, whether `$-` reports `s`, whether the shell can be
    /// interactive, and which input backend gets selected.
    pub const fn will_read_commands_from_stdin(&self) -> bool {
        if self.command.is_some() {
            // -c supplies the command.
            false
        } else if self.read_commands_from_stdin {
            // -s makes any non-option arguments positional parameters, not a script to run.
            true
        } else {
            // Otherwise the first non-option argument, if any, names a script to run.
            self.script_args.is_empty()
        }
    }

    /// Returns whether or not the arguments indicate that the shell should run in interactive mode.
    pub fn is_interactive(&self) -> bool {
        // If -i is provided, then that overrides any further consideration; it forces
        // interactive mode.
        if self.interactive {
            return true;
        }

        // Running a -c command or a named script is not interactive.
        if !self.will_read_commands_from_stdin() {
            return false;
        }

        // If *either* stdin or stderr is not a terminal, then we're not in interactive mode.
        if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
            return false;
        }

        // In all other cases, we assume interactive mode.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_values() {
        let args = CommandLineArgs::default_values();
        // Verify some basic defaults
        assert!(!args.interactive);
        assert!(!args.login);
        assert!(args.command.is_none());
        assert_eq!(args.script_args, Vec::<String>::new());
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn test_will_read_commands_from_stdin() {
        // (arguments, whether commands will be read from stdin)
        let cases = [
            (vec![], true),
            (vec!["-i"], true),
            (vec!["-c", "echo hi"], false),
            (vec!["-c", "echo hi", "name"], false),
            // `-i` forces an interactive shell, but `-c` still supplies the commands.
            (vec!["-i", "-c", "echo hi"], false),
            // `-c` is a plain flag; the command string is the first non-option argument.
            (vec!["-cl", "echo hi"], false),
            (vec!["-c", "-l", "echo hi"], false),
            (vec!["script.sh"], false),
            (vec!["-i", "script.sh"], false),
            // `-s` claims the script slot, so trailing words are positional parameters.
            (vec!["-s"], true),
            (vec!["-s", "myarg"], true),
            (vec!["-i", "-s", "myarg"], true),
            (vec!["-si", "myarg"], true),
            // `--` in option position is consumed as the end-of-options marker.
            (vec!["--", "script.sh"], false),
            (vec!["-s", "--", "myarg"], true),
        ];

        for (args, expected) in cases {
            // NOTE: This deliberately goes through `parse_shell_args` and not the derived
            // `parse_words`; only the former applies brush's `--` and `-c` handling, so only
            // the former sees what the shell sees.
            let parsed = CommandLineArgs::parse_shell_args(
                std::iter::once("brush")
                    .chain(args.iter().copied())
                    .map(String::from),
            )
            .expect("arguments should parse");
            assert_eq!(
                parsed.will_read_commands_from_stdin(),
                expected,
                "for arguments: {args:?}"
            );
        }
    }

    /// `cargo xtask gen completion` writes the script from the command's name
    /// alone, without linking brush.
    #[test]
    fn completion_scripts_need_only_the_name() {
        use winnow_args::Args as _;
        use winnow_args::complete::{Shell, script};
        for &shell in Shell::ALL {
            assert_eq!(
                CommandLineArgs::completion_script(shell),
                script("brush", shell),
                "{shell:?}"
            );
        }
    }

    /// Each script asks brush itself for its answers.
    #[test]
    fn completion_scripts_call_back_into_brush() {
        use winnow_args::Args as _;
        use winnow_args::complete::Shell;
        for &shell in Shell::ALL {
            assert!(
                CommandLineArgs::completion_script(shell).contains("brush __complete_word__"),
                "{shell:?}"
            );
        }
    }

    #[test]
    fn help_lists_every_flag() {
        use winnow_args::Args as _;
        let data = CommandLineArgs::help_data();
        let help = winnow_args::help::render(data, &[], false);
        let flags: Vec<_> = data
            .items
            .iter()
            .filter(|item| !item.hide && !item.positional)
            .collect();
        assert!(flags.len() > 30, "only {} flags", flags.len());
        // Each flag starts a row of its own, as `-l, --login` or `--norc`.
        let has_row = |names: &str| {
            help.lines().any(|line| {
                line.trim_start()
                    .strip_prefix(names)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
            })
        };
        for flag in flags {
            let names: Vec<_> = [
                flag.short.map(|short| format!("-{short}")),
                flag.plus.map(|plus| format!("+{plus}")),
                flag.long.map(|long| format!("--{long}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            let names = names.join(", ");
            assert!(has_row(&names), "no `{names}` row in:\n{help}");
        }
        assert!(has_row("--help"), "no `--help` row in:\n{help}");
    }
}
