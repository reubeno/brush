//! Expansion support for shell instances.

use std::borrow::Cow;

use crate::{
    error, expansion, extensions,
    interp::{self, ExecutionParameters},
    variables::{ArrayKind, ArrayLiteral},
};

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns the current value of the IFS variable, or the default value if it is not set.
    pub fn ifs(&self) -> Cow<'_, str> {
        self.env_var("IFS")
            .filter(|var| var.value().is_set())
            .map_or_else(|| " \t\n".into(), |var| var.value().to_cow_str(self))
    }

    /// Returns the separator that joins the fields of `$*` and `${arr[*]}`: the first
    /// character of IFS, or nothing at all when IFS is empty (an unset IFS is a space).
    pub(crate) fn ifs_joiner(&self) -> String {
        self.ifs()
            .chars()
            .next()
            .map_or_else(String::new, String::from)
    }

    /// Applies basic shell expansion to the provided string.
    ///
    /// # Arguments
    ///
    /// * `s` - The string to expand.
    pub async fn basic_expand_string<S: AsRef<str>>(
        &mut self,
        params: &ExecutionParameters,
        s: S,
    ) -> Result<String, error::Error> {
        let result = expansion::basic_expand_word(self, params, s.as_ref()).await?;
        Ok(result)
    }

    /// Applies full shell expansion and field splitting to the provided string; returns
    /// a sequence of fields.
    ///
    /// # Arguments
    ///
    /// * `s` - The string to expand and split.
    pub async fn full_expand_and_split_string<S: AsRef<str>>(
        &mut self,
        params: &ExecutionParameters,
        s: S,
    ) -> Result<Vec<String>, error::Error> {
        let result = expansion::full_expand_and_split_word(self, params, s.as_ref()).await?;
        Ok(result)
    }

    /// Expands the subscript of an array's element as the shell does in an assignment, without
    /// evaluating it. [`Self::assign_env_var`] and [`Self::unset_env_element`] take the result.
    ///
    /// # Arguments
    ///
    /// * `params` - The execution parameters to use.
    /// * `subscript` - The subscript, without its brackets.
    /// * `kind` - The kind of array that it's for.
    pub async fn expand_subscript(
        &mut self,
        params: &ExecutionParameters,
        subscript: &str,
        kind: ArrayKind,
    ) -> Result<String, error::Error> {
        interp::expand_subscript(self, params, subscript, kind).await
    }

    /// Reads text such as `(a "$b" [k]=c)` as a list, and expands its elements as the shell does in
    /// an assignment, without evaluating their subscripts. [`Self::assign_env_var`] takes the
    /// result.
    ///
    /// It's an [`error::ErrorKind::InvalidArrayLiteral`] if the text isn't a list.
    ///
    /// # Arguments
    ///
    /// * `params` - The execution parameters to use.
    /// * `text` - The text, including its parentheses.
    /// * `kind` - The kind of array that it's for.
    pub async fn expand_array_literal(
        &mut self,
        params: &ExecutionParameters,
        text: &str,
        kind: ArrayKind,
    ) -> Result<ArrayLiteral, error::Error> {
        let not_a_list = || error::ErrorKind::InvalidArrayLiteral(text.to_owned());
        let elements =
            brush_parser::word::parse_compound_assignment_value(text, &self.parser_options())
                .map_err(|_| not_a_list())?;

        // TODO(arrays): the parser takes `[a b]=c` and `[a[1]]=b` for values. Refuse them
        // rather than assign something else.
        let mut elements_from_bracket = elements
            .iter()
            .skip_while(|(subscript, value)| subscript.is_some() || !value.value.starts_with('['));
        if elements_from_bracket
            .any(|(subscript, value)| subscript.is_some() || value.value.contains("]="))
        {
            return Err(not_a_list().into());
        }

        let expanded = interp::expand_elements(self, params, &elements, kind).await?;
        Ok(ArrayLiteral(expanded))
    }
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::Shell;
    use crate::error::ErrorKind;

    #[tokio::test]
    async fn expand_array_literal_expands_elements_once() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let params = shell.default_exec_params();
        shell.set_env_global("v", crate::ShellVariable::new("a $b"))?;

        let text = r#"(x "$v" ["1+$v"]=$v)"#;
        let list = shell
            .expand_array_literal(&params, text, ArrayKind::Indexed)
            .await?;
        let elements: Vec<_> = list
            .0
            .iter()
            .map(|(subscript, value)| (subscript.as_deref(), value.as_str()))
            .collect();
        assert_eq!(
            elements,
            [(None, "x"), (None, "a $b"), (Some("1+a $b"), "a $b")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn expand_array_literal_refuses_other_text() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let params = shell.default_exec_params();
        for text in [
            "",
            "a",
            "(a",
            "(a (b))",
            "(a) b",
            "([a b]=c)",
            "([a[1]]=b)",
            "([a b [c]=d)",
        ] {
            let result = shell
                .expand_array_literal(&params, text, ArrayKind::Indexed)
                .await;
            assert!(
                result.is_err_and(|err| matches!(err.kind(), ErrorKind::InvalidArrayLiteral(_))),
                "{text}"
            );
        }
        Ok(())
    }
}
