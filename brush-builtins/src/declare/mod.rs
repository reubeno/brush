mod display;
mod operand;

use std::{io::Write, mem};

use brush_core::{
    CommandArg, Error, ErrorKind, ExecutionContext, ExecutionExitCode, ExecutionResult, Shell,
    ShellExtensions,
    env::{AssignmentOptions, EnvironmentLookup, EnvironmentScope},
    variables::{
        ArrayKind, ArrayLiteral, ShellValue, ShellValueLiteral, ShellValueUnsetType, ShellVariable,
        ShellVariableUpdateTransform,
    },
};

use operand::{Operand, Target};

#[cfg(feature = "builtin.declare")]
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

#[cfg(feature = "builtin.declare")]
brush_winnow_args_adapter::impl_parse_args!(DeclareCommand, declarations = declarations);

#[cfg(feature = "builtin.declare")]
impl<SE: brush_core::ShellExtensions> brush_core::builtins::Builtin<SE> for DeclareCommand {
    type Error = DeclareError;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        self.options
            .request(DeclareVerb::Declare, &self.declarations)
            .execute(&self.declarations, context)
            .await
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
#[cfg_attr(
    not(all(feature = "builtin.declare", feature = "builtin.export")),
    allow(dead_code, reason = "the builtins that use these can be left out")
)]
pub(crate) enum DeclareVerb {
    /// `declare`, or its synonym `typeset`.
    Declare,
    Local,
    Readonly,
    Export,
}

impl DeclareVerb {
    /// Returns whether the builtin gives an attribute itself, rather than by an option. It then
    /// takes `-p` with operands for nothing, and `-f` for the kind of names.
    const fn implies_attribute(self) -> bool {
        matches!(self, Self::Readonly | Self::Export)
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
    pub(crate) exported: Option<bool>,
}

impl Changes {
    /// Returns whether there's one that a readonly variable refuses, besides those of its kind of
    /// array.
    const fn affect_values(&self) -> bool {
        self.capitalize.is_some()
            || self.integer.is_some()
            || self.lowercase.is_some()
            || self.nameref.is_some()
            || self.uppercase.is_some()
            || matches!(self.readonly, Some(false))
    }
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
                exported: matches!(verb, DeclareVerb::Export).then_some(true),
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
    pub(crate) async fn execute(
        &self,
        declarations: &[CommandArg],
        mut context: ExecutionContext<'_, impl ShellExtensions>,
    ) -> Result<ExecutionResult, DeclareError> {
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
                self.process_operand(&mut context, declaration).await?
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
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: &CommandArg,
    ) -> Result<bool, DeclareError> {
        let name = operand.to_string();
        if !self.verb.implies_attribute() && name.contains('=') {
            writeln!(
                context.stderr(),
                "{}: cannot use `-f' to make functions",
                context.command_name
            )?;
            return Ok(false);
        }

        let Changes {
            readonly,
            traced,
            exported,
            ..
        } = self.changes;
        let changes_attributes = exported.is_some() || traced.is_some() || readonly.is_some();
        if !changes_attributes || (self.print && !self.verb.implies_attribute()) {
            return Ok(self.display_operand(context, operand)?);
        }

        let Some(function) = context.shell.func_mut(&name) else {
            // As with display, only the status of `declare` tells.
            if self.verb.implies_attribute() {
                writeln!(
                    context.stderr(),
                    "{}: {name}: not a function",
                    context.command_name
                )?;
            }
            return Ok(false);
        };
        match readonly {
            Some(true) => function.set_readonly(),
            Some(false) if function.is_readonly() => {
                let err = Error::from(ErrorKind::ReadonlyFunction(name));
                writeln!(context.stderr(), "{}: {err}", context.command_name)?;
                return Ok(false);
            }
            _ => (),
        }
        match exported {
            Some(true) => function.export(),
            Some(false) => function.unexport(),
            None => (),
        }
        match traced {
            Some(true) => function.enable_trace(),
            Some(false) => function.disable_trace(),
            None => (),
        }
        Ok(true)
    }

    /// Declares what an operand says, reporting why it can't be. Returns whether that succeeded.
    async fn process_operand(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        arg: &CommandArg,
    ) -> Result<bool, DeclareError> {
        if matches!(self.verb, DeclareVerb::Local)
            && matches!(arg, CommandArg::String(s) if s == "-")
        {
            // TODO(local): `local -` allows shadowing the current `set` options (i.e., $-), with
            // subsequent updates getting discarded when the current local scope is popped.
            tracing::warn!("not yet implemented: local -");
            return Ok(true);
        }

        let operand = Operand::parse(arg, &context.shell.parser_options());
        let invalid_name = match &operand {
            None => Some(arg.to_string()),
            // `readonly` and `export` take no elements.
            Some(operand)
                if self.verb.implies_attribute()
                    && operand.subscript.is_some()
                    && !matches!(operand.value, Some(ShellValueLiteral::Array(_))) =>
            {
                Some(operand.target_name())
            }
            Some(_) => None,
        };
        let (Some(operand), None) = (operand, &invalid_name) else {
            writeln!(
                context.stderr(),
                "{}: `{}': not a valid identifier",
                context.command_name,
                invalid_name.unwrap_or_default()
            )?;
            return Ok(false);
        };

        let names_builtin = !self.verb.implies_attribute() || self.kind_option(&operand).is_some();
        if self.verb.implies_attribute() && context.shell.options().print_commands_and_arguments {
            self.trace_assignment(context, &operand).await;
        }

        let err = match self.declare(context, operand).await {
            Ok(()) => return Ok(true),
            Err(err) => err,
        };
        // In POSIX mode, a failed operand ends the shell too for a special builtin.
        if err.ends_builtin || (self.verb.implies_attribute() && context.shell.options().posix_mode)
        {
            return Err(err);
        }
        // Like bash, don't always name the builtin.
        if names_builtin && !matches!(err.reason.kind(), ErrorKind::BadArraySubscript(_)) {
            write!(context.stderr(), "{}: ", context.command_name)?;
        }
        writeln!(context.stderr(), "{err}")?;
        Ok(false)
    }

    /// Traces an assignment as if it were a command of its own, as bash does for `readonly` and
    /// `export`, if it's one of text without `-a` or `-A`. (The shell traces lists itself.)
    async fn trace_assignment(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: &Operand,
    ) {
        if let Some(value @ ShellValueLiteral::Scalar(_)) = &operand.value
            && self.kind_option(operand).is_none()
        {
            let op = if operand.append { "+=" } else { "=" };
            let assignment = format!("{}{op}{value}", operand.name);
            context
                .shell
                .trace_command(&context.params, assignment)
                .await;
        }
    }

    /// Declares what an operand says.
    async fn declare(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: Operand,
    ) -> Result<(), DeclareError> {
        let is_list_syntax = matches!(operand.value, Some(ShellValueLiteral::Array(_)));
        let target = self.target(context.shell, &operand);

        if is_list_syntax && operand.subscript.is_some() {
            return Err(DeclareError {
                variable: Some(operand.target_name()),
                reason: ErrorKind::AssigningListToArrayMember.into(),
                ends_builtin: true,
            });
        }
        if let Err(reason) = self.place_variable(context.shell, &operand, target) {
            // Bash still gives the attribute that the builtin is for, but no others.
            if !is_list_syntax
                && self.verb.implies_attribute()
                && let Some(var) = target.variable_mut(context.shell, &operand.name)
            {
                self.apply_export(var);
                self.apply_readonly(var);
            }
            return Err(DeclareError {
                variable: Some(operand.name),
                reason,
                ends_builtin: is_list_syntax,
            });
        }

        if let Some(var) = target.variable_mut(context.shell, &operand.name) {
            self.apply_attributes(var);
            // This comes before the value because `set -a` prevails.
            if !is_list_syntax {
                self.apply_export(var);
            }
        }

        let name = operand.name.clone();
        let assigned = self.assign(context, operand, target).await;

        // As in bash, a list that can't be assigned prevents these, and other values don't.
        if (assigned.is_ok() || !is_list_syntax)
            && let Some(var) = target.variable_mut(context.shell, &name)
        {
            if is_list_syntax {
                self.apply_export(var);
            }
            self.apply_readonly(var);
        }
        assigned
    }

    /// Returns where the variable is that an operand is about.
    fn target(&self, shell: &Shell<impl ShellExtensions>, operand: &Operand) -> Target {
        let is_local = match self.verb {
            DeclareVerb::Declare | DeclareVerb::Local => shell.in_function() && !self.create_global,
            DeclareVerb::Readonly | DeclareVerb::Export => false,
        };
        let (scope, lookup) = if is_local {
            let scope = EnvironmentScope::Local;
            (scope, EnvironmentLookup::OnlyInCurrent(scope))
        } else if self.create_global && operand.subscript.is_none() {
            (EnvironmentScope::Global, EnvironmentLookup::OnlyInGlobal)
        } else {
            (EnvironmentScope::Global, EnvironmentLookup::Anywhere)
        };
        Target { lookup, scope }
    }

    /// Sees to it that the variable exists, with the kind of array asked for, or refuses that. It has
    /// to be in place before anything is assigned, since what's assigned can refer to it.
    fn place_variable(
        &self,
        shell: &mut Shell<impl ShellExtensions>,
        operand: &Operand,
        target: Target,
    ) -> Result<(), Error> {
        let name = operand.name.as_str();
        let is_local = target.scope == EnvironmentScope::Local;
        let kind_option = self.kind_option(operand);
        let needs_array = operand.subscript.is_some()
            || matches!(operand.value, Some(ShellValueLiteral::Array(_)));

        // With `-I`, a new local variable starts as a copy of the variable that's visible (without
        // being a name reference). A readonly one can't be shadowed that way, and neither can a
        // global one without `-I`.
        if is_local && target.variable(shell, name).is_none() {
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
                var.unset_treat_as_nameref();
                if kind_option.is_some() {
                    var.resolve_in_place(shell);
                }
                shell.env_mut().add(name, var, target.scope)?;
            }
        }

        let exports_new_variables = shell.options().export_variables_on_modification;
        let Some(var) = target.variable_mut(shell, name) else {
            // `export -n` has nothing to do then.
            if operand.value.is_none()
                && self.changes.exported == Some(false)
                && self.verb.implies_attribute()
            {
                return Ok(());
            }
            let kind = kind_option.or_else(|| needs_array.then_some(ArrayKind::Indexed));
            let unset_type = kind.map_or(ShellValueUnsetType::Untyped, ShellValueUnsetType::from);
            let mut var = ShellVariable::new(ShellValue::Unset(unset_type));
            // With `set -a`, bash exports a global variable when it's created, even without a value,
            // unless an option or a subscript says that it's an array.
            let declares_array = operand.subscript.is_some()
                || self.changes.indexed_array == Some(true)
                || self.changes.associative_array == Some(true);
            if exports_new_variables && !is_local && !declares_array {
                var.export();
            }
            // As in bash, if the value turns out to be bad, this is an empty array rather than unset.
            if kind.is_some() && matches!(operand.value, Some(ShellValueLiteral::Scalar(_))) {
                var.assign(ShellValueLiteral::Array(ArrayLiteral::new(vec![])), false)?;
            }
            return shell.env_mut().add(name, var, target.scope);
        };

        let existing_kind = var.value().array_kind();
        if var.is_readonly()
            && (operand.value.is_some()
                || needs_array
                || kind_option.is_some()
                || self.changes.indexed_array == Some(false)
                || self.changes.associative_array == Some(false)
                || self.changes.affect_values())
        {
            return Err(ErrorKind::ReadonlyVariable.into());
        }
        let removes_kind = match existing_kind {
            Some(ArrayKind::Indexed) => self.changes.indexed_array == Some(false),
            Some(ArrayKind::Associative) => self.changes.associative_array == Some(false),
            None => false,
        };
        if removes_kind {
            return Err(ErrorKind::RemovingArrayAttribute.into());
        }

        // (Only an option makes a dynamic variable an ordinary array.)
        let is_dynamic = matches!(var.value(), ShellValue::Dynamic { .. });
        let kind = kind_option.or_else(|| {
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

    /// Returns the kind of array that the options ask for.
    fn kind_option(&self, operand: &Operand) -> Option<ArrayKind> {
        // To `readonly` and `export`, these are about the value.
        if self.verb.implies_attribute() && operand.value.is_none() {
            None
        } else if self.changes.indexed_array == Some(true) {
            Some(ArrayKind::Indexed)
        } else if self.changes.associative_array == Some(true) {
            Some(ArrayKind::Associative)
        } else {
            None
        }
    }

    /// Assigns an operand's value to its variable, which is in place. In an operand that the parser
    /// didn't take for an assignment (say, a quoted one), text in parentheses can be a list.
    ///
    /// The operand has been expanded with the rest of the command. As in bash, this expands these
    /// subscripts once more:
    ///
    /// * That of an element (`declare 'a[$i]=x'`), whatever the word looked like. With
    ///   `array_expand_once`, not if the parser took it for an assignment.
    /// * Those in a list that's text, as part of reading it.
    /// * Those in any list for an indexed array, except with `array_expand_once`.
    async fn assign(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: Operand,
        target: Target,
    ) -> Result<(), DeclareError> {
        let kind_option = self.kind_option(&operand);
        let target_name = operand.target_name();
        let Some(value) = operand.value else {
            return Ok(());
        };
        let kind = target
            .variable(context.shell, &operand.name)
            .and_then(|var| var.value().array_kind());

        // Without a kind, it's a dynamic variable.
        let subscript_kind = kind.unwrap_or(ArrayKind::Indexed);
        let expands_once = context.shell.options().array_expand_once;

        let (subscript, value, is_list_syntax) = match value {
            ShellValueLiteral::Array(_) => (None, value, true),
            // For the whole variable, even if there's a subscript.
            ShellValueLiteral::Scalar(text)
                if text.starts_with('(')
                    && text.ends_with(')')
                    && (kind_option.is_some()
                        || (!self.verb.implies_attribute()
                            && operand.subscript.is_none()
                            && kind.is_some())) =>
            {
                let list = context
                    .shell
                    .expand_array_literal(&context.params, &text, subscript_kind)
                    .await?;
                (None, ShellValueLiteral::Array(list), false)
            }
            value => {
                let subscript = match operand.subscript {
                    Some(subscript) if subscript.is_empty() => {
                        let err = ErrorKind::BadArraySubscript(target_name);
                        return Err(DeclareError::of_operand(err.into()));
                    }
                    Some(subscript) if expands_once && operand.is_parsed => Some(subscript),
                    Some(subscript) => {
                        let subscript = context
                            .shell
                            .expand_subscript(&context.params, &subscript, subscript_kind)
                            .await?;
                        // In arithmetic, nothing is 0.
                        if subscript.is_empty() && subscript_kind == ArrayKind::Associative {
                            let err = ErrorKind::BadArraySubscript(target_name);
                            return Err(DeclareError::of_operand(err.into()));
                        }
                        Some(subscript)
                    }
                    // As in bash, text for an array goes to its first element, and that isn't
                    // subject to `set -a`, except with `readonly` and `export`.
                    None => {
                        (!self.verb.implies_attribute() && kind.is_some()).then(|| "0".to_owned())
                    }
                };
                (subscript, value, false)
            }
        };

        let is_quoted_list = matches!(value, ShellValueLiteral::Array(_)) && !is_list_syntax;
        let value = match value {
            ShellValueLiteral::Array(list)
                if subscript_kind == ArrayKind::Indexed && !expands_once =>
            {
                let mut elements = list.into_elements();
                for (subscript, _) in &mut elements {
                    if let Some(subscript) = subscript {
                        *subscript = context
                            .shell
                            .expand_subscript(&context.params, subscript, subscript_kind)
                            .await?;
                    }
                }
                ShellValueLiteral::Array(ArrayLiteral::new(elements))
            }
            value => value,
        };
        let options = AssignmentOptions::builder()
            .append(operand.append)
            .lookup_policy(target.lookup)
            .ignore_allexport(self.verb.implies_attribute() && self.changes.exported == Some(false))
            .build();
        let assigned =
            context
                .shell
                .assign_env_var(&operand.name, subscript.as_deref(), value, options);
        assigned.or_else(|err| match err.kind() {
            // This only cuts such a list short.
            ErrorKind::BadArraySubscript(_) if is_quoted_list => {
                writeln!(context.stderr(), "{err}")?;
                Ok(())
            }
            ErrorKind::EvalError(_) => Err(err.into()),
            _ if is_list_syntax => Err(err.into()),
            _ => Err(DeclareError::of_operand(err)),
        })
    }

    const fn apply_export(&self, var: &mut ShellVariable) {
        match self.changes.exported {
            Some(true) => var.export(),
            Some(false) => var.unexport(),
            None => var,
        };
    }

    fn apply_readonly(&self, var: &mut ShellVariable) {
        // (Taking the attribute away has been refused.)
        if self.changes.readonly == Some(true) {
            var.set_readonly();
        }
    }

    /// Applies the attributes that affect no more than the values that are assigned later.
    fn apply_attributes(&self, var: &mut ShellVariable) {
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
    }
}

/// Why a declaration builtin failed.
#[derive(Debug)]
pub(crate) struct DeclareError {
    /// What an operand names, if the reason doesn't say.
    variable: Option<String>,
    reason: Error,
    /// Whether this ends the builtin, rather than only failing the operand.
    // TODO(errors): bash also abandons the rest of the line.
    ends_builtin: bool,
}

impl DeclareError {
    /// Returns an error that only fails an operand, for a reason that names the variable if needed.
    const fn of_operand(reason: Error) -> Self {
        Self {
            variable: None,
            reason,
            ends_builtin: false,
        }
    }
}

impl std::fmt::Display for DeclareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(variable) = &self.variable {
            write!(f, "{variable}: ")?;
        }
        self.reason.fmt(f)
    }
}

impl std::error::Error for DeclareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.reason)
    }
}

impl<E: Into<Error>> From<E> for DeclareError {
    fn from(err: E) -> Self {
        Self {
            ends_builtin: true,
            ..Self::of_operand(err.into())
        }
    }
}

impl From<&DeclareError> for ExecutionExitCode {
    fn from(err: &DeclareError) -> Self {
        (&err.reason).into()
    }
}

impl brush_core::BuiltinError for DeclareError {
    fn as_io_error(&self) -> Option<&std::io::Error> {
        self.reason.as_io_error()
    }
}
