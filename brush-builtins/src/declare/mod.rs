mod display;

use std::io::Write;

use brush_core::{
    CommandArg, Error, ErrorKind, ExecutionContext, ExecutionExitCode, ExecutionResult,
    ShellExtensions,
    declarations::{AttributeChanges, Declaration, DeclarationScope, DeclaredValue},
    env::AssignmentOptions,
    escape, lists,
    references::{Reference, ReferenceSyntax},
    variables::{Key, ShellValueLiteral, ShellVariable},
};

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
brush_winnow_args_adapter::impl_parse_args!(
    DeclareCommand,
    declarations = declarations,
    scope = Local
);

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
            print: self.print,
            declaration: Declaration {
                scope: if self.create_global {
                    DeclarationScope::Global
                } else {
                    DeclarationScope::Local
                },
                inherit: !self.locals_inherit_from_prev_scope.is_empty(),
                changes: AttributeChanges {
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
    pub(crate) print: bool,
    /// What's asked of variables, including the attribute that the builtin gives itself. In a
    /// listing, the attributes to give select what's listed.
    pub(crate) declaration: Declaration,
}

impl Request {
    /// Returns a request for what the builtin does without options.
    pub(crate) fn new(verb: DeclareVerb) -> Self {
        Self {
            verb,
            functions: false,
            function_names_only: false,
            print: false,
            declaration: Declaration {
                scope: if verb.implies_attribute() {
                    DeclarationScope::Visible
                } else {
                    DeclarationScope::Local
                },
                inherit: false,
                changes: AttributeChanges {
                    readonly: matches!(verb, DeclareVerb::Readonly).then_some(true),
                    exported: matches!(verb, DeclareVerb::Export).then_some(true),
                    ..AttributeChanges::default()
                },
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
            && self.declaration.changes.indexed_array == Some(true)
            && self.declaration.changes.associative_array == Some(true)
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

        let AttributeChanges {
            readonly,
            traced,
            exported,
            ..
        } = self.declaration.changes;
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
        if matches!(self.verb, DeclareVerb::Local) && arg.text() == "-" {
            // TODO(local): `local -` allows shadowing the current `set` options (i.e., $-), with
            // subsequent updates getting discarded when the current local scope is popped.
            tracing::warn!("not yet implemented: local -");
            return Ok(true);
        }

        let operand = match self.read_operand(context, arg) {
            Ok(operand) => operand,
            Err(name) => {
                writeln!(
                    context.stderr(),
                    "{}: `{name}': not a valid identifier",
                    context.command_name,
                )?;
                return Ok(false);
            }
        };

        let is_plain = self.verb.implies_attribute() && operand.declaration.kind().is_none();
        if is_plain
            && let Some(value) = operand.value
            && context.shell.options().print_commands_and_arguments
        {
            // It's traced as if it were a command of its own, as bash does.
            let value = escape::quote_if_needed(value, escape::QuoteMode::SingleQuote);
            let op = if operand.append { "+=" } else { "=" };
            let trace = format!("{}{op}{value}", operand.reference);
            context.shell.trace_command(&context.params, trace).await;
        }

        let err = match self.declare(context, &operand).await {
            Ok(()) => return Ok(true),
            Err(err) => err,
        };
        // In POSIX mode, a failed operand ends the shell too for a special builtin.
        if err.ends_builtin || (self.verb.implies_attribute() && context.shell.options().posix_mode)
        {
            return Err(err);
        }
        // Like bash, don't always name the builtin.
        if !is_plain && !matches!(err.reason.kind(), ErrorKind::BadArraySubscript(_)) {
            write!(context.stderr(), "{}: ", context.command_name)?;
        }
        writeln!(context.stderr(), "{err}")?;
        Ok(false)
    }

    /// Reads an operand. If there's no valid name, returns what there is instead.
    fn read_operand<'a>(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
        arg: &'a CommandArg,
    ) -> Result<Operand<'a>, String> {
        let text = || arg.to_string();
        let (reference, rest) =
            Reference::read_prefix(context.shell, arg, ReferenceSyntax::Declare)
                .map_err(|_| text())?;
        let (append, value) = match (rest.strip_prefix("+="), rest.strip_prefix('=')) {
            (Some(value), _) => (true, Some(value)),
            (_, Some(value)) => (false, Some(value)),
            _ if rest.is_empty() => (false, None),
            _ => return Err(text()),
        };
        // An empty subscript is another error if there's a value.
        let is_empty = |reference: &Reference| {
            let subscript = reference.subscript.as_ref();
            subscript.is_some_and(|subscript| subscript.text().is_empty())
        };
        if value.is_none() && is_empty(&reference) {
            return Err(text());
        }
        // `readonly` and `export` take no elements.
        if self.verb.implies_attribute() && reference.subscript.is_some() {
            return Err(reference.to_string());
        }

        let mut declaration = self.declaration;
        // To `readonly` and `export`, these are about the value, and only one of them counts.
        if self.verb.implies_attribute() {
            let changes = &mut declaration.changes;
            if value.is_none() {
                changes.indexed_array = None;
            }
            if value.is_none() || changes.indexed_array.is_some() {
                changes.associative_array = None;
            }
        }
        Ok(Operand {
            declaration,
            reference,
            append,
            value,
        })
    }

    /// Declares what an operand says.
    async fn declare(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: &Operand<'_>,
    ) -> Result<(), DeclareError> {
        let Operand {
            declaration,
            reference,
            value,
            ..
        } = operand;
        let name = reference.name.as_str();
        let is_element = reference.subscript.is_some();
        let target = declaration.target(context.shell, is_element);

        // `export -n` has nothing to do for a variable that doesn't exist.
        if self.verb.implies_attribute()
            && declaration.changes.exported == Some(false)
            && value.is_none()
            && target.variable(context.shell, name).is_none()
        {
            return Ok(());
        }

        let form = match value {
            Some(_) => DeclaredValue::Text,
            None => DeclaredValue::None,
        };
        if let Err(reason) = declaration.place(context.shell, name, is_element, form) {
            // Bash still gives the attribute that the builtin is for, but no others.
            if self.verb.implies_attribute()
                && let Some(var) = target.variable_mut(context.shell, name)
            {
                self.apply_export(var);
                self.apply_readonly(var);
            }
            return Err(DeclareError {
                variable: Some(name.to_owned()),
                reason,
                ends_builtin: false,
            });
        }

        if let Some(var) = target.variable_mut(context.shell, name) {
            declaration.changes.apply_to_values(var);
            // This comes before the value because `set -a` prevails.
            self.apply_export(var);
            // As in bash, an element that's declared readonly doesn't get its value.
            if is_element {
                self.apply_readonly(var);
            }
        }

        let assigned = match value {
            Some(value) => self.assign(context, operand, value).await,
            None => Ok(()),
        };
        // As in bash, a value that can't be assigned doesn't prevent this.
        if let Some(var) = target.variable_mut(context.shell, name) {
            self.apply_readonly(var);
        }
        match assigned {
            Err(err)
                if is_element
                    && declaration.changes.readonly == Some(true)
                    && matches!(err.reason.kind(), ErrorKind::ReadonlyVariable) =>
            {
                // As in bash, this is no failure.
                writeln!(context.stderr(), "{err}")?;
                Ok(())
            }
            assigned => assigned,
        }
    }

    /// Assigns an operand's value to its variable, which is in place. Text in parentheses can be a
    /// list.
    async fn assign(
        &self,
        context: &mut ExecutionContext<'_, impl ShellExtensions>,
        operand: &Operand<'_>,
        value: &str,
    ) -> Result<(), DeclareError> {
        let Operand {
            declaration,
            reference,
            ..
        } = operand;
        let ExecutionContext { shell, params, .. } = context;
        let name = reference.name.as_str();
        let is_element = reference.subscript.is_some();
        let target = declaration.target(shell, is_element);
        let options = AssignmentOptions::builder()
            .append(operand.append)
            .lookup_policy(target.lookup)
            .ignore_allexport(
                self.verb.implies_attribute() && declaration.changes.exported == Some(false),
            )
            .build();

        let var = target.variable(shell, name);
        let is_array = var.is_some_and(|var| var.value().array_kind().is_some());
        let takes_list = declaration.kind().is_some()
            || (!self.verb.implies_attribute() && !is_element && is_array);
        if takes_list && value.len() > 1 && value.starts_with('(') && value.ends_with(')') {
            // It's for the whole variable, even if there's a subscript.
            return Ok(lists::assign_text(shell, params, name, value, options).await?);
        }

        let key = match reference.resolve(shell, params, target.lookup).await {
            // As in bash, text for an array goes to its first element, and that isn't subject to
            // `set -a`, except with `readonly` and `export`.
            Ok(None) if is_array && !self.verb.implies_attribute() => Some(Key::Index(0)),
            Ok(key) => key,
            Err(err) => return Err(DeclareError::of_operand(err)),
        };
        let value = ShellValueLiteral::Scalar(value.to_owned());
        shell
            .assign_env_var(name, key, value, options)
            .map_err(DeclareError::of_operand)
    }

    const fn apply_export(&self, var: &mut ShellVariable) {
        match self.declaration.changes.exported {
            Some(true) => var.export(),
            Some(false) => var.unexport(),
            None => var,
        };
    }

    fn apply_readonly(&self, var: &mut ShellVariable) {
        // (Taking the attribute away has been refused.)
        if self.declaration.changes.readonly == Some(true) {
            var.set_readonly();
        }
    }
}

/// What an operand declares.
struct Operand<'a> {
    /// What's asked of the variable.
    declaration: Declaration,
    /// The variable or element.
    reference: Reference,
    /// Whether the value is appended.
    append: bool,
    value: Option<&'a str>,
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
    /// Returns an error of an operand, for a reason that names the variable if needed. As in bash, it
    /// only ends the builtin if it's one of arithmetic.
    fn of_operand(reason: Error) -> Self {
        Self {
            variable: None,
            ends_builtin: matches!(reason.kind(), ErrorKind::EvalError(_)),
            reason,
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
