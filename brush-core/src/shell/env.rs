//! Environment support for shell.

use std::borrow::Cow;

use crate::env::{AssignmentOptions, EnvironmentLookup, EnvironmentScope};
use crate::variables::{ArrayLiteral, Key, ShellValue, ShellValueLiteral, ShellValueUnsetType};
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

    /// Assigns a value to a variable, or to one element of it.
    ///
    /// Everything must have been expanded and evaluated already, with one exception: a value for an
    /// integer variable is evaluated here, as arithmetic, which can itself assign to variables. To get
    /// a key from a subscript, use [`Reference::key_to_assign`](crate::references::Reference::key_to_assign).
    ///
    /// Text assigned to a variable, and not to an element of it, also marks the variable exported if
    /// the shell's `allexport` option (`set -a`) is on, unless it's a dynamic variable or `options`
    /// say to ignore that.
    ///
    /// The name isn't validated. Assigning text to a dynamic variable, or to an element of one,
    /// succeeds without storing anything.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to assign to.
    /// * `key` - The key of the element to assign to, if it's to be one. An element can't be assigned
    ///   a list.
    /// * `value` - The value.
    /// * `options` - Whether to append, where to look for the variable, and whether to ignore `set -a`.
    pub fn assign_env_var(
        &mut self,
        name: &str,
        key: Option<Key>,
        value: ShellValueLiteral,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let result = match (value, key) {
            (ShellValueLiteral::Scalar(text), key) => self.assign_text(name, key, text, options),
            (ShellValueLiteral::Array(elements), None) => {
                self.assign_array(name, elements, options)
            }
            (ShellValueLiteral::Array(_), Some(key)) => {
                let err = error::Error::from(error::ErrorKind::AssigningListToArrayMember);
                Err(err.for_variable(&std::format!("{name}[{key}]")))
            }
        };
        result.map_err(|err| err.for_variable(name))
    }

    /// Unsets one element of a variable. Returns whether there was one. A variable that isn't an array
    /// is its own element 0, and has no others.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable.
    /// * `key` - The key of the element.
    pub fn unset_env_element(&mut self, name: &str, key: &Key) -> Result<bool, error::Error> {
        let Some((_, var)) = self.env.get_mut(name) else {
            return Ok(false);
        };
        let is_array =
            matches!(var.value(), ShellValue::Dynamic { .. }) || var.value().array_kind().is_some();
        if !is_array && *key == Key::Index(0) {
            return Ok(self.env.unset(name)?.is_some());
        }
        var.unset_key(key).map_err(|err| err.for_variable(name))
    }

    /// Assigns text to a variable or to an element of it; see [`Self::assign_env_var`].
    fn assign_text(
        &mut self,
        name: &str,
        key: Option<Key>,
        mut value: String,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let AssignmentOptions {
            append,
            lookup_policy,
            ignore_allexport,
        } = options;

        let export = self.options.export_variables_on_modification && !ignore_allexport;
        let assign = |var: &mut ShellVariable, value| {
            if let Some(key) = key {
                return var.assign_at_key(key, value, append);
            }
            var.assign(ShellValueLiteral::Scalar(value), append)?;
            if export && !matches!(var.value(), ShellValue::Dynamic { .. }) {
                var.export();
            }
            Ok(())
        };

        if let Some(var) = self.env.get_mut_using_policy(name, lookup_policy) {
            if !var.is_treated_as_integer() {
                return assign(var, value);
            }
            // Evaluating the value needs the shell, and may change the variable.
            value = arithmetic::eval_expanded(self, &value)?.to_string();
            if let Some(var) = self.env.get_mut_using_policy(name, lookup_policy) {
                return assign(var, value);
            }
        }
        if !lookup_policy.scope_filter()(EnvironmentScope::Global) {
            return Err(error::ErrorKind::MissingScopeForNewVariable.into());
        }
        let mut var = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
        assign(&mut var, value)?;
        self.env.add(name, var, EnvironmentScope::Global)
    }

    /// Assigns a list to a variable; see [`Self::assign_env_var`]. That never exports it.
    fn assign_array(
        &mut self,
        name: &str,
        mut elements: ArrayLiteral,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let AssignmentOptions {
            append,
            lookup_policy,
            ignore_allexport: _,
        } = options;
        if let Some(var) = self.env.get_mut_using_policy(name, lookup_policy) {
            if !var.is_treated_as_integer() {
                return var.assign(ShellValueLiteral::Array(elements), append);
            }
            // Evaluating the values needs the shell, and may change the variable.
            for (_, value) in &mut elements.0 {
                *value = arithmetic::eval_expanded(self, value)?.to_string();
            }
            if let Some(var) = self.env.get_mut_using_policy(name, lookup_policy) {
                return var.assign(ShellValueLiteral::Array(elements), append);
            }
        }
        if !lookup_policy.scope_filter()(EnvironmentScope::Global) {
            return Err(error::ErrorKind::MissingScopeForNewVariable.into());
        }
        let array = ShellValue::indexed_array_from_literals(elements)?;
        self.env
            .add(name, ShellVariable::new(array), EnvironmentScope::Global)
    }

    /// Returns the value to assign to a variable: if it's an integer, what the text evaluates to, and
    /// the text itself otherwise.
    pub(crate) fn evaluate_for_variable(
        &mut self,
        name: &str,
        lookup: EnvironmentLookup,
        value: String,
    ) -> Result<String, error::Error> {
        let is_integer = self
            .env
            .get_using_policy(name, lookup)
            .is_some_and(ShellVariable::is_treated_as_integer);
        if is_integer {
            Ok(arithmetic::eval_expanded(self, &value)?.to_string())
        } else {
            Ok(value)
        }
    }
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::Shell;

    /// Assigns to the variable `a`.
    fn assign(
        shell: &mut Shell,
        key: Option<Key>,
        value: ShellValueLiteral,
    ) -> Result<(), error::Error> {
        shell.assign_env_var("a", key, value, AssignmentOptions::default())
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
    async fn assign_env_var_evaluates_values_of_integers() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let mut var = ShellVariable::new("");
        var.treat_as_integer();
        shell.set_env_global("a", var)?;

        assign(&mut shell, None, "1+1".into())?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#""2""#));
        assign(&mut shell, None, vec!["2*3", "a[0]"].into())?;
        assert_eq!(shown(&shell)?.as_deref(), Some(r#"([0]="6" [1]="2")"#));
        assign(&mut shell, Some(Key::Index(4)), "a+1".into())?;
        assert_eq!(
            shown(&shell)?.as_deref(),
            Some(r#"([0]="6" [1]="2" [4]="7")"#)
        );
        assert!(assign(&mut shell, None, "1/0".into()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_refuses_list_for_element() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        assert!(assign(&mut shell, Some(Key::Index(1)), vec!["x"].into()).is_err());
        assert_eq!(shown(&shell)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn assign_env_var_refuses_scope_that_lookup_misses() -> Result<(), error::Error> {
        let mut shell = Shell::builder().build().await?;
        let lookup = EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local);
        for value in [vec!["x"].into(), "x".into()] {
            let options = AssignmentOptions::builder().lookup_policy(lookup).build();
            let result = shell.assign_env_var("a", None, value, options);
            assert!(result.is_err());
        }
        assert_eq!(shown(&shell)?, None);
        Ok(())
    }
}
