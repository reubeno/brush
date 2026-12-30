use brush_core::{CommandArg, ExecutionResult, builtins};

use crate::declare::{DeclareError, DeclareOptions, DeclareVerb, LOCAL_DECLARATIONS};

/// Declare variables local to the current function, or display them.
#[derive(winnow_args::Args)]
#[arg(
    usage = "local [OPTIONS] [DECLARATIONS]...",
    plus_options,
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct LocalCommand {
    #[arg(flatten)]
    options: DeclareOptions,

    // N.B. These are skipped by winnow-args, but filled in by `impl_parse_args!`.
    #[arg(skip)]
    declarations: Vec<CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(
    LocalCommand,
    operands = declarations,
    role = LOCAL_DECLARATIONS
);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for LocalCommand {
    type Error = DeclareError;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        self.options
            .request(DeclareVerb::Local, &self.declarations)
            .execute(&self.declarations, context)
            .await
    }
}
