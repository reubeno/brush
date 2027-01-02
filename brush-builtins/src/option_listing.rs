use std::io::{self, Write};

use brush_core::{
    namedoptions::{self, ShellOptionKind},
    options::RuntimeOptions,
};
use itertools::Itertools as _;

/// Writes the options in one namespace as a table or as commands that restore their values.
pub fn write_shell_option_settings(
    options: &RuntimeOptions,
    kind: ShellOptionKind,
    table: bool,
    output: &mut impl Write,
) -> io::Result<()> {
    for option in namedoptions::options(kind)
        .iter()
        .sorted_by_key(|option| option.name)
    {
        let enabled = option.definition.get(options);
        let name = option.name;
        if table {
            let width = if matches!(kind, ShellOptionKind::Shopt) {
                20
            } else {
                15
            };
            let value = if enabled { "on" } else { "off" };
            writeln!(output, "{name:width$}\t{value}")?;
        } else {
            let sign = if enabled { '-' } else { '+' };
            match kind {
                ShellOptionKind::Set => writeln!(output, "set {sign}{name}")?,
                ShellOptionKind::SetO => writeln!(output, "set {sign}o {name}")?,
                ShellOptionKind::Shopt => {
                    let action = if enabled { "-s" } else { "-u" };
                    writeln!(output, "shopt {action} {name}")?;
                }
            }
        }
    }
    Ok(())
}
