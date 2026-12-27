# API migration: 0.5.0 to unreleased

This transition covers required public API migrations for `brush-parser`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-parser/MIGRATIONS.md).

The baseline is [published 0.5.0](https://docs.rs/brush-parser/0.5.0/brush_parser/).

| Change | Affected consumers |
|---|---|
| [Empty `for` lists](#an-empty-for-list-is-distinct-from-no-list) | Interpreters, visitors, AST construction, serialized ASTs |
| [Arithmetic text](#arithmetic-text-is-kept-as-written) | Consumers that compare, test or display arithmetic text; `parse_tokens` callers |
| [Listings](#listings-of-for-and-case-commands-read-back) | Consumers that compare or store the text of displayed ASTs |

### An empty `for` list is distinct from no list

`brush_parser::ast::ForClauseCommand::values` keeps its type,
`Option<Vec<Word>>`, but the parser now uses it to tell two loops apart that
both used to be `None`:

| Input | 0.5.0 | Now | The loop is over |
|---|---|---|---|
| `for x; do ...` | `None` | `None` | The positional parameters |
| `for x in; do ...` | `None` | `Some(vec![])` | Nothing |

**The compiler won't point out code this affects.** Review each use of `values`:

- Treat `None` as `"$@"`, and only `None`. Code that took it to mean an empty
  list was already wrong for `for x; do ...`.
- Don't assume that the list in a `Some` holds a word, as in `values[0]`.
- When constructing a loop over nothing, use `Some(vec![])`.

```rust
use brush_parser::ast;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
fn values(script: &str) -> Result<Option<Vec<ast::Word>>, Box<dyn std::error::Error>> {
    let options = brush_parser::ParserOptions::default();
    let program = brush_parser::Parser::new(script.as_bytes(), &options).parse_program()?;
    let ast::CompoundListItem(and_or, _) = &program.complete_commands[0].0[0];
    match &and_or.first.seq[0] {
        ast::Command::Compound(ast::CompoundCommand::ForClause(clause), _) => {
            Ok(clause.values.clone())
        }
        _ => Err("not a for loop".into()),
    }
}

assert!(values("for x; do echo; done")?.is_none());
assert!(values("for x in; do echo; done")?.is_some_and(|words| words.is_empty()));
# Ok(())
# }
```

With `serde`, `values` for `for x in; do ...` is now serialized as an empty list
instead of null. An AST serialized by 0.5.0 holds null for both loops, so the two
can't be told apart in it: parse the original source again.

Verify by running both loops with positional parameters set. Without any, the
two behave the same.

### Listings of `for` and `case` commands read back

The `Display` text of two commands changed, so that parsing it again yields the
same command:

| Command | 0.5.0 | Now |
|---|---|---|
| `ForClauseCommand` whose `values` is `None` | `for x in ;` | `for x in "$@";` |
| `CaseItem` whose first pattern is the word `esac` | `esac)` | `(esac)` |

Update expected output and snapshots that hold this text. Regenerate stored
listings from the original source: the current parser reads a stored
`for x in ;` as a loop over nothing, and rejects a stored `esac)`.

### Arithmetic text is kept as written

`brush_parser::ast::ArithmeticCommand::expr` and the `initializer`, `condition`
and `updater` of `brush_parser::ast::ArithmeticForClauseCommand` keep their types,
but their text now holds the blanks that the source has. In 0.5.0, those at the
edges were dropped, and any others became a single space. Results also depend on
how the script was parsed, as tokens don't hold the blanks between them:

| Input | 0.5.0 | `Parser` | `parse_tokens` |
|---|---|---|---|
| `((  x  +  1  ))` | `"x + 1"` | `"  x  +  1  "` | `" x + 1 "` |
| `(( ))` | `""` | `" "` | `" "` |
| The first part of `for ((  i = 0  ;;))` | `"i = 0"` | `"i = 0  "` | `"i = 0 "` |

The parts of a `for` loop's header lose the spaces and tabs before them, but not
those after them. If a `#` in the text is followed by a newline before the `))`,
`Parser` now keeps the text from the `#` on, which 0.5.0 dropped as a comment.
As in Bash, that isn't valid arithmetic.

**The compiler won't point out code this affects.**

- Trim the text before comparing it, or before testing whether an arithmetic
  command is empty. An empty part of a `for` loop's header is still `""`.
- When evaluating a `for` loop, treat an empty part as `1`, as Bash does. That
  matters for the condition, which is then always true.
- Use `Parser` rather than `parse_tokens` where the exact text matters.

```rust
use brush_parser::ast;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let options = brush_parser::ParserOptions::default();
let program = brush_parser::Parser::new(&b"((  x + 1 ))"[..], &options).parse_program()?;
let ast::CompoundListItem(and_or, _) = &program.complete_commands[0].0[0];
let ast::Command::Compound(ast::CompoundCommand::Arithmetic(command), _) = &and_or.first.seq[0]
else {
    return Err("not an arithmetic command".into());
};

assert_eq!(command.expr.value, "  x + 1 ");
assert_eq!(command.expr.value.trim(), "x + 1");
# Ok(())
# }
```

`Display` changes along with the text: `(( x ))` is no longer listed as `((x))`,
and an empty part of a `for` loop's header is listed as `1`, so `for ((;;))`
becomes `for ((1; 1; 1))`. Update expected output, snapshots and stored ASTs that
hold this text.
