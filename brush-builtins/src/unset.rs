use std::borrow::Cow;
use std::io::Write;

use brush_core::{ExecutionResult, Shell, builtins};

/// Unset a variable.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct UnsetCommand {
    #[arg(flatten)]
    name_interpretation: UnsetNameInterpretation,

    /// Names of variables to unset.
    #[arg(positional)]
    names: Vec<String>,
}

// Only `-f` with `-v` is rejected, and at execution time: `-n` combines with either.
#[derive(winnow_args::Args)]
pub(crate) struct UnsetNameInterpretation {
    /// Treat each name as a shell function.
    #[arg(short = 'f')]
    shell_functions: bool,

    /// Treat each name as a shell variable.
    #[arg(short = 'v')]
    shell_variables: bool,

    /// Treat each name as a name reference.
    #[arg(short = 'n')]
    name_references: bool,
}

impl UnsetNameInterpretation {
    pub const fn unspecified(&self) -> bool {
        !self.shell_functions && !self.shell_variables && !self.name_references
    }
}

brush_winnow_args_adapter::impl_parse_args!(UnsetCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for UnsetCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        if self.name_interpretation.shell_functions && self.name_interpretation.shell_variables {
            writeln!(
                context.stderr(),
                "{}: cannot simultaneously unset a function and a variable",
                context.command_name
            )?;
            return Ok(ExecutionResult::general_error());
        }

        //
        // TODO(nameref): implement nameref
        //
        if self.name_interpretation.name_references {
            return brush_core::error::unimp("unset: name references are not yet implemented");
        }

        let unspecified = self.name_interpretation.unspecified();
        let mut failure = None;

        #[expect(clippy::needless_continue)]
        for name in &self.names {
            if unspecified || self.name_interpretation.shell_variables {
                // Try to parse the name as a parameter. If we can't, don't bail; it may not be a
                // valid variable name/parameter but could still be a function name.
                if let Ok(parameter) =
                    brush_parser::word::parse_parameter(name, &context.shell.parser_options())
                {
                    let result = match parameter {
                        brush_parser::word::Parameter::Positional(_) => continue,
                        brush_parser::word::Parameter::Special(_) => continue,
                        brush_parser::word::Parameter::Named(name) => context
                            .shell
                            .env_mut()
                            .unset(name.as_str())
                            .map(|v| v.is_some()),
                        brush_parser::word::Parameter::NamedWithIndex { name, index } => {
                            unset_array_index(
                                context.shell,
                                &context.params,
                                name.as_str(),
                                index.as_str(),
                            )
                            .await
                        }
                        brush_parser::word::Parameter::NamedWithAllIndices {
                            name: _,
                            concatenate: _,
                        } => continue,
                    };

                    match result {
                        Ok(true) => continue,
                        Ok(false) => (),
                        // Like bash, a name that can't be unset (a readonly one, say) doesn't stop
                        // the rest. The first such error is returned once they're done, so in
                        // POSIX mode it still ends the shell, as any special builtin's error does.
                        Err(e) => {
                            failure.get_or_insert(e);
                            continue;
                        }
                    }
                }
            }

            // TODO(unset): Deal with readonly functions
            if unspecified || self.name_interpretation.shell_functions {
                if context.shell.undefine_func(name) {
                    continue;
                }
            }
        }

        failure.map_or(Ok(ExecutionResult::success()), Err)
    }
}

async fn unset_array_index(
    shell: &mut Shell<impl brush_core::ShellExtensions>,
    params: &brush_core::ExecutionParameters,
    name: &str,
    index: &str,
) -> Result<bool, brush_core::Error> {
    let Some((_, var)) = shell.env().get(name) else {
        return Ok(false);
    };

    // `unset_index` refuses a readonly array too, but only after the subscript is evaluated;
    // bash refuses it first, so `unset 'a[i++]'` leaves `i` alone.
    if var.is_readonly() {
        let err = brush_core::Error::from(brush_core::ErrorKind::ReadonlyVariable);
        return Err(err.for_variable(name));
    }

    // First check to see if it's an associative array.
    let is_assoc_array = var.value().is_associative_array();

    // Compute which index we should actually use. Associative arrays treat the subscript as a
    // scalar word, while indexed arrays evaluate it as an arithmetic expression. Unless
    // `assoc_expand_once` / `array_expand_once` disables the extra expansion, expand the subscript
    // first so quoted arguments such as `unset 'm[$k]'` or `unset 'a[$i]'` work as in bash.
    let index_to_use: Cow<'_, str> = if is_assoc_array {
        if shell.options().assoc_expand_once || shell.options().array_expand_once {
            index.into()
        } else {
            shell.basic_expand_string(params, index).await?.into()
        }
    } else if shell.options().array_expand_once {
        let index_as_expr = brush_parser::arithmetic::parse(index)?;
        let evaluated_index = shell.eval_arithmetic(&index_as_expr)?;
        evaluated_index.to_string().into()
    } else {
        let evaluated_index =
            brush_core::arithmetic::expand_and_eval(shell, params, index, false).await?;
        evaluated_index.to_string().into()
    };

    // Now we can try to unset, and return the result.
    shell.env_mut().unset_index(name, index_to_use.as_ref())
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use anyhow::Result;
    use brush_core::builtins::Builtin;
    use brush_core::env::AssignmentOptions;
    use brush_core::variables::{ShellValue, ShellValueLiteral, ShellValueUnsetType};
    use brush_core::{ExecutionContext, ShellVariable};

    async fn run_unset(shell: &mut Shell, names: &[&str]) -> Result<ExecutionResult> {
        let cmd = UnsetCommand {
            name_interpretation: UnsetNameInterpretation {
                shell_functions: false,
                shell_variables: false,
                name_references: false,
            },
            names: names.iter().map(|s| (*s).to_owned()).collect(),
        };
        let params = shell.default_exec_params();
        let ctx = ExecutionContext::new(shell, "unset".to_owned(), params);
        Ok(cmd.execute(ctx).await?)
    }

    #[tokio::test]
    async fn unset_expands_quoted_associative_subscript() -> Result<()> {
        let mut shell = Shell::builder().build().await?;
        shell.set_env_global(
            "m",
            ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::AssociativeArray)),
        )?;
        shell.assign_env_var(
            "m",
            Some("key"),
            ShellValueLiteral::Scalar("value".to_owned()),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "m",
            Some("a b"),
            ShellValueLiteral::Scalar("spaced".to_owned()),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "k",
            None,
            ShellValueLiteral::Scalar("key".to_owned()),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "ks",
            None,
            ShellValueLiteral::Scalar("a b".to_owned()),
            AssignmentOptions::default(),
        )?;

        assert!(
            run_unset(&mut shell, &["m[$k]", r#"m["$ks"]"#])
                .await?
                .is_success()
        );

        let m = shell.env_var("m").map(ShellVariable::value);
        assert!(
            matches!(m, Some(ShellValue::AssociativeArray(entries)) if entries.is_empty()),
            "expected empty associative array, got {m:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn unset_respects_assoc_expand_once() -> Result<()> {
        let mut shell = Shell::builder().build().await?;
        shell.options_mut().assoc_expand_once = true;
        shell.set_env_global(
            "m",
            ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::AssociativeArray)),
        )?;
        shell.assign_env_var(
            "m",
            Some("key"),
            ShellValueLiteral::Scalar("expanded".to_owned()),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "m",
            Some("$k"),
            ShellValueLiteral::Scalar("literal".to_owned()),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "k",
            None,
            ShellValueLiteral::Scalar("key".to_owned()),
            AssignmentOptions::default(),
        )?;

        assert!(run_unset(&mut shell, &["m[$k]"]).await?.is_success());

        let m = shell.env_var("m").map(ShellVariable::value);
        assert!(
            matches!(
                m,
                Some(ShellValue::AssociativeArray(entries))
                    if entries.len() == 1 && entries.get("key").map(String::as_str) == Some("expanded")
            ),
            "expected only key=>expanded to remain, got {m:?}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn unset_expands_quoted_indexed_subscript() -> Result<()> {
        let mut shell = Shell::builder().build().await?;
        shell.assign_env_var(
            "a",
            None,
            ShellValueLiteral::from(vec!["zero", "one", "two"]),
            AssignmentOptions::default(),
        )?;
        shell.assign_env_var(
            "i",
            None,
            ShellValueLiteral::Scalar("1".to_owned()),
            AssignmentOptions::default(),
        )?;

        assert!(run_unset(&mut shell, &["a[$i]"]).await?.is_success());

        let a = shell.env_var("a").map(ShellVariable::value);
        assert!(
            matches!(
                a,
                Some(ShellValue::IndexedArray(entries))
                    if entries.len() == 2 && !entries.contains_key(&1)
            ),
            "expected index 1 removed, got {a:?}"
        );

        Ok(())
    }
}
