# API migration: 0.5.0 to unreleased

This transition covers required public API migrations for `brush-parser`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-parser/MIGRATIONS.md).

The baseline is [published 0.5.0](https://docs.rs/brush-parser/0.5.0/brush_parser/).

| Change | Affected consumers |
|---|---|
| [Empty `for` lists](#an-empty-for-list-is-distinct-from-no-list) | Interpreters, visitors, AST construction, serialized ASTs |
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

The text of other commands, and of functions that hold them, changed too, to what bash
displays:

| Command | 0.5.0 | Now |
|---|---|---|
| Redirections before or between words | `>f echo a` | `echo a > f` |
| Duplicated descriptors | `echo a >& 2` | `echo a 1>&2` |
| Closed descriptors | `echo a <& -` | `echo a 0>&-` |
| Process substitutions | `cat <(( a; b ))` | `cat <(a; b)` |
| Pipelines | `a \|b` | `a \| b` |
| Pipelines with `\|&` | `a 2>& 1 \|b` | `a 2>&1 \| b` |
| Background commands | `a&`, with what follows on a new line | `a & b` |
| Function definitions (`Command::Function`) | `f () ` | `function f () ` |
| Redirections of compound commands and function bodies | `}> f2>& 1` | `} > f 2>&1` |
| The last line of a here-document with a quoted delimiter | `'X'` | `X` |

A `FunctionDefinition` by itself is still displayed without `function`, as `declare -f`
does for the function that it's given.

A command named like a reserved word, which can only follow a redirection, doesn't read
back, as in bash: `>f if` is now displayed as `if > f`.

Update expected output and snapshots that hold this text. Regenerate stored
listings from the original source: the current parser reads a stored
`for x in ;` as a loop over nothing, and rejects a stored `esac)`.
