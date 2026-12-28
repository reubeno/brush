# API migration: 0.6.0 to unreleased

This transition covers required public API migrations for `brush-core`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-core/MIGRATIONS.md).

The baseline is [published 0.6.0](https://docs.rs/brush-core/0.6.0/brush_core/).

| Change | Affected consumers |
|---|---|
| [Assignments](#variables-are-assigned-through-the-shell) | Builtins and embedders that assign to variables or to elements of arrays |

### Variables are assigned through the shell

`update_or_add` and `update_or_add_array_element` of
`brush_core::env::ShellEnvironment` are removed. Use
`brush_core::Shell::assign_env_var`, which assigns to a variable or to one of its
elements as an assignment in a script does.

Before:

```rust,ignore
shell.env_mut().update_or_add(
    "v",
    ShellValueLiteral::Scalar(text),
    |_| Ok(()),
    EnvironmentLookup::Anywhere,
    EnvironmentScope::Global,
)?;
shell.env_mut().update_or_add_array_element(
    "a",
    index.to_string(),
    value,
    |_| Ok(()),
    EnvironmentLookup::Anywhere,
    EnvironmentScope::Global,
)?;
```

After:

```rust
use brush_core::env::AssignmentOptions;
use brush_core::variables::ShellValueLiteral;

# fn assign(
#     shell: &mut brush_core::Shell,
#     text: String,
#     index: i64,
#     value: String,
# ) -> Result<(), brush_core::Error> {
shell.assign_env_var(
    "v",
    None,
    ShellValueLiteral::Scalar(text),
    AssignmentOptions::default(),
)?;
shell.assign_env_var(
    "a",
    Some(&index.to_string()),
    ShellValueLiteral::Scalar(value),
    AssignmentOptions::default(),
)?;
# Ok(())
# }
```

What the compiler can't show:

- Unless the variable is an associative array, a subscript, also one in a list, is
  evaluated as arithmetic. Text that wasn't a number used to count as 0; now it can
  be an expression, and can fail.
- Text assigned to a variable marks it exported if `set -a` is on. To prevent that,
  build the options with `AssignmentOptions::builder().ignore_allexport(true)`.
- To look for the variable elsewhere than in every scope, build the options with
  `AssignmentOptions::builder().lookup_policy(...)`. A variable that doesn't exist
  yet is always created globally. For another scope, add it first with
  `ShellEnvironment::add`.
- There's no updater. To change the variable's attributes, get it with
  `ShellEnvironment::get_mut` after the assignment.

To verify, assign to a variable with and without `set -a`, and to an element of
an existing array, of a variable that doesn't exist yet, and of an associative
array.
