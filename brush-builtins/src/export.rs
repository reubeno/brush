use brush_core::{CommandArg, ExecutionResult, builtins};

use crate::declare::{DeclareError, DeclareVerb, Request, VISIBLE_DECLARATIONS};

/// Add or update exported shell variables.
#[derive(winnow_args::Args)]
#[arg(
    usage = "export [OPTIONS] [DECLARATIONS]...",
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct ExportCommand {
    /// Use indexed arrays for assignments, and display only those.
    #[arg(short = 'a')]
    make_indexed_array: bool,

    /// Use associative arrays for assignments, and display only those.
    #[arg(short = 'A')]
    make_associative_array: bool,

    /// Names are treated as function names.
    #[arg(short = 'f')]
    names_are_functions: bool,

    /// Un-export the names.
    #[arg(short = 'n')]
    unexport: bool,

    /// Display all exported names.
    #[arg(short = 'p')]
    print: bool,

    // N.B. These are skipped by winnow-args, but filled in by `impl_parse_args!`.
    #[arg(skip)]
    declarations: Vec<CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(
    ExportCommand,
    operands = declarations,
    role = VISIBLE_DECLARATIONS
);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for ExportCommand {
    type Error = DeclareError;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let mut request = Request::new(DeclareVerb::Export);
        request.functions = self.names_are_functions;
        request.print = self.print;
        request.declaration.changes.indexed_array = self.make_indexed_array.then_some(true);
        request.declaration.changes.associative_array = self.make_associative_array.then_some(true);
        if self.unexport {
            request.declaration.changes.exported = Some(false);
        }
        request.execute(&self.declarations, context).await
    }
}
