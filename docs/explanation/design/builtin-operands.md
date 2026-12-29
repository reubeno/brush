# How builtins receive their operands

This is about `CommandArg` and `builtins::DeclarationRole` in `brush-core`.

## The problem

The shell expands a command's words before it runs the command, and to most builtins the
resulting text is all there is. For a few, bash also goes by how a word was written:

| Command | What's special |
|---|---|
| `declare x=$v` | The word is expanded as an assignment is: its value isn't split. |
| `declare a=(1 "$v")` | The word is a list, which has no form as text. |
| `unset a[$k]` | The subscript isn't expanded again. In `unset "a[$k]"` it is. |

The last one needs explaining. Both words are expanded to the same text, at the same time,
and `set -x` shows them alike. `unset` then expands the subscript in its operand, so that
`unset 'a[$k]'` works. If the subscript was written without quotes, that would expand the
value of `k`, so there bash leaves it out. The text can't tell which it was.

## The interface

An argument has one of these forms:

* `CommandArg::String`: text.
* `CommandArg::Assignment`: an assignment, with its parts expanded.
* `CommandArg::Element`: a name and a subscript, written as such, with the subscript
  expanded.

All have been expanded, exactly once, and all can be turned into text.

A builtin gets the last two only if it asks for them, with its `DeclarationRole`:

| Role | Gets | Builtins |
|---|---|---|
| `None` | text only | most |
| `Utility` | assignments | `declare`, `export`, `local`, `readonly`, `typeset`; `builtin`, to pass them on |
| `Elements` | elements | `unset` |

## Who decides what

* **The parser** says what a word looks like. It knows no builtins.
* **The interpreter** knows both the words as written and the builtins, so it chooses the
  form. For elements, the command has to name the builtin plainly, as in bash: `unset` or
  `command unset`, but not `"unset"`, `$cmd`, `builtin unset` or `command -p unset`. This
  rule is in one place, `OperandForms` in `interp.rs`.
* **`command`** passes its operands on as they are, and doesn't interpret them.
* **The builtin** decides what a form means. `unset` expands the subscript of a `String`
  once more, unless `array_expand_once` is set, and never that of an `Element`.

## Alternatives

* **Never expand again, or always.** Without a second expansion, `unset 'a[$k]'` doesn't
  work, as it does in bash. With one for all, `unset a[$k]` misses keys such as `$x`,
  and runs a command substitution that's in one.
* **Give builtins unexpanded words.** `unset` doesn't need these: its operands are expanded
  before redirections apply, and are split and globbed like any others. Each builtin would
  have to do that itself, in the right order.
* **`Element` for every command.** Then there's no role to declare, but any builtin that
  looks for `CommandArg::String` could miss `a[1]`, every command pays for the check, and
  `builtin` has to undo it.
* **Ask how an argument was written**, through a method of `Invocation`. That's a second
  description of the same argument, which has to be kept in step when arguments are
  passed on, as `command` does.

## Limits

The interpreter knows `command` by its name, since it's the only builtin that's looked
through. Elements are for operands that name something. A builtin that treats quoted and
unquoted text alike, as `read`, `printf -v` and `test -v` do, has no use for them.

`DeclarationRole` was named for the declaration utilities. `Elements` fits in as another
way to name a variable, although `unset` declares nothing. If a third form is added, a
broader name would be better, such as `OperandForm`.
