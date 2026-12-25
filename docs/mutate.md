# `brighella mutate` — do the new tests catch anything?

```
brighella mutate [--repo DIR] [--base REV] [--head REV] [--max N]
                 [--timeout SECS] [--build CMD] [--work DIR]
                 [--no-heavy-run] [--no-self-check] [--json] [-- TEST_CMD…]
```

Green tests prove little by themselves: a test that asserts nothing, or
asserts the wrong thing, is green too. The usual proof is to break the code
on purpose ("removed the check — 7 tests went red"). `mutate` does that
breaking itself, on the lines a branch added, and says where the tests did
**not** notice.

## What it does

1. **Takes the new lines.** `git diff -U0 BASE...HEAD` (base: `origin/main`),
   Rust files under a `src/` folder only. Left out: `tests/`, `benches/`,
   `examples/`, files named `tests.rs` or `test_support.rs`, a module file
   declared `#[cfg(test)] mod NAME;`, and every item under `#[cfg(test)]`
   inside a file. Comments, strings and char literals are never touched.
2. **Makes mutants**, one change at one place each:

   | rule | change |
   |---|---|
   | `eq` | `==` ↔ `!=` |
   | `cmp` | ` < ` ↔ ` >= `, ` > ` ↔ ` <= ` (spaced, as rustfmt writes a comparison; generics are never spaced) |
   | `logic` | ` && ` ↔ ` \|\| ` (not a closure `\|\|`) |
   | `not` | `!cond` → `cond` (not `!=`, not a macro's `!`) |
   | `bool` | `true` ↔ `false` |
   | `early-return` | `if COND { … return Err(…) / bail!(…) … }` → `if false { … }`: the error exit never fires. Found from an added `if` line or an added `return Err` / `bail!` line under it. Not `if let`. |
   | `none` | `Some(x)` → `None` where it is returned (`return Some(…)`, or the block's tail) |
   | `one` | `+ 1` ↔ `- 1`, `+= 1` ↔ `-= 1` (binary only) |
   | `is-empty` | `x.is_empty()` → `!x.is_empty()` |

   `?` is never touched. A mutant that does not build is skipped
   (`no-compile`), not a finding.
3. **Chooses at most `--max` (40)** of them, the same ones every time: the
   files share the budget in turn, and inside a file the chosen mutants are
   evenly spaced over it, not its first lines.
4. **Runs each in a copy.** The copy is `git archive` of the head commit in
   `--work` (`~/build/mutate/NAME/tree`); the checkout and its `.git` are
   only read (a test checks the checkout's bytes and `git status` before and
   after). Uncommitted changes are not part of the run: commit first, or
   give `--head`. The build folder (`…/target`, as `CARGO_TARGET_DIR`) is
   kept between mutants and between runs. For each mutant: write the file,
   build (`cargo test --no-run -q`, or `--build CMD`), test (`cargo test -q`,
   or `-- TEST_CMD…`), put the file back. Every cargo goes through
   `heavy-run` when it is on `PATH` (`--no-heavy-run`: directly), inside
   `timeout`, so the time in the queue does not count against the limit.
5. **Judges.** A failing test: `killed`. Over the limit (`--timeout`; by
   default three times the tests' own time on the unchanged copy plus a
   minute): `timeout`. Green: `SURVIVED` — the tests are blind at that
   place; the report gives `file:line:col`, the rule and the change.

Before the mutants, the unchanged copy is built and tested: red there is a
failure (exit 1), since every mutant would look killed.

When the test command is not `cargo test …`, give `--build CMD` so that a
mutant that does not build is told from a killed one; without it every
failure counts as killed.

## The self-check

Before the project, the method is tried on a small crate of its own
(`~/build/mutate/NAME/self-check`): `is_adult(age) { age >= 18 }` with a test
of its border, and `lucky(x) { x == 7 }` with none. `>=` → `<` must be
killed and `==` → `!=` must survive. Anything else means the machinery
itself is broken (a test command that always fails, a copy that is not
what is built, …): `BLIND`, exit 1. `--no-self-check` skips it.

## Exit codes

| code | meaning |
|---|---|
| 0 | no mutant survived (or nothing to mutate) |
| 3 | at least one survived |
| 1 | failure: BLIND, tests red without mutants, git or the copy failed |
| 2 | usage |

## Examples

```bash
# the branch against origin/main
brighella mutate

# one merged commit, 20 mutants
brighella mutate --base 7d7eab8^ --head 7d7eab8 --max 20

# only one test binary
brighella mutate -- cargo test -q --lib land::
```

Logs of every build and test are in `~/build/mutate/NAME/logs/`
(`NNN-build.txt`, `NNN-test.txt`, numbered as in the progress lines).
