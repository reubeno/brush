use crate::{
    ExecutionParameters, cache, error, expansion, extensions,
    shell::Shell,
    sys::{self, users},
};
use brush_parser::prompt::PromptPiece;
use std::path::Path;

const VERSION_MAJOR: &str = env!("CARGO_PKG_VERSION_MAJOR");
const VERSION_MINOR: &str = env!("CARGO_PKG_VERSION_MINOR");
const VERSION_PATCH: &str = env!("CARGO_PKG_VERSION_PATCH");

pub(crate) async fn expand_prompt(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    spec: &str,
) -> Result<String, error::Error> {
    // Parse the prompt spec into its pieces.
    let prompt_pieces = parse_prompt(spec, shell.parser_options().parser_impl)?;

    // Now, render each piece.
    let mut formatted_prompt = String::new();
    let expand = shell.options().expand_prompt_strings;
    for piece in prompt_pieces {
        // When further expansion is enabled, we scope expansion to source text from
        // the original prompt spec. That also includes handling `\\`, which escapes
        // what follows it, and `\044`, which stands for a `$` that expands.
        let apply_quoting = expand
            && !matches!(
                piece,
                PromptPiece::Literal(_)
                    | PromptPiece::EscapedSequence(_)
                    | PromptPiece::Backslash
                    | PromptPiece::AsciiCharacter(_)
            );

        let formatted_piece = format_prompt_piece(shell, piece)?;

        if apply_quoting {
            formatted_prompt.push_str(
                &brush_parser::word::DoubleQuotedTextKind::Prompt.quote(&formatted_piece),
            );
        } else {
            formatted_prompt.push_str(&formatted_piece);
        }
    }

    if expand {
        match expansion::basic_expand_prompt_word(shell, params, &formatted_prompt).await {
            Ok(expanded) => formatted_prompt = expanded,
            // As in bash, a prompt that fails to expand (e.g., a bad substitution) is reported
            // and shown as it was before this expansion. It's done here, not in the callers,
            // because every prompt (PS0-PS2, PS4, `${x@P}`) wants it and only here is the
            // unexpanded text at hand.
            Err(err) => {
                let _ = shell.display_error(&mut params.stderr(shell), &err);
            }
        }
    }

    Ok(formatted_prompt)
}

fn parse_prompt(
    spec: &str,
    parser_impl: brush_parser::ParserImpl,
) -> Result<Vec<brush_parser::prompt::PromptPiece>, brush_parser::WordParseError> {
    thread_local! {
        static CACHE: cache::Cache<
            (String, brush_parser::ParserImpl),
            Vec<brush_parser::prompt::PromptPiece>,
        > = cache::new();
    }
    cache::get_or_parse(&CACHE, (spec.to_owned(), parser_impl), || {
        brush_parser::prompt::parse_with(spec, parser_impl)
    })
}

fn format_prompt_piece(
    shell: &Shell<impl extensions::ShellExtensions>,
    piece: brush_parser::prompt::PromptPiece,
) -> Result<String, error::Error> {
    let formatted = match piece {
        brush_parser::prompt::PromptPiece::EscapedSequence(s) => s,
        brush_parser::prompt::PromptPiece::Literal(l) => l,
        brush_parser::prompt::PromptPiece::AsciiCharacter(c) => {
            char::from_u32(c).map_or_else(String::new, |c| c.to_string())
        }
        brush_parser::prompt::PromptPiece::Backslash => "\\".to_owned(),
        brush_parser::prompt::PromptPiece::BellCharacter => "\x07".to_owned(),
        brush_parser::prompt::PromptPiece::CarriageReturn => "\r".to_owned(),
        brush_parser::prompt::PromptPiece::CurrentCommandNumber => {
            shell.command_number().to_string()
        }
        brush_parser::prompt::PromptPiece::CurrentHistoryNumber => {
            return error::unimp("prompt: current history number");
        }
        brush_parser::prompt::PromptPiece::CurrentUser => users::get_current_username()?,
        brush_parser::prompt::PromptPiece::CurrentWorkingDirectory {
            tilde_replaced,
            basename,
        } => format_current_working_directory(shell, tilde_replaced, basename),
        brush_parser::prompt::PromptPiece::Date(format) => {
            format_date(&crate::timing::to_local(jiff::Timestamp::now()), &format)
        }
        brush_parser::prompt::PromptPiece::DollarOrPound => {
            if users::is_root() {
                "#".to_owned()
            } else {
                "$".to_owned()
            }
        }
        // NOTE: We mimic bash and convert \[ into \001, a.k.a. RL_PROMPT_START_IGNORE.
        // It will need to get removed before it's actually displayed. While present it
        // also has the important (compatible) side effect of ensuring the text on either
        // side of it is not concatenated together, potentially resulting in incompatible
        // variable expansions. Also, we *only* do this if the shell is interactive.
        brush_parser::prompt::PromptPiece::EndNonPrintingSequence => {
            if shell.options().interactive {
                "\x02".to_owned()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::EscapeCharacter => "\x1b".to_owned(),
        brush_parser::prompt::PromptPiece::Hostname {
            only_up_to_first_dot,
        } => {
            let hn = sys::network::get_hostname()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if only_up_to_first_dot && let Some((first, _)) = hn.split_once('.') {
                return Ok(first.to_owned());
            }
            hn
        }
        brush_parser::prompt::PromptPiece::Newline => "\n".to_owned(),
        brush_parser::prompt::PromptPiece::NumberOfManagedJobs => {
            shell.jobs().jobs.len().to_string()
        }
        brush_parser::prompt::PromptPiece::ShellBaseName => {
            if let Some(shell_name) = shell.current_shell_name() {
                Path::new(shell_name.as_ref())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::ShellRelease => {
            std::format!("{VERSION_MAJOR}.{VERSION_MINOR}.{VERSION_PATCH}")
        }
        brush_parser::prompt::PromptPiece::ShellVersion => {
            std::format!("{VERSION_MAJOR}.{VERSION_MINOR}")
        }
        // NOTE: See above note for EndNonPrintingSequence
        brush_parser::prompt::PromptPiece::StartNonPrintingSequence => {
            if shell.options().interactive {
                "\x01".to_owned()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::TerminalDeviceBaseName => {
            sys::terminal::try_get_terminal_device_path()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
                .unwrap_or_default()
        }
        brush_parser::prompt::PromptPiece::Time(time_fmt) => {
            format_time(&crate::timing::to_local(jiff::Timestamp::now()), &time_fmt)
        }
    };

    Ok(formatted)
}

fn format_current_working_directory(
    shell: &Shell<impl extensions::ShellExtensions>,
    tilde_replaced: bool,
    basename: bool,
) -> String {
    let mut working_dir_str = shell.working_dir().to_string_lossy().to_string();

    if tilde_replaced {
        working_dir_str = shell.tilde_shorten(working_dir_str);
    }

    if basename && let Some(filename) = Path::new(&working_dir_str).file_name() {
        working_dir_str = filename.to_string_lossy().to_string();
    }

    // ast-grep-ignore: platform-cfg-outside-sys
    if cfg!(windows) {
        working_dir_str = working_dir_str.replace('\\', "/");
    }

    working_dir_str
}

fn format_time(
    datetime: &jiff::ZonedDateTime,
    format: &brush_parser::prompt::PromptTimeFormat,
) -> String {
    let fmt = match format {
        brush_parser::prompt::PromptTimeFormat::TwelveHourAM => "%I:%M %p",
        brush_parser::prompt::PromptTimeFormat::TwelveHourHHMMSS => "%I:%M:%S",
        brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMM => "%H:%M",
        brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMMSS => "%H:%M:%S",
    };

    crate::timing::strftime(datetime, fmt)
}

fn format_date(
    datetime: &jiff::ZonedDateTime,
    format: &brush_parser::prompt::PromptDateFormat,
) -> String {
    let fmt = match format {
        brush_parser::prompt::PromptDateFormat::WeekdayMonthDate => "%a %b %d",
        brush_parser::prompt::PromptDateFormat::Custom(fmt) => fmt.as_str(),
    };

    crate::timing::strftime(datetime, fmt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_time() {
        // Create a well-known test date/time.
        let dt = "2024-12-25T13:34:56.789Z[UTC]"
            .parse::<jiff::ZonedDateTime>()
            .unwrap();

        assert_eq!(
            format_time(&dt, &brush_parser::prompt::PromptTimeFormat::TwelveHourAM),
            "01:34 PM"
        );

        assert_eq!(
            format_time(
                &dt,
                &brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMMSS
            ),
            "13:34:56"
        );

        assert_eq!(
            format_time(
                &dt,
                &brush_parser::prompt::PromptTimeFormat::TwelveHourHHMMSS
            ),
            "01:34:56"
        );
    }

    #[test]
    fn test_format_date() {
        // Create a well-known test date/time.
        let dt = "2024-12-25T12:34:56.789Z[UTC]"
            .parse::<jiff::ZonedDateTime>()
            .unwrap();

        assert_eq!(
            format_date(
                &dt,
                &brush_parser::prompt::PromptDateFormat::WeekdayMonthDate
            ),
            "Wed Dec 25"
        );

        assert_eq!(
            format_date(
                &dt,
                &brush_parser::prompt::PromptDateFormat::Custom(String::from("%Y-%m-%d"))
            ),
            "2024-12-25"
        );

        assert_eq!(
            format_date(
                &dt,
                &brush_parser::prompt::PromptDateFormat::Custom(String::from(
                    "%Y-%m-%d %H:%M:%S.%f"
                ))
            ),
            "2024-12-25 12:34:56.789"
        );
    }
}
