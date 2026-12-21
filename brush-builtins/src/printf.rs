use std::{ffi::OsString, io::Write, ops::ControlFlow};
use uucore::format;

use brush_core::{Error, ErrorKind, ExecutionResult, builtins, escape, expansion};

/// Format a string.
#[derive(winnow_args::Args)]
#[arg(disable_help_flag, disable_version_flag, disable_help_subcommand)]
pub(crate) struct PrintfCommand {
    /// If specified, the output of the command is assigned to this variable.
    #[arg(short = 'v', allow_hyphen_values)]
    output_variables: Vec<String>,

    /// Format string + arguments to the format string.
    #[arg(positional, stop_flags, required)]
    format_and_args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(PrintfCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for PrintfCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        // Every -v name must be valid, not just the last one, which is used.
        let parser_options = context.shell.parser_options();
        if let Some(invalid) = self
            .output_variables
            .iter()
            .find(|name| !valid_output_variable(name, &parser_options))
        {
            writeln!(
                context.stderr(),
                "{}: `{invalid}': not a valid identifier",
                context.command_name
            )?;
            return Ok(ExecutionResult::new(2));
        }

        // uucore reports an argument that isn't a number (`%d abc`) on stderr
        // and in its exit code, then formats it as 0 and carries on; the
        // exit code is how we return 1 for it, as bash does.
        uucore::error::set_exit_code(0);
        let clock = Clock {
            started: epoch_seconds(context.shell.started()),
        };
        let mut stderr = context.stderr();
        let command = &context.command_name;
        let mut warn = |text: &str| writeln!(stderr, "{command}: warning: {text}");

        if let Some(variable_name) = self.output_variables.last() {
            // Format to a u8 vector.
            let mut result: Vec<u8> = vec![];
            format(
                self.format_and_args.as_slice(),
                &clock,
                &mut result,
                &mut warn,
            )?;

            // Convert to a string.
            let result_str = String::from_utf8(result).map_err(|_| {
                brush_core::ErrorKind::PrintfInvalidUsage("invalid UTF-8 output".into())
            })?;

            // Assign to the selected variable.
            expansion::assign_to_named_parameter(
                context.shell,
                &context.params,
                variable_name,
                result_str,
            )
            .await?;
        } else {
            let stdout = context.stdout();
            format(self.format_and_args.as_slice(), &clock, stdout, &mut warn)?;
            context.stdout().flush()?;
        }

        Ok(ExecutionResult::new(u8::from(
            uucore::error::get_exit_code() != 0,
        )))
    }
}

/// Whether `name` is a variable name, or one followed by a non-empty `[subscript]`,
/// by the grammar of an assignment's name. The subscript isn't evaluated here.
fn valid_output_variable(name: &str, options: &brush_parser::ParserOptions) -> bool {
    use brush_parser::ast::{AssignmentName, AssignmentValue};
    match brush_parser::word::parse_scalar_assignment(&format!("{name}="), options) {
        Ok(assignment) if !assignment.append => {
            matches!(&assignment.value, AssignmentValue::Scalar(word) if word.value.is_empty())
                && match assignment.name {
                    AssignmentName::VariableName(_) => true,
                    AssignmentName::ArrayElementName(_, index) => !index.is_empty(),
                }
        }
        _ => false,
    }
}

/// Takes a warning of `printf`, such as an invalid time format.
type Warn<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

fn format(
    format_and_args: &[String],
    clock: &Clock,
    writer: impl Write,
    warn: &mut Warn<'_>,
) -> Result<(), brush_core::Error> {
    match format_and_args {
        // Handle format string with arguments using uucore
        [fmt, args @ ..] => format_via_uucore(fmt, args.iter(), clock, writer, warn),
        // Handle case with no format string (we shouldn't be able to get here since parsing
        // fails when the format string is missing)
        [] => Err(ErrorKind::PrintfInvalidUsage("missing operand".into()).into()),
    }
}

fn format_via_uucore(
    format_string: &str,
    args: impl Iterator<Item = impl Into<OsString>>,
    clock: &Clock,
    mut writer: impl Write,
    warn: &mut Warn<'_>,
) -> Result<(), brush_core::Error> {
    // Convert string arguments to FormatArgument::Unparsed
    let format_args: Vec<_> = args
        .map(|s| format::FormatArgument::Unparsed(s.into()))
        .collect();

    // Parse format string once.
    let format_items = parse_format_string(format_string)?;

    // Wrap the format arguments.
    let mut format_args_wrapper = format::FormatArguments::new(&format_args);

    // Determine whether the format string contains any specifiers that consume arguments. If it
    // doesn't, then we must only run through it once -- even when extra arguments are provided --
    // since otherwise we'd loop forever waiting for arguments that will never be consumed. This
    // matches the behavior of other shells, which print such a format string exactly once.
    let format_consumes_args = format_items.iter().any(|item| {
        matches!(
            item,
            Item::Format(format::FormatItem::Spec(_), _) | Item::Time(_)
        ) || matches!(item, Item::BadTime(bad) if bad.stars > 0)
    });

    // Keep going until we've exhausted all format arguments. Also make sure to run at least once
    // even if there's no format arguments.
    while format_args.is_empty() || !format_args_wrapper.is_exhausted() {
        // Process all format items, in order. We'll bail when we're told to stop.
        for item in &format_items {
            let (item, backslash_quote) = match item {
                Item::Format(item, backslash_quote) => (item, backslash_quote),
                Item::Time(spec) => {
                    write_time(spec, &mut format_args_wrapper, clock, &mut writer)?;
                    continue;
                }
                Item::BadTime(bad) => {
                    if let Ok(format::Spec::QuotedString { position }) =
                        format::Spec::parse(&mut &b"q"[..])
                    {
                        for _ in 0..bad.stars {
                            format_args_wrapper.next_i64(position);
                        }
                    }
                    warn(&format!(
                        "`{}': invalid time format specification",
                        bad.found
                    ))?;
                    writer.write_all(bad.text.as_bytes())?;
                    continue;
                }
            };
            if let (format::FormatItem::Spec(format::Spec::QuotedString { position }), true) =
                (item, *backslash_quote)
            {
                let arg = format_args_wrapper.next_string(*position).to_string_lossy();
                let quoted = quote_printf_q(&arg);
                write!(writer, "{quoted}")?;
                continue;
            }

            let control_flow = item
                .write(&mut writer, &mut format_args_wrapper)
                .map_err(|e| match e {
                    // Propagate I/O errors directly so they can be handled appropriately
                    format::FormatError::IoError(io_err) => Error::from(io_err),
                    // Wrap other format errors
                    other => Error::from(ErrorKind::PrintfInvalidUsage(std::format!(
                        "printf formatting error: {other}"
                    ))),
                })?;

            if control_flow == ControlFlow::Break(()) {
                break;
            }
        }

        // If the format string doesn't consume any arguments, stop now; otherwise we'd reprocess
        // it forever since no arguments will ever be consumed.
        if !format_consumes_args {
            break;
        }

        // Start next batch if not exhausted
        if !format_args_wrapper.is_exhausted() {
            format_args_wrapper.start_next_batch();
        }

        if format_args.is_empty() {
            break;
        }
    }

    Ok(())
}

fn quote_printf_q(s: &str) -> String {
    // Like bash's, this escapes commas too, so the result is safe even inside a brace
    // expansion.
    let options = escape::QuoteOptions::builder()
        .preferred_mode(escape::QuoteMode::BackslashEscape)
        .quote_commas(true)
        .build();
    escape::quote(s, &options).into_owned()
}

/// A format item: one that uucore writes, with whether a `%q` gets bash's quoting, a
/// `%(format)T`, or a `%(` with a bad time format.
enum Item {
    Format(format::FormatItem<format::EscapedChar>, bool),
    Time(TimeSpec),
    BadTime(BadTime),
}

/// A `%[flags][width][.precision](` that starts no valid `%(format)T`. Bash takes an
/// argument for each `*`, writes a warning that names the character after the `)`, if there
/// is one, writes the spec up to its `(` as text, and reads the rest of the format again.
struct BadTime {
    text: String,
    found: String,
    stars: usize,
}

/// A `%[flags][width][.precision](format)T` spec: a time in seconds since the epoch, with
/// a `strftime`-style format. A width or a precision of `None` is a `*`.
struct TimeSpec {
    left: bool,
    width: Option<i64>,
    precision: Option<i64>,
    format: String,
}

/// What a `%(format)T` spec needs from the shell: the time that it started, for the
/// argument `-2`.
#[derive(Default)]
struct Clock {
    started: i64,
}

fn epoch_seconds(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

fn parse_format_string(format_string: &str) -> Result<Vec<Item>, brush_core::Error> {
    let mut items = vec![];
    let mut rest = format_string;
    while let Some((before, time, after)) = split_time_spec(rest) {
        items.extend(parse_uucore_items(before)?);
        items.push(time);
        rest = after;
    }
    items.extend(parse_uucore_items(rest)?);
    Ok(items)
}

/// Finds the first `%[flags][width][.precision](format)T` of a format. Returns the text
/// before it, its item, and the text after it. A `%%` is plain text.
fn split_time_spec(text: &str) -> Option<(&str, Item, &str)> {
    let mut start = 0;
    while let Some(offset) = text.get(start..)?.find('%') {
        let after = start + offset + 1;
        let tail = text.get(after..)?;
        if tail.starts_with('%') {
            start = after + 1;
            continue;
        }
        if let Some((time, length)) = time_spec(tail) {
            return Some((text.get(..after - 1)?, time, text.get(after + length..)?));
        }
        start = after;
    }
    None
}

/// Parses `[flags][width][.precision](format)T`, the text after a `%`. Returns the item and
/// the length of the text that it takes. The format ends at the first `)`. A format with a
/// `(`, a format with no `)`, and a `)` with no `T` after it give an `Item::BadTime`.
fn time_spec(text: &str) -> Option<(Item, usize)> {
    let (modifiers, rest) = text.split_at(text.find('(')?);
    let (flags, counts) = modifiers.split_at(
        modifiers
            .find(|c| !"-+ #0".contains(c))
            .unwrap_or(modifiers.len()),
    );
    let (width, precision) = counts
        .split_once('.')
        .map_or((counts, None), |(w, p)| (w, Some(p)));
    let count = |t: &str| match t {
        "*" => Some(None),
        "" => Some(Some(0)),
        _ => t.parse().ok().map(Some),
    };
    let width = count(width)?;
    let precision = precision.map_or(Some(Some(-1)), count)?;
    let body = rest.get(1..)?;
    let format = body
        .find(')')
        .and_then(|close| body.get(..close))
        .filter(|format| !format.contains('('));
    let next = format
        .and_then(|format| body.get(format.len() + 1..))
        .and_then(|tail| tail.chars().next());
    let Some(format) = format.filter(|_| next == Some('T')) else {
        let text = format!("%{modifiers}(");
        let found = next.map(String::from).unwrap_or_default();
        let stars = usize::from(width.is_none()) + usize::from(precision.is_none());
        let bad = BadTime { text, found, stars };
        return Some((Item::BadTime(bad), modifiers.len() + 1));
    };
    let spec = TimeSpec {
        left: flags.contains('-'),
        width,
        precision,
        format: format.to_owned(),
    };
    Some((Item::Time(spec), modifiers.len() + format.len() + 3))
}

/// Writes the time of a `%(format)T` spec, as bash does. No argument and `-1` are now, and
/// `-2` is the time that the shell started. A time outside the range of dates writes
/// nothing.
fn write_time(
    spec: &TimeSpec,
    args: &mut format::FormatArguments<'_>,
    clock: &Clock,
    mut writer: impl Write,
) -> Result<(), brush_core::Error> {
    let Ok(format::Spec::QuotedString { position: next }) = format::Spec::parse(&mut &b"q"[..])
    else {
        return Ok(());
    };
    let width = spec.width.unwrap_or_else(|| args.next_i64(next));
    let precision = spec.precision.unwrap_or_else(|| args.next_i64(next));
    let seconds = match args.peek_arg().map(|_| args.next_i64(next)) {
        None | Some(-1) => epoch_seconds(std::time::SystemTime::now()),
        Some(-2) => clock.started,
        Some(seconds) => seconds,
    };
    let text = brush_core::timing::format_epoch(seconds, &spec.format).unwrap_or_default();
    let text: String = text
        .chars()
        .take(usize::try_from(precision).unwrap_or(usize::MAX))
        .collect();
    let fill = usize::try_from(width.unsigned_abs()).map_or(0, |w| w.saturating_sub(text.len()));
    if spec.left || width < 0 {
        write!(writer, "{text}{}", " ".repeat(fill))?;
    } else {
        write!(writer, "{}{text}", " ".repeat(fill))?;
    }
    Ok(())
}

fn parse_uucore_items(format_string: &str) -> Result<Vec<Item>, brush_core::Error> {
    let format_items: Result<Vec<_>, _> = format::parse_spec_and_escape(format_string.as_bytes())
        .map(|result| match result {
            Ok(item @ format::FormatItem::Spec(format::Spec::QuotedString { .. })) => {
                Ok(Item::Format(item, true))
            }
            Ok(item) => Ok(Item::Format(item, false)),
            // Fixed q/Q modifiers are deliberately ignored; dynamic modifiers remain unsupported
            // until uucore exposes quoted-string metadata.
            Err(format::FormatError::SpecError(spec, span))
                if matches!(spec.last(), Some(b'q' | b'Q'))
                    && !spec.contains(&b'*')
                    && !spec.contains(&b'$') =>
            {
                let mut bare_q: &[u8] = b"q";
                let item = format::Spec::parse(&mut bare_q)
                    .map(format::FormatItem::Spec)
                    .map_err(|spec| format::FormatError::SpecError(spec.to_vec(), span))?;
                Ok(Item::Format(item, !spec.contains(&b'#')))
            }
            Err(error) => Err(error),
        })
        .collect();

    // Observe any errors we encountered along the way.
    let format_items = format_items
        .map_err(|e| ErrorKind::PrintfInvalidUsage(format!("printf parsing error: {e}")))?;

    Ok(format_items)
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn sprintf_via_uucore(
        format_string: &str,
        args: impl Iterator<Item = impl Into<OsString>>,
    ) -> Result<String> {
        Ok(sprintf_warnings(format_string, args)?.0)
    }

    fn sprintf_warnings(
        format_string: &str,
        args: impl Iterator<Item = impl Into<OsString>>,
    ) -> Result<(String, Vec<String>)> {
        let mut result = vec![];
        let mut warnings = vec![];
        let mut warn = |text: &str| {
            warnings.push(text.to_owned());
            Ok(())
        };
        format_via_uucore(
            format_string,
            args,
            &Clock::default(),
            &mut result,
            &mut warn,
        )?;
        Ok((String::from_utf8(result)?, warnings))
    }

    #[test]
    fn test_basic_sprintf() -> Result<()> {
        assert_eq!(sprintf_via_uucore("%s", std::iter::once(&"xyz"))?, "xyz");
        assert_eq!(sprintf_via_uucore(r"%d\n", std::iter::once(&"1"))?, "1\n");

        Ok(())
    }

    #[test]
    fn test_sprintf_without_args() -> Result<()> {
        let empty: [&str; 0] = [];

        assert_eq!(sprintf_via_uucore("xyz", empty.iter())?, "xyz");
        assert_eq!(sprintf_via_uucore("%s|", empty.iter())?, "|");

        Ok(())
    }

    #[test]
    fn test_sprintf_time() -> Result<()> {
        let clock = Clock { started: 86_400 };
        let mut result = vec![];
        format_via_uucore(
            "%(%s)T|",
            ["0", "-2"].iter(),
            &clock,
            &mut result,
            &mut |_| Ok(()),
        )?;
        assert_eq!(String::from_utf8(result)?, "0|86400|");
        assert_eq!(
            sprintf_via_uucore(
                "[%-4(%s)T][%.1(%s)T][%*(%s)T]",
                ["7", "42", "3", "7"].iter()
            )?,
            "[7   ][4][  7]"
        );
        let empty: [&str; 0] = [];
        assert_eq!(sprintf_via_uucore("%%(%%)T", empty.iter())?, "%(%)T");

        Ok(())
    }

    #[test]
    fn test_sprintf_bad_time() -> Result<()> {
        let warning = |found: &str| vec![format!("`{found}': invalid time format specification")];
        assert_eq!(
            sprintf_warnings("[%-5(a)b)T %s]", ["x"].iter())?,
            ("[%-5(a)b)T x]".to_owned(), warning("b"))
        );
        assert_eq!(
            sprintf_via_uucore("[%*.*(a)b)T|%s]", ["5", "3", "x", "6", "4", "y"].iter())?,
            "[%*.*(a)b)T|x][%*.*(a)b)T|y]"
        );
        let empty: [&str; 0] = [];
        assert_eq!(
            sprintf_warnings("%(a(b)T|%(a)", empty.iter())?,
            (
                "%(a(b)T|%(a)".to_owned(),
                [warning(""), warning("")].concat()
            )
        );

        Ok(())
    }

    #[test]
    fn test_sprintf_with_cycles() -> Result<()> {
        assert_eq!(sprintf_via_uucore("%s|", ["x", "y"].iter())?, "x|y|");

        Ok(())
    }
}
