---
name: brush-code-review
description: Review a brush pull request or your own change before opening one. Covers design and layering, Bash compatibility, whether tests prove the fix, regressions and public API breaks. Use for any code review in this repository.
---

# Reviewing brush changes

Read [AGENTS.md](../../../AGENTS.md) and the
[independent-implementation policy](../../../CONTRIBUTING.md#independent-implementation-and-provenance)
first. Never inspect Bash source, patches or upstream Bash tests while
reviewing, not even to settle a finding.

This skill is for reviewers and for authors checking their own work before
opening a pull request. CI already enforces formatting, clippy (including the
bans on `panic`, `expect_used`, `todo` and `unwrap_in_result`), missing rustdoc
and platform `cfg` outside `sys`. Don't comment on those. Spend the review on
the judgment calls below.

## Labelling findings

Use [Conventional Comments](https://conventionalcomments.org/) labels:
`issue(blocking):`, `issue:`, `question:`, `suggestion:` and `nit:`. Mark
something blocking only when it must change before merge, as defined in the
sections below. Put each finding on
the line it concerns and give a concrete input or scenario that shows the
problem.

## Claims about Bash behavior

Say "Bash does X" only after running X in a real Bash. Include the command,
the Bash version and the output. If you can't run Bash, ask instead:
`question: Does Bash accept 'fc -l 2x' as entry 2? A compat case would settle it.`
Don't present a recollection or a manual reading as observed behavior.

## Running commands

If a brush binary is already built (in Copilot code review, setup steps
build `target/debug/brush`; locally, use your own build), you may compare
small snippets in both shells:

```bash
repo=$(git rev-parse --show-toplevel)
d=$(mktemp -d) && cd "$d"
timeout 10 bash --norc --noprofile -c 'SNIPPET'; echo "status=$?"
timeout 10 "$repo/target/debug/brush" --norc --noprofile -c 'SNIPPET'; echo "status=$?"
```

(`timeout` comes with GNU coreutils; on macOS it may be `gtimeout`.)

- Run snippets from a scratch directory, never inside the checkout, and don't
  modify the repository.
- When reviewing someone else's pull request, keep each command under 10
  seconds and the whole session to a few minutes. Don't build, and don't run
  `cargo test`, the compat suite or other test suites: CI runs those. When
  checking your own change, you still run the checks AGENTS.md requires
  before finishing.
- Quote the snippet, `bash --version`, and both outputs and statuses in the
  finding. Where it fits, write the snippet as a YAML compat case the author
  can paste.
- If there's no binary, or a command fails for reasons unrelated to the
  change, fall back to asking (see above).

## 1. Design: approach, overreach and layering

**First, challenge the approach.** Read the linked issue, if any, and state
the problem without describing the proposed solution. Which constraints are
actual requirements, and which come from the current implementation? Compare
the proposal with at least one materially different approach. Could a simpler
design address the root cause with fewer tradeoffs? Is there a fundamentally
better way to model the required behavior that would handle a broader set
of use cases with less complexity?

If several findings stem from the same design decision, lead with that
decision and use the concrete failures to explain why it matters.

Each part of brush has one job. The parser turns text into syntax and knows
nothing about a running shell. `brush-core` owns shell semantics: expansion,
execution, variables and jobs. Builtins meet core through one contract and
implement only their own behavior. The front end presents what core produces
without recreating shell semantics. `sys` holds platform differences so the
rest stays platform-neutral.
[architecture.md](../../../docs/explanation/architecture.md) spells out these
roles and the layering principles behind them.

Review each change for separation of concerns. Flag code that takes on a
concern belonging to another component, solves again a problem that a shared
facility already solves (or should), or reaches into another component's
internals or state instead of its public API. For each new function, type or
module, ask whose job it is and whether one place already does it. Two places
doing the same job drift apart, and the copy misses cases the original
handles.

The patterns below are common examples, not a complete list. Treat anything
with the same shape as overreach, even when it matches none of them:

- **Hand-built builtin plumbing.** A builtin that parses its own arguments,
  writes its own usage or `--help` text, or buffers its own output. Argument
  rules belong in the builtin's parser declaration (winnow-args attributes
  such as `required_unless`, `requires`, `conflicts` and `overrides`). Help and usage come
  from the shared builtin content. Output goes through the shared I/O.
- **Ignoring core helpers.** Opening paths with `std::fs` where the shell's
  open files apply (`/dev/fd/N`, process substitution, redirections). Reading a
  variable's raw value where `resolve_value()` is needed, so dynamic variables
  such as `RANDOM` work. Re-implementing quoting, pattern matching or
  expansion instead of calling the existing code.
- **Wrong layer.** Code in a crate that shouldn't own it, platform code
  outside `sys`, or a second path that duplicates an existing sequence
  instead of sharing it.

How hard to push depends on whether a pattern is spreading:

- **Block** (`issue(blocking):`) when the code bypasses a facility that
  already exists, when the same pattern now appears a second time, or when
  the change sets up a pattern that other code will copy. This applies even
  if the facility doesn't exist yet: say what it should be.
- **Suggest** (`suggestion:`) for a first, self-contained instance with no
  existing facility to use. Describe the facility, but don't ask a small fix
  to build it.

## 2. Bash compatibility

Check the changed behavior against Bash, following the rule on claims
above. Consider status codes, stderr, option ordering, `--`, empty and
out-of-range operands, non-UTF-8 input, and interactive versus
non-interactive modes where they apply.

When you find a difference the PR didn't introduce, don't stay silent and
don't just list it. Say which kind it is:

- **Wrong design:** the difference shows the fix's approach can't extend to
  the correct behavior. `issue(blocking):`, and explain why.
- **Needs a tweak:** a small change within this PR handles it. Use `issue:`
  or `suggestion:`, with the case.
- **Separate case:** it's real but independent of this fix. Don't comment
  inline. Collect these in one list in the review summary, each with a
  compat case marked `known_failure` that the author can paste, so the gap is
  recorded and the fix left to another PR. Not blocking.

Wrong-design and needs-a-tweak findings go inline, on the lines concerned.

## 3. Tests that prove the fix

Shell behavior changes need YAML compat cases under
[`brush-shell/tests/cases/`](../../../brush-shell/tests/cases/) (builtins in
`compat/builtins/`), compared against Bash. New public APIs need unit tests
where feasible. Flag a test that would not catch the bug:

- **It would pass with the bug.** It ignores stderr or the exit status where
  they matter, runs the check in a subshell or pipeline that hides the
  effect, or relies on `known_failure` or `ignore_stderr` so loosely that the
  original bug still satisfies it. Ask yourself whether reverting the fix
  would make this case fail.
- **It's platform-fragile.** It depends on GNU-only tools, `/bin/sh`, or
  spawning processes, and lacks `incompatible_platforms`, `incompatible_configs`
  or `known_failure_platforms`. CI runs on Linux, macOS, Windows and WASI.
  (`incompatible_os` matches Linux distribution IDs such as `fedora`, not
  platforms.)
- **It bundles or overlaps.** Several behaviors in one case, so one failure
  hides another, or a new case that absorbs lines of an existing one.
- **It's a unit test where a compat case fits.** Shell-visible behavior
  tested only in Rust, so it's never compared against Bash.

Then look for cases no test covers:

- **Map behaviors to tests.** List each behavior the diff changes, including
  error paths and new branches, and find the test that exercises it. Name the
  ones with none, with a concrete input for each.
- **Mutate it mentally.** For each changed condition or statement, ask
  whether flipping the comparison, dropping the line or swapping the branch
  would make any test fail. If nothing would, the logic is untested.

## 4. Builds and modes CI doesn't run

- **Feature subsets.** Each builtin is behind a `builtin.*` feature in
  `brush-builtins`. CI builds the default and full feature sets, not subsets.
  Since warnings are denied, a helper or type used only by code gated on one
  feature fails to build when that feature is off. Check that
  every new item's `cfg` matches the features of all its users.
- **sh and POSIX modes.** `--sh` and `--posix` change behavior, and the compat
  suite's `sh` configuration is opt-in and not run in CI. If the change
  touches a code path that checks these modes, ask how each mode is covered.
- **Platform stubs.** WASI and Windows use stubs under `sys` that may succeed
  unconditionally or return fixed values. Check that logic depending on, say,
  whether input is a terminal still behaves correctly when the stub answers.

## 5. Inputs a fuzzer would find

For changes to the parser, arithmetic, expansion, patterns, or numeric option
handling, look for inputs that break the code:

- **Numeric limits.** `i64::MIN`, `u64::MAX`, values just past a limit, and
  numbers followed by junk.
- **Pathological input.** Deep nesting or long repetitions that could take
  exponential time or recurse without bound.
- **Unusual bytes.** NUL, invalid UTF-8, empty input, and input that ends
  midway through a construct.

## 6. Regressions and public API

- **Lost behavior.** Check what the old code did on every platform, including
  stubs under `sys`, error paths and closed descriptors. A change that turns
  an I/O error into silent success is a regression.
- **Blocking and async.** Synchronous I/O on an async path can deadlock a
  current-thread runtime.
- **Public API.** Every exported item in every crate is public, because all
  crates are published. Removing, renaming or reshaping one, adding a field to
  an exhaustive struct, or adding a variant to an exhaustive enum is breaking.
  CI reports public API diffs but doesn't fail on them. When downstream code
  must change, require migration notes, using the
  [breaking-api-change skill](../breaking-api-change/SKILL.md). Watch serde
  shapes too: a new required field breaks saved state. Read CI's public API
  diff report when it's available, and if you can search other repositories,
  check how downstream projects use what changed.
- **New configuration** should go through the existing builders.

## 7. Provenance

Flag anything that looks derived from Bash's implementation rather than its
behavior: Bash-internal names, tables with no stated source, or comments that
describe Bash internals. Use `question:` to ask where it came from. Never go
and compare it with Bash source yourself.

## 8. Small items

- `nit:` for clones that aren't needed.
- The pull request title must follow Conventional Commits, because a
  squash merge uses it as the commit message and the changelog is generated
  from commit messages. For other merge methods, each commit message must
  follow it.
