//! Environment support for shell.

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
    /// A subscript in a list can't be empty, and neither can a key. (On its own, an empty subscript of
    /// an indexed array is 0.)
    ///
    /// Everything must have been expanded already (for a subscript, see [`Self::expand_subscript`]),
    /// and nothing is expanded again. That's on purpose, although for `a=([sub]=x)` and an indexed
    /// array, bash does that. `declare` and its like, which expand more, do so themselves.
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

    /// Unsets one element of a variable, as `unset 'name[1]'` does. Returns whether there was one.
    ///
    /// The subscript means what it does to [`Self::assign_env_var`], but `*` and `@` stand for all
    /// elements of an indexed array, which is empty then. A variable that isn't an array is its own
    /// element 0.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable.
    /// * `subscript` - The subscript of the element: expanded, but not evaluated.
    pub fn unset_env_element(&mut self, name: &str, subscript: &str) -> Result<bool, error::Error> {
        let Some(var) = self.env_var(name) else {
            return Ok(false);
        };
        if subscript.is_empty() {
            return Ok(false);
        }
        // Refuse this before the subscript is evaluated: `unset 'a[i++]'` leaves `i` alone then.
        if var.is_readonly() {
            let err = error::Error::from(error::ErrorKind::ReadonlyVariable);
            return Err(err.for_variable(name));
        }

        let is_set = var.value().is_set();
        let is_dynamic = matches!(var.value(), ShellValue::Dynamic { .. });
        match var.value().array_kind() {
            Some(ArrayKind::Associative) => return self.env.unset_index(name, subscript),
            Some(ArrayKind::Indexed) if matches!(subscript, "*" | "@") => {
                if is_set {
                    let nothing = ShellValueLiteral::Array(ArrayLiteral(vec![]));
                    self.assign_env_var(name, None, nothing, AssignmentOptions::default())?;
                }
                return Ok(is_set);
            }
            None if is_dynamic => return Ok(false),
            None if matches!(subscript, "*" | "@") => {
                let err = error::Error::from(error::ErrorKind::NotArray);
                return Err(err.for_variable(name));
            }
            _ => (),
        }

        let is_array = var.value().array_kind().is_some();
        let index = arithmetic::eval_expanded(self, subscript)?;
        if !is_array && index == 0 {
            return Ok(self.env.unset(name)?.is_some());
        }
        self.env.unset_index(name, &index.to_string())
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
            Some("") => {
                let element = std::format!("{name}[]");
                return Err(error::ErrorKind::BadArraySubscript(element).into());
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
        elements: ArrayLiteral,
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

        // A key can't be empty. As below, the elements before it are assigned.
        if var.value().is_associative_array()
            && let Some(i) = elements
                .0
                .iter()
                .position(|(key, _)| key.as_ref().is_some_and(String::is_empty))
        {
            let mut elements = elements.0;
            let (_, value) = elements.swap_remove(i);
            elements.truncate(i);
            var.assign(ShellValueLiteral::Array(ArrayLiteral(elements)), append)?;
            return Err(error::ErrorKind::BadArraySubscript(std::format!("[]={value}")).into());
        }

        // Without subscripts to evaluate, this is only a matter of storing data. (If the elements
        // could run past the largest index possible, then they're stored below, up to there.)
        // TODO(dynamic): evaluate them for those dynamic variables that can be assigned to.
        if var.value().is_associative_array()
            || matches!(var.value(), ShellValue::Dynamic { .. })
            || (elements.0.iter().all(|(key, _)| key.is_none())
                && i64::try_from(elements.0.len()).is_ok_and(|len| {
                    var.next_index()
                        .is_some_and(|i| i.checked_add(len).is_some())
                }))
        {
            return var.assign(ShellValueLiteral::Array(elements), append);
        }

        // Clear the array, or make the variable one. As in bash, one that's unset stays that way
        // until it gets an element.
        if var.value().is_set() {
            var.assign(ShellValueLiteral::Array(ArrayLiteral(vec![])), append)?;
        } else {
            var.convert_to_array_kind(ArrayKind::Indexed)?;
        }
        let mut next_index = var.next_index();
        for (subscript, value) in elements.0 {
            let index = match subscript {
                Some(subscript) if subscript.is_empty() => {
                    let element = std::format!("[]={value}");
                    return Err(error::ErrorKind::BadArraySubscript(element).into());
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

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::Shell;
    use crate::env::EnvironmentLookup;

    /// Returns a list of the elements given as subscript and value; an empty subscript is none.
    fn list(elements: &[(&str, &str)]) -> ArrayLiteral {
        ArrayLiteral(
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
    async fn assign_array_refuses_empty_key() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        shell.set_env_global(
            "a",
            ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::AssociativeArray)),
        )?;
        // (An empty subscript in `list` is none.)
        let elements = [("k", "x"), ("", "y"), ("l", "z")]
            .map(|(key, value)| (Some(key.to_owned()), value.to_owned()));
        let result = shell.assign_env_var(
            "a",
            None,
            ShellValueLiteral::Array(ArrayLiteral(elements.into())),
            AssignmentOptions::default(),
        );
        assert!(result.is_err());
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([k]="x" )"#));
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
