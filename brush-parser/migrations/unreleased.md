# API migration: 0.5.0 to unreleased

This transition covers required public API migrations for `brush-parser`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-parser/MIGRATIONS.md).

The baseline is [published 0.5.0](https://docs.rs/brush-parser/0.5.0/brush_parser/).

### Combined output redirects can target a process substitution

In `brush_parser::ast::IoRedirect`, exhaustive matches previously handled
`IoRedirect::OutputAndError(word, append)` for all `&>` and `&>>` redirects.
Add a separate arm for `IoRedirect::OutputAndErrorProcessSubstitution(kind,
command, append)`. AST visitors should visit the subshell command in the new
arm rather than treating the target as a filename. The append flag still
distinguishes `&>>` from `&>`.

`>& >(...)` uses the existing `IoRedirect::File` variant with
`IoFileRedirectKind::DuplicateOutput` and an
`IoFileRedirectTarget::ProcessSubstitution` target rather than a
`Duplicate` target. Consumers that interpret redirects should send stdout and
stderr to the same substitution when the destination descriptor is omitted or
is 1.

With the `serde` feature, serialized redirects can include the new variant;
existing variants keep their serialized shape. Update schema validators and
test parsing and visiting `command &> >(consumer)` and `command >& >(consumer)`.
