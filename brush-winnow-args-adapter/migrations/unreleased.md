# API migration: 0.1.0 to unreleased

This transition covers required public API migrations for `brush-winnow-args-adapter`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-winnow-args-adapter/MIGRATIONS.md).

The baseline is [published 0.1.0](https://docs.rs/brush-winnow-args-adapter/0.1.0/brush_winnow_args_adapter/).

| Change | Affected consumers |
|---|---|
| [Roles](#builtins-that-take-declarations-give-their-role) | Builtins that use the forms `declarations = …` of `impl_parse_args!` |

### Builtins that take declarations give their role

`impl_parse_args!(Type, declarations = field)` is now
`impl_parse_args!(Type, operands = field, role = role)`.
The role is a `brush_core::builtins::OperandRole`. Its change is described in the
[migration guide of `brush-core`](https://github.com/reubeno/brush/blob/main/brush-core/MIGRATIONS.md).

Before:

```rust,ignore
brush_winnow_args_adapter::impl_parse_args!(DeclareCommand, declarations = declarations);
```

After:

```rust
use brush_core::builtins::OperandRole;
use brush_core::commands::CommandArg;
use brush_core::declarations::Declaration;

#[derive(winnow_args::Args)]
struct DeclareCommand {
    #[arg(short = 'i')]
    integer: bool,
    #[arg(skip)]
    declarations: Vec<CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(
    DeclareCommand,
    operands = declarations,
    role = OperandRole::Declarations(|words| {
        let mut declaration = Declaration::default();
        declaration.changes.integer = words.contains(&"-i").then_some(true);
        declaration
    })
);
```

What the compiler can't show:

- The shell assigns the list in `x=(1 2)` before the builtin runs, with what the role's function
  returns, and `field` gets `x`.

To verify, run the builtin with an option, with `x=1` and with `x=(1 2)`.
