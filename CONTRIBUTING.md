# Contributing to Brighella

## The rule: abilities live only here

Brighella is the one home of the robot's abilities for every project that
uses it (Rexon, Arlecchino, the game ports). In particular:

1. **A new ability goes into Brighella.** This covers a new step kind, a new
   check, a new stand, a better way to scroll, find, click or compare, a new
   report line, and a fix to any of these. It never goes into a project's
   tree, even when only one project needs it today. Add it here with tests.
   Then move the pin (`rev`) in every project that uses Brighella, so they all
   get it in the same way.
2. **A project gives facts, not abilities.** The only extension point is the
   [`App`](src/app.rs) trait. A hook is a fact about the application: its
   window binary, where it keeps its settings, how its journal reads, its own
   wire protocol. Every hook has a default, so a project with no special
   needs implements only `name` and `window_exe`, or uses the `brighella`
   binary as it is. A new hook needs a reason that cannot be expressed as an
   ability for everyone.
3. **No copies.** A project depends on Brighella through Cargo (a git
   dependency pinned by `rev`) or runs the installed `brighella` binary. It
   never vendors, copies or forks the engine's sources.
4. **Scenarios stay in their project**, in `tools/robot-scenarios/`, next to
   the code they check. A scenario that only shows a new ability goes into
   this repository's tests instead.

## A new subcommand

A new subcommand (`brighella NAME …`) is ONE line in `COMMANDS` in
[`src/commands.rs`](src/commands.rs), in its alphabetical place: its name,
`reach` (`AllRobots` if a project's own robot should know it too,
`Brighella` if only the `brighella` binary), its module's `main` and its
usage line. Do not add `if args.first() …` checks or `eprintln!` usage lines
to `src/bin/brighella.rs` or `src/robot.rs`, nor a list of subcommands to
the crate documentation in `src/lib.rs`: both binaries dispatch from the
table, and print usage from it. Tests keep the table sorted and without
repeats. Apart from that line, the new module goes into the `pub mod` list
of `src/lib.rs` and its documentation into `docs/`.

## Working on Brighella together with a project

To try a change before you commit it here, point the project at your local
copy for one build without editing its manifest:

```bash
cargo build --release -p <robot crate> \
  --config 'patch."https://github.com/wehrwolfmann/brighella".brighella.path="/path/to/brighella"'
```

Then commit here, and move the project's `rev` to the new commit in a commit
of its own.

## Checks

```bash
cargo fmt --all
cargo clippy --all-targets
cargo test
```

Before a pull request: `brighella pre-review` — the mistakes Codex used to
find, looked for in the branch (docs/pre-review.md). Fix a finding or allow
it with a reason.

Before a push: `brighella push-gate` — fmt, clippy, the tests the change can
break and `pre-review`, with one verdict (docs/push-gate.md); a test that did
not run is not a pass. `brighella push-gate --install-hook` makes it a
pre-push hook (`git push --no-verify` skips it once).


The decisions are covered by unit tests that need no X server and no bus:
the scenario format, the safety door, matching, picture comparison, and the
desktop stand's plans. A change to what the robot does on a stand should also
be run against a real project: `--all` on a fresh build of Rexon, or
whichever project the change is for. Compare the PASS/FAIL list before and
after the change.

Commits: English, short, in the imperative mood.
