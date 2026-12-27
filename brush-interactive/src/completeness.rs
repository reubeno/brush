//! Deciding whether accumulated input forms a complete shell program.
//!
//! Input backends read a line at a time and need to know when they have enough to hand
//! over for execution.

/// Returns whether the given accumulated input is an incomplete shell program, i.e.
/// whether more input must be read before it can be executed.
///
/// Acquires the shell lock without blocking. Input is read between commands, with no
/// other task holding the lock, so acquisition is expected to succeed; blocking instead
/// isn't an option because backends also run on single-threaded runtimes.
///
/// # Arguments
///
/// * `shell_ref` - The shell whose parsing options should be used.
/// * `input` - The lines accumulated so far, including the newline that ended the last one.
#[allow(dead_code, reason = "the crate can be built without an input backend")]
pub(crate) fn needs_more_input(
    shell_ref: &crate::ShellRef<impl brush_core::ShellExtensions>,
    input: &str,
) -> bool {
    let Ok(shell) = shell_ref.try_lock() else {
        tracing::warn!("shell was unexpectedly busy; treating input as complete");
        return false;
    };

    match shell.parse_string(input) {
        Err(err) => err.is_incomplete(),
        // Parsed cleanly. One catch: a trailing backslash-newline is a line
        // continuation, which the tokenizer drops silently at end of input. Ask again
        // with the newline removed; that leaves the input incomplete (e.g., an
        // unterminated escape, or a here-document body not yet ended) only if that
        // backslash was really escaping the newline.
        Ok(_) => input
            .strip_suffix('\n')
            .filter(|line| line.ends_with('\\'))
            .is_some_and(|line| {
                shell
                    .parse_string(line)
                    .is_err_and(|err| err.is_incomplete())
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // Telling incomplete input from invalid input is the parser's job, tested there. These
    // cover what's added to it: line continuations.

    async fn assert_needs_more(expected: bool, inputs: &[&str]) {
        let shell = brush_core::Shell::builder().build().await.unwrap();
        let shell_ref: crate::ShellRef = Arc::new(tokio::sync::Mutex::new(shell));

        for input in inputs {
            assert_eq!(
                needs_more_input(&shell_ref, input),
                expected,
                "for input {input:?}"
            );
        }
    }

    #[tokio::test]
    async fn trailing_line_continuation_needs_more() {
        assert_needs_more(
            true,
            &[
                "echo a\\\n",
                "printf '%s' \\\n",
                "echo \"quoted\" \\\n",
                // A `#` that's quoted or mid-word doesn't start a comment.
                "echo \"# not a comment\" \\\n",
                "echo '# not a comment' \\\n",
                "echo a#b \\\n",
                // The tag comes on the next line.
                "cat << \\\n",
                "cat <<\\\n",
                // This joins the next line onto what would be the end tag.
                "cat <<E\nabc\nE\\\n",
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn backslash_that_continues_no_line_needs_no_more() {
        assert_needs_more(
            false,
            &[
                // It's escaped itself.
                "echo a\\\\\n",
                // The line it continues has been read.
                "echo a\\\nb\n",
                // It escapes a blank.
                "echo a\\ \n",
                "echo a\\\t\n",
                // It's literal in single quotes and in comments.
                "echo 'a\\'\n",
                "echo hi # trailing\\\n",
                "# whole-line comment\\\n",
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn parse_errors_decide_before_line_continuations() {
        assert_needs_more(true, &["if true\n"]).await;
        // More input can't repair a bad token, so don't sit waiting for it.
        assert_needs_more(false, &["echo ;;\n", "echo ;; \\\n"]).await;
    }

    #[tokio::test]
    async fn complete_programs_need_no_more() {
        assert_needs_more(false, &["", "\n", "echo a\n", "cat <<''\nbody\n\n"]).await;
    }
}
