use super::ParseError;
use crate::args::CommandLineArgs;
use brush_core::namedoptions::{ShellOptionKind, options as named_options};
use winnow_args::Args as _;

// A process argument cannot contain NUL. An explicitly empty option name still fails.
pub(super) const LIST_OPTIONS: &str = "\0";

pub(super) struct Normalized {
    pub(super) words: Vec<String>,
    pub(super) usage_error_status: u8,
}

/// Keep the operand boundary intact while separating short options. In a short
/// bundle, each o or O takes its name from the next argument, never from the bundle.
pub(super) fn normalize(mut words: impl Iterator<Item = String>) -> Result<Normalized, ParseError> {
    let help = CommandLineArgs::help_data();
    let mut normalized = Vec::new();
    let mut short_seen = false;
    let mut show_version = false;
    let mut show_help = false;
    let mut errexit = false;
    while let Some(word) = words.next() {
        if word == "--" || word == "-" {
            if !show_help && !show_version {
                normalized.push("--".into());
                normalized.extend(words);
            }
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, false), |(name, _)| (name, true));
            let definition = help.items.iter().find(|flag| {
                flag.long == Some(name)
                    || flag.aliases.contains(&name)
                    || flag.visible_aliases.contains(&name)
            });
            if short_seen && is_bash_long_option(name) {
                return Err(ParseError {
                    message: format!("brush: {word}: invalid option after a short option"),
                    exit_code: usage_error_status(errexit),
                });
            }
            if attached && matches!(name, "rcfile" | "init-file" | "help") {
                return Err(ParseError {
                    message: format!("brush: {word}: invalid option"),
                    exit_code: 2,
                });
            }
            let takes_value = definition.is_some_and(|flag| flag.value_name.is_some());
            show_version |= name == "version";
            if name == "help" {
                show_help = true;
                continue;
            }
            let value = if takes_value && !attached {
                Some(words.next().ok_or_else(|| ParseError {
                    message: format!("brush: --{name}: option requires an argument"),
                    exit_code: usage_error_status(errexit),
                })?)
            } else {
                None
            };
            normalized.push(word);
            normalized.extend(value);
        } else if let Some(sign) = word.chars().next().filter(|&c| c == '-' || c == '+')
            && word.len() > 1
        {
            if show_help || show_version {
                break;
            }
            short_seen = true;
            for flag in word.chars().skip(1) {
                if !help.items.iter().any(|option| {
                    let spelling = if sign == '-' {
                        option.short
                    } else {
                        option.plus
                    };
                    spelling == Some(flag)
                }) {
                    return Err(ParseError {
                        message: format!("brush: {sign}{flag}: invalid option"),
                        exit_code: usage_error_status(errexit),
                    });
                }
                normalized.push(format!("{sign}{flag}"));
                if matches!(flag, 'o' | 'O') {
                    let name = words.next().unwrap_or_else(|| LIST_OPTIONS.into());
                    validate_option_name(flag, &name)?;
                    if flag == 'o' && name == "errexit" {
                        errexit = sign == '-';
                    }
                    normalized.push(name);
                } else if flag == 'e' {
                    errexit = sign == '-';
                }
            }
        } else {
            if !show_help && !show_version {
                normalized.push(word);
                normalized.extend(words);
            }
            break;
        }
    }
    // Winnow prints help as soon as it sees the flag. Bash first validates all
    // leading long options, then prints help before processing any short options.
    if show_help {
        normalized.push("--help".into());
    }
    Ok(Normalized {
        words: normalized,
        usage_error_status: usage_error_status(errexit),
    })
}

// Bash reports usage errors after errexit as status 1. Invalid named
// settings have their own status and are checked as they are encountered.
const fn usage_error_status(errexit: bool) -> u8 {
    if errexit { 1 } else { 2 }
}

fn validate_option_name(flag: char, name: &str) -> Result<(), ParseError> {
    let (kind, diagnostic) = if flag == 'o' {
        (ShellOptionKind::SetO, "invalid option name")
    } else {
        (ShellOptionKind::Shopt, "invalid shell option name")
    };
    if name == LIST_OPTIONS || named_options(kind).get(name).is_some() {
        return Ok(());
    }
    Err(ParseError {
        message: format!("brush: {name}: {diagnostic}"),
        exit_code: 2,
    })
}

// Brush-specific long flags remain available up to the first operand.
fn is_bash_long_option(name: &str) -> bool {
    matches!(
        name,
        "debugger"
            | "dump-po-strings"
            | "dump-strings"
            | "help"
            | "init-file"
            | "login"
            | "noediting"
            | "noprofile"
            | "norc"
            | "posix"
            | "pretty-print"
            | "rcfile"
            | "restricted"
            | "verbose"
            | "version"
    )
}
