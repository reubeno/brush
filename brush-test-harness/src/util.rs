//! Utility functions for the test harness.

use anyhow::Result;

/// Get the OS ID from /etc/os-release file.
/// Returns the value of the ID field, which is the canonical OS identifier.
/// For example: "ubuntu", "opensuse-tumbleweed", "fedora", etc.
pub fn get_host_os_id() -> Option<String> {
    os_release::OsRelease::new().ok().and_then(|info| {
        if info.id.is_empty() {
            None
        } else {
            Some(info.id)
        }
    })
}

/// Makes what a pty session read from the shell human-readable, by removing VT escape sequences.
pub fn make_pty_output_readable<S: AsRef<str>>(output: S) -> String {
    strip_ansi_escapes::strip_str(output)
}

/// Encodes a string or regex for passing to rexpect.
///
/// rexpect's reader turns each incoming byte into a `char` (`byte as char`), so the shell's
/// UTF-8 output arrives as Latin-1-style text: `é` (`0xc3 0xa9`) is buffered as `Ã©`. Mapping
/// the needle's UTF-8 bytes to chars the same way makes expectations match what the reader
/// holds. ASCII, including regex metacharacters, is unchanged.
#[cfg(pty)]
pub fn encode_pty_needle(needle: &str) -> String {
    needle.bytes().map(char::from).collect()
}

/// Reverses [`encode_pty_needle`]: maps each char back to its byte and decodes the bytes as
/// (lossy) UTF-8, so output returned by rexpect reads as the shell wrote it.
#[cfg(pty)]
pub fn decode_pty_output(output: &str) -> String {
    let bytes: Vec<u8> = output
        .chars()
        .filter_map(|c| u8::try_from(u32::from(c)).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Writes a diff between two strings to a writer.
pub fn write_diff(
    writer: &mut impl std::io::Write,
    indent: usize,
    left: &str,
    right: &str,
) -> Result<()> {
    use colored::Colorize;

    let indent_str = " ".repeat(indent);

    let diff = diff::lines(left, right);
    for d in diff {
        let formatted = match d {
            diff::Result::Left(l) => std::format!("{indent_str}- {l}").red(),
            diff::Result::Both(l, _) => std::format!("{indent_str}  {l}").bright_black(),
            diff::Result::Right(r) => std::format!("{indent_str}+ {r}").green(),
        };

        writeln!(writer, "{formatted}")?;
    }

    Ok(())
}

/// Resolves the first element of the given launcher token list to an absolute path.
///
/// This is needed because the test harness clears env vars (including `PATH`)
/// before spawning child processes, so a launcher binary referenced by name
/// (e.g., `wasmtime`) would fail to resolve at exec time.
pub fn resolve_launcher_path(tokens: &mut [String]) -> Result<()> {
    let Some(first) = tokens.first() else {
        return Ok(());
    };
    if std::path::Path::new(first.as_str()).is_absolute() {
        return Ok(());
    }
    let resolved = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(first.as_str()))
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow::anyhow!("could not resolve launcher binary '{first}' in PATH"))?;
    tokens[0] = resolved.to_string_lossy().into_owned();
    Ok(())
}

/// Gets the bash version string from the given bash path.
pub fn get_bash_version_str(bash_path: &std::path::Path) -> Result<String> {
    use anyhow::Context;

    let output = std::process::Command::new(bash_path)
        .arg("--norc")
        .arg("--noprofile")
        .arg("-c")
        .arg("echo -n ${BASH_VERSINFO[0]}.${BASH_VERSINFO[1]}.${BASH_VERSINFO[2]}")
        .output()
        .context("failed to retrieve bash version")?
        .stdout;

    let ver_str = String::from_utf8(output)?;

    Ok(ver_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_output_keeps_backslashes() {
        // A transcript is decoded already, so a backslash in it is just text: it must not be
        // unescaped.
        let output = "a\\tb";
        assert_eq!(make_pty_output_readable(output), output);
    }

    #[test]
    fn readable_output_drops_vt_escape_sequences() {
        assert_eq!(make_pty_output_readable("\u{1b}[31mred\u{1b}[0m"), "red");
    }

    #[cfg(pty)]
    #[test]
    fn pty_needle_encoding_round_trips_utf8() {
        assert_eq!(decode_pty_output(&encode_pty_needle("é\n")), "é\n");
    }

    #[cfg(pty)]
    #[test]
    fn pty_output_decoding_is_lossy_for_invalid_bytes() {
        let encoded: String = [0xff_u8, b'a'].into_iter().map(char::from).collect();
        assert_eq!(decode_pty_output(&encoded), "\u{fffd}a");
    }
}
