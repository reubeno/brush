# API migration: 0.5.0 to unreleased

This transition covers required public API migrations for `brush-parser`.
For other transitions, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-parser/MIGRATIONS.md).

The baseline is [published 0.5.0](https://docs.rs/brush-parser/0.5.0/brush_parser/).

### Redirects can name a descriptor variable

Exhaustive matches on `brush_parser::ast::IoRedirect` must handle the new
`NamedFile`, `NamedHereDocument`, and `NamedHereString` variants. Previously,
a visitor could handle file redirections solely with this arm:

```rust,ignore
IoRedirect::File(_, kind, target) => visit_file_redirect(kind, target),
```

To visit file redirection operations and their targets regardless of how the
descriptor is selected, extend the arm:

```rust,ignore
IoRedirect::File(_, kind, target) | IoRedirect::NamedFile(_, kind, target) => {
    visit_file_redirect(kind, target);
}
```

Likewise, handle `NamedHereDocument(name, doc)` alongside
`HereDocument(fd, doc)`, and `NamedHereString(name, word)` alongside
`HereString(fd, word)`.

An interpreter must also use the variable name: a redirect like `{fd}>out`
stores the allocated descriptor in `fd`, while `{fd}>&-` uses the descriptor
already stored there. Do not treat either form as a default stdout redirection.
With `serde`, consumers must accept the three new variants; existing variant
shapes are unchanged.

Verify that visiting or interpreting `{fd}>out` handles the named destination
and that `2>out` still uses descriptor 2.
