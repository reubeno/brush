# API migration: 0.6.0 to unreleased

This transition covers required public API migrations for `brush-core`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-core/MIGRATIONS.md).

The baseline is [published 0.6.0](https://docs.rs/brush-core/0.6.0/brush_core/).

| Change | Affected consumers |
|---|---|
| [Assignments](#variables-are-assigned-through-the-shell) | Builtins and embedders that assign to variables or to elements of arrays |
| [Array conversions](#one-function-makes-a-variable-an-array) | Builtins and embedders that turn variables into arrays |
| [Failed assignments](#failed-assignments-in-arithmetic-say-why) | Consumers that match on arithmetic errors, or compare the text of errors |
| [Functions](#functions-can-be-readonly) | Embedders that define or remove functions |
| [Arguments](#arguments-can-be-elements-of-arrays) | Code that matches on `CommandArg` |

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

There's no updater, and a new variable is always global. To create one in another
scope, or to change its attributes, use the same lookup policy throughout:

```rust
use brush_core::env::{AssignmentOptions, EnvironmentLookup, EnvironmentScope};
use brush_core::variables::{
    ShellValue, ShellValueLiteral, ShellValueUnsetType, ShellVariable,
};

# fn assign(shell: &mut brush_core::Shell, text: String) -> Result<(), brush_core::Error> {
let lookup_policy = EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local);
let env = shell.env_mut();
if env.get_mut_using_policy("v", lookup_policy).is_none() {
    let unset = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
    env.add("v", unset, EnvironmentScope::Local)?;
}
shell.assign_env_var(
    "v",
    None,
    ShellValueLiteral::Scalar(text),
    AssignmentOptions::builder()
        .lookup_policy(lookup_policy)
        .build(),
)?;
if let Some(var) = shell.env_mut().get_mut_using_policy("v", lookup_policy) {
    var.export();
}
# Ok(())
# }
```

What the compiler can't show:

- Unless the variable is an associative array, a subscript, also one in a list, is
  evaluated as arithmetic:
  - Text that wasn't a number used to count as 0. Now it can be an expression, which
    can fail, and can assign to variables (`n=5`).
  - A leading 0 means octal: `010` is index 8 and no longer 10, and `08` is an error.
  - A negative index is an error if there's no such array. It used to count as 0.
- `ShellEnvironment::add` replaces a variable that's already in that scope, so look for
  it first, as above. If the assignment then fails, the unset variable stays.
- `ShellEnvironment::get_mut` returns the innermost variable, which may not be the one
  that a lookup policy finds.
- If the lookup policy doesn't look in the global scope and finds no variable, the
  assignment is an error.
- Text assigned to a variable marks it exported if `set -a` is on. To prevent that,
  build the options with `AssignmentOptions::builder().ignore_allexport(true)`.
- Assigning to an element of a dynamic variable (e.g. `GROUPS`) succeeds without storing
  anything. It used to be an error.
- `assign_env_var` needs a `Shell`. With only a `ShellEnvironment`, find the variable with
  `get_mut_using_policy`, or add it, and use `ShellVariable::assign` or
  `ShellVariable::assign_at_index`. These don't evaluate subscripts.
- With the `serde` feature, a serialized `ShellEnvironment` no longer has the field
  `export_variables_on_modification`. Formats that name their fields can still load
  the old form, but 0.6.0 can't load the new one; other formats can do neither.

To verify, assign to a variable with and without `set -a`, to one that a variable in
an inner scope hides, and to an element of an existing array, of a variable that
doesn't exist yet, and of an associative array.

### One function makes a variable an array

`convert_to_indexed_array` and `convert_to_associative_array` of
`brush_core::ShellVariable` are replaced by `convert_to_array_kind`, which takes
a `brush_core::variables::ArrayKind`.
[How a variable becomes an array](https://github.com/reubeno/brush/blob/main/docs/explanation/design/array-conversion.md)
explains the design.

Before:

```rust,ignore
var.convert_to_indexed_array()?;
var.convert_to_associative_array()?;
```

After:

```rust
use brush_core::variables::ArrayKind;

# fn convert(var: &mut brush_core::ShellVariable) -> Result<(), brush_core::Error> {
var.convert_to_array_kind(ArrayKind::Associative)?;
# Ok(())
# }
```

What the compiler can't show, compared with 0.6.0:

- A variable that's unset stays unset, and only its type changes. It used to get an
  empty element 0.
- A readonly variable is refused, even if it's an array of that kind already.
- An unset array of the other kind is refused, as one that's set is.

To find out what kind of array a value is, use `ShellValue::array_kind`.

To verify, convert an unset variable, text, a readonly variable, and an array of the
other kind.

### Failed assignments in arithmetic say why

`brush_core::arithmetic::EvalError::FailedToUpdateEnvironment` now carries the
error from the assignment.

Before:

```rust,ignore
matches!(err, EvalError::FailedToUpdateEnvironment)
```

After:

```rust
use brush_core::arithmetic::EvalError;

# fn is_failed_assignment(err: &EvalError) -> bool {
matches!(err, EvalError::FailedToUpdateEnvironment(_))
# }
```

What the compiler can't show: an error from assigning to a variable now names the
variable when it's displayed, as in `r: readonly variable`. The messages of
`ErrorKind::ReadonlyVariable`, `ErrorKind::ConvertingAssociativeArrayToIndexedArray`
and `ErrorKind::ConvertingIndexedArrayToAssociativeArray` changed too. Match on
`Error::kind` rather than on the text.

To verify, assign to a readonly variable in arithmetic.

### Functions can be readonly

`Shell::define_func` and `Shell::undefine_func` now return a `Result`, which is
`ErrorKind::ReadonlyFunction` if the function is readonly.
[Readonly and traced functions](https://github.com/reubeno/brush/blob/main/docs/explanation/design/function-attributes.md)
explains the design.

Before:

```rust,ignore
shell.define_func(name, definition, &source_info);
let removed: bool = shell.undefine_func(name);
```

After:

```rust,ignore
shell.define_func(name, definition, &source_info)?;
let removed: bool = shell.undefine_func(name)?;
```

`Shell::define_func_from_str` returns that error too. `Shell::funcs_mut` still gives access
to the functions without a check, so code that uses it has to look at
`Registration::is_readonly` itself.

To verify, mark a function readonly, and then define it again and remove it.

### Arguments can be elements of arrays

`brush_core::CommandArg` has a new variant, `Element`, for an operand that was written
as an element of an array, such as `a[$i]`. Only a builtin whose `DECLARATION_ROLE` is
the new `DeclarationRole::Elements` gets one, so what other builtins receive hasn't
changed. Code that matches on `CommandArg` exhaustively needs another arm.
[How builtins receive their operands](https://github.com/reubeno/brush/blob/main/docs/explanation/design/builtin-operands.md)
explains the design.

Before:

```rust,ignore
match arg {
    CommandArg::String(text) => text,
    CommandArg::Assignment(assignment) => assignment.to_string(),
}
```

After, if the difference doesn't matter:

```rust
use brush_core::CommandArg;

# fn text(arg: CommandArg) -> String {
match arg {
    CommandArg::Assignment(assignment) => assignment.to_string(),
    CommandArg::String(_) | CommandArg::Element { .. } => arg.into(),
}
# }
```

To verify, build the crate. For a builtin that takes the new role, run it with `a[1]` and
with `"a[1]"` as an operand.
