# API migration from 0.5.0 to unreleased

This transition covers required public API migrations for `brush-parser`.
The baseline is [published 0.5.0](https://docs.rs/brush-parser/0.5.0/brush_parser/).
See the [crate migration index](https://github.com/reubeno/brush/blob/main/brush-parser/MIGRATIONS.md)
for other transitions.

### Handle current-shell command substitutions

Exhaustive matches on `brush_parser::word::WordPiece` need a new arm for
`WordPiece::CurrentShellCommandSubstitution { command, reply }`. For a visitor,
add the new variant alongside `WordPiece::CommandSubstitution` and
`WordPiece::BackquotedCommandSubstitution` so it visits their command bodies.

```rust
use brush_parser::word::WordPiece;

fn substitution_body(piece: &WordPiece) -> Option<&str> {
    match piece {
        WordPiece::CommandSubstitution(command)
        | WordPiece::BackquotedCommandSubstitution(command)
        | WordPiece::CurrentShellCommandSubstitution { command, .. } => Some(command),
        _ => None,
    }
}
```

Interpreters should evaluate the new variant in the caller's shell environment
with a local scope. For `${ command; }`, capture stdout and trim trailing
newlines. When `reply` is true, as in `${| command; }`, leave stdout connected to
the caller and use the local `REPLY` value verbatim. Test both forms with
assignments that must remain visible in the caller.

With `serde`, readers of serialized word pieces also need to recognize the new
variant and its `command` and `reply` fields.
