use itertools::Itertools;
use std::{io::Write, sync::LazyLock};

use brush_core::{
    Error, ErrorKind, ExecutionResult, builtins,
    env::{self, AssignmentOptions, EnvironmentLookup, EnvironmentScope},
    parser::ast,
    variables::{
        self, ArrayKind, ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType,
        ShellVariable, ShellVariableUpdateTransform,
    },
};

/// Display or update variables and their attributes.
#[derive(Default, winnow_args::Args)]
#[arg(
    usage = "declare [OPTIONS] [DECLARATIONS]...",
    plus_options,
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct DeclareCommand {
    /// Constrain to function names or definitions.
    #[arg(short = 'f')]
    function_names_or_defs_only: bool,

    /// Constrain to function names only.
    #[arg(short = 'F')]
    function_names_only: bool,

    /// Create global variable, if applicable.
    #[arg(short = 'g')]
    create_global: bool,

    /// When creating a local variable that shadows another variable of the same name,
    /// then initialize it with the contents and attributes of the variable being shadowed.
    #[arg(short = 'I')]
    locals_inherit_from_prev_scope: bool,

    /// Display each item's attributes and values.
    #[arg(short = 'p')]
    print: bool,

    /// Make the variable an indexed array.
    #[arg(short = 'a', plus = 'a')]
    make_indexed_array: Vec<bool>,

    /// Make the variable an associative array.
    #[arg(short = 'A', plus = 'A')]
    make_associative_array: Vec<bool>,

    /// Enable capitalize-on-assignment for the variable.
    #[arg(short = 'c', plus = 'c')]
    capitalize_value_on_assignment: Vec<bool>,

    /// Mark the variable as integer-typed.
    #[arg(short = 'i', plus = 'i')]
    make_integer: Vec<bool>,

    /// Enable lowercase-on-assignment for the variable.
    #[arg(short = 'l', plus = 'l')]
    lowercase_value_on_assignment: Vec<bool>,

    /// Mark the variable as a name reference.
    #[arg(short = 'n', plus = 'n')]
    make_nameref: Vec<bool>,

    /// Mark the variable as read-only.
    #[arg(short = 'r', plus = 'r')]
    make_readonly: Vec<bool>,

    /// Enable tracing for the variable.
    #[arg(short = 't', plus = 't')]
    make_traced: Vec<bool>,

    /// Enable uppercase-on-assignment for the variable.
    #[arg(short = 'u', plus = 'u')]
    uppercase_value_on_assignment: Vec<bool>,

    /// Mark the variable for export.
    #[arg(short = 'x', plus = 'x')]
    make_exported: Vec<bool>,

    //
    // Declarations
    //
    // N.B. These are skipped by winnow-args, but filled in by `impl_parse_args!`.
    #[arg(skip)]
    declarations: Vec<brush_core::CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(DeclareCommand, declarations = declarations);

/// The change an attribute's `-X` (`true`) and `+X` (`false`) options make:
/// `+X` wins wherever it is given.
fn change(options: &[bool]) -> Option<bool> {
    if options.contains(&false) {
        Some(false)
    } else if options.contains(&true) {
        Some(true)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum DeclareVerb {
    Declare,
    Local,
    Readonly,
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for DeclareCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        let verb = match context.command_name.as_str() {
            "local" => DeclareVerb::Local,
            "readonly" => DeclareVerb::Readonly,
            _ => DeclareVerb::Declare,
        };

        if matches!(verb, DeclareVerb::Local) && !context.shell.in_function() {
            writeln!(context.stderr(), "can only be used in a function")?;
            return Ok(ExecutionResult::general_error());
        }

        let mut result = ExecutionResult::success();
        if !self.declarations.is_empty() {
            for declaration in &self.declarations {
                if self.print && !matches!(verb, DeclareVerb::Readonly) {
                    if !self.try_display_declaration(&context, declaration, verb)? {
                        result = ExecutionResult::general_error();
                    }
                } else {
                    if !self.process_declaration(&mut context, declaration, verb)? {
                        result = ExecutionResult::general_error();
                    }
                }
            }
        } else {
            // Display matching declarations from the variable environment.
            if !self.function_names_only && !self.function_names_or_defs_only {
                self.display_matching_env_declarations(&context, verb)?;
            }

            // Do the same for functions.
            if !matches!(verb, DeclareVerb::Local | DeclareVerb::Readonly)
                && (!self.print || self.function_names_only || self.function_names_or_defs_only)
            {
                self.display_matching_functions(&context)?;
            }
        }

        Ok(result)
    }
}

impl DeclareCommand {
    fn try_display_declaration(
        &self,
        context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        declaration: &brush_core::CommandArg,
        verb: DeclareVerb,
    ) -> Result<bool, brush_core::Error> {
        let name = match declaration {
            brush_core::CommandArg::String(s) => s,
            brush_core::CommandArg::Assignment(_) => {
                writeln!(context.stderr(), "declare: {declaration}: not found")?;
                return Ok(false);
            }
        };

        let lookup = if matches!(verb, DeclareVerb::Local) {
            EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local)
        } else {
            EnvironmentLookup::Anywhere
        };

        if self.function_names_only || self.function_names_or_defs_only {
            if let Some(func_registration) = context.shell.funcs().get(name) {
                if self.function_names_only {
                    if self.print {
                        writeln!(context.stdout(), "declare -f {name}")?;
                    } else {
                        writeln!(context.stdout(), "{name}")?;
                    }
                } else {
                    writeln!(context.stdout(), "{}", func_registration.definition())?;
                }
                Ok(true)
            } else {
                // For some reason, bash does not print an error message in this case.
                Ok(false)
            }
        } else if let Some(variable) = context.shell.env().get_using_policy(name, lookup) {
            let mut cs = variable.attribute_flags(context.shell);
            if cs.is_empty() {
                cs.push('-');
            }

            let resolved_value = variable.resolve_value(context.shell);
            let separator_str = if matches!(resolved_value, ShellValue::Unset(_)) {
                ""
            } else {
                "="
            };

            writeln!(
                context.stdout(),
                "declare -{cs} {name}{separator_str}{}",
                resolved_value.format(variables::FormatStyle::DeclarePrint, context.shell)?
            )?;

            Ok(true)
        } else {
            writeln!(context.stderr(), "declare: {name}: not found")?;
            Ok(false)
        }
    }

    /// `declare -f` with attribute flags applies them to the named function rather than
    /// displaying it (e.g. `declare -ft name`, `declare -fx name`).
    fn apply_function_attributes(
        &self,
        context: &mut brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        declaration: &brush_core::CommandArg,
    ) -> bool {
        let func = match declaration {
            brush_core::CommandArg::String(name) => context.shell.func_mut(name),
            brush_core::CommandArg::Assignment(_) => None,
        };

        // As with display, bash reports failure without printing an error message here.
        let Some(func) = func else {
            return false;
        };

        match change(&self.make_exported) {
            Some(true) => func.export(),
            Some(false) => func.unexport(),
            None => (),
        }

        // TODO(declare): function tracing (-t) isn't tracked; it's accepted silently.
        true
    }

    const fn declaration_lookup_policy(
        &self,
        create_var_local: bool,
        has_assigned_index: bool,
    ) -> EnvironmentLookup {
        if create_var_local {
            EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local)
        } else if self.create_global && !has_assigned_index {
            EnvironmentLookup::OnlyInGlobal
        } else {
            EnvironmentLookup::Anywhere
        }
    }

    fn process_declaration(
        &self,
        context: &mut brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        declaration: &brush_core::CommandArg,
        verb: DeclareVerb,
    ) -> Result<bool, brush_core::Error> {
        let create_var_local = matches!(verb, DeclareVerb::Local)
            || (matches!(verb, DeclareVerb::Declare)
                && context.shell.in_function()
                && !self.create_global);

        if (self.function_names_or_defs_only || self.function_names_only)
            && (change(&self.make_traced).is_some() || change(&self.make_exported).is_some())
        {
            return Ok(self.apply_function_attributes(context, declaration));
        }

        if self.function_names_or_defs_only || self.function_names_only {
            return self.try_display_declaration(context, declaration, verb);
        }

        // Extract the variable name and the initial value being assigned (if any).
        let (name, assigned_index, initial_value, name_is_array, append) =
            Self::declaration_to_name_and_value(declaration)?;

        // Special-case: `local -`
        if name == "-" && matches!(verb, DeclareVerb::Local) {
            // TODO(local): `local -` allows shadowing the current `set` options (i.e., $-), with
            // subsequent updates getting discarded when the current local scope is popped.
            tracing::warn!("not yet implemented: local -");
            return Ok(true);
        }

        // Make sure it's a valid name.
        if !env::valid_variable_name(name.as_str()) {
            writeln!(
                context.stderr(),
                "{}: `{name}': not a valid identifier",
                context.command_name
            )?;
            return Ok(false);
        }

        // Figure out where we should look.
        let lookup = self.declaration_lookup_policy(create_var_local, assigned_index.is_some());

        // `local -I x[=v]` / `declare -I` (bash 5.0+): the new local inherits
        // value and attributes from the nearest same-name variable in an
        // enclosing scope instead of starting unset; `+=` appends to the
        // inherited value. With no same-name variable anywhere, fall through
        // to ordinary creation.
        let inherited = if self.locals_inherit_from_prev_scope && create_var_local {
            context.shell.env_var(&name).cloned()
        } else {
            None
        };

        // The variable has to be in place before anything is assigned to it, since the subscripts
        // of an array's elements can refer to it.
        let scope = if create_var_local {
            EnvironmentScope::Local
        } else {
            EnvironmentScope::Global
        };
        if let Some(var) = inherited {
            // Refuse what a readonly variable doesn't allow before there's a local variable.
            if var.is_readonly()
                && (initial_value.is_some() || change(&self.make_readonly) == Some(false))
            {
                return Err(Error::from(ErrorKind::ReadonlyVariable).for_variable(&name));
            }
            context.shell.env_mut().add(&name, var, scope)?;
        } else if let Some(var) = context.shell.env_mut().get_mut_using_policy(&name, lookup) {
            // A bare `readonly -a name` doesn't retype an existing variable.
            if !matches!(verb, DeclareVerb::Readonly) || initial_value.is_some() {
                if let Err(err) = self.convert_to_requested_kind(var) {
                    // As in bash, the operands after this one are still declared, except if it has
                    // a list, or if the error ends the shell: `readonly` is a special builtin.
                    let ends_shell =
                        matches!(verb, DeclareVerb::Readonly) && context.shell.options().posix_mode;
                    if ends_shell || matches!(initial_value, Some(ShellValueLiteral::Array(_))) {
                        return Err(err.for_variable(&name));
                    }
                    writeln!(context.stderr(), "{}: {name}: {err}", context.command_name)?;
                    return Ok(false);
                }
            }
        } else {
            let unset_type = self.unset_type_of_new_variable(name_is_array);
            let mut var = ShellVariable::new(ShellValue::Unset(unset_type));
            // With `set -a`, bash exports a global variable when it's created, even without a value,
            // unless it's declared as an array.
            if context.shell.options().export_variables_on_modification
                && !create_var_local
                && !self.declares_array(assigned_index.is_some())
            {
                var.export();
            }
            context.shell.env_mut().add(&name, var, scope)?;
        }

        let Some(var) = context.shell.env_mut().get_mut_using_policy(&name, lookup) else {
            return Ok(true);
        };
        self.apply_attributes_before_update(var)?;

        // For an element, a readonly variable is refused before the subscript is evaluated.
        if assigned_index.is_some() && initial_value.is_some() && var.is_readonly() {
            return Err(Error::from(ErrorKind::ReadonlyVariable).for_variable(&name));
        }

        // As in bash, text for an array goes to its first element, except with readonly.
        let is_for_first_element = var.value().is_array()
            && matches!(initial_value, Some(ShellValueLiteral::Scalar(_)))
            && !matches!(verb, DeclareVerb::Readonly);
        let subscript = assigned_index
            .as_deref()
            .or_else(|| is_for_first_element.then_some("0"));

        if let Some(value) = initial_value {
            context.shell.assign_env_var(
                &name,
                subscript,
                value,
                AssignmentOptions::builder()
                    .append(append)
                    .lookup_policy(lookup)
                    .build(),
            )?;
        }

        if let Some(var) = context.shell.env_mut().get_mut_using_policy(&name, lookup) {
            self.apply_attributes_after_update(var, verb)
                .map_err(|err| err.for_variable(&name))?;
        }

        Ok(true)
    }

    /// Makes the variable an array of the kind that `-a` or `-A` asks for, if either is given.
    fn convert_to_requested_kind(&self, var: &mut ShellVariable) -> Result<(), brush_core::Error> {
        if change(&self.make_associative_array).is_some() {
            var.convert_to_array_kind(ArrayKind::Associative)?;
        }
        if change(&self.make_indexed_array).is_some() {
            var.convert_to_array_kind(ArrayKind::Indexed)?;
        }
        Ok(())
    }

    /// Returns whether an array is asked for by an option or a subscript, and not only by a value.
    fn declares_array(&self, has_subscript: bool) -> bool {
        has_subscript
            || change(&self.make_indexed_array).is_some()
            || change(&self.make_associative_array).is_some()
    }

    /// Returns the type of a new variable, before anything is assigned to it.
    fn unset_type_of_new_variable(&self, name_is_array: bool) -> ShellValueUnsetType {
        if change(&self.make_indexed_array).is_some() {
            ShellValueUnsetType::IndexedArray
        } else if change(&self.make_associative_array).is_some() {
            ShellValueUnsetType::AssociativeArray
        } else if name_is_array {
            ShellValueUnsetType::IndexedArray
        } else {
            ShellValueUnsetType::Untyped
        }
    }

    #[expect(clippy::type_complexity)]
    fn declaration_to_name_and_value(
        declaration: &brush_core::CommandArg,
    ) -> Result<
        (
            String,
            Option<String>,
            Option<ShellValueLiteral>,
            bool,
            bool,
        ),
        brush_core::Error,
    > {
        let name;
        let assigned_index;
        let initial_value;
        let name_is_array;
        let append;

        match declaration {
            brush_core::CommandArg::String(s) => {
                // We need to handle the case of someone invoking `declare array[index]`.
                // In such case, we ignore the index and treat it as a declaration of
                // the array.
                #[allow(
                    clippy::unwrap_in_result,
                    clippy::unwrap_used,
                    reason = "regex is valid and should not fail"
                )]
                static ARRAY_AND_INDEX_RE: LazyLock<fancy_regex::Regex> =
                    LazyLock::new(|| fancy_regex::Regex::new(r"^(.*?)\[(.*?)\]$").unwrap());

                if let Some(captures) = ARRAY_AND_INDEX_RE.captures(s)? {
                    name = captures
                        .get(1)
                        .ok_or_else(|| {
                            brush_core::ErrorKind::InternalError("declaration parse error".into())
                        })?
                        .as_str()
                        .to_owned();

                    assigned_index = captures.get(2).map(|m| m.as_str().to_owned());
                    name_is_array = true;
                } else {
                    name = s.clone();
                    assigned_index = None;
                    name_is_array = false;
                }
                initial_value = None;
                append = false;
            }
            brush_core::CommandArg::Assignment(assignment) => {
                match &assignment.name {
                    ast::AssignmentName::VariableName(var_name) => {
                        name = var_name.to_owned();
                        assigned_index = None;
                    }
                    ast::AssignmentName::ArrayElementName(var_name, index) => {
                        if matches!(assignment.value, ast::AssignmentValue::Array(_)) {
                            let err = Error::from(ErrorKind::AssigningListToArrayMember);
                            return Err(err.for_variable(&assignment.name.to_string()));
                        }

                        name = var_name.to_owned();
                        assigned_index = Some(index.to_owned());
                    }
                }

                append = assignment.append;

                match &assignment.value {
                    ast::AssignmentValue::Scalar(s) => {
                        initial_value = Some(ShellValueLiteral::Scalar(s.value.clone()));
                        name_is_array = assigned_index.is_some();
                    }
                    ast::AssignmentValue::Array(a) => {
                        initial_value = Some(ShellValueLiteral::Array(ArrayLiteral::new(
                            a.iter()
                                .map(|(i, v)| {
                                    (i.as_ref().map(|w| w.value.clone()), v.value.clone())
                                })
                                .collect(),
                        )));
                        name_is_array = true;
                    }
                }
            }
        }

        Ok((name, assigned_index, initial_value, name_is_array, append))
    }

    fn display_matching_env_declarations(
        &self,
        context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        verb: DeclareVerb,
    ) -> Result<(), brush_core::Error> {
        //
        // Dump all declarations. Use attribute flags to filter which variables are dumped.
        //

        // We start by excluding all variables that are not enumerable.
        #[expect(clippy::type_complexity)]
        let mut filters: Vec<Box<dyn Fn((&String, &ShellVariable)) -> bool>> =
            vec![Box::new(|(_, v)| v.is_enumerable())];

        // Add filters depending on verb.
        if matches!(verb, DeclareVerb::Readonly) {
            filters.push(Box::new(|(_, v)| v.is_readonly()));
        }

        // Add filters depending on attribute flags. Only `-X` filters; `+X` doesn't.
        let given = |options: &[bool]| options.contains(&true);
        if given(&self.make_indexed_array) {
            filters.push(Box::new(|(_, v)| {
                matches!(v.value(), ShellValue::IndexedArray(_))
            }));
        }
        if given(&self.make_associative_array) {
            filters.push(Box::new(|(_, v)| {
                matches!(v.value(), ShellValue::AssociativeArray(_))
            }));
        }
        if given(&self.make_integer) {
            filters.push(Box::new(|(_, v)| v.is_treated_as_integer()));
        }
        if given(&self.capitalize_value_on_assignment) {
            filters.push(Box::new(|(_, v)| {
                matches!(
                    v.get_update_transform(),
                    ShellVariableUpdateTransform::Capitalize
                )
            }));
        }
        if given(&self.lowercase_value_on_assignment) {
            filters.push(Box::new(|(_, v)| {
                matches!(
                    v.get_update_transform(),
                    ShellVariableUpdateTransform::Lowercase
                )
            }));
        }
        if given(&self.make_nameref) {
            filters.push(Box::new(|(_, v)| v.is_treated_as_nameref()));
        }
        if given(&self.make_readonly) {
            filters.push(Box::new(|(_, v)| v.is_readonly()));
        }
        if given(&self.make_traced) {
            filters.push(Box::new(|(_, v)| v.is_trace_enabled()));
        }
        if given(&self.uppercase_value_on_assignment) {
            filters.push(Box::new(|(_, v)| {
                matches!(
                    v.get_update_transform(),
                    ShellVariableUpdateTransform::Uppercase
                )
            }));
        }
        if given(&self.make_exported) {
            filters.push(Box::new(|(_, v)| v.is_exported()));
        }

        let iter_policy = if matches!(verb, DeclareVerb::Local) {
            EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local)
        } else {
            EnvironmentLookup::Anywhere
        };

        // Iterate through an ordered list of all matching declarations tracked in the
        // environment.
        for (name, variable) in context
            .shell
            .env()
            .iter_using_policy(iter_policy)
            .filter(|pair| filters.iter().all(|f| f(*pair)))
            .sorted_by_key(|v| v.0)
        {
            if self.print {
                let mut cs = variable.attribute_flags(context.shell);
                if cs.is_empty() {
                    cs.push('-');
                }

                let separator_str = if matches!(variable.value(), ShellValue::Unset(_)) {
                    ""
                } else {
                    "="
                };

                writeln!(
                    context.stdout(),
                    "declare -{cs} {name}{separator_str}{}",
                    variable
                        .value()
                        .format(variables::FormatStyle::DeclarePrint, context.shell)?
                )?;
            } else {
                writeln!(
                    context.stdout(),
                    "{name}={}",
                    variable
                        .value()
                        .format(variables::FormatStyle::Basic, context.shell)?
                )?;
            }
        }

        Ok(())
    }

    fn display_matching_functions(
        &self,
        context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    ) -> Result<(), brush_core::Error> {
        for (name, registration) in context.shell.funcs().iter().sorted_by_key(|v| v.0) {
            if self.function_names_only {
                writeln!(context.stdout(), "declare -f {name}")?;
            } else {
                writeln!(context.stdout(), "{}", registration.definition())?;
            }
        }

        Ok(())
    }

    #[expect(clippy::unnecessary_wraps)]
    fn apply_attributes_before_update(
        &self,
        var: &mut ShellVariable,
    ) -> Result<(), brush_core::Error> {
        if let Some(value) = change(&self.make_integer) {
            if value {
                var.treat_as_integer();
            } else {
                var.unset_treat_as_integer();
            }
        }
        if let Some(value) = change(&self.capitalize_value_on_assignment) {
            if value {
                var.set_update_transform(ShellVariableUpdateTransform::Capitalize);
            } else if matches!(
                var.get_update_transform(),
                ShellVariableUpdateTransform::Capitalize
            ) {
                var.set_update_transform(ShellVariableUpdateTransform::None);
            }
        }
        if let Some(value) = change(&self.lowercase_value_on_assignment) {
            if value {
                var.set_update_transform(ShellVariableUpdateTransform::Lowercase);
            } else if matches!(
                var.get_update_transform(),
                ShellVariableUpdateTransform::Lowercase
            ) {
                var.set_update_transform(ShellVariableUpdateTransform::None);
            }
        }
        if let Some(value) = change(&self.make_nameref) {
            if value {
                var.treat_as_nameref();
            } else {
                var.unset_treat_as_nameref();
            }
        }
        if let Some(value) = change(&self.make_traced) {
            if value {
                var.enable_trace();
            } else {
                var.disable_trace();
            }
        }
        if let Some(value) = change(&self.uppercase_value_on_assignment) {
            if value {
                var.set_update_transform(ShellVariableUpdateTransform::Uppercase);
            } else if matches!(
                var.get_update_transform(),
                ShellVariableUpdateTransform::Uppercase
            ) {
                var.set_update_transform(ShellVariableUpdateTransform::None);
            }
        }
        if let Some(value) = change(&self.make_exported) {
            if value {
                var.export();
            } else {
                var.unexport();
            }
        }

        Ok(())
    }

    fn apply_attributes_after_update(
        &self,
        var: &mut ShellVariable,
        verb: DeclareVerb,
    ) -> Result<(), brush_core::Error> {
        if matches!(verb, DeclareVerb::Readonly) {
            var.set_readonly();
        } else if let Some(value) = change(&self.make_readonly) {
            if value {
                var.set_readonly();
            } else {
                var.unset_readonly()?;
            }
        }

        Ok(())
    }
}
