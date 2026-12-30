//! Declarations of variables, as `declare`, `local`, `export` and `readonly` make them.
//!
//! A declaration is carried out in up to two steps, both with a [`Declaration`]. The shell assigns the
//! lists that are written in it while it expands the command's words, as in bash. Then the builtin
//! runs, and gets only the names of these variables. So nothing about the builtin is asked in the
//! first step but its [`DeclarationScope`], and it only minds options that are written plainly.

use brush_parser::ast;

use crate::{
    ErrorKind, ExecutionParameters, Shell, ShellVariable,
    env::{AssignmentOptions, EnvironmentLookup, EnvironmentScope},
    error, extensions,
    lists::DeclaredList,
    variables::{
        ArrayKind, ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType,
        ShellVariableUpdateTransform,
    },
};

/// Where a variable that's declared is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeclarationScope {
    /// In the function that runs, or global outside of one, as for `declare`.
    #[default]
    Local,
    /// Global, as with `-g`.
    Global,
    /// Wherever there's one that's visible, or else global, as for `export`.
    Visible,
}

/// What's asked of a variable that's declared.
#[derive(Clone, Copy, Debug, Default)]
pub struct Declaration {
    /// Where the variable is.
    pub scope: DeclarationScope,
    /// Whether a new local variable starts as a copy of the one it shadows.
    pub inherit: bool,
    /// The attributes to change.
    pub changes: AttributeChanges,
}

/// The attributes to give (`true`) to a variable, or to take away (`false`).
#[derive(Clone, Copy, Debug, Default)]
#[expect(missing_docs, reason = "the names are those of the attributes")]
pub struct AttributeChanges {
    pub indexed_array: Option<bool>,
    pub associative_array: Option<bool>,
    pub capitalize: Option<bool>,
    pub integer: Option<bool>,
    pub lowercase: Option<bool>,
    pub nameref: Option<bool>,
    pub readonly: Option<bool>,
    pub traced: Option<bool>,
    pub uppercase: Option<bool>,
    pub exported: Option<bool>,
}

/// What a variable is declared with, besides its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredValue {
    /// Nothing (`declare x`).
    None,
    /// Text (`declare x=1`), or `(…)` in text.
    Text,
    /// A list written as such (`declare x=(1 2)`).
    List,
}

/// Where a variable is in the environment.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    /// Where to look for it.
    pub lookup: EnvironmentLookup,
    /// Where to create it.
    pub scope: EnvironmentScope,
}

impl Target {
    /// Returns the variable, if there's one.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `name` - The name of the variable.
    pub fn variable<'a>(
        self,
        shell: &'a Shell<impl extensions::ShellExtensions>,
        name: &str,
    ) -> Option<&'a ShellVariable> {
        shell.env().get_using_policy(name, self.lookup)
    }

    /// Like [`Self::variable`], but to change it.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `name` - The name of the variable.
    pub fn variable_mut<'a>(
        self,
        shell: &'a mut Shell<impl extensions::ShellExtensions>,
        name: &str,
    ) -> Option<&'a mut ShellVariable> {
        shell.env_mut().get_mut_using_policy(name, self.lookup)
    }
}

impl Declaration {
    /// Returns the kind of array that's asked for.
    pub const fn kind(&self) -> Option<ArrayKind> {
        match self.changes {
            AttributeChanges {
                associative_array: Some(true),
                ..
            } => Some(ArrayKind::Associative),
            AttributeChanges {
                indexed_array: Some(true),
                ..
            } => Some(ArrayKind::Indexed),
            _ => None,
        }
    }

    /// Returns where the variable is that's declared.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `is_element` - Whether it's declared with a subscript, as in `declare x[1]`.
    pub fn target(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
        is_element: bool,
    ) -> Target {
        let (scope, lookup) = match self.scope {
            DeclarationScope::Local if shell.in_function() => {
                let scope = EnvironmentScope::Local;
                (scope, EnvironmentLookup::OnlyInCurrent(scope))
            }
            // As in bash, `-g` makes no difference to an element's variable if there's one.
            DeclarationScope::Global if !is_element => {
                (EnvironmentScope::Global, EnvironmentLookup::OnlyInGlobal)
            }
            _ => (EnvironmentScope::Global, EnvironmentLookup::Anywhere),
        };
        Target { lookup, scope }
    }

    /// Sees to it that the variable exists, with the kind of array asked for, or refuses that. It has
    /// to be in place before anything is assigned, since what's assigned can refer to it. This gives it
    /// no other attributes.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `name` - The name of the variable.
    /// * `is_element` - Whether it's declared with a subscript, as in `declare x[1]`.
    /// * `value` - What it's declared with.
    pub fn place(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        name: &str,
        is_element: bool,
        value: DeclaredValue,
    ) -> Result<(), error::Error> {
        let target = self.target(shell, is_element);
        let is_local = target.scope == EnvironmentScope::Local;
        let needs_array = is_element || value == DeclaredValue::List;
        if is_local && target.variable(shell, name).is_none() {
            self.shadow(shell, name, target.scope)?;
        }

        let exports_new_variables = shell.options().export_variables_on_modification;
        let Some(var) = target.variable_mut(shell, name) else {
            let kind = self
                .kind()
                .or_else(|| needs_array.then_some(ArrayKind::Indexed));
            let unset_type = kind.map_or(ShellValueUnsetType::Untyped, ShellValueUnsetType::from);
            let mut var = ShellVariable::new(ShellValue::Unset(unset_type));
            // With `set -a`, bash exports a global variable when it's created, even without a value,
            // unless an option or a subscript says that it's an array.
            if exports_new_variables && !is_local && !is_element && self.kind().is_none() {
                var.export();
            }
            // As in bash, if the value turns out to be bad, this is an empty array rather than unset,
            // unless it's local.
            if kind.is_some() && value == DeclaredValue::Text && !is_local {
                var.assign(ShellValueLiteral::Array(ArrayLiteral::new(vec![])), false)?;
            }
            return shell.env_mut().add(name, var, target.scope);
        };

        let changes = &self.changes;
        if var.is_readonly()
            && (value != DeclaredValue::None || needs_array || changes.affect_readonly())
        {
            return Err(ErrorKind::ReadonlyVariable.into());
        }
        let existing_kind = var.value().array_kind();
        let removes_kind = match existing_kind {
            Some(ArrayKind::Indexed) => changes.indexed_array == Some(false),
            Some(ArrayKind::Associative) => changes.associative_array == Some(false),
            None => false,
        };
        if removes_kind {
            return Err(ErrorKind::RemovingArrayAttribute.into());
        }

        // (Only an option makes a dynamic variable an ordinary array.)
        let is_dynamic = matches!(var.value(), ShellValue::Dynamic { .. });
        let kind = self.kind().or_else(|| {
            (needs_array && !is_dynamic).then(|| existing_kind.unwrap_or(ArrayKind::Indexed))
        });
        if let Some(kind) = kind {
            let had_text = existing_kind.is_none() && var.value().is_set();
            var.convert_to_array_kind(kind)?;
            // The text becomes an element, but not in a local variable.
            if had_text && is_local {
                var.assign(ShellValueLiteral::Array(ArrayLiteral::new(vec![])), false)?;
            }
        }
        Ok(())
    }

    /// Prepares for a new local variable. It starts as a copy of the visible one if it's to inherit
    /// that. A readonly one can't be shadowed that way, and neither can a global one in any case.
    fn shadow(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        name: &str,
        scope: EnvironmentScope,
    ) -> Result<(), error::Error> {
        let shadowed = if self.inherit {
            shell.env_var(name)
        } else {
            let lookup = EnvironmentLookup::OnlyInGlobal;
            shell.env().get_using_policy(name, lookup)
        };
        if shadowed.is_some_and(ShellVariable::is_readonly) {
            return Err(ErrorKind::ReadonlyVariable.into());
        }
        if let Some(mut var) = shadowed.filter(|_| self.inherit).cloned() {
            // (It's not a name reference.)
            var.unset_treat_as_nameref();
            if self.kind().is_some() {
                var.resolve_in_place(shell);
            }
            shell.env_mut().add(name, var, scope)?;
        }
        Ok(())
    }
}

/// The words of a command that makes declarations, up to a list that's to be assigned.
#[derive(Default)]
pub(crate) struct DeclarationWords {
    /// What the options among them ask of the variables of lists.
    declaration: Declaration,
    /// Whether one wasn't an option.
    has_operand: bool,
}

impl DeclarationWords {
    /// Returns the words of a command that has none yet, but its name.
    ///
    /// # Arguments
    ///
    /// * `scope` - The scope in which the builtin declares variables.
    pub(crate) fn new(scope: DeclarationScope) -> Self {
        Self {
            declaration: Declaration {
                scope,
                ..Declaration::default()
            },
            has_operand: false,
        }
    }

    /// Takes note of the next word.
    ///
    /// # Arguments
    ///
    /// * `word` - The word, as it's written.
    pub(crate) fn note(&mut self, word: &str) {
        let (value, letters) = match (word.strip_prefix('-'), word.strip_prefix('+')) {
            (Some(letters), _) => (true, letters),
            (_, Some(letters)) => (false, letters),
            _ => {
                self.has_operand = true;
                return;
            }
        };
        let Declaration {
            scope,
            inherit,
            changes,
        } = &mut self.declaration;
        for letter in letters.chars() {
            // As in bash, these count even after an operand.
            match (letter, value) {
                ('a', true) => changes.indexed_array = Some(true),
                ('A', true) => changes.associative_array = Some(true),
                ('I', true) => *inherit = true,
                ('g', true) if *scope == DeclarationScope::Local => {
                    *scope = DeclarationScope::Global;
                }
                _ => (),
            }
            let change = match letter {
                'c' => &mut changes.capitalize,
                'i' => &mut changes.integer,
                'l' => &mut changes.lowercase,
                't' => &mut changes.traced,
                'u' => &mut changes.uppercase,
                _ => continue,
            };
            // `+i` wins over `-i`.
            if !self.has_operand && *change != Some(false) {
                *change = Some(value);
            }
        }
    }

    /// Assigns a list that's written in a declaration. This is a step of its own, before the builtin
    /// runs, and even if that turns out to refuse its arguments.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `assignment` - The assignment, as it's written.
    /// * `list` - The words of its list.
    pub(crate) async fn assign_list(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        assignment: &ast::Assignment,
        list: &[ast::Word],
    ) -> Result<(), error::Error> {
        let name = match &assignment.name {
            ast::AssignmentName::VariableName(name) => name,
            element @ ast::AssignmentName::ArrayElementName(..) => {
                let err = error::Error::from(ErrorKind::AssigningListToArrayMember);
                return Err(err.for_variable(&element.to_string()));
            }
        };

        let declaration = &self.declaration;
        let list = DeclaredList::expand(shell, params, list, declaration.kind()).await?;
        if shell.options().print_commands_and_arguments {
            let op = if assignment.append { "+=" } else { "=" };
            let trace = std::format!("{name}{op}{list}");
            shell.trace_command(params, trace).await;
        }

        let target = declaration.target(shell, false);
        let was_readonly = target
            .variable(shell, name)
            .is_some_and(ShellVariable::is_readonly);
        if let Err(err) = declaration.place(shell, name, false, DeclaredValue::List) {
            let err = err.for_variable(name);
            // As in bash, a local variable that can't be had doesn't end the command: the builtin
            // finds that out itself.
            if target.scope == EnvironmentScope::Local && !was_readonly {
                return shell.display_error(&mut params.stderr(shell), &err);
            }
            return Err(err);
        }
        if let Some(var) = target.variable_mut(shell, name) {
            declaration.changes.apply_to_values(var);
        }
        let options = AssignmentOptions::builder()
            .append(assignment.append)
            .lookup_policy(target.lookup)
            .build();
        list.assign(shell, params, name, options).await
    }
}

impl AttributeChanges {
    /// Returns whether there's one that a readonly variable refuses.
    const fn affect_readonly(&self) -> bool {
        self.indexed_array.is_some()
            || self.associative_array.is_some()
            || self.capitalize.is_some()
            || self.integer.is_some()
            || self.lowercase.is_some()
            || self.nameref.is_some()
            || self.uppercase.is_some()
            || matches!(self.readonly, Some(false))
    }

    /// Applies the changes that affect no more than the values that are assigned later: all but the
    /// kind of array, `exported` and `readonly`.
    ///
    /// # Arguments
    ///
    /// * `var` - The variable.
    pub fn apply_to_values(&self, var: &mut ShellVariable) {
        match self.integer {
            Some(true) => var.treat_as_integer(),
            Some(false) => var.unset_treat_as_integer(),
            None => var,
        };
        match self.nameref {
            Some(true) => var.treat_as_nameref(),
            Some(false) => var.unset_treat_as_nameref(),
            None => var,
        };
        match self.traced {
            Some(true) => var.enable_trace(),
            Some(false) => var.disable_trace(),
            None => var,
        };

        let transforms = [
            (self.capitalize, ShellVariableUpdateTransform::Capitalize),
            (self.lowercase, ShellVariableUpdateTransform::Lowercase),
            (self.uppercase, ShellVariableUpdateTransform::Uppercase),
        ];
        let mut given = transforms
            .iter()
            .filter(|(change, _)| *change == Some(true));
        match (given.next(), given.next()) {
            (Some((_, transform)), None) => {
                var.set_update_transform(*transform);
            }
            // More than one cancel each other.
            (Some(_), Some(_)) => {
                var.set_update_transform(ShellVariableUpdateTransform::None);
            }
            (None, _) => {
                let present = var.get_update_transform();
                if transforms
                    .iter()
                    .any(|(change, transform)| *change == Some(false) && *transform == present)
                {
                    var.set_update_transform(ShellVariableUpdateTransform::None);
                }
            }
        }
    }
}
