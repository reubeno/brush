# Reading case patterns inside command substitutions

Consider a script that chooses a label and then prints it.

```sh
x=green
label=$(case "$x" in
    red|green) printf primary ;;
    *) printf other ;;
esac)
printf '<%s>\n' "$label"
```

The result should be `<primary>`. Older versions can report a syntax error near
`;;` or the end of the input. The problem starts earlier, at the first `)`.
Spelling the patterns as `(red|green)` and `(*)` avoids this ambiguity on
affected versions. Both spellings are valid. An author can use either one
without changing which commands run.

## Why the first closing parenthesis matters

The outer command contains a single assignment word. The tokenizer must find
its full extent before the command parser can recognize the assignment.
When expansion later splits the word into pieces, it must find the very same
boundary. In this example the substitution contains three closing parentheses
and no literal opening parenthesis of its own. Counting characters alone ends
the substitution at `green)`. The outer parser then sees pieces of the
inner command and can report an error far from the cause.

The tokenizer and the word parser share the expansion reader in
[`tokenizer.rs`](../../brush-parser/src/tokenizer.rs). The word parser uses
the reader's byte position to take a slice of the original word. A caller
can therefore recover the complete body, including quotes and multibyte
text, and continue reading exactly after the substitution.

## Balancing an implicit opener

Each command-substitution frame records its position in a possible case
command. The [position transitions](../../brush-parser/src/tokenizer/case_pattern.rs)
observe completed tokens in source order. They recognize the reserved word
`case` where a command can begin, then consume the selector before expecting
`in`. This distinction matters for `case in in ...` and `echo case x in`.

| Input just read | Outstanding closing parentheses | Reason |
| --- | ---: | --- |
| `$(case "$x" in` | 1 | Only the substitution is open. |
| `red` | 2 | A bare first pattern word implies one opener. |
| `\|green` | 2 | Alternatives share a delimiter. |
| `)` | 1 | The normal closing logic consumes the pattern delimiter. |
| `printf primary ;;` | 1 | Another arm or the end of the list may follow. |
| `*` then `)` | 2 then 1 | The default arm balances the same way. |
| `printf other ;; esac` | 1 | The list ends without starting another pattern. |
| `)` | 0 | The substitution ends. |

The implicit opener changes only a counter. It inserts no bytes into the
token or the source span. An explicit `(` already increments the counter.
Waiting for the first pattern word also handles empty lists and trailing
arm separators. Bash's `;&` and `;;&` start the same decision as `;;`.

Nested substitutions have independent frames. Within one frame, a case in
an arm body can finish before the enclosing arm separator. A surrounding
subshell adds its own real pair of parentheses. The same counting rule
works at any such depth. Tracking takes constant additional space per
expansion frame and does not reparse prefixes or introduce new recursion.

## Where can a command start?

The same four words can be a case header and its first pattern, or just
arguments. Consider these Bash commands.

```bash
v=$(echo <(printf ok) case x in other); echo "$v"
v=$(time -p case x in x) echo ok;; esac); echo "$v"
v=$(function f case x in x) echo ok;; esac; f); echo "$v"
```

The first example passes a descriptor path and four more arguments to
`echo`. Treating every `)` as the start of a new command would give
`other` an implicit opener and consume the real substitution terminator.
Closing a process substitution leaves the reader in argument position.
A separator such as `;` or `&&` can start a command again. Two closing
parentheses have special roles here. The end of a case pattern starts
its arm body, and the empty pair in `f()` introduces a function body.

In the second example `time` can take the optional flag `-p`. In the third
example `function` takes a name and the parentheses after it are optional.
In both examples the next word starts a command. After `function f (`
the reader needs one more token to tell an empty pair from a subshell
body. In `function f (case x in x) echo ok;; esac)` the first word inside
the parentheses already starts a command. The tracker recognizes
these prefixes in Bash command position, so `echo time -p case x in other`
still supplies ordinary arguments. An incomplete substitution must still
fail even when an arm has a closing parenthesis.

## Keeping data and syntax separate

Blank-only tokens preserve spacing but cannot be a selector or pattern.
Quoted words, array values, extended test operands and arithmetic expressions
can contain the same words as a case header. Here-document tags and bodies
are data too. Observing tokens before the here-document queue rearranges
them avoids interpreting the body as a command. A nested `$(...)` still gets
a fresh command frame wherever the tokenizer recognizes that expansion.

The [command grammar](../../brush-parser/src/parser/peg.rs) also needs to
distinguish the end of the list from a final pattern. In
`(case x in x) :;; esac)`, greedily reading `esac)` as an empty arm would
steal the subshell's delimiter. An unquoted `esac` at the start of an arm
ends the list. A quoted `'esac'`, an explicitly parenthesized `(esac)` or an
alternative such as `x|esac)` can still match the literal word.

## Checking the behavior

Run the parser tests and the shell comparison tests from the workspace root.

```sh
cargo test -p brush-parser
cargo test --test brush-compat-tests -- 'command substitution'
```

The tokenizer tests check the outer byte span and the exact command piece
followed by a literal suffix. They also check that a pattern delimiter
cannot complete an unfinished substitution. The grammar tests cover a
subshell immediately after the last arm. The compatibility tests compare
observable output with Bash, including prompt and here-document expansion.
A successful outer parse alone cannot establish that the intended branch
ran. See [issue 1052](https://github.com/reubeno/brush/issues/1052) for the
original symptom.
