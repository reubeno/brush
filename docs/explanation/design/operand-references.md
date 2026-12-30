# How operands name variables

This is about `CommandArg`, `builtins::OperandRole` and the modules `references`, `declarations`
and `lists` in `brush-core`.

## The problem

Many commands take the name of a variable or of an array's element: `unset 'a[$i]'`,
`read a[1]`, `printf -v`, `test -v`, `declare m[$k]=v`, and `${!r}`. In bash, what the
subscript means doesn't only depend on the text:

* The shell has expanded the operand like any other word, and the command expands the
  subscript *again*, so that `unset 'a[$i]'` works.
* That could expand the value of `k` in `unset m[$k]`. So bash goes by how the word was
  written, but each command does so in its own way, and the option `assoc_expand_once`
  changes it.
* `declare a=(1 "$v")` has a list, which has no form as text. Bash assigns it while it
  expands the words of the command, so that `declare a=(1 2) b=${a[1]}` works.
* The subscript is a key or arithmetic, depending on the variable.

If each command decides this for itself, they drift apart, and text that's final gets
expanded once more.

## The interface

A reference takes these forms on its way to the variable:

| Form | What's known |
|---|---|
| `CommandArg` | text, and `WrittenAs`: whether its word looked like text, a reference or an assignment |
| `Reference` | a name, and maybe a `Subscript`: `Source` if it's still to be expanded, or `Final` |
| `Key` | an index or a text. That's final. |

* `Reference::read` turns the first into the second. The rules by which a command does that are
  a `ReferenceSyntax`. They're all in one table, `ReferenceSyntax::split_subscript`.
* `Reference::resolve` turns the second into the third. It expands and evaluates, so it needs
  the shell and is asynchronous.
* `Shell::assign_env_var`, `Shell::unset_env_element` and `ShellValue::get_at` take only keys.
  They expand nothing, and can't be given text that still has to be.

A builtin states what its operands are, with its `OperandRole`:

| Role | The shell | Builtins |
|---|---|---|
| `Plain` | passes on text | most |
| `References` | marks words like `a[$i]` | `unset`, `read`, `printf` |
| `Declarations(scope)` | marks assignments, doesn't split them, and assigns lists | `declare`, `export`, `local`, `readonly`, `typeset` |

## Lists in declarations

In `declare -i a=(1 2) b=$a`, the shell assigns the list by itself, and `declare` gets
`-i a b=1`. For that, the shell reads the options that are written before the list. It
doesn't ask the builtin, because in bash these mean the same for all of these commands, even
where the builtin then refuses them: `export -i a=(1+1)` evaluates the value. The one thing
that differs is where the variable is, so that's part of the role, as a `DeclarationScope`.

A `Declaration` says what to do with a variable (its scope, and the attributes to change).
Both the shell and the builtin use it, so that `a=(1 2)` and `a='(1 2)'` follow the same rules.

`lists` reads a list's elements, whether it's written in a script or given as text. It's the
only place that looks for their keys. The parser only finds the words.

## Who decides what

* **The parser** says what a word looks like, and where a subscript ends
  (`word::split_subscript`). It knows no builtins and no variables.
* **The interpreter** chooses the marks, and runs the step for a list. The command has to name
  the builtin plainly: `declare` but not `"declare"`. `OperandWords` in `interp.rs` has this
  rule.
* **`Reference`** decides whether a subscript is expanded again.
* **The builtin** decides what to do with the variable, and words its errors.
* **The variable** decides how a value is stored. It evaluates no subscripts.

## Differences from bash

`declare a=([$k]=x)` is written down as text and read again by bash, with one character of the
key left without quotes if there's a `]` in it. That character can open a quote and so have a
command in the key run, even with `assoc_expand_once`. In brush it's text. This only changes
results that are garbage anyway.

## Alternatives

* **Run the builtin a second time, on just the list.** The builtin then has to know that it's
  such a run: it mustn't complain about its options, print anything, or fail where bash
  goes on. Hooks see a command that isn't there. Any builtin that takes declarations would
  have to get this right.
* **Pass the list to the builtin**, as a form of `CommandArg`. The words after it are expanded
  before it's assigned, which is the wrong order, and a builtin that only passes its operands
  on has to handle it.
* **Have `CommandArg` hold the parts**, such as the name and the subscript. Commands
  disagree on where the subscript ends, so the parts would be right for only some of them.
* **Turn off the second expansion.** Then `unset 'a[$i]'` doesn't work. There's the option
  for those who want that.

## Limits

* Subscripts within arithmetic, as in `$((m[$k]))`, are evaluated by the arithmetic evaluator,
  which can't expand anything.
* After some errors, bash gives up the rest of the line, and brush doesn't yet.
