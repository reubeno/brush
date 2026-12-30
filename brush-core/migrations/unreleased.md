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
| [Arguments](#arguments-are-text-that-knows-how-it-was-written) | Builtins that take `CommandArg`s |
| [Roles](#a-role-says-what-a-builtins-operands-are) | Implementors of `ParseArgs` with a `DECLARATION_ROLE`, and embedders that look at one |
| [Keys](#elements-of-arrays-have-keys) | Consumers that read, assign or unset elements of arrays by text |
| [Names](#operands-that-name-variables-are-references) | Builtins that use `assign_to_named_parameter` |
| [`test`](#test-expressions-are-evaluated-asynchronously) | Callers of `tests::eval_expr` |
| [Option](#array_expand_once-and-assoc_expand_once-are-one-option) | Consumers of `RuntimeOptions::assoc_expand_once` |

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
use brush_core::variables::{Key, ShellValueLiteral};

# fn assign(
#     shell: &mut brush_core::Shell,
#     text: String,
#     index: u64,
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
    Some(Key::Index(index)),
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

- An element is given by its key, which nothing evaluates, and no longer by text. To get one from a
  subscript, see [Keys](#elements-of-arrays-have-keys).
- A value for an integer variable is evaluated as arithmetic, which can fail, and can assign to
  variables (`n=5`). Text that wasn't a number used to count as 0.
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
  `ShellVariable::assign_at_key`. These don't evaluate the values of integers.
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
error from the assignment. `EvalError` also has a new variant, `InSubscript`, which wraps an
error in the subscript of an array, so an exhaustive `match` needs an arm for it.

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

An error in `a[1/0]` is now `InSubscript(DivideByZero)` rather than `DivideByZero`. It's displayed
the same.

To verify, assign to a readonly variable in arithmetic, and divide by zero in a subscript.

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

### Arguments are text that knows how it was written

`brush_core::CommandArg` is a struct now. `text()` is what it holds, and `written()` says
whether its word looked like text, an assignment or a reference to an element of an array.
[How operands name variables](https://github.com/reubeno/brush/blob/main/docs/explanation/design/operand-references.md)
explains the design.

Before:

```rust,ignore
match arg {
    CommandArg::String(text) => text,
    CommandArg::Assignment(assignment) => assignment.to_string(),
}
let arg = CommandArg::String(text);
```

After:

```rust
use brush_core::{CommandArg, commands::WrittenAs};

# fn text(arg: &CommandArg) -> &str {
arg.text()
# }
# fn new(text: String) -> CommandArg {
let arg = CommandArg::from(text);
# arg
# }
let assignment = CommandArg::new("x=1", WrittenAs::Assignment);
```

What the compiler can't show:

- An assignment isn't parsed any more. A builtin that took its parts from
  `CommandArg::Assignment` has to split `text()`, with `Reference::read_prefix` if there can be a
  subscript.
- A list is never an argument. See the next change.

To verify, run a builtin that prints its arguments with `x=1`, `"x=1"` and `a[1]`.

### A role says what a builtin's operands are

`ParseArgs::DECLARATION_ROLE` is now `OPERAND_ROLE`, `brush_core::builtins::DeclarationRole` is
`OperandRole`, and `Registration::declaration_role` is `operand_role`.

| 0.6.0 | Now |
|---|---|
| `DeclarationRole::None` | `OperandRole::Plain` |
| `DeclarationRole::Utility` | `OperandRole::Declarations(read)` |

`read` is a `brush_core::declarations::ReadDeclaration`: a function that's given the words between
the command's name and a list, and tells what they ask of the list's variable.

Before:

```rust,ignore
const DECLARATION_ROLE: DeclarationRole = DeclarationRole::Utility;
```

After:

```rust
use brush_core::builtins::OperandRole;
use brush_core::declarations::Declaration;

const OPERAND_ROLE: OperandRole = OperandRole::Declarations(|words| {
    let mut declaration = Declaration::default();
    if words.contains(&"-A") {
        declaration.changes.associative_array = Some(true);
    }
    declaration
});
```

What the compiler can't show:

- The shell assigns the list in `x=(a b)` before the builtin runs, and passes `x`. It does so
  even if the builtin then refuses its arguments. The scope and the attributes are those that
  `read` returned; the builtin still has to give the variable any others.
- `OperandRole` can't be compared with `==`. Use `matches!`.
- With the new role `OperandRole::References`, words such as `a[$i]` arrive marked as references,
  and are neither split nor matched with files.

To verify, run the builtin with `x=1`, with `x=(a b)`, and with an option that changes how a list is
read.

### Elements of arrays have keys

An element is now found by a `brush_core::variables::Key`, which is an `Index` or a `Text`, and
not by text. Nothing evaluates a key.

| Affected | Now |
|---|---|
| `ShellVariable::assign_at_index(text, …)` | `assign_at_key(key, …)` |
| `ShellVariable::unset_index(text)` | `unset_key(&key)` |
| `ShellEnvironment::unset_index(name, text)` | `Shell::unset_env_element(name, &key)`, or `ShellVariable::unset_key` |
| `ShellValue::get_at(text, shell)` | `get_at(&key, shell)`, which can't fail |
| `ShellValue::to_assignable_str(Option<&str>, …)` | `to_assignable_str(Option<&Key>, …)` |
| `ArrayLiteral::new(Vec<(Option<String>, String)>)` | `ArrayLiteral::new(Vec<(Option<Key>, String)>)` |
| `ShellValue::indexed_array_from_literals(literals)` | the same, but it returns a `Result` |

Before:

```rust,ignore
let value = var.value().get_at("1", shell)?;
```

After:

```rust
use std::borrow::Cow;

use brush_core::variables::Key;

# fn get<'a>(
#     shell: &'a brush_core::Shell,
#     var: &'a brush_core::ShellVariable,
# ) -> Option<Cow<'a, str>> {
let value = var.value().get_at(&Key::Index(1), shell);
# value
# }
```

What the compiler can't show:

- To get a key from a subscript that a user gave, read a `Reference` as below. A number in a
  string isn't an index: `Key::Text("1".into())` isn't found in an indexed array.
- `indexed_array_from_literals` fails for a `Key::Text`, and if an element would have to follow the
  largest index.

To verify, read, assign and unset an element of an indexed and of an associative array.

### Operands that name variables are references

`brush_core::expansion::assign_to_named_parameter` is removed. Read a
`brush_core::references::Reference` from the operand, and assign to that.

Before:

```rust,ignore
expansion::assign_to_named_parameter(shell, &params, &name, value).await?;
```

After:

```rust
use brush_core::references::{Reference, ReferenceSyntax};

# async fn assign(
#     shell: &mut brush_core::Shell,
#     params: &brush_core::ExecutionParameters,
#     operand: &brush_core::CommandArg,
#     value: String,
# ) -> Result<bool, brush_core::Error> {
let Ok(reference) = Reference::read(shell, operand, ReferenceSyntax::ASSIGN) else {
    return Ok(false); // It isn't a name or an element.
};
reference.assign(shell, params, value, false).await?;
# Ok(true)
# }
```

What the compiler can't show:

- Pass on the `CommandArg` that the builtin got, with the role `OperandRole::References`. One made
  of its text has lost how it was written, so its subscript may be expanded once more.
- Positional and special parameters aren't names.

To verify, assign to `x`, to `a[1]`, to `m[$k]` with a `k` that holds a `$`, and to `1x`.

### `test` expressions are evaluated asynchronously

`brush_core::tests::eval_expr` is asynchronous now, since `-v` expands the subscript of an element.
Add `.await`.

To verify, evaluate `-v 'a[$i]'`.

### `array_expand_once` and `assoc_expand_once` are one option

`brush_core::options::RuntimeOptions::assoc_expand_once` is removed, since `shopt` takes it as
another name for `array_expand_once`. Use that field.

To verify, set the option by either name, and look at `RuntimeOptions::array_expand_once`.
