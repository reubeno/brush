# Readonly and traced functions

This is about `functions::Registration` and `Shell::define_func` and `Shell::undefine_func` in
`brush-core`.

## The problem

Like variables, functions have attributes: exported, readonly (`readonly -f`) and traced
(`declare -ft`). A readonly function can't be defined again or removed, by a script or by a
builtin, so what defines and removes functions has to be able to fail.

## The interface

A `Registration` holds a function's definition and its attributes, with a method to set and
to read each. None takes readonly away, since nothing in bash does.

`Shell::define_func` and `Shell::undefine_func` return a `Result`. The error is
`ErrorKind::ReadonlyFunction`, which has the function's name. When a function is defined
again, the new definition keeps the attributes of the old one.

## Who decides what

* **`Registration`** only stores attributes.
* **`Shell`** enforces readonly, in the functions above, and gives a new definition the old
  attributes. All definitions in scripts and all of the builtins go through it.
* **The shell's traps** go by the traced attribute of the function that's running, to decide
  whether it inherits the `DEBUG` trap.
* **The declaration builtins** set attributes and display them.

`Shell::funcs_mut` still gives access to all functions without checks. It's for embedders,
and to them readonly is only information.

## Alternatives

* **Check in the interpreter and in `unset`.** Then each new caller has to remember to.
* **Return whether it worked.** `undefine_func` already returns whether there was such a
  function, and "there's none" and "it's readonly" have different messages and statuses.
* **Check in `FunctionEnv`.** It would leave embedders no way around it, and it doesn't cover
  `FunctionEnv::get_mut`, through which a definition can be replaced.
