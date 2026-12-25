# Tests that depend on the folder's name: `brighella path-robust`

On 25.12.2026 `update_recordings` (`src/j2me_suite.rs`) failed only in a
working copy called `wt-brighella-flaky`: a fake script of the test matched
`*flaky*` against the whole path. Such a test is red for whoever picks an
unlucky name and green for everybody else. `path-robust` looks for them.

```bash
brighella path-robust --repo ~/Projects/brighella
brighella path-robust --repo . --name 'мой тест' --name 'a"b'    # own awkward names
brighella path-robust --repo . -- cargo test --lib                # another command
brighella path-robust --repo . --keep --work ~/build/pr-check     # keep the copies
```

## What a run does

1. The committed HEAD of `--repo` is cloned (`git clone --local`) into a
   plain folder `WORK/plain/repo` (a neutral name: the source folder may be
   awkward itself, `wt-brighella-flaky`) and into every awkward one `WORK/ODD/ODD`
   (default `ODD` = `odd dir 'q' ü flaky test tmp`: a space, a quote,
   non-ASCII, the words flaky, test and tmp). Uncommitted changes are not in
   the copies, and the report says so. `WORK` is `~/build/path-robust` by
   default and must not be awkward itself.
2. The command (`cargo test --no-fail-fast`, or what follows `--`) runs in
   each copy, one after the other, through `heavy-run` (`--no-heavy`:
   directly), with `CARGO_TARGET_DIR=<copy>/target`, so every copy builds its own even
   when the Cargo config sets `[build] target-dir`.
3. Every libtest line `test NAME ... ok|FAILED|ignored` is keyed by its test
   binary and its crate (`unittests src/lib.rs [CRATE] :: NAME`, `Doc-tests x :: …`; the path in
   brackets after `Running` is left out), and the runs are compared:
   * **path-dependent** — green in the plain folder, red in the awkward one;
   * **missing** — green in the plain folder, not run in the awkward one;
     an awkward run that gave no test line at all is one finding with the
     end of its log (the project does not even build there);
   * **now ignored** — green in the plain folder, ignored in the awkward one
     (it stopped running there);
   * notes only: red in both, red in the plain folder only, ignored in the
     plain folder, only in the awkward run. Every combination of ok / FAILED /
     ignored / not run in the two folders has one verdict (a table test
     checks all sixteen).
4. The copies are removed unless `--keep`; the logs (`plain.log`,
   `odd-N.log`) stay in `WORK`.

## The control

A check that cannot fail proves nothing. Before the project, the same
comparison runs on a fixture crate written into `WORK/control`: a test that
asserts its `CARGO_MANIFEST_DIR` ends in `/repo` (the name of the plain
copy; every awkward copy is named after its awkward folder, whatever it is),
and one that does not look at the path. The first must come out
path-dependent and the second must not; otherwise the run stops as BLIND.
`--no-control` skips it (for example with a command that is not cargo test
and a repeated run).

## Exit codes

0 — no finding; 1 — no verdict (no test line in the plain run, a failed
clone, a blind control); 2 — bad arguments; 3 — a finding.
