//! Implements the command-line interface for the `brush` shell.

use crate::args::{CommandLineArgs, InputBackendType, StartupOption};
use crate::brushctl::ShellBuilderBrushBuiltinExt as _;
use crate::bundled;
use crate::config;
use crate::error_formatter;
use crate::events;
use crate::productinfo;
use brush_builtins::ShellBuilderExt as _;
use brush_core::namedoptions::options as named_options;
#[cfg(feature = "experimental-builtins")]
use brush_experimental_builtins::ShellBuilderExt as _;
use std::io::IsTerminal;
use std::io::Write;
use std::sync::LazyLock;
use std::{path::Path, sync::Arc};
use tokio::sync::Mutex;
use winnow_args::Args as _;

mod argv;

static TRACE_EVENT_CONFIG: LazyLock<Arc<tokio::sync::Mutex<Option<events::TraceEventConfig>>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(None)));

type BrushShellExtensions = brush_core::extensions::ShellExtensionsImpl<error_formatter::Formatter>;
type BrushShell = brush_core::Shell<BrushShellExtensions>;

/// A rendered command-line diagnostic and its process exit code.
#[derive(Debug)]
pub(crate) struct ParseError {
    pub(crate) message: String,
    pub(crate) exit_code: u8,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

fn render_parse_error(err: &winnow_args::Error, usage_error_status: u8) -> ParseError {
    // Help goes to stdout with status 0. Usage errors go to stderr.
    // Colored when the stream each goes to is a terminal that shows color.
    use std::io::IsTerminal as _;
    use winnow_args::{color::Theme, help::Style};
    const THEME: Theme = Theme::uniform(brush_winnow_args_adapter::HELP_PALETTE);
    match err.render_help_styled(
        "brush",
        Style::themed(&THEME, std::io::stdout().is_terminal()),
    ) {
        Some(message) => ParseError {
            message,
            exit_code: 0,
        },
        None => ParseError {
            message: err.render(Style::themed(&THEME, std::io::stderr().is_terminal())),
            exit_code: usage_error_status,
        },
    }
}

impl CommandLineArgs {
    /// Parses the shell command line, with the program name as the first word.
    pub(crate) fn parse_shell_args(
        itr: impl IntoIterator<Item = String>,
    ) -> Result<Self, ParseError> {
        let args = argv::normalize(itr.into_iter().skip(1))?;
        let words = winnow_args::words(&args.words);
        let mut this = Self::parse_words(&words)
            .map_err(|err| render_parse_error(&err, args.usage_error_status))?;

        if this.version {
            return Err(ParseError {
                message: format!("{} {}", productinfo::PRODUCT_NAME, crate::args::VERSION),
                exit_code: 0,
            });
        }

        // Highlighting is always on in experimental builds.
        this.enable_highlighting |= DEFAULT_ENABLE_HIGHLIGHTING;

        // With `-c`, bash takes the command string from the first operand; the
        // operands after it keep their usual meaning, so the next one sets `$0`
        // and the rest become positional parameters.
        if this.command_string_mode {
            if this.script_args.is_empty() {
                return Err(ParseError {
                    message: "brush: -c: option requires an argument".to_owned(),
                    exit_code: args.usage_error_status,
                });
            }
            this.command = Some(this.script_args.remove(0));
        }

        Ok(this)
    }
}

/// Main entry point for the `brush` shell.
pub fn run() {
    //
    // Install the bundled-command registry so it's available both for
    // bundled dispatch (handled next) and for builtin shim registration
    // during shell construction. With no bundled-providing features enabled
    // the registry is empty and both code paths become no-ops.
    //
    bundled::install_default_providers();

    //
    // If we were invoked as `brush <DISPATCH_FLAG> <name> [args...]`, run the
    // bundled command and exit before doing any shell setup. This is the
    // hot path for in-binary coreutils invocations.
    //
    if let Some(code) = bundled::maybe_dispatch() {
        std::process::exit(code);
    }

    //
    // Install panic handlers to clean up on panic.
    //
    install_panic_handlers();

    //
    // Answer a request from a generated completion script (`brush __complete_word__ ...`)
    // before parsing: it isn't part of the shell's command line.
    //
    let completion_args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(answer) = CommandLineArgs::completion_request(&completion_args) {
        let _ = write!(std::io::stdout(), "{answer}");
        std::process::exit(0);
    }

    //
    // Parse args.
    //
    let args: Vec<_> = std::env::args().collect();

    let parsed_args = match CommandLineArgs::parse_shell_args(args.iter().cloned()) {
        Ok(parsed_args) => parsed_args,
        Err(error) => {
            // Help and version requests succeed, so they go to stdout like any
            // other requested output; real failures go to stderr. Help already
            // ends with a newline.
            let message = error.message.trim_end_matches('\n');
            let _ = if error.exit_code == 0 {
                writeln!(std::io::stdout(), "{message}")
            } else {
                writeln!(std::io::stderr(), "{message}")
            };
            std::process::exit(i32::from(error.exit_code));
        }
    };

    //
    // Run.
    //
    #[cfg(any(unix, windows))]
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    #[cfg(not(any(unix, windows)))]
    let mut builder = tokio::runtime::Builder::new_current_thread();

    let Ok(runtime) = builder.enable_all().build() else {
        tracing::error!("error: failed to create Tokio runtime");
        std::process::exit(1);
    };

    let result = runtime.block_on(run_async(&args, parsed_args));

    let exit_code = match result {
        Ok(code) => code,
        Err(err) => {
            tracing::error!("error: {err:#}");
            1
        }
    };

    std::process::exit(i32::from(exit_code));
}

/// Installs panic handlers to report our panic and cleanly exit on panic.
fn install_panic_handlers() {
    //
    // Set up panic handler. On release builds, it will capture panic details to a
    // temporary .toml file and report a human-readable message to the screen.
    //
    human_panic::setup_panic!(
        human_panic::Metadata::new(productinfo::PRODUCT_NAME, productinfo::PRODUCT_VERSION)
            .homepage(env!("CARGO_PKG_HOMEPAGE"))
            .support("please post a GitHub issue at https://github.com/reubeno/brush/issues/new")
    );

    //
    // If stdout is connected to a terminal, then register a new panic handler that
    // resets the terminal and then invokes the previously registered handler. In
    // dev/debug builds, the previously registered handler will be the default
    // handler; in release builds, it will be the one registered by `human_panic`.
    //
    if std::io::stdout().is_terminal() {
        let original_panic_handler = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            // Best-effort attempt to reset the terminal to defaults.
            let _ = try_reset_terminal_to_defaults();

            // Invoke the original handler
            original_panic_handler(panic_info);
        }));
    }
}

#[cfg(feature = "experimental")]
pub(crate) const DEFAULT_ENABLE_HIGHLIGHTING: bool = true;
#[cfg(not(feature = "experimental"))]
pub(crate) const DEFAULT_ENABLE_HIGHLIGHTING: bool = false;

/// Run the brush shell. Returns the exit code.
///
/// # Arguments
///
/// * `cli_args` - The command-line arguments to the shell, in string form.
/// * `args` - The already-parsed command-line arguments.
#[doc(hidden)]
async fn run_async(
    cli_args: &[String],
    args: CommandLineArgs,
) -> Result<u8, brush_interactive::ShellError> {
    // Initializing tracing.
    let mut event_config = TRACE_EVENT_CONFIG.lock().await;
    *event_config = Some(events::TraceEventConfig::init(
        &args.enabled_debug_events,
        &args.disabled_events,
    ));
    drop(event_config);

    // Load configuration file.
    let file_config = config::load_config(args.no_config, args.config_file.as_deref())
        .into_config_or_log()
        .map_err(|e| brush_interactive::ShellError::IoError(std::io::Error::other(e)))?;

    // Instantiate an appropriately configured shell and wrap it in an `Arc`. Note that we do
    // *not* run any code in the shell yet. We'll delay loading profiles and such until after
    // we've set up everything else (in `run_in_shell`).
    let shell: BrushShell = instantiate_shell(&args, cli_args).await?;
    let shell = Arc::new(Mutex::new(shell));

    // Run with the selected input backend. Each branch instantiates the concrete
    // backend type and calls `run_in_shell`, preserving static dispatch.
    let default_backend = get_default_input_backend_type(&args);
    let selected_backend = args.input_backend.unwrap_or(default_backend);

    // Build UI options by merging config file with CLI args.
    #[allow(unused_variables, reason = "not used when no backend features enabled")]
    let ui_options = file_config.to_ui_options(&args);

    let result = match selected_backend {
        #[cfg(reedline_backend)]
        InputBackendType::Reedline => {
            let mut input_backend =
                brush_interactive::ReedlineInputBackend::new(&ui_options, &shell)?;
            run_in_shell(&shell, args, &mut input_backend, &ui_options).await
        }
        #[cfg(not(reedline_backend))]
        InputBackendType::Reedline => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(basic_backend)]
        InputBackendType::Basic => {
            let mut input_backend = brush_interactive::VtInputBackend::default().with_basic_style();
            let mut locked_shell = shell.lock().await;
            input_backend.install_key_bindings(&mut locked_shell);
            drop(locked_shell);
            run_in_shell(&shell, args, &mut input_backend, &ui_options).await
        }
        #[cfg(not(basic_backend))]
        InputBackendType::Basic => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(minimal_backend)]
        InputBackendType::Minimal => {
            let mut input_backend = brush_interactive::MinimalInputBackend;
            run_in_shell(&shell, args, &mut input_backend, &ui_options).await
        }
        #[cfg(not(minimal_backend))]
        InputBackendType::Minimal => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(vt_backend)]
        InputBackendType::Vt => {
            let mut input_backend =
                brush_interactive::VtInputBackend::default().with_ui_options(&ui_options);
            let mut locked_shell = shell.lock().await;
            input_backend.install_key_bindings(&mut locked_shell);
            drop(locked_shell);
            run_in_shell(&shell, args, &mut input_backend, &ui_options).await
        }
        #[cfg(not(vt_backend))]
        InputBackendType::Vt => Err(brush_interactive::ShellError::InputBackendNotSupported),
    };

    // Display any error that percolated up.
    let exit_code = match result {
        Ok(code) => code,
        Err(brush_interactive::ShellError::ShellError(e)) => {
            let shell = shell.lock().await;
            let mut stderr = shell.stderr();
            let _ = shell.display_error(&mut stderr, &e);
            drop(shell);
            1
        }
        Err(err) => {
            tracing::error!("error: {err:#}");
            1
        }
    };

    Ok(exit_code)
}

/// Runs the shell according to the provided command-line arguments.
/// Also responsible for loading profiles and rc files as appropriate.
///
/// # Arguments
///
/// * `shell_ref` - A reference to the shell to run.
/// * `args` - The parsed command-line arguments.
/// * `input_backend` - The input backend to use.
/// * `ui_options` - The user interface options to use.
async fn run_in_shell(
    shell_ref: &brush_interactive::ShellRef<impl brush_core::ShellExtensions>,
    args: CommandLineArgs,
    input_backend: &mut impl brush_interactive::InputBackend,
    ui_options: &brush_interactive::UIOptions,
) -> Result<u8, brush_interactive::ShellError> {
    let read_commands_from_stdin = args.will_read_commands_from_stdin();
    let interactive_options: brush_interactive::InteractiveOptions = ui_options.into();

    // Before config files run, so they (and what they source) observe it -- and only for a
    // shell that goes on to read commands interactively below, since only such a shell
    // dispatches hooks.
    if read_commands_from_stdin {
        brush_interactive::init_zsh_style_hooks(
            &mut *shell_ref.lock().await,
            &interactive_options,
        )?;
    }

    // Load profile and rc files as appropriate.
    initialize_shell(shell_ref, &args).await?;

    // If a command was specified via -c, then run that command and then exit. Its result
    // is also the shell's last exit status, which is what's returned below for every mode.
    if let Some(command) = args.command {
        let _ = shell_ref.lock().await.run_dash_c_command(command).await?;

    // Otherwise read commands interactively: -s was given (positional args become parameters;
    // a script named among them is *not* run), or nothing to run was specified.
    } else if read_commands_from_stdin {
        brush_interactive::InteractiveShell::new(shell_ref, input_backend, &interactive_options)?
            .run_interactively()
            .await?;

    // Otherwise a script path was given; run it. As with -c, its status is returned below.
    } else {
        let _ = shell_ref
            .lock()
            .await
            .run_script(
                Path::new(&args.script_args[0]),
                args.script_args.iter().skip(1),
            )
            .await?;
    }

    // Make sure to return the last result observed in the shell.
    let result = shell_ref.lock().await.last_exit_status();

    Ok(result)
}

/// Initializes a shell by loading profile and rc files as appropriate.
///
/// # Arguments
///
/// * `shell_ref` - A reference to the shell to initialize.
/// * `args` - The parsed command-line arguments.
async fn initialize_shell(
    shell_ref: &brush_interactive::ShellRef<impl brush_core::ShellExtensions>,
    args: &CommandLineArgs,
) -> Result<(), brush_interactive::ShellError> {
    // Compute desired profile-loading behavior.
    let profile = if args.no_profile {
        brush_core::ProfileLoadBehavior::Skip
    } else {
        brush_core::ProfileLoadBehavior::LoadDefault
    };

    // Compute desired rc-loading behavior.
    let rc = if args.no_rc {
        brush_core::RcLoadBehavior::Skip
    } else if let Some(rc_file) = &args.rc_file {
        brush_core::RcLoadBehavior::LoadCustom(rc_file.clone())
    } else {
        brush_core::RcLoadBehavior::LoadDefault
    };

    shell_ref.lock().await.load_config(&profile, &rc).await?;

    Ok(())
}

/// Instantiates a shell from command-line arguments. Does *not* run any code in the shell.
///
/// # Arguments
///
/// * `args` - The parsed command-line arguments.
/// * `cli_args` - The raw command-line arguments.
async fn instantiate_shell(
    args: &CommandLineArgs,
    cli_args: &[String],
) -> Result<BrushShell, brush_interactive::ShellError> {
    #[cfg(feature = "experimental-load")]
    let mut shell = if let Some(load_file) = &args.load_file {
        instantiate_shell_from_file(load_file.as_path())?
    } else {
        instantiate_shell_from_args(args, cli_args).await?
    };

    #[cfg(not(feature = "experimental-load"))]
    let mut shell = instantiate_shell_from_args(args, cli_args).await?;

    // Register shims for any bundled commands in the installed registry.
    // Done here (not inside the inner instantiators) so both paths are
    // covered from a single site.
    bundled::register_shims(&mut shell);

    Ok(shell)
}

#[cfg(feature = "experimental-load")]
fn instantiate_shell_from_file(
    file_path: &Path,
) -> Result<BrushShell, brush_interactive::ShellError> {
    let mut shell: BrushShell = serde_json::from_reader(std::fs::File::open(file_path)?)
        .map_err(|e| brush_interactive::ShellError::IoError(std::io::Error::other(e)))?;

    // NOTE: We need to manually register builtins because we can't serialize/deserialize them.
    // TODO(serde): we should consider whether we could/should at least track *which* are enabled.
    let builtin_set = if shell.options().sh_mode {
        brush_builtins::BuiltinSet::ShMode
    } else {
        brush_builtins::BuiltinSet::BashMode
    };

    let builtins = brush_builtins::default_builtins(builtin_set);

    for (builtin_name, builtin) in builtins {
        shell.builtins_mut().register(builtin_name, builtin);
    }

    // Add experimental builtins (if enabled).
    #[cfg(feature = "experimental-builtins")]
    for (builtin_name, builtin) in brush_experimental_builtins::experimental_builtins() {
        shell.builtins_mut().register(builtin_name, builtin);
    }

    Ok(shell)
}

/// Instantiates a shell from command-line arguments. Does *not* run any code in the shell.
///
/// # Arguments
///
/// * `args` - The parsed command-line arguments.
/// * `cli_args` - The raw command-line arguments.
async fn instantiate_shell_from_args(
    args: &CommandLineArgs,
    cli_args: &[String],
) -> Result<BrushShell, brush_interactive::ShellError> {
    // Compute login flag.
    let login = args.login || cli_args.first().is_some_and(|argv0| argv0.starts_with('-'));
    let sh_mode = args.sh_mode();

    // Compute shell name.
    let shell_name = if args.command.is_some() && !args.script_args.is_empty() {
        Some(args.script_args[0].clone())
    } else if !cli_args.is_empty() {
        Some(cli_args[0].clone())
    } else if sh_mode {
        // Simulate having been run as "sh".
        Some(String::from("sh"))
    } else {
        None
    };

    // Compute positional shell arguments.
    let shell_args = if args.command.is_some() {
        Some(args.script_args.iter().skip(1).cloned().collect())
    } else if args.read_commands_from_stdin {
        Some(args.script_args.clone())
    } else {
        None
    };

    // Commands are read from stdin if -s was provided, or if no command was specified (either via
    // -c or as a positional argument).
    let read_commands_from_stdin = args.will_read_commands_from_stdin();

    let builtin_set = if sh_mode {
        brush_builtins::BuiltinSet::ShMode
    } else {
        brush_builtins::BuiltinSet::BashMode
    };

    // Identify the file descriptors to inherit.
    let fds = args
        .inherited_fds
        .iter()
        .filter_map(|&fd| brush_core::sys::fd::try_get_file_for_open_fd(fd).map(|file| (fd, file)))
        .collect();

    // Select parser implementation to use.
    #[cfg(feature = "experimental-parser")]
    let parser_impl = if args.experimental_parser {
        brush_core::parser::ParserImpl::Winnow
    } else {
        brush_core::parser::ParserImpl::Peg
    };

    #[cfg(not(feature = "experimental-parser"))]
    let parser_impl = brush_core::parser::ParserImpl::Peg;

    // Set up the shell builder with the requested options.
    // NOTE: We skip loading profile and rc files here; that will be handled later after we've
    // fully instantiated everything we want set before running any code.
    let shell = brush_core::Shell::builder_with_extensions::<BrushShellExtensions>()
        .login(login)
        .interactive(args.is_interactive())
        .command_string_mode(args.command.is_some())
        .no_editing(args.no_editing)
        .profile(brush_core::ProfileLoadBehavior::Skip)
        .rc(brush_core::RcLoadBehavior::Skip)
        .do_not_inherit_env(args.do_not_inherit_env)
        .fds(fds)
        .maybe_shell_args(shell_args)
        .read_commands_from_stdin(read_commands_from_stdin)
        .maybe_shell_name(shell_name)
        .shell_product_display_str(productinfo::get_product_display_str())
        .sh_mode(sh_mode)
        .parser(parser_impl)
        .error_formatter(new_error_behavior(args))
        .shell_version(env!("CARGO_PKG_VERSION").to_string());

    // Add builtins.
    let shell = shell.default_builtins(builtin_set).brush_builtins();

    // Add experimental builtins (if enabled).
    #[cfg(feature = "experimental-builtins")]
    let shell = shell.experimental_builtins();

    // Build the shell.
    let mut listings = Ok(());
    let mut shell = shell
        .build_with_runtime_options(|options| {
            for (kind, name, on) in args.startup_options.iter().map(StartupOption::setting) {
                if name == argv::LIST_OPTIONS {
                    if listings.is_ok() {
                        listings = brush_builtins::write_shell_option_settings(
                            options,
                            kind,
                            on,
                            &mut std::io::stdout().lock(),
                        );
                    }
                } else if let Some(definition) = named_options(kind).get(name) {
                    definition.set(options, on);
                }
            }
        })
        .await?;
    listings?;

    // Noninteractive startup can enable monitor mode only with a controlling
    // terminal on stderr. Option listings above still show the requested setting.
    #[cfg(unix)]
    if !args.is_interactive()
        && shell.options().enable_job_control
        && !brush_core::sys::terminal::stderr_has_controlling_terminal()
    {
        let _ = writeln!(shell.stderr(), "brush: no job control in this shell");
        shell.options_mut().enable_job_control = false;
    }

    // Make adjustments.
    if let Some(xtrace_file_path) = &args.xtrace_file_path {
        enable_xtrace_to_file(&mut shell, xtrace_file_path)?;
    }

    Ok(shell)
}

fn enable_xtrace_to_file(
    shell: &mut brush_core::Shell<impl brush_core::ShellExtensions>,
    file_path: &Path,
) -> Result<(), brush_interactive::ShellError> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(file_path)
        .map_err(|e| {
            brush_interactive::ShellError::FailedToCreateXtraceFile(file_path.to_path_buf(), e)
        })?;

    let file = brush_core::openfiles::OpenFile::from(file);
    let file_fd = shell.open_files_mut().add(file)?;

    shell.options_mut().print_commands_and_arguments = true;
    shell.set_env_global(
        "BASH_XTRACEFD",
        brush_core::ShellVariable::new(file_fd.to_string()),
    )?;

    Ok(())
}

const fn new_error_behavior(args: &CommandLineArgs) -> error_formatter::Formatter {
    error_formatter::Formatter {
        use_color: !args.disable_color,
    }
}

// The default input backend must be one this build offers.
#[cfg(not(any(reedline_backend, vt_backend, basic_backend, minimal_backend)))]
compile_error!("no input backend is enabled that works on this target; enable `minimal`");

/// Whether this build offers the given input backend; see `build.rs`.
const fn is_input_backend_available(backend: InputBackendType) -> bool {
    match backend {
        InputBackendType::Reedline => cfg!(reedline_backend),
        InputBackendType::Basic => cfg!(basic_backend),
        InputBackendType::Minimal => cfg!(minimal_backend),
        InputBackendType::Vt => cfg!(vt_backend),
    }
}

fn get_default_input_backend_type(args: &CommandLineArgs) -> InputBackendType {
    // With --noediting, prefer the same simple backends as for redirected input.
    default_input_backend_type(
        !args.no_editing && std::io::stdin().is_terminal() && args.will_read_commands_from_stdin(),
    )
}

/// Returns the input backend to use if none is requested: the first this build
/// offers, of the richest for commands typed at a terminal, or else the simplest.
///
/// # Arguments
///
/// * `at_terminal` - Whether to prefer backends designed for terminal editing.
fn default_input_backend_type(at_terminal: bool) -> InputBackendType {
    use InputBackendType as B;

    // If stdin isn't a terminal, then `reedline` doesn't do the right thing
    // (reference: https://github.com/nushell/reedline/issues/509), so it comes last.
    let preferred = if at_terminal {
        [B::Reedline, B::Vt, B::Basic, B::Minimal]
    } else {
        [B::Minimal, B::Vt, B::Basic, B::Reedline]
    };

    // Some backend is always offered (see the `compile_error!` above).
    preferred
        .into_iter()
        .find(|backend| is_input_backend_available(*backend))
        .unwrap_or(B::Minimal)
}

pub(crate) fn get_event_config() -> Arc<tokio::sync::Mutex<Option<events::TraceEventConfig>>> {
    TRACE_EVENT_CONFIG.clone()
}

fn try_reset_terminal_to_defaults() -> Result<(), std::io::Error> {
    #[cfg(any(unix, windows))]
    {
        // Reset the console.
        let exec_result = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::terminal::EnableLineWrap,
            crossterm::style::ResetColor,
            crossterm::event::DisableMouseCapture,
            crossterm::event::DisableBracketedPaste,
            crossterm::cursor::Show,
            crossterm::cursor::MoveToNextLine(1),
        );

        let raw_result = crossterm::terminal::disable_raw_mode();

        exec_result?;
        raw_result?;
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use anyhow::Result;
    use pretty_assertions::{assert_eq, assert_matches};

    fn args(strs: &[&str]) -> Vec<String> {
        strs.iter().map(|s| s.to_string()).collect()
    }

    fn startup_settings(args: &CommandLineArgs) -> Vec<(&str, bool)> {
        args.startup_options
            .iter()
            .map(|option| {
                let (_, name, enabled) = option.setting();
                (name, enabled)
            })
            .collect()
    }

    #[test]
    fn plus_options_are_options_only_before_operands() -> Result<()> {
        let parsed = CommandLineArgs::parse_shell_args(args(&[
            "brush", "+o", "errexit", "-o", "nounset", "+O", "extglob", "script", "+o", "+Oz",
        ]))?;
        assert_eq!(
            startup_settings(&parsed),
            [("errexit", false), ("nounset", true), ("extglob", false)]
        );
        assert_eq!(parsed.script_args, ["script", "+o", "+Oz"]);

        let parsed = CommandLineArgs::parse_shell_args(args(&[
            "brush", "-xc", "echo", "arg0", "+o", "--", "--posix", "+O",
        ]))?;
        assert_eq!(startup_settings(&parsed), [("x", true)]);
        assert_eq!(parsed.command.as_deref(), Some("echo"));
        assert_eq!(parsed.script_args, ["arg0", "+o", "--", "--posix", "+O"]);
        Ok(())
    }

    #[test]
    fn parse_empty_args() -> Result<()> {
        let parsed_args = CommandLineArgs::parse_shell_args(args(&["brush"]))?;
        assert_matches!(parsed_args.script_args.as_slice(), []);
        Ok(())
    }

    #[test]
    fn parse_script_and_args() -> Result<()> {
        let parsed_args = CommandLineArgs::parse_shell_args(args(&[
            "brush",
            "some-script",
            "-x",
            "1",
            "--option",
        ]))?;
        assert_eq!(
            parsed_args.script_args,
            ["some-script", "-x", "1", "--option"]
        );
        Ok(())
    }

    #[test]
    fn parse_script_and_args_with_double_dash_in_script_args() -> Result<()> {
        let parsed_args = CommandLineArgs::parse_shell_args(args(&["brush", "some-script", "--"]))?;
        assert_eq!(parsed_args.script_args, ["some-script", "--"]);
        Ok(())
    }

    #[test]
    fn parse_unknown_args() {
        let result = CommandLineArgs::parse_shell_args(args(&["brush", "--unknown-option"]));
        assert!(result.is_err());
    }

    #[test]
    fn parse_c_with_double_dash_separator() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "--", "echo hello", "arg0"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert_eq!(parsed_args.script_args, ["arg0"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_double_dash_no_command() {
        assert!(CommandLineArgs::parse_shell_args(args(&["brush", "-c", "--"])).is_err());
    }

    #[test]
    fn parse_c_with_double_dash_command_is_double_dash() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "--", "--", "echo", "hi"]))?;
        assert_eq!(parsed_args.command, Some("--".to_string()));
        assert_eq!(parsed_args.script_args, ["echo", "hi"]);
        Ok(())
    }

    #[test]
    fn parse_ec_with_double_dash_separator() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-ec", "--", "echo hello", "arg0"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert_eq!(startup_settings(&parsed_args), [("e", true)]);
        assert_eq!(parsed_args.script_args, ["arg0"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_value_before_double_dash_unchanged() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "echo hi", "--", "arg0"]))?;
        assert_eq!(parsed_args.command, Some("echo hi".to_string()));
        assert_eq!(parsed_args.script_args, ["--", "arg0"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_option_before_command() -> Result<()> {
        // bash takes -c's command string from the first operand, so options may
        // sit between the two: `bash -c -l 'echo hello' arg0`.
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "-l", "echo hello", "arg0"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert!(parsed_args.login);
        assert_eq!(parsed_args.script_args, ["arg0"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_value_taking_option_before_command() -> Result<()> {
        // -o consumes its own value, so the first operand is still the command.
        let parsed_args = CommandLineArgs::parse_shell_args(args(&[
            "brush",
            "-c",
            "-o",
            "errexit",
            "echo hello",
        ]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert_eq!(startup_settings(&parsed_args), [("errexit", true)]);
        assert_eq!(parsed_args.script_args, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn parse_ec_with_option_before_command() -> Result<()> {
        // Only the `c` leaves the combined group; -e still applies.
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-ec", "-l", "echo hello"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert_eq!(startup_settings(&parsed_args), [("e", true)]);
        assert!(parsed_args.login);
        Ok(())
    }

    #[test]
    fn parse_c_with_several_options_before_command() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "-l", "-x", "echo hello"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert!(parsed_args.login);
        assert_eq!(startup_settings(&parsed_args), [("x", true)]);
        assert_eq!(parsed_args.script_args, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn parse_c_after_value_taking_option() -> Result<()> {
        // "errexit" is -o's value rather than an operand, so option parsing
        // continues and the command is still the first operand.
        let parsed_args = CommandLineArgs::parse_shell_args(args(&[
            "brush",
            "-o",
            "errexit",
            "-c",
            "-l",
            "echo hello",
        ]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert_eq!(startup_settings(&parsed_args), [("errexit", true)]);
        assert!(parsed_args.login);
        Ok(())
    }

    #[test]
    fn parse_c_after_script_stays_a_script_argument() -> Result<()> {
        // Option parsing stops at the first operand, so these reach the script:
        // `bash announce.sh -c -l` passes "-c" and "-l" as $1 and $2.
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "announce.sh", "-c", "-l"]))?;
        assert!(parsed_args.command.is_none());
        assert!(!parsed_args.login);
        assert_eq!(parsed_args.script_args, ["announce.sh", "-c", "-l"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_double_dash_and_option_like_command() -> Result<()> {
        // After `--`, the next token is the command even when it looks like an
        // option: `bash -c -- -l 'echo zero'` runs `-l` with $0 of "echo zero".
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "--", "-l", "echo zero"]))?;
        assert_eq!(parsed_args.command, Some("-l".to_string()));
        assert!(!parsed_args.login);
        assert_eq!(parsed_args.script_args, ["echo zero"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_option_and_no_command() {
        // bash: "-c: option requires an argument", exit 2.
        assert!(CommandLineArgs::parse_shell_args(args(&["brush", "-c", "-l"])).is_err());
    }

    #[test]
    fn parse_c_with_option_then_double_dash() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "-l", "--", "echo hello"]))?;
        assert_eq!(parsed_args.command, Some("echo hello".to_string()));
        assert!(parsed_args.login);
        assert_eq!(parsed_args.script_args, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn parse_c_with_option_and_doubled_double_dash() -> Result<()> {
        // Only the first `--` terminates options; the second is the command
        // operand, matching `bash -c -l -- -- echo hi`.
        let parsed_args = CommandLineArgs::parse_shell_args(args(&[
            "brush", "-c", "-l", "--", "--", "echo", "hi",
        ]))?;
        assert_eq!(parsed_args.command, Some("--".to_string()));
        assert_eq!(parsed_args.script_args, ["echo", "hi"]);
        Ok(())
    }

    #[test]
    fn parse_c_combined_with_other_flags() -> Result<()> {
        // `-c` groups with other short flags in any order, as in `brush -cl "echo hi"`.
        for argv in [
            &["brush", "-cl", "echo hi", "name"][..],
            &["brush", "-lc", "echo hi", "name"][..],
            &["brush", "-c", "-l", "echo hi", "name"][..],
        ] {
            let parsed_args = CommandLineArgs::parse_shell_args(args(argv))?;
            assert!(parsed_args.login, "for {argv:?}");
            assert_eq!(
                parsed_args.command,
                Some("echo hi".to_string()),
                "for {argv:?}"
            );
            assert_eq!(parsed_args.script_args, ["name"], "for {argv:?}");
        }
        Ok(())
    }

    #[test]
    fn parse_c_without_command_string() {
        assert!(CommandLineArgs::parse_shell_args(args(&["brush", "-c"])).is_err());
    }

    #[test]
    fn parse_c_with_empty_command_string() -> Result<()> {
        let parsed_args = CommandLineArgs::parse_shell_args(args(&["brush", "-c", ""]))?;
        assert_eq!(parsed_args.command, Some(String::new()));
        Ok(())
    }

    #[test]
    fn invalid_startup_option_names_are_rejected() -> Result<()> {
        // Named flags consume the following word even when it looks like a
        // switch or the end-of-options marker.
        for value in ["-c", "+e", "--", "", "nosuch"] {
            for (flag, diagnostic) in [
                ("-o", "invalid option name"),
                ("+o", "invalid option name"),
                ("-O", "invalid shell option name"),
                ("+O", "invalid shell option name"),
            ] {
                let result =
                    CommandLineArgs::parse_shell_args(args(&["brush", flag, value, "-c", ":"]));
                let error = result
                    .err()
                    .ok_or_else(|| anyhow::anyhow!("{flag} unexpectedly accepted {value:?}"))?;
                assert_eq!(error.exit_code, 2);
                assert_eq!(error.message, format!("brush: {value}: {diagnostic}"));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn startup_sh_and_posix_options_apply_in_order() -> Result<()> {
        for (flags, sh, posix) in [
            (&["--sh"][..], true, true),
            (&["+o", "posix", "--sh"][..], true, true),
            (&["--sh", "+o", "posix"][..], true, false),
            (&["+o", "posix", "-o", "posix"][..], false, true),
            (&["--posix", "+o", "posix"][..], false, false),
        ] {
            let mut argv = args(&["brush"]);
            argv.extend(args(flags));
            argv.extend(args(&["-c", ":"]));
            let parsed = CommandLineArgs::parse_shell_args(argv.clone())?;
            let shell = instantiate_shell_from_args(&parsed, &argv).await?;
            assert_eq!(
                (shell.options().sh_mode, shell.options().posix_mode),
                (sh, posix),
                "for {flags:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn startup_history_option_takes_effect_during_shell_initialization() -> Result<()> {
        // History storage is created during initialization, using the final
        // setting from the command line.
        let argv = args(&["brush", "+o", "history", "-o", "history", "-c", ":"]);
        let parsed = CommandLineArgs::parse_shell_args(argv.clone())?;
        let shell = instantiate_shell_from_args(&parsed, &argv).await?;
        assert!(shell.history().is_some());
        Ok(())
    }

    #[test]
    fn parse_o_in_a_short_option_bundle() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-eo", "errexit", "-c", ":"]))?;
        assert_eq!(
            startup_settings(&parsed_args),
            [("e", true), ("errexit", true)]
        );
        assert_eq!(parsed_args.command.as_deref(), Some(":"));

        // An option name always occupies its own argument, even inside a bundle.
        let error = CommandLineArgs::parse_shell_args(args(&["brush", "-oerrexit", "--", "echo"]));
        assert!(matches!(error, Err(ParseError { exit_code: 2, .. })));
        Ok(())
    }

    #[test]
    fn parse_bool_flag_before_double_dash_not_transformed() -> Result<()> {
        // -e is a boolean flag, not -c. The -- ends the options, so
        // everything after it is positional (including -c).
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-e", "--", "-c", "echo"]))?;
        assert!(parsed_args.command.is_none());
        assert_eq!(startup_settings(&parsed_args), [("e", true)]);
        assert_eq!(parsed_args.script_args, ["-c", "echo"]);
        Ok(())
    }

    #[test]
    fn parse_s_with_double_dash_separator() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-s", "--", "--", "a"]))?;
        assert!(parsed_args.read_commands_from_stdin);
        assert_eq!(parsed_args.script_args, ["--", "a"]);
        Ok(())
    }

    #[test]
    fn parse_double_dash_before_script() -> Result<()> {
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "--", "script.sh", "--", "x"]))?;
        assert_eq!(parsed_args.script_args, ["script.sh", "--", "x"]);
        Ok(())
    }

    #[test]
    fn parse_c_with_double_dash_and_later_double_dash() -> Result<()> {
        // The first -- ends option parsing. The second reaches the command
        // as a literal argument.
        let parsed_args =
            CommandLineArgs::parse_shell_args(args(&["brush", "-c", "--", "echo", "--", "more"]))?;
        assert_eq!(parsed_args.command, Some("echo".to_string()));
        assert_eq!(parsed_args.script_args, ["--", "more"]);
        Ok(())
    }

    #[test]
    fn parse_c_flag_group_edge_cases() -> Result<()> {
        // `-C` is a different flag.
        let parsed_args = CommandLineArgs::parse_shell_args(args(&["brush", "-C", "script.sh"]))?;
        assert!(!parsed_args.command_string_mode);
        assert!(parsed_args.command.is_none());

        // `-oc` is `-o` with an invalid option name, so it fails instead of
        // enabling command-string mode.
        let result = CommandLineArgs::parse_shell_args(args(&["brush", "-oc", "script.sh"]));
        assert!(matches!(result, Err(ParseError { exit_code: 2, .. })));
        Ok(())
    }

    #[test]
    fn defaults_to_an_available_input_backend() {
        for at_terminal in [true, false] {
            let backend = default_input_backend_type(at_terminal);
            assert!(is_input_backend_available(backend), "{backend:?}");
        }
    }

    #[cfg(reedline_backend)]
    #[test]
    fn defaults_to_reedline_at_a_terminal() {
        assert_eq!(default_input_backend_type(true), InputBackendType::Reedline);
    }

    #[cfg(all(not(reedline_backend), vt_backend))]
    #[test]
    fn defaults_to_vt_at_a_terminal_without_reedline() {
        assert_eq!(default_input_backend_type(true), InputBackendType::Vt);
    }

    #[cfg(minimal_backend)]
    #[test]
    fn defaults_to_minimal_away_from_a_terminal() {
        assert_eq!(default_input_backend_type(false), InputBackendType::Minimal);
    }
}
