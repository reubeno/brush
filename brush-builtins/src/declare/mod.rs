mod display;

use std::{io::Write, mem, sync::LazyLock};

use brush_core::{
    CommandArg, ErrorKind, ExecutionExitCode, ExecutionResult, builtins,
    env::{self, AssignmentOptions, EnvironmentLookup, EnvironmentScope},
    parser::ast,
    variables::{
        ArrayKind, ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType, ShellVariable,
        ShellVariableUpdateTransform,
    },
};

/// Display or update variables and their attributes.
#[derive(winnow_args::Args)]
#[arg(
    usage = "declare [OPTIONS] [DECLARATIONS]...",
    plus_options,
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct DeclareCommand {
    #[arg(flatten)]
    options: DeclareOptions,

    // N.B. These are skipped by winnow-args, but filled in by `impl_parse_args!`.
    #[arg(skip)]
    declarations: Vec<CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(DeclareCommand, declarations = declarations);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for DeclareCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        self.options
            .request(DeclareVerb::Declare, &self.declarations)
            .execute(&self.declarations, context)
    }
}

/// The options of `declare` and `local`.
#[cfg(feature = "builtin.declare")]
#[derive(winnow_args::Args)]
#[arg(plus_options)]
pub(crate) struct DeclareOptions {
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
    #[arg(short = 'I', plus = 'I')]
    locals_inherit_from_prev_scope: Vec<bool>,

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
}

#[cfg(feature = "builtin.declare")]
impl DeclareOptions {
    /// Returns what the options ask of a builtin, given its operands.
    pub(crate) fn request(&self, verb: DeclareVerb, declarations: &[CommandArg]) -> Request {
        // An attribute can have both `-X` (`true`) and `+X` (`false`). `+X` wins then, but in a
        // listing `-X` still selects.
        let change = |options: &[bool]| {
            let wins = declarations.is_empty();
            (!options.is_empty()).then(|| options.contains(&wins) == wins)
        };
        Request {
            functions: self.function_names_or_defs_only || self.function_names_only,
            function_names_only: self.function_names_only,
            create_global: self.create_global,
            inherit: !self.locals_inherit_from_prev_scope.is_empty(),
            print: self.print,
            changes: Changes {
                indexed_array: change(&self.make_indexed_array),
                associative_array: change(&self.make_associative_array),
                capitalize: change(&self.capitalize_value_on_assignment),
                integer: change(&self.make_integer),
                lowercase: change(&self.lowercase_value_on_assignment),
                nameref: change(&self.make_nameref),
                readonly: change(&self.make_readonly),
                traced: change(&self.make_traced),
                uppercase: change(&self.uppercase_value_on_assignment),
                exported: change(&self.make_exported),
            },
            ..Request::new(verb)
        }
    }
}

/// The declaration builtin that's carried out.
#[derive(Clone, Copy)]
pub(crate) enum DeclareVerb {
    /// `declare`, or its synonym `typeset`.
    Declare,
    Local,
    Readonly,
}

impl DeclareVerb {
    /// Returns whether the builtin gives an attribute itself, rather than by an option. It then
    /// takes `-p` with operands for nothing, and `-f` for the kind of names.
    const fn implies_attribute(self) -> bool {
        matches!(self, Self::Readonly)
    }
}

/// What a declaration builtin is asked to do.
pub(crate) struct Request {
    verb: DeclareVerb,
    /// The operands name functions, or functions are listed, rather than variables.
    pub(crate) functions: bool,
    /// Functions are displayed without their definitions.
    function_names_only: bool,
    create_global: bool,
    /// A new local variable starts as a copy of the one it shadows.
    inherit: bool,
    pub(crate) print: bool,
    pub(crate) changes: Changes,
}

/// The attributes to give (`true`) or take away (`false`), including the one that the builtin gives
/// itself. In a listing, those to give select what's listed.
#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) indexed_array: Option<bool>,
    pub(crate) associative_array: Option<bool>,
    capitalize: Option<bool>,
    integer: Option<bool>,
    lowercase: Option<bool>,
    nameref: Option<bool>,
    readonly: Option<bool>,
    traced: Option<bool>,
    uppercase: Option<bool>,
    exported: Option<bool>,
}

impl Request {
    /// Returns a request for what the builtin does without options.
    pub(crate) fn new(verb: DeclareVerb) -> Self {
        Self {
            verb,
            functions: false,
            function_names_only: false,
            create_global: false,
            inherit: false,
            print: false,
            changes: Changes {
                readonly: matches!(verb, DeclareVerb::Readonly).then_some(true),
                ..Changes::default()
            },
        }
    }

    /// Carries out a declaration builtin.
    ///
    /// # Arguments
    ///
    /// * `declarations` - Its operands.
    /// * `context` - The context it's executed in.
    pub(crate) fn execute(
        &self,
        declarations: &[CommandArg],
        mut context: brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        if matches!(self.verb, DeclareVerb::Local) && !context.shell.in_function() {
            writeln!(
                context.stderr(),
                "{}: can only be used in a function",
                context.command_name
            )?;
            return Ok(ExecutionResult::general_error());
        }
        if declarations.is_empty() {
            self.display_all(&context)?;
            return Ok(ExecutionResult::success());
        }
        if !self.verb.implies_attribute()
            && !self.print
            && self.changes.indexed_array == Some(true)
            && self.changes.associative_array == Some(true)
        {
            writeln!(
                context.stderr(),
                "{}: -a: invalid option",
                context.command_name
            )?;
            return Ok(ExecutionExitCode::InvalidUsage.into());
        }

        let mut result = ExecutionResult::success();
        for declaration in declarations {
            let succeeded = if self.functions {
                self.process_function(&mut context, declaration)?
            } else if self.print && !self.verb.implies_attribute() {
                self.display_operand(&context, declaration)?
            } else {
                self.process_declaration(&mut context, declaration)?
            };
            if !succeeded {
                result = ExecutionResult::general_error();
            }
        }
        Ok(result)
    }

    /// Displays the function that an operand names, or changes its attributes if there are options
    /// for that (e.g. `declare -fx name`). Returns whether that succeeded.
    fn process_function(
        &self,
        context: &mut brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        operand: &CommandArg,
    ) -> Result<bool, brush_core::Error> {
        let name = operand.to_string();
        if name.contains('=') {
            writeln!(
                context.stderr(),
                "{}: cannot use `-f' to make functions",
                context.command_name
            )?;
            return Ok(false);
        }

        let exported = self.changes.exported;
        if self.print || (exported.is_none() && self.changes.traced.is_none()) {
            return self.display_operand(context, operand);
        }
        // As with display, only the status tells that there's no such function.
        let Some(function) = context.shell.func_mut(&name) else {
            return Ok(false);
        };
        match exported {
            Some(true) => function.export(),
            Some(false) => function.unexport(),
            None => (),
        }
        // TODO(declare): function tracing (-t) isn't tracked; it's accepted silently.
        Ok(true)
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
        declaration: &CommandArg,
    ) -> Result<bool, brush_core::Error> {
        let create_var_local = matches!(self.verb, DeclareVerb::Local)
            || (matches!(self.verb, DeclareVerb::Declare)
                && context.shell.in_function()
                && !self.create_global);

        // Extract the variable name and the initial value being assigned (if any).
        let (name, assigned_index, initial_value, name_is_array, append) =
            Self::declaration_to_name_and_value(declaration)?;

        // Special-case: `local -`
        if name == "-" && matches!(self.verb, DeclareVerb::Local) {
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
        let inherited = if self.inherit && create_var_local {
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
                && (initial_value.is_some() || self.changes.readonly == Some(false))
            {
                return Err(ErrorKind::ReadonlyVariable.into());
            }
            context.shell.env_mut().add(&name, var, scope)?;
        } else if let Some(var) = context.shell.env_mut().get_mut_using_policy(&name, lookup) {
            // A bare `readonly -a name` doesn't retype an existing variable.
            if !matches!(self.verb, DeclareVerb::Readonly) || initial_value.is_some() {
                if self.changes.associative_array.is_some() {
                    var.convert_to_array_kind(ArrayKind::Associative)?;
                }
                if self.changes.indexed_array.is_some() {
                    var.convert_to_array_kind(ArrayKind::Indexed)?;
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
        self.apply_attributes_before_update(var);

        // For an element, a readonly variable is refused before the subscript is evaluated.
        if assigned_index.is_some() && initial_value.is_some() && var.is_readonly() {
            return Err(ErrorKind::ReadonlyVariable.into());
        }

        // As in bash, text for an array goes to its first element, except with readonly.
        let is_for_first_element = var.value().is_array()
            && matches!(initial_value, Some(ShellValueLiteral::Scalar(_)))
            && !matches!(self.verb, DeclareVerb::Readonly);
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
            self.apply_attributes_after_update(var)?;
        }

        Ok(true)
    }

    /// Returns whether an array is asked for by an option or a subscript, and not only by a value.
    const fn declares_array(&self, has_subscript: bool) -> bool {
        has_subscript
            || self.changes.indexed_array.is_some()
            || self.changes.associative_array.is_some()
    }

    /// Returns the type of a new variable, before anything is assigned to it.
    const fn unset_type_of_new_variable(&self, name_is_array: bool) -> ShellValueUnsetType {
        if self.changes.indexed_array.is_some() {
            ShellValueUnsetType::IndexedArray
        } else if self.changes.associative_array.is_some() {
            ShellValueUnsetType::AssociativeArray
        } else if name_is_array {
            ShellValueUnsetType::IndexedArray
        } else {
            ShellValueUnsetType::Untyped
        }
    }

    #[expect(clippy::type_complexity)]
    fn declaration_to_name_and_value(
        declaration: &CommandArg,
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
            CommandArg::String(s) => {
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
            CommandArg::Assignment(assignment) => {
                match &assignment.name {
                    ast::AssignmentName::VariableName(var_name) => {
                        name = var_name.to_owned();
                        assigned_index = None;
                    }
                    ast::AssignmentName::ArrayElementName(var_name, index) => {
                        if matches!(assignment.value, ast::AssignmentValue::Array(_)) {
                            return Err(ErrorKind::AssigningListToArrayMember.into());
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

    fn apply_attributes_before_update(&self, var: &mut ShellVariable) {
        match self.changes.integer {
            Some(true) => var.treat_as_integer(),
            Some(false) => var.unset_treat_as_integer(),
            None => var,
        };
        match self.changes.nameref {
            Some(true) => var.treat_as_nameref(),
            Some(false) => var.unset_treat_as_nameref(),
            None => var,
        };
        match self.changes.traced {
            Some(true) => var.enable_trace(),
            Some(false) => var.disable_trace(),
            None => var,
        };

        for (change, transform) in [
            (
                self.changes.capitalize,
                ShellVariableUpdateTransform::Capitalize,
            ),
            (
                self.changes.lowercase,
                ShellVariableUpdateTransform::Lowercase,
            ),
            (
                self.changes.uppercase,
                ShellVariableUpdateTransform::Uppercase,
            ),
        ] {
            match change {
                Some(true) => var.set_update_transform(transform),
                Some(false)
                    if mem::discriminant(&var.get_update_transform())
                        == mem::discriminant(&transform) =>
                {
                    var.set_update_transform(ShellVariableUpdateTransform::None);
                }
                _ => (),
            }
        }
        match self.changes.exported {
            Some(true) => var.export(),
            Some(false) => var.unexport(),
            None => var,
        };
    }

    fn apply_attributes_after_update(
        &self,
        var: &mut ShellVariable,
    ) -> Result<(), brush_core::Error> {
        match self.changes.readonly {
            Some(true) => {
                var.set_readonly();
            }
            Some(false) => {
                var.unset_readonly()?;
            }
            None => (),
        }

        Ok(())
    }
}
