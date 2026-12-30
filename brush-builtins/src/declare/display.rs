//! Lists variables and functions for the declaration builtins.

use itertools::Itertools;
use std::io::Write;

use brush_core::{
    CommandArg, Error, ExecutionContext, ShellExtensions,
    env::{EnvironmentLookup, EnvironmentScope},
    functions,
    variables::{ArrayKind, FormatStyle, ShellValue, ShellVariable, ShellVariableUpdateTransform},
};

use super::{DeclareVerb, Request};

impl Request {
    /// Displays the variable or function that an operand names. Returns whether there is one.
    pub(super) fn display_operand(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
        operand: &CommandArg,
    ) -> Result<bool, Error> {
        let name = operand.to_string();

        if self.functions {
            if let Some(function) = context.shell.funcs().get(&name) {
                if self.function_names_only && !self.print {
                    writeln!(context.stdout(), "{name}")?;
                } else {
                    self.display_function(context, &name, function, self.print)?;
                }
                return Ok(true);
            }
        } else {
            let lookup = self.listing_lookup();
            if let Some(variable) = context.shell.env().get_using_policy(&name, lookup) {
                Displayed::new(context, variable).display(context, &name)?;
                return Ok(true);
            }
        }

        // As in bash, without `-p` only the status tells.
        if self.print {
            writeln!(
                context.stderr(),
                "{}: {name}: not found",
                context.command_name
            )?;
        }
        Ok(false)
    }

    /// Lists what's selected when there are no operands.
    pub(super) fn display_all(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
    ) -> Result<(), Error> {
        // As in bash, the options of `local` select nothing.
        if matches!(self.verb, DeclareVerb::Local) {
            return self.display_variables(context, &VariableFilter::default());
        }
        if self.functions {
            return self.display_functions(context);
        }

        let filter = self.variable_filter();
        self.display_variables(context, &filter)?;
        // `declare` on its own lists everything there is.
        if matches!(self.verb, DeclareVerb::Declare) && !self.print && filter.is_empty() {
            self.display_functions(context)?;
        }
        Ok(())
    }

    const fn listing_lookup(&self) -> EnvironmentLookup {
        match self.verb {
            DeclareVerb::Local => EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local),
            DeclareVerb::Declare | DeclareVerb::Readonly | DeclareVerb::Export => {
                EnvironmentLookup::Anywhere
            }
        }
    }

    /// Lists the variables that the filter selects. If the builtin gives an attribute itself, they
    /// must have that one too.
    fn display_variables<'a>(
        &self,
        context: &'a ExecutionContext<'_, impl ShellExtensions>,
        filter: &VariableFilter<'a>,
    ) -> Result<(), Error> {
        let as_declarations =
            self.print || !matches!(self.verb, DeclareVerb::Declare) || !filter.is_empty();
        let is_eligible = |variable: &ShellVariable| match self.verb {
            DeclareVerb::Declare | DeclareVerb::Local => true,
            DeclareVerb::Readonly => variable.is_readonly(),
            DeclareVerb::Export => variable.is_exported(),
        };
        let variables = context
            .shell
            .env()
            .iter_using_policy(self.listing_lookup())
            .filter(|(_, variable)| variable.is_enumerable() && is_eligible(variable))
            .sorted_by_key(|(name, _)| *name);

        for (name, variable) in variables {
            if as_declarations {
                let displayed = Displayed::new(context, variable);
                if filter.selects(&displayed) {
                    displayed.display(context, name)?;
                }
            } else {
                let value = variable.value().format(FormatStyle::Basic, context.shell)?;
                writeln!(context.stdout(), "{name}={value}")?;
            }
        }
        Ok(())
    }

    /// Returns what the attribute options select variables by. Only `-x` does; `+x` doesn't.
    fn variable_filter(&self) -> VariableFilter<'_> {
        use ShellVariableUpdateTransform::{Capitalize, Lowercase, Uppercase};

        let changes = &self.declaration.changes;
        let array_kind = if changes.indexed_array == Some(true) {
            Some(ArrayKind::Indexed)
        } else if changes.associative_array == Some(true) {
            Some(ArrayKind::Associative)
        } else {
            None
        };

        let options: [(Option<bool>, Selector<Displayed<'_>>); 9] = [
            // As in bash, after `-a` this is an attribute like the others, one that no indexed
            // array has.
            (
                changes
                    .associative_array
                    .filter(|_| array_kind == Some(ArrayKind::Indexed)),
                |v| v.value.is_associative_array(),
            ),
            (changes.integer, |v| v.variable.is_treated_as_integer()),
            (changes.capitalize, |v| {
                matches!(v.variable.get_update_transform(), Capitalize)
            }),
            (changes.lowercase, |v| {
                matches!(v.variable.get_update_transform(), Lowercase)
            }),
            (changes.uppercase, |v| {
                matches!(v.variable.get_update_transform(), Uppercase)
            }),
            (changes.nameref, |v| v.variable.is_treated_as_nameref()),
            (changes.traced, |v| v.variable.is_trace_enabled()),
            // What the builtin itself gives selects nothing: all that it lists has that.
            (
                changes
                    .readonly
                    .filter(|_| !matches!(self.verb, DeclareVerb::Readonly)),
                |v| v.variable.is_readonly(),
            ),
            (
                changes
                    .exported
                    .filter(|_| !matches!(self.verb, DeclareVerb::Export)),
                |v| v.variable.is_exported(),
            ),
        ];
        let attributes = options
            .into_iter()
            .filter_map(|(change, selector)| (change == Some(true)).then_some(selector))
            .collect();
        VariableFilter {
            array_kind,
            attributes,
        }
    }

    /// Lists the functions that the options select: with an attribute option, only those that have
    /// the attribute, each followed by its attributes.
    fn display_functions(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
    ) -> Result<(), Error> {
        // Options for attributes that only variables have select no function.
        let changes = &self.declaration.changes;
        let for_variables = [
            changes.indexed_array,
            changes.associative_array,
            changes.capitalize,
            changes.integer,
            changes.lowercase,
            changes.nameref,
            changes.uppercase,
        ];
        if for_variables.contains(&Some(true)) {
            return Ok(());
        }

        let options: [(bool, Selector<functions::Registration>); 3] = [
            (
                changes.exported == Some(true) || matches!(self.verb, DeclareVerb::Export),
                functions::Registration::is_exported,
            ),
            (
                changes.readonly == Some(true),
                functions::Registration::is_readonly,
            ),
            (
                changes.traced == Some(true),
                functions::Registration::is_trace_enabled,
            ),
        ];
        let selectors: Vec<_> = options
            .into_iter()
            .filter_map(|(is_given, selector)| is_given.then_some(selector))
            .collect();

        let functions = context
            .shell
            .funcs()
            .iter()
            .filter(|(_, function)| is_selected(*function, &selectors))
            .sorted_by_key(|(name, _)| *name);
        for (name, function) in functions {
            self.display_function(context, name, function, self.functions)?;
        }
        Ok(())
    }

    /// Displays a function: its definition unless only names are asked for, and a declaration, which
    /// follows a definition only `with_attributes` and if there are any.
    fn display_function(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
        name: &str,
        function: &functions::Registration,
        with_attributes: bool,
    ) -> Result<(), Error> {
        if !self.function_names_only {
            writeln!(context.stdout(), "{}", function.definition())?;
        }

        let flags: String = [
            (function.is_readonly(), 'r'),
            (function.is_trace_enabled(), 't'),
            (function.is_exported(), 'x'),
        ]
        .into_iter()
        .filter_map(|(is_set, flag)| is_set.then_some(flag))
        .collect();
        if self.function_names_only || (with_attributes && !flags.is_empty()) {
            writeln!(context.stdout(), "declare -f{flags} {name}")?;
        }
        Ok(())
    }
}

/// What the options select variables by.
#[derive(Default)]
struct VariableFilter<'a> {
    /// The kind of array that they must be, if any.
    array_kind: Option<ArrayKind>,
    /// Attributes of which they must have one, if there are any.
    attributes: Vec<Selector<Displayed<'a>>>,
}

impl<'a> VariableFilter<'a> {
    const fn is_empty(&self) -> bool {
        self.array_kind.is_none() && self.attributes.is_empty()
    }

    fn selects(&self, variable: &Displayed<'a>) -> bool {
        (self.array_kind.is_none() || variable.value.array_kind() == self.array_kind)
            && is_selected(variable, &self.attributes)
    }
}

/// Tells whether a variable or function has an attribute.
type Selector<T> = fn(&T) -> bool;

fn is_selected<T>(item: &T, selectors: &[Selector<T>]) -> bool {
    selectors.is_empty() || selectors.iter().any(|selector| selector(item))
}

/// A variable to display as `declare -p` does.
struct Displayed<'a> {
    variable: &'a ShellVariable,
    /// Its value, resolved only once: a dynamic one can change between reads.
    value: ShellValue,
}

impl<'a> Displayed<'a> {
    fn new(
        context: &ExecutionContext<'_, impl ShellExtensions>,
        variable: &'a ShellVariable,
    ) -> Self {
        let value = variable.resolve_value(context.shell);
        Self { variable, value }
    }

    fn display(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
        name: &str,
    ) -> Result<(), Error> {
        let mut flags = self.variable.attribute_flags_for_value(&self.value);
        if flags.is_empty() {
            flags.push('-');
        }
        let separator = if matches!(self.value, ShellValue::Unset(_)) {
            ""
        } else {
            "="
        };
        writeln!(
            context.stdout(),
            "declare -{flags} {name}{separator}{}",
            self.value
                .format(FormatStyle::DeclarePrint, context.shell)?
        )?;
        Ok(())
    }
}
