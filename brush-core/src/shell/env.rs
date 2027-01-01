//! Environment support for shell.

use brush_parser::ParserOptions;
use std::borrow::Cow;

use crate::env::{AssignmentOptions, EnvironmentScope};
use crate::variables::{
    ArrayKind, ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType,
};
use crate::{ShellVariable, arithmetic, error};

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Tries to retrieve a variable from the shell's environment, converting it into its
    /// string form.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn env_str(&self, name: &str) -> Option<Cow<'_, str>> {
        self.env.get_str(name, self)
    }

    /// Tries to retrieve a variable from the shell's environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn env_var(&self, name: &str) -> Option<&ShellVariable> {
        self.env.get(name).map(|(_, var)| var)
    }

    /// Tries to set a global variable in the shell's environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to add.
    /// * `var` - The variable contents to add.
    pub fn set_env_global(&mut self, name: &str, var: ShellVariable) -> Result<(), error::Error> {
        self.env.set_global(name, var)
    }

    /// Assigns a value to a variable or to one element of it, as `name=value`, `name[1]=value` and
    /// `name=(...)` do.
    ///
    /// This is where subscripts get their meaning, both the one given and those in a list. If the
    /// variable is an associative array, they're keys. Otherwise it is or becomes an indexed array,
    /// and they're arithmetic. In a list, each is evaluated when its element's turn comes, and sees
    /// the elements before it. If there's an error, those stay.
    ///
    /// Arithmetic can itself assign to variables, as `n=5` does, and takes a number with a leading 0
    /// as octal.
    ///
    /// Everything must have been expanded already, and nothing is expanded again. That's on
    /// purpose, although bash expands some subscripts of an indexed array once more.
    ///
    /// Text assigned to a variable, and not to an element of it, also marks the variable exported if
    /// the shell's `allexport` option (`set -a`) is on, unless it's a dynamic variable or `options`
    /// say to ignore that.
    ///
    /// The name isn't validated. Assigning text to a dynamic variable, or to an element of one,
    /// succeeds without storing anything. For now, the subscripts in a list for a dynamic variable
    /// (e.g. `GROUPS`) aren't evaluated, but passed to [`ShellVariable::assign`] as they are.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to assign to.
    /// * `subscript` - The subscript of the element to assign to, if it's to be one: expanded, but
    ///   not evaluated. An element can't be assigned a list.
    /// * `value` - The value, expanded, but with any subscripts in it not evaluated.
    /// * `options` - Whether to append, where to look for the variable, and whether to ignore `set -a`.
    pub fn assign_env_var(
        &mut self,
        name: &str,
        subscript: Option<&str>,
        value: ShellValueLiteral,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let result = match value {
            ShellValueLiteral::Scalar(text) => self.assign_text(name, subscript, text, options),
            ShellValueLiteral::Array(elements) => match subscript {
                None => self.assign_array(name, elements, options),
                Some(subscript) => {
                    let err = error::Error::from(error::ErrorKind::AssigningListToArrayMember);
                    return Err(err.for_variable(&std::format!("{name}[{subscript}]")));
                }
            },
        };
        result.map_err(|err| match (err.kind(), subscript) {
            (error::ErrorKind::ArrayIndexOutOfRange(_), Some(subscript)) => {
                err.for_variable(&std::format!("{name}[{subscript}]"))
            }
            _ => err.for_variable(name),
        })
    }

    /// Assigns text to a variable or to an element of it; see [`Self::assign_env_var`].
    fn assign_text(
        &mut self,
        name: &str,
        subscript: Option<&str>,
        value: String,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let AssignmentOptions {
            append,
            lookup_policy,
            ignore_allexport,
        } = options;

        let is_associative = |var: &ShellVariable| var.value().is_associative_array();
        let key = match subscript {
            Some(subscript)
                if !self
                    .env
                    .get_using_policy(name, lookup_policy)
                    .is_some_and(is_associative) =>
            {
                Some(arithmetic::eval_expanded(self, subscript)?.to_string())
            }
            subscript => subscript.map(str::to_owned),
        };
        let export = self.options.export_variables_on_modification && !ignore_allexport;
        let assign = |var: &mut ShellVariable| {
            if let Some(key) = key {
                return var.assign_at_index(key, value, append);
            }
            var.assign(ShellValueLiteral::Scalar(value), append)?;
            if export && !matches!(var.value(), ShellValue::Dynamic { .. }) {
                var.export();
            }
            Ok(())
        };

        // Evaluating the subscript may have created the variable, so look for it only now.
        if let Some(var) = self.env.get_mut_using_policy(name, lookup_policy) {
            return assign(var);
        }
        if !lookup_policy.scope_filter()(EnvironmentScope::Global) {
            return Err(error::ErrorKind::MissingScopeForNewVariable.into());
        }
        let mut var = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
        assign(&mut var)?;
        self.env.add(name, var, EnvironmentScope::Global)
    }

    /// Assigns a list to a variable; see [`Self::assign_env_var`].
    fn assign_array(
        &mut self,
        name: &str,
        list: ArrayLiteral,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let AssignmentOptions {
            append,
            lookup_policy,
            ignore_allexport: _, // A list never exports the variable.
        } = options;
        let not_found = || error::Error::from(error::ErrorKind::MissingScopeForNewVariable);

        if self.env.get_using_policy(name, lookup_policy).is_none() {
            if !lookup_policy.scope_filter()(EnvironmentScope::Global) {
                return Err(not_found());
            }
            let var = ShellVariable::new(ShellValue::indexed_array_from_strs(&[]));
            self.env.add(name, var, EnvironmentScope::Global)?;
        }
        let var = self
            .env
            .get_mut_using_policy(name, lookup_policy)
            .ok_or_else(not_found)?;

        // Without subscripts to evaluate, this is only a matter of storing data. (If the elements
        // could run past the largest index possible, then they're stored below, up to there.)
        // TODO(dynamic): evaluate them for those dynamic variables that can be assigned to.
        if var.value().is_associative_array()
            || matches!(var.value(), ShellValue::Dynamic { .. })
            || (list.elements.iter().all(|(key, _)| key.is_none())
                && i64::try_from(list.elements.len()).is_ok_and(|len| {
                    var.next_index()
                        .is_some_and(|i| i.checked_add(len).is_some())
                }))
        {
            return var.assign(ShellValueLiteral::Array(list), append);
        }

        // Clear the array, or make the variable one. As in bash, one that's unset stays that way
        // until it gets an element.
        if var.value().is_set() {
            var.assign(ShellValueLiteral::Array(ArrayLiteral::new(vec![])), append)?;
        } else {
            var.convert_to_array_kind(ArrayKind::Indexed)?;
        }
        let mut next_index = var.next_index();
        let is_written = list.is_written;
        let parser_options = self.parser_options();
        for (subscript, value) in list.elements {
            let (subscript, value) = match subscript {
                Some(subscript) if is_written => {
                    split_expanded_element(&parser_options, subscript, value)
                }
                subscript => (subscript, value),
            };
            let index = match subscript {
                // Elsewhere in arithmetic, nothing counts as 0.
                Some(subscript) if is_written && subscript.is_empty() => {
                    let element = std::format!("[]={value}");
                    return Err(error::ErrorKind::ArrayIndexOutOfRange(element).into());
                }
                Some(subscript) => arithmetic::eval_expanded(self, &subscript)?,
                None => next_index.ok_or_else(|| {
                    // It would be one more than the largest index possible.
                    error::ErrorKind::ArrayIndexOutOfRange(
                        i64::MAX.unsigned_abs().wrapping_add(1).to_string(),
                    )
                })?,
            };

            // The subscript may have changed the variable (as `a[2]=7` does), so find it again.
            let var = self
                .env
                .get_mut_using_policy(name, lookup_policy)
                .ok_or_else(not_found)?;
            // A negative index counts from the end of the array as it is now.
            // (One past the largest index possible doesn't fit in an i64.)
            let end = var
                .next_index()
                .map_or_else(|| i128::from(i64::MAX) + 1, i128::from);
            var.assign_at_index(index.to_string(), value, false)?;
            let key = i128::from(index) + if index < 0 { end } else { 0 };
            next_index = i64::try_from(key + 1).ok();
        }

        Ok(())
    }
}

/// Returns the subscript, if any, and the value of an element that's written as `[subscript]=value`
/// in a list for an indexed array, given the two parts once expanded.
///
/// As in bash, the subscript is what's found in the expanded text. It can end earlier than the one
/// that was written (`["2]=5"]=v` is `[2]=5]=v`). If there's none, the whole text is the value
/// (`["1]"]=v` is `[1]]=v`).
fn split_expanded_element(
    parser_options: &ParserOptions,
    subscript: String,
    value: String,
) -> (Option<String>, String) {
    // Most subscripts hold nothing that could make a difference.
    if !subscript.contains(['[', ']', '\\', '\'', '"', '`', '$']) {
        return (Some(subscript), value);
    }

    let element = std::format!("[{subscript}]={value}");
    let (subscript, value) = brush_parser::word::split_array_element(&element, parser_options);
    (subscript.map(str::to_owned), value.to_owned())
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::Shell;
    use crate::env::EnvironmentLookup;
    use brush_parser::ast;

    /// Returns a list of the elements given as subscript and value; an empty subscript is none.
    fn list(elements: &[(&str, &str)]) -> ArrayLiteral {
        ArrayLiteral::new(
            elements
                .iter()
                .map(|(key, value)| {
                    let key = (!key.is_empty()).then(|| (*key).to_owned());
                    (key, (*value).to_owned())
                })
                .collect(),
        )
    }

    /// Assigns the list to the global variable `a`.
    fn assign(shell: &mut Shell, elements: &[(&str, &str)]) -> Result<(), error::Error> {
        shell.assign_env_var(
            "a",
            None,
            ShellValueLiteral::Array(list(elements)),
            AssignmentOptions::default(),
        )
    }

    /// Assigns the value to an element of the global variable `a`.
    fn assign_element(
        shell: &mut Shell,
        subscript: &str,
        value: ShellValueLiteral,
        append: bool,
    ) -> Result<(), error::Error> {
        shell.assign_env_var(
            "a",
            Some(subscript),
            value,
            AssignmentOptions::builder().append(append).build(),
        )
    }

    /// Returns the variable `a` as `declare -p` shows its value.
    fn shown(shell: &Shell) -> Result<Option<String>, error::Error> {
        shell
            .env_var("a")
            .map(|var| {
                var.value()
                    .format(crate::variables::FormatStyle::DeclarePrint, shell)
                    .map(Cow::into_owned)
            })
            .transpose()
    }

    #[tokio::test]
    async fn assign_array_evaluates_subscripts() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        assign(&mut shell, &[("1+1", "x"), ("", "y"), ("-1", "z")])?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([2]="x" [3]="z")"#));
        Ok(())
    }

    #[tokio::test]
    async fn assign_array_takes_subscripts_of_associative_array_as_keys() -> Result<(), error::Error>
    {
        let mut shell = Shell::builder().build().await?;
        shell.set_env_global(
            "a",
            ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::AssociativeArray)),
        )?;
        assign(&mut shell, &[("1+1", "x")])?;

        let value = shell.env_var("a").map(ShellVariable::value);
        assert!(
            matches!(value, Some(ShellValue::AssociativeArray(values))
                if values.iter().eq([(&"1+1".to_owned(), &"x".to_owned())])),
            "{value:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn assign_array_splits_only_elements_that_were_written() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;

        // These subscripts are given as such. Nothing counts as 0, and the other isn't valid.
        let given = |subscript: &str| {
            let elements = vec![(Some(subscript.to_owned()), "v".to_owned())];
            ShellValueLiteral::Array(ArrayLiteral::new(elements))
        };
        shell.assign_env_var("a", None, given(""), AssignmentOptions::default())?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([0]="v")"#));
        let result = shell.assign_env_var("a", None, given("1]=x"), AssignmentOptions::default());
        assert!(result.is_err());

        let written =
            ast::AssignmentValue::Array(vec![(Some(ast::Word::new("1]=x")), ast::Word::new("v"))]);
        shell.assign_env_var(
            "a",
            None,
            ShellValueLiteral::from_expanded(written),
            AssignmentOptions::default(),
        )?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([1]="x]=v")"#));
        Ok(())
    }

    #[tokio::test]
    async fn assign_array_keeps_elements_before_error() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        assign(&mut shell, &[("", "old"), ("", "older")])?;
        assert!(assign(&mut shell, &[("", "x"), ("1/0", "y"), ("", "z")]).is_err());
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([0]="x")"#));
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_evaluates_subscript_of_element() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        assign_element(&mut shell, "1+1", "x".into(), false)?;
        assign_element(&mut shell, "-1", "y".into(), true)?;
        // The subscript is evaluated first, and may assign to the same variable.
        assign_element(&mut shell, "a[0]=5", "z".into(), false)?;
        assert_eq!(
            shown(&shell)?.as_deref(),
            Some(r#"([0]="5" [2]="xy" [5]="z")"#)
        );
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_takes_subscript_of_associative_array_as_key() -> Result<(), error::Error>
    {
        let mut shell = Shell::builder().build().await?;
        shell.set_env_global(
            "a",
            ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::AssociativeArray)),
        )?;
        assign_element(&mut shell, "1+1", "x".into(), false)?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([1+1]="x" )"#));
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_does_not_create_variable_on_error() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        assert!(assign_element(&mut shell, "-1", "x".into(), false).is_err());
        assert!(assign_element(&mut shell, "1/0", "x".into(), false).is_err());
        assert_eq!(shown(&shell)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_refuses_list_for_element() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let value = ShellValueLiteral::Array(list(&[("", "x")]));
        assert!(assign_element(&mut shell, "a=1", value, false).is_err());
        // The subscript wasn't evaluated either.
        assert_eq!(shown(&shell)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_refuses_scope_that_lookup_misses() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let result = shell.assign_env_var(
            "a",
            None,
            ShellValueLiteral::Array(list(&[("1+1", "x")])),
            AssignmentOptions::builder()
                .lookup_policy(EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local))
                .build(),
        );
        assert!(result.is_err());
        assert_eq!(shown(&shell)?, None);
        Ok(())
    }
}
