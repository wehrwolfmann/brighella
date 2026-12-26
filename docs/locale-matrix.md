# `brighella locale-matrix` — locale, parallel or broken?

```
brighella locale-matrix [--repo DIR] [--locale L]… [--no-serial] [--no-heavy]
                        [--logs DIR] [--json] [-- TEST_CMD…]
```

A test that fails in one run and passes in another is easy to blame on the
wrong thing. In Rexon `qt_steam_parity::foreign_tag_cache_keeps_every_startup_movie`
failed now and then; the locale was suspected first, and it was a race with
another test over the interface language of the shared process.

`locale-matrix` runs the test command (default `cargo test`, `sh -c` in
`--repo`) under each locale — `LANG=C.UTF-8` and `LANG=ru_RU.UTF-8` unless
`--locale` is given (repeat it for more) — twice each: as the tests run
normally, and with `--test-threads=1` (added after the command's `--`, or
after a new one; `RUST_TEST_THREADS=1` as well). `LC_ALL` and `LC_MESSAGES` are set to
the same locale and `LANGUAGE` is emptied, so nothing the caller had wins;
an inherited `RUST_TEST_THREADS` is taken out of the parallel runs.

The failed tests are read from libtest's output (`test NAME ... FAILED`,
`---- NAME stdout ----`) and sorted:

| group | means |
|---|---|
| depend on the locale | fails one-at-a-time under some locales, passes under others |
| depend on running in parallel | fails together, passes one-at-a-time under the same locale: a shared process — global state, the current folder, environment variables, one file for all |
| fail only one-at-a-time | relies on an order the parallel run happens to give |
| fail in every run | broken for real |

With `--no-serial` the locale and parallel runs cannot be told apart; the
tests that fail in some runs are listed as such.

```
locale-matrix
  C.UTF-8 parallel                   2 failed     0.8s  ~/.cache/brighella/locale-matrix/lm/C.UTF-8-parallel.log
  C.UTF-8 --test-threads=1           1 failed     0.9s  ~/.cache/brighella/locale-matrix/lm/C.UTF-8-serial.log
  ru_RU.UTF-8 parallel               3 failed     0.7s  ~/.cache/brighella/locale-matrix/lm/ru_RU.UTF-8-parallel.log
  ru_RU.UTF-8 --test-threads=1       2 failed     0.9s  ~/.cache/brighella/locale-matrix/lm/ru_RU.UTF-8-serial.log

Depend on the locale (1):
  tests::date_label_is_english  — fail one-at-a-time under ru_RU.UTF-8

Depend on running in parallel (shared process or global state) (1):
  tests::startup_movie_cache  — fail together, pass alone under C.UTF-8, ru_RU.UTF-8

Fail in every run (1):
  tests::broken_for_good
```

A locale `locale -a` does not list is noted: the C library falls back to
`C` for it, so only code that reads `LANG` itself sees the difference.

A run that failed with no failed test named (it did not build, the harness
died) is BROKEN: the comparison means nothing, exit 1.

Every run goes through `heavy-run` when it is on `PATH` (`--no-heavy`: not):
four full test runs are heavy work. The output of each run is kept in
`--logs DIR` (default `$XDG_CACHE_HOME/brighella/locale-matrix/NAME`, NAME
the folder's name).

Exit codes: 0 no test failed, 3 failed tests (in any group), 1 a broken run
or an error, 2 usage. `--json` gives the runs and the groups.

The tests build a small crate under `target/` with a test that reads `LANG`,
two that share a global, one that always fails and one that passes.
