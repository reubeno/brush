# How a variable becomes an array

This is about `ShellVariable::convert_to_array_kind` and `variables::ArrayKind` in
`brush-core`.

## The problem

`declare -a v`, `declare -A v` and `v[1]=x` all make an array of a variable that may exist
already. What happens to it depends on what it is, and in bash the rules are the same for
both kinds of array:

| The variable | Becomes |
|---|---|
| is unset | an unset array: `declare -p` shows no value |
| is text | an array whose element 0 is that text |
| is an array of that kind | what it was |
| is an array of the other kind | an error |
| is readonly | an error |

There were two functions, one for each kind, and their rules had drifted apart.

## The interface

One function takes the kind, as an `ArrayKind`: `Indexed` or `Associative`. The same type
says how a subscript is read, as arithmetic or as a key, in `Shell::expand_subscript` and
`Shell::expand_array_literal`. `ShellValue::array_kind` tells which kind a value is, set or
not, and is `None` for one that's no array.

## Who decides what

* **The variable** knows the rules in the table. It evaluates nothing, and refuses only what
  no caller may do.
* **The caller** decides whether to convert, and to which kind. `declare` goes by its
  options, and then by what the variable is. It also has the rules that depend on more than
  the variable, such as that the text of a local one is dropped.
* **`Shell::assign_env_var`** gives subscripts their meaning, once the variable is what it
  should be.

## Alternatives

* **Keep two functions.** Each caller that has a kind would have to choose between them, and
  each rule would be written twice.
* **A `bool`**, as in `convert_to_array(true)`. It can't be read where it's called.
* **`ShellValueUnsetType`**, which exists already. It has a third case, for variables that
  aren't arrays, which would have to be refused at run time.
* **Convert as part of an assignment.** `declare -a v` assigns nothing.
