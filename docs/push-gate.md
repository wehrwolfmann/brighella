# `brighella push-gate` — CI's checks, here, before the push

```
brighella push-gate [--repo DIR] [--base REV] [--allow-dirty] [--allow-skipped]
                    [--no-heavy-run] [--no-pre-review] [--json] [--hook]
brighella push-gate --install-hook [--repo DIR] [--force]
```

A push whose tests nobody read is how a pull request goes red in CI: the
fix was sent, the output of `cargo test` was not looked at. `push-gate` runs
what CI would run, on this machine, and says in one line whether the branch
may go out.

## What it checks

The commits a push would send: from the merge base of `--base` and `HEAD`
to `HEAD`. Without `--base` the base is the branch's upstream; with no
upstream, `main` of a remote (`origin` first, then the others).

For every Cargo package a changed file belongs to (the nearest folder with a
`Cargo.toml` above it):

1. `cargo fmt --all -- --check` — once per workspace;
2. `cargo clippy --all-targets [--locked] -- -D warnings`;
3. the tests the change can break:
   * only integration test files changed (`tests/NAME.rs`,
     `tests/NAME/main.rs`) — `cargo test --test NAME` for each;
   * Markdown that no Rust file of the package names (no `include_str!`,
     no `#[doc = …]`) — no tests;
   * anything else — a source file, a fixture, a helper module under
     `tests/`, `Cargo.toml`, `build.rs` — **every** test of the package.
     When it is not sure, it runs all: the safe side.
4. `pre-review` on the same diff (docs/pre-review.md).

`--locked` is added when the package has a `Cargo.lock`, as CI builds.
Heavy steps go through `heavy-run` when it is on `PATH` (`--no-heavy-run`:
directly). The whole output of every step is kept in
`.git/push-gate/STEP-PACKAGE.log` (inside the git folder: never committed).

## What fails it

* a step that exits with an error;
* **a test that did not run**: an ignored test (`#[ignore]`) of a touched
  package, a test target that ran 0 tests, a `cargo test` with no
  `test result:` line at all. Not run is not passed. `--allow-skipped`
  accepts them, on purpose;
* a working tree that differs from `HEAD` in tracked files: the checks would
  read files the push does not send. Commit or stash, or `--allow-dirty`.
  Files not tracked by git are not looked at;
* a base it cannot find, a diff it cannot read: a gate that could not check
  is not a pass.

A test that returns early by itself ("no Xvfb here, skipping") looks like a
pass to libtest and to the gate; it cannot be told apart.

## Output

```
push-gate (origin/main … HEAD 1a2b3c4d5e): 3 files changed, 1 Cargo packages
  package . — tests: all (src/lib.rs changed)
  ok     cargo fmt --all -- --check [.] (0.3 s): formatted
  FAILED cargo clippy --all-targets --locked -- -D warnings [.] (11.2 s): error: unused variable: `x` (src/lib.rs:3:9)
         log: /path/.git/push-gate/clippy-top.log
  ok     cargo test --locked [.] (41.0 s): 312 passed, 0 failed, 0 ignored
  ok     brighella pre-review --base origin/main --head HEAD (0.2 s): 0 findings in 2 Rust files
NOT READY TO PUSH: clippy (.): error: unused variable: `x` (src/lib.rs:3:9)
To push anyway, once: git push --no-verify
```

Exit 0 — `READY TO PUSH`; 1 — `NOT READY TO PUSH: …` with the first failing
line; 2 — a wrong argument. `--json` gives the files, packages, test scopes,
steps and the verdict as JSON.

## The pre-push hook

`--install-hook` writes `pre-push` in the repository's hooks folder (where
`git rev-parse --git-path hooks` says: `core.hooksPath` or the common git
folder, so every worktree of the repository shares it). The hook runs this
binary (its absolute path) as `push-gate --hook`: it reads the refs git is
about to push, lets a push that sends nothing (a deletion) through, refuses
a push of a commit other than `HEAD` (the gate checked `HEAD`'s tree), and
otherwise runs the whole gate. A hook that was not written by
`push-gate` is never replaced unless `--force`.

Skipping the hook for one push: `git push --no-verify`.
