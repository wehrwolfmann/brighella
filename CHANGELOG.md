# Changelog

## Unreleased

- Added — `land --rerequest-reviews` asks Codex for heads it never saw: a
  PR whose last finished (or failed) review is of an older commit than the
  head goes to "ask" with "head 798e68c is newer than the reviewed 6be9976
  (2 commits since)", or "replaces the reviewed …" after a force-push or a
  rebase. Told by history (the PR's commit list, else GitHub's compare:
  `behind` is not asked; a failed compare is an error), not by "another
  SHA"; once per head, as for the limit. On 26.12 #72 and #73 were skipped
  as "not on the limit". `docs/land.md`.
- Changed — `land` says where Codex's findings stand by the review threads
  (every page; a cut answer is an error), not by Codex's summary flag that
  stays "unresolved" after a fix: "findings not addressed" (an open thread
  on the head itself), "findings open, commits since (answer/resolve the
  threads)", "findings resolved". In `--plan` and `--rerequest-reviews`.
- Added — `land` knows Codex's usage limit: a review that failed on "You
  have reached your Codex usage limits" reads "Codex on its limit (usage
  limits, since HH:MM), waiting", not "no review"; when the limit began is
  kept in `$XDG_CACHE_HOME/brighella/codex-limit.json`, so a PR Codex has
  not answered yet says so too. `land --rerequest-reviews [--dry-run]`
  writes `@codex review` after the reset into every open PR of ours whose
  last review failed on the limit, once per head; it asks the first PR,
  waits for the answer and stops (exit 3) when Codex is still on its limit.
  Without the network it is an error. Tests on recorded gh answers.
  `docs/land.md`.
- Added — `locale-matrix`: runs the tests under `LANG=C.UTF-8` and
  `LANG=ru_RU.UTF-8` (or `--locale` …), each in parallel and with
  `--test-threads=1`, and sorts the failed tests: depend on the locale,
  depend on running in parallel (shared process or global state), fail only
  one-at-a-time, fail in every run. A run that failed with no test named is
  BROKEN. Through `heavy-run`. `docs/locale-matrix.md`.
- Added — `flag-matrix`: runs a script of ours in its plan-only mode (its
  dry-run flag, or an environment variable from the config) for every
  combination of its flags with sets of positional arguments, and finds the
  flags that change nothing in a combination (SILENT) and the cases whose
  exit code or output is not the expected one. `docs/flag-matrix.md`, with
  an example config for Rexon's `scripts/check`.
- Fixed — what was left after the reviews of #58–#63:
  - `inbox`: check runs that are queued or in progress are "CI still
    running", not a clean PR; a PR whose `mergeable` is still null is read
    again (up to three times) and otherwise stays "merge state unknown".
  - `ci-lint`: a step with an empty `run` or `uses` (`- uses:` reads as
    null) and a job with an empty `uses` are findings.
  - `tools-refresh`: when an install breaks off and putting an earlier copy
    back fails too, the report names the copy that is still the new build.
  - `po-status`: octal escapes (`\303\251`) are bytes of UTF-8, not one
    character each; letters of U+1E00–U+1EFF (Vietnamese) and Latin
    Extended C–E count as Latin.
  - `release-check`: `tree-after` catches a step that edits a file which
    was already dirty (the file's bytes are compared, not only its
    `git status` row).
  - `land --plan` / `--apply`: merged PRs of a stack are read with an own
    GraphQL query; `gh pr list --json commits` asked for every commit's
    authors and GitHub refused it ("1,000,000 possible nodes … exceeds the
    maximum limit of 500,000").
  - `land`: conflicts in `README.md` / `README.*.md` where both sides added
    paragraphs or list items are united (paragraphs one blank line apart,
    list items one list); when the block boundaries are not sure it stops.
  - `land`: tests for the six mutants `mutate` found surviving
    (`no_codex_ok` default, asking Codex in someone else's PR, a commit
    carried with its own id, the stack's words, two conditions of Codex's
    limit notice).
  - `pre-review`: `first-page` follows an endpoint bound to a variable to
    its `api(…)` call later in the function; `shell-quote` checks an added
    line inside a multi-line shell template; replaying notes matches
    findings inside a function that is the whole file.
  - `path-robust`: a run folder with " (" in its name no longer changes the
    keys of its tests (cargo's `Running TARGET (PATH)` is cut at the first
    " ("); a failed spawn in `path-robust` and `tools-refresh` says on
    stderr when its log cannot be written either (found by `pre-review` on
    main).
  - `tools-refresh`: a backup cut short by a full disk is removed (and said
    so) instead of staying as a short `TOOL.before-DATE` that looked real
    and pushed the next run to `-2` (found by `faults`, #65).
  - `jar-info`: a jar found but not readable (cut short, not a zip) is exit
    1, like a query that found none; it was 0 — a false "fine" for scripts
    (found by `faults`, #65).
- `reply-facts`: the facts and numbers for an answer to a person, gathered
  by the robot instead of by hand. For `OWNER/REPO#N`: what the last person
  asked (sentences ending in `?`, quoted lines), what we said before and the
  promises in it, each matched against our commits (done, done locally but
  not pushed, open); where the names the question gives — code spans, flags,
  files, identifiers, exit codes, versions — are in our checkout
  (`path:line`); our commits, branches and pull requests since our last
  answer, and how far main is ahead of its remote. Numbers come only from
  files: each `[[run]]` of the config reads a `j2me-check --suite` summary
  (with its `engine-order.md` tables) or JSON, optionally after running the
  command that makes it (through `heavy-run`); a table puts the runs side by
  side with the change, every row with its source files; a run not finished
  is named, never filled in. `--draft FILE` checks a draft against the
  summary: numbers in no source, numbers only from a run a later one
  replaced, promises already kept or kept by nothing, branches only local,
  paths and flags that do not exist; exit 3. No network is an error (exit
  1), not an empty summary. Reading only. See `docs/reply-facts.md`.
- Tests pass in a folder with a space, a quote or non-ASCII letters in its
  name (found by `path-robust`: 29 tests were red there). The fake tools of
  the tests take paths through `util::shell_quote` or as arguments of their
  own (`"$1"`) instead of pasting them into `'…'` or bare: `land`'s fake
  `gh` (its `$G` and its loop over `ls` split on a space; a `--check`
  path not quoted), `j2me_parity` (wrote outside its folder),
  `j2me_twins` (the fake compiler logs its arguments split by tabs),
  `notifications`, `upstream_status`, `weblate_watch`, `palm`. The program
  itself: the session stand's beacon wrote to `'LOG'` unquoted, so a log
  path with a `'` broke it; now quoted. `shell_quote` lives once in
  `src/util.rs` (was in `vm_stand`, `scenario`, `stand_system`).
- `mutate`: do the tests of a branch's new lines catch anything? The added
  lines of Rust code under `src/` (not tests, not `#[cfg(test)]`) get one
  small mistake at a time — `==` ↔ `!=`, `<` ↔ `>=`, `>` ↔ `<=`, `&&` ↔
  `||`, a dropped `!`, `true` ↔ `false`, an early `return Err`/`bail!`
  that never fires, a returned `Some(x)` → `None`, `+ 1` ↔ `- 1`,
  `x.is_empty()` → `!x.is_empty()` — each built and tested in a copy made by
  `git archive` under `~/build/mutate/` (the checkout is only read; its own
  build folder kept between mutants), through `heavy-run`, with a time
  limit. Survivors are where the tests are blind: `file:line`, rule, change;
  exit 3. Mutants that do not build are skipped. `--max` (40) spreads the
  choice evenly over files and places, the same every time. A crate of its
  own checks the method first (one mutant must die, one must live), else
  BLIND, exit 1. See `docs/mutate.md`.
- `land` lands stacked PRs and waits for Codex. A PR built on a PR of ours
  merged by squash (its base still that branch, or moved to main by GitHub
  while its commits carry the merged PR's — matched by id or, after a
  rebase, by headline and author date) goes onto main with `git rebase
  --onto` without the merged PR's commits; its base is changed before the
  push so the push starts the CI; a new head without checks is closed and
  reopened once. Conflicts where both sides only added lines are kept from
  both: `CHANGELOG.md`, `docs/*.md`, the `pub mod` list of `src/lib.rs`
  and the table of `src/commands.rs` (sorted, no repeats; a line inside a
  hunk shaped like a conflict marker is an ambiguous conflict and stops); then fmt,
  clippy `-D warnings` and the tests run locally (`--check`, through
  `heavy-run`), red stops before the push; a conflict in code stops.
  Codex's review state (`codex-review-state:v1`) is waited for while it
  runs (`--codex-wait`, 15 min); usage limits, a failed review or one still
  running stop unless the owner gives `--no-codex-ok`. A review of another
  commit than the head stands only when the whole PR is the same change
  (patch-id, as after our own rebase); otherwise `@codex review` is asked
  once and its review of the head waited for. A stacked commit matched by
  headline and date must have the same patch-id (`--verbatim`: whitespace
  counts), else the stack stops; so must every commit before the cut (an
  own commit there stops); merged PRs are read in full (a list that
  may be cut stops). A merge counts only when GitHub shows the PR MERGED,
  whatever `gh` exited with.
- `brighella inbox`: what people wait for from us in our own repositories,
  read from the open issues and pull requests themselves over all time, not
  from notifications (a question in arlecchino#1 was missed that way). Every
  repository of the owner that is no fork and not archived, or the list of
  `~/.config/brighella/inbox.toml`. Groups: waiting for our answer (the last
  word of a person is not ours, with the days), new contributors, we
  promised and went quiet (our last word holds `will`/`I'll`/`after`/
  `посмотрю`/… and nothing for 7 days), people's pull requests that need
  help (red CI, CI waiting for approval, a conflict, a merge state GitHub
  has not computed yet), and the rest as one
  line of counts. Bots and our own actions are not people. Every list page
  by page; a repository that fails is named and the others report; the last
  line counts what was checked; `--json`. Reading only.
- `brighella merge-sanity [--repo DIR] [--since REV]`: the traces of a
  conflict resolved badly after merges — conflict markers in any tracked
  file, a line or paragraph repeated in `CHANGELOG.md`, `docs/*.md` and the
  `//!` headers (the line of `src/lib.rs` repeated on 25.12 is caught), a
  name repeated or out of order in the `mod` list of `src/lib.rs` and in the
  table of `src/commands.rs`. Clean on Brighella, Arlecchino and Rexon.
- `brighella path-robust --repo DIR [-- CMD…]`: tests that pass or fail by
  the name of their folder (25.12: `update_recordings` was red only in
  `wt-brighella-flaky`). The committed HEAD is cloned into a plain folder and
  an awkward one (a space, a quote, non-ASCII, flaky/test/tmp), the tests run
  in both through heavy-run, and every test green in the plain folder and red
  or missing in the awkward one is a finding. Its control: a fixture crate
  with a test that depends on the path must be caught, the other test not.
- `brighella tools-refresh [--config FILE] [--dry-run]`: the shared
  `arlecchino` binary and the installed `midp-rt.jar` rebuilt from
  Arlecchino's HEAD (heavy-run; midp-rt only when its build is older than its
  sources, the `midp-rt-fresh` rule), compared by content, the old copy kept
  as `<file>.before-<date>`, the new one put in with `install` through a temporary file and
  an atomic rename, then the suites run (`midp-rt-fresh-installed`, `game-regressions`); red puts the
  old copies back and says why (a copy that cannot be put back is no
  verdict, named in the report). A broken build replaces nothing.
- `brighella ci-lint [--repo DIR]`: `.github/workflows/*.yml` checked with
  actionlint when it is there, else by an own minimal check (no tabs, YAML
  reads, `on`/`jobs`, `runs-on` and `steps` per job or a reusable `uses`,
  `run` or `uses` per step, `needs` known, `${{ }}` closed); the report says
  which of the two checked. New dependency: `yaml-rust2`.
- `release-check --config FILE`: everything to check before a release, one
  command for every project (docs/release-check.md): a clean tree on the
  right branch, pushed, with the `must_merge` branches merged; one version in
  the Cargo.toml files of the workspace, the PKGBUILD and the metainfo (a
  conflict names its files); a dated CHANGELOG section of the version with
  nothing left under Unreleased; the tag not there yet (or, `--after`, there,
  annotated and signed, here and on the remote); `merge-sanity` when this
  brighella has it; the project's commands through heavy-run, each with a time
  limit and a log. One table and the exit code; `--dry-run`, `--only`,
  `--json`. A working config for Arlecchino 2.1.0 in
  docs/release-check.arlecchino.example.toml. Logs must stay outside the
  repository, and after the commands `tree-after` checks that they left the
  tree as they found it.
- `po-status --dir PO_DIR [--pot FILE]`: by language, all strings,
  translated, fuzzy, untranslated, obsolete, `msgfmt -c`, and what the
  template has that a file lacks; the suspicious entries: placeholders
  (printf, Qt, braces), rich-text tags, endings and newlines, a translation
  far longer or shorter than its source, and msgmerge's guesses (a fuzzy
  entry far from its old source, a neighbour's translation copied, the
  English of another string as in «Allow» → «yellow»). Our own .po parser; a
  control catalog makes a check that misses its case BLIND
  (docs/po-status.md). On Rexon: 9 languages complete; it found «Switch to
  SDDM…» translated with another sentence in de, es, fr (fixed since).
  Plural forms are checked one by one against their source; CJK is told by
  the header or by all translations.
- `pre-review`: the kinds of mistakes Codex kept finding in our pull requests,
  looked for in a branch before the pull request: only the added lines of
  Rust files (diff against the merge base with `--base`, origin/main by
  default), each with its function around it. Fourteen kinds: first page
  only, a cut result called complete, unknown taken as 0, a swallowed write
  error, stale state, look-alike identity, relative paths into another cwd,
  a path told by its `/`, same-name collisions, non-atomic replacement,
  env against config, a key overwritten in a loop, hand-quoted shell
  scripts, guessed parsing of another program's output. A finding names the
  Codex note it comes from; `// pre-review: allow KIND — reason` silences one
  on purpose. `--replay PR…` runs the rules on the diffs Codex reviewed: on
  #34–#60 they would have caught 28 of 51 notes (25 for the right reason);
  what stays with Codex is in docs/pre-review.md.
- Codex review notes on #34–#54 checked on main and the real ones fixed:
  `notifications` reads a PR's review comments always (a reply in an old
  thread was missed); `machine-health` and `load-watch` take an unread
  MemAvailable as unknown, not 0 (it blocked every run); `load-watch` reports
  log write errors; `upstream-dupes` is INCOMPLETE when a search matched more
  than the page read; `jar-info --risk` keeps one method's http:// and sms://
  calls apart; `pascal-twins` makes its paths absolute for the compiler and
  finds a unit used from an `{$I …}` include; `weblate-watch` accepts pages
  without `count` read to the end.
- Subcommands are one table (`src/commands.rs`): a new one is one line
  there, not a check in each binary plus a usage line; `brighella --help`
  now lists `grade` and `autoplay` too, a project's robot all the
  subcommands it knows.
- `jar-info` asks Arlecchino whether a jar is a MIDletPascal program
  (`arlecchino pascal-check --json`, one run for a report or the whole
  `--summary`) instead of deciding it alone: its verdict decides, with the
  compiler's version, obfuscated or not, and the roles of the classes it
  identified (`roles  FW midlet, g program`), so an obfuscated program whose
  runtime was renamed (`kaleostra.jar`) is MIDletPascal now. The arlecchino:
  `--arlecchino BIN`, `[tools] arlecchino` of the jar-index config, of the
  corpus, then `PATH`. The own check by the runtime's class names stays as
  the fallback (`--no-arlecchino`, no arlecchino, an arlecchino that fails);
  every report says who answered, and a jar where the two differ is shown
  as `disagree`. On our index: 8 MIDletPascal jars before, 9 after
  (kaleostra), no other change.
- `land`: a stack of our own pull requests. `--plan` only looks: CI,
  mergeable, the conflict with the current base found locally (`git
  merge-tree`; only `CHANGELOG.md` or in code, with the files), Codex notes
  nobody answered, and an order to merge in (a stacked PR after its base,
  fewer shared files first). `--apply 32,34,35` takes exactly that list in
  that order: rebase on the fresh base (a `CHANGELOG.md`-only conflict keeps
  both sides, any other stops), `--force-with-lease` push, wait for the CI,
  stop on red or on an unanswered Codex note newer than the last commit,
  `gh pr merge --squash --delete-branch`, wait for the next one's mergeable.
- `brighella notifications [--since 12h] [--all] [--json] [--mark-read]`:
  what GitHub notified us about, per notification with what actually
  happened since we last looked — merged or closed, Codex findings (how
  many, P1/P2, file:line), a person's answer (who, its start), a bot
  asking for a rebase, red CI — grouped as "to act on" and "for
  information"; Codex review summaries and usage limits, the approval
  notifier and our own actions are counted on one "hidden" line. A thread
  that could not be read in full is marked incomplete, never empty. Marks
  nothing read without `--mark-read`.
- `brighella codex-review [--repo OWNER/REPO]… [--json]`: Codex's review
  comments on our open pull requests — priority, file:line, gist, whether
  we answered in the thread, and "maybe fixed" when a newer commit touches
  the file; sums up how many are without an answer.
- `brighella load-watch [--every 120] [--log FILE] [--warn-temp 88] [--hot-temp 92] [--once] [--json]`:
  a night watch over load and heat. Every N seconds one line, in the format of
  the shell loop it replaces plus new fields: `HH:MM load=… temp=+…°C mem=…G
  heavy=N(kind:n,…)` (CPU temperature from hwmon k10temp Tctl / coretemp
  Package without `sensors`, `temp=unknown` when there is no sensor, never 0;
  heavy jobs: cargo, rustc, linkers, javac, qemu), marked `WARN` / `HOT` past
  the limits. HOT for two samples in a row adds a `HOT for N min` line with
  the five processes that took the most CPU since the previous sample.
  `--crit-temp 95`: a sample at or above it is marked `HOT CRIT` and gets a
  `CRIT: top processes` line at once, without waiting for a second sample.
  `load-watch summary FILE` summarises a log, old lines included: peak
  temperature and load with their times, minutes at or above warn and hot,
  averages, the longest hot stretch, the CRIT samples with their times.
- `brighella machine-health [--json] [--strict]`: is this machine fit for a
  run — the running kernel has its modules (`/usr/lib/modules/$(uname -r)`;
  a kernel update had taken them away and an NTFS disk would not mount), a
  reboot is pending (a newer kernel of the same flavour installed, or the
  running systemd not the installed one), kernel-modules-hook is
  installed with `linux-modules-cleanup.service` enabled, CPU temperature,
  load per core, MemAvailable, free space of `~/build` and `/tmp` (on a
  tmpfs by its size: warn below 10 %, fail below 2 % or 1 GB); each check
  `ok`/`warn`/`fail` with what to do, limits on the command line. Exit code
  0, 1 (a warning, with `--strict`), 2 (a failure). `--all` and `--scenario`
  run the checks first: a failure stops the run with its reasons before any
  stand starts, warnings are printed and the run goes on; `--skip-health`
  runs anyway.
- `j2me-check --suite`: a `cargo-test` suite runs `cargo test … --
  --show-output`. libtest kept the output of passed tests to itself, so the
  `SKIP:` line of a test that skipped its fixture and returned never reached
  the log and the suite was OK: Arlecchino's determinism suite with a
  broken javac read `OK, 2 passed, 0 skipped`. A `filter` of `--nocapture`
  (the workaround) or `--show-output` is not doubled.
- `upstream-dupes`: before an issue or a pull request is filed elsewhere,
  looks for the ones already there that say the same — `--where
  github:OWNER/REPO` (issues and PRs, open, closed, merged),
  `gitlab:HOST/GROUP/PROJECT` (issues and merge requests, anonymous or with
  the upstream-status token), `bugzilla:URL[/PRODUCT]` (open and closed
  bugs, with the upstream-status API key from the keyring), and
  `archflyspray`, told as not supported (bugs.archlinux.org is a static
  copy without a search) with where to look instead. Candidates are ranked
  by the weighted share of the query's significant words in the title or
  text — a word rare among the candidates weighs more (IDF), a synonym
  counts too (built-in groups such as upgrade/update, remove/delete/missing,
  crash/segfault/SIGSEGV, plus `[dupes] synonyms`), and searches with a
  synonym swapped in find reports in other words — plus a bonus for the
  whole phrase; an Arch GitLab issue moved from Flyspray
  shows its old `FS#`. A tracker that did not answer every search makes the
  result `INCOMPLETE` (exit 3), never "nothing found". `--from-config NAME`
  takes the trackers from `[dupes]` of the upstream-status config. Read
  only: nothing is created or commented.
- `j2me-check --suite`: a `pascal-twins` suite compiles our own Pascal
  programs (`.pas` / `.mpsrc`) with the MIDletPascal compiler of this
  machine, feeds the class files to Arlecchino's `pascal-check --json` and
  checks what each source's `expect:` comments say: the compiler version,
  the classes' roles, functions and their result slots, procedures, the
  counters of a method (booleans, string copies, …), the built-ins inlined,
  or `not-pascal`. A unit a program uses is compiled first; `{ mode: -m2 }`
  gives a source its compiler options. Its built-in controls spoil the
  class files of a source that passed — an `iinc` in `M.R`, `M` moved into a
  package — which must not be recognised, and turn its version, which must
  fail. Our twins are in `tests/fixtures/pascal-twins/`.
- `weblate-watch`: the strings still waiting in our translations on Weblate
  (Hosted Weblate by default), read only: per translation of
  `~/.config/brighella/weblate.toml` its statistics (total, per cent
  translated, fuzzy, failing checks) and every unit untranslated or needing
  editing — id, context, source, current target, location — page by page.
  `--since-last` lists only the units not shown before (memory in
  `~/.cache/brighella/weblate-state.json`), `--tsv` writes
  `id\tsource\ttarget` for translating, `--json` everything. The API key
  comes from the keyring and never shows up in arguments or output; failed
  calls are tried again, and a translation not read whole is `incomplete`
  and keeps its memory.
- Scenarios: `do = "reboot"` reboots the VM stand's machine in the middle of a
  scenario (`[stand] vm` with a `disk`): the run writes into its own layer
  over the disk instead of `-snapshot`, the guest robot stops after the
  step, the guest runs `systemctl reboot` (a hard reset after the step's
  `timeout`), the agent comes back by itself through an autostart entry, a
  new boot id is required, and the robot goes on at the next step with the
  window started anew. The report holds every boot; with `--no-vm` the step
  fails. A UEFI machine keeps its run's variable store across the boot (the
  same qemu is reset). A guest that does not come back (no desktop or agent
  in `boot_seconds`, the same boot id) fails the run with that reason and
  the reports of the boots before. See `docs/robot.md` (Bazzite KDE → GNOME
  → KDE).
- `[stand] vm`: `uefi = true` in a machine's description boots it with the
  OVMF firmware from a per-run copy of its variable store (`ovmf-vars.fd`
  of the machine's folder, or the firmware's empty one): installed
  image-based systems (Fedora Kinoite, openSUSE Aeon, Vanilla OS, NixOS,
  SteamOS) boot only in UEFI mode. The machine's own files are never
  written.
- `[stand] vm_only`: the robot inside the machine (`--vm-guest`, a live run
  there) runs the scenario; it was skipped there as off its machine, so a
  `vm_only` scenario never ran anywhere.
- `j2me-check --suite`: an `engine-order` suite decompiles the same jars
  with several Arlecchino engine lists (`[[suite.variant]]`: another order,
  an engine more or less) and compares each with the reference on the
  gate's numbers — isolated errors, whole-tree errors, classes still
  failing, semdiff — by jar (`engine-order.md`) and in total; a variant's
  `claim` (`not-worse`, `better`) must hold. Its built-in negative control
  cuts the reference down to one engine and requires it to be judged worse.
- `brighella grade …`: the name guesser's grades and the J2ME corpus
  stand's tools, formerly Python scripts outside the tree: `metrics` (a
  names.map against the real names of an open-source build), `truth` (that
  truth from ProGuard's mapping and the debug build), `twin`, `ewj`, `map`
  (against a person's names of a twin game), `corpus-sum`, `corpus-table`,
  `code-quality`, `jar-strings`, `version-match`, `antenna-pp`, `mpgram-lang`,
  and for twin games `twin-truth` (a twin map as a truth), `twin-map` (the
  person's names written over a port-rust map) and `pack-texts`.
  `right-wrong` prints the JSON line a `[[grade]]` of `j2me-check --audits`
  reads; `self-test` spoils a known case and fails when a spoil goes unseen.
  The outputs are those of the scripts, byte for byte.
- `upstream-status`: a summary of our pull requests, merge requests,
  issues and bugs in other projects — GitHub (`gh`), GitLab instances
  (`glab`), Bugzilla (REST) — grouped by what needs doing: merged/closed
  since the last summary, a person (not a bot) answered (with the first 200
  characters of it), needs a rebase, CI red (marked when their base branch
  is red too), needs a look (whatever the rules cannot settle: a bot-like
  login not on the bot list, changes requested, closed without a merge, a
  changed title, an unknown state, a part that could not be read),
  unchanged. The last line accounts for every item checked. Keys come
  from the keyring (`secret = { service = "…" }`, `src/secret.rs`): with
  one, Bugzilla finds our bugs by itself (reporter, CC, commented); the key
  and our login never reach a child's arguments, the report or an error.
  A PR in conflict or long quiet gets a hint whether it is still needed
  (`superseded?`, `still needed`, `unclear`): are the files it changes and
  the lines it fixes still in their base branch; `--staleness OWNER/REPO#N`
  checks one. A state file
  remembers the last look; a failing or hanging source is named and the
  others still report. `--json` for scripts.
- `upstream-main --config FILE`: is our merged change still in the other
  project's branch, and does it work there? One `[[check]]` per merged pull
  request: `contains` (a file or directory of the branch has a text or a
  regular expression, or with `absent` no longer has it) and `commit` (a SHA
  in the branch's history, or a title, which survives a squash) through the
  forge's API — `gh api` for GitHub, the REST API for GitLab instances, `git`
  for a local repository — and, with `--build`, a kept shallow clone, a build
  through `heavy-run` and a verify command judged by its exit and output.
  Every line is `ok`, `FAILED` or `error` (could not read — never a verdict);
  negative controls (a text no file holds, a title no commit has, an output
  the verify cannot have) must fail, or the check is `BLIND`; a check that
  proved nothing (only a skipped build) is `unverified`, exit 5. The build
  is pinned to the commit the light checks read. `--only`, `--json`;
  docs/upstream-main.md and a working example with real merges.
- `agents`: what the background agents on a machine are busy with, in one
  table (docs/agents.md). Every worktree of the configured repositories
  (`agents.toml`): branch, commits on top of its base, changed and untracked
  files, minutes since the newest file or commit, pushed or not; the heavy-run
  jobs (running and queued), cargo, rustc, linkers, podman, qemu and test
  binaries, each tied to the copy it runs in by its working directory; load
  per core, `Tctl` and available memory. A state from honest signs only
  (`testing`, `building`, `queued`, `committed`, `editing`, `idle`,
  `unknown-base`, `clean`…), `--json` for programs.
- `jar-info NAME_OR_PATH…`: finds our J2ME jars by a part of their file
  name, MIDlet-Name or vendor in an index of configured folders
  (`~/.config/brighella/jar-index.toml`, kept fresh by folder mtimes,
  `--reindex`), and tells their path, sha256, copies, manifest, classes,
  what made them (MIDletPascal by its runtime classes, never by the manifest
  alone; MobileBASIC; Java, obfuscated ones "undetermined"), the frameworks
  (Mobile Processing, Hecl, Kahlua, J2ME Polish, LWUIT, ExEn as "probably")
  and 3D APIs (M3G, MascotCapsule) they use, and our status: corpus entries,
  recordings, scouting results, work folders. `--summary` counts the whole
  index by maker and framework. See `docs/jar-info.md`.
- Stand: a `window_shot` step takes a picture of one X window found by its
  `WM_CLASS` (as `[stand] x_class` finds it, with or without AT-SPI), cut from
  the stand's screen by the window's own geometry and saved as `<name>.png`;
  with `contains`/`lacks` (and `ocr_lang`, e.g. `"eng+rus"`) it reads that
  picture with tesseract and judges the text of that window alone. No such
  window, nothing read, or a missing/forbidden text turns the step red. It
  replaces `import` + `magick -crop` + `tesseract` by hand in a `stand_run`.
- `stand_run`: `{app}` (the application's binary) and `{home}`, `{config}`,
  `{data}`, `{cache}`, `{state}` are filled in the command, shell-quoted when
  needed — one function shared with the session stand — so a scenario starts
  the same application again (`{app} --page settings`) without a hard-coded
  path.
- `package-watch`: re-checks the cases that wait for a package. A TOML file
  lists `[[watch]]`es (pacman packages, a command run through `heavy-run`
  with a time limit, `expect_exit`/`expect_output`/`expect_no_output` as
  substrings or regexes, `on_pass`, `min_version`); a watch runs when
  `pacman -Q` shows its versions moved since the last run (state in
  `~/.local/state/brighella/package-watch.json`) or with `--force`, and says
  `PASS`, `still failing` or `error` (did not start, exit 126/127, time
  limit); the others say `unchanged` with their last result. Two controls of
  the judge run first: an impossible expectation must stay failing (exit 4
  otherwise). `--init` records a baseline, `--dry-run` shows what would run,
  `--json`. `--updates FILE|-` lists the pending updates (`checkupdates`,
  `pacman -Qu`, `yay -Qu`) that concern us, with the notes of the watches
  and of `[[relevant]]` entries. Versions compare as pacman's `vercmp`.
  Examples of a pacman hook and a systemd user timer: docs/package-watch.md.
- `jar-info --risk`: tells, from the class files and without running
  anything, where a J2ME program sends SMS (`javax.wireless.messaging`,
  `sms://`, Siemens/Samsung SMS, MIDletPascal's `SM.send`), opens the
  network (`Connector.open` with `http://`, `socket://`, ..., MIDletPascal's
  `H.L` openHttp), calls or opens links (`platformRequest` `tel:`/URL) and
  touches contacts, files or the location: per calling `Class.method`, with
  the numbers, URLs and SMS texts written as constants next to the call (an
  address completed at run time by its constant start), addresses in other
  strings, SMS-number manifest attributes, and one summary line ("sends SMS
  to 1 number (…), opens 2 URLs" or "no risky API"). MIDletPascal runtime
  and library code is followed to the program's call; `--json` too. The
  class parser keeps the string constants and calls of every method body in
  code order (`ClassInfo::code`). See `docs/jar-info.md`.
- `j2me-check --suite … --update-recordings`: a `replay-list` recording
  that no longer replays is recorded again from the same events with the
  midp-rt under test (`replay --hashes-out`); the new file replaces it only
  when two independent replays of it match, the old one kept next to it as
  `<name>.before-<date>.json`. A recording that does not match twice stays red
  and untouched.
- `j2me-check --suite`: a `midp-rt-fresh` suite checks that the reference
  midp-rt (the suite's `midp_rt`, else `[tools]`) is the build of
  Arlecchino's tree (`source`): the same bytes as
  `midp-rt/build/midp-rt.jar`, and that build no older than its sources. A
  stale reference is red and says what to run; its built-in negative control
  lays an outdated copy in its place and requires it to be caught.
- Session stand: a foreground `run` waits at most its step's `timeout` (at
  least 2 minutes); a program still running then — one waiting for a
  notification's answer nobody gives — is stopped with its group and fails
  the step instead of hanging the whole run.
- Scenarios: `words` finds an element by a whole word of its name or
  description (case-sensitive, any of a list). With `assert … gone = true` it
  checks the register of a translation: a German window that says «Sie» uses
  no informal «du», «dein», «euch» on a page.
- `untranslated`: a phrase of another Latin-script language holding one word
  an English interface also uses («Bei jeder Anmeldung ein neues Video»,
  «Mostrar ao fazer login») is not English any more — it needs an English
  function word too, or interface words for at least half of it.
- `j2me-check`: every check proves it can fail. The corpus check runs
  `port-check --self-test` (the port's output and the reference spoiled in
  known ways must each diverge as they must): a MATCH whose self-test is
  not `OK` is `blind` (exit 4), the port columns say `MATCH ✓`. The readable
  port is built `--readable on --tidy on`, the plain one with both off, as
  Arlecchino's names-check. `--suite`: a `command` kind (any command with
  `setup` steps, judged by its exit, lines and `[[suite.metric]]` numbers
  with bounds) and `[[suite.control]]` negative controls for every kind —
  the check on a spoiled input (a stale runtime, a recording with a spoiled
  frame hash: `spoil`) must fail, for the reason in `because`, within
  `within_s`, or the suite is `BLIND`. Built in: a `replay-list` spoils a
  frame hash of a recording that replayed, `wine-media` runs the self-test
  without the DLLs. `cargo-test` takes `package` and `test = "lib"`.
- `j2me-check --suite [NAME…]`: checks of Arlecchino's runtimes besides the
  games' ports, as `[[suite]]`s of the corpus file — `cargo-test` (a named
  fixture test of Arlecchino: sound lengths, player events in midp-rt and the
  port; a skipped fixture fails), `replay-list` (recordings replayed with the
  midp-rt under test, a failure replayed with a baseline: old or new) and
  `wine-media` (the Windows build's `media selftest` and `media convert`
  under Wine give the Linux build's bytes). One table, `summary.md`.
- `j2me-check --audits` and `[game.audit]`/`[[grade]]` in the corpus file:
  Arlecchino's `float-audit`, `device-audit` and `variants` with what they must
  answer and their self-tests, `float-audit --port` on the port the check made,
  and name-guesser grades with bounds; `audits/audits.md`/`.json`, exit 3 when an
  answer moves or a self-test goes blind (docs/robot.md).
- `autoplay`: mode `palm` — the automatic player on the original of a Palm
  OS game (EDGE) in the deterministic emulator (`cp-uarm --deterministic`).
  A cell keeps a session file (`save-session`; a run from it keeps the
  game's memory frame for frame), a round starts two emulators from the
  chosen cell and plays meaningful actions (walk to a tile under the
  camera, talk to or hit a creature, open a door, answer, pick up, rest, cast;
  when the hero is hit he stops walking and hits back), reading
  the game's memory between them (map, tile, hit points, level, experience,
  gold, things, every quest's stage, variables; kills and maps seen are
  counted along the path). Hints may name tiles to walk to (`target: MAP X
  Y`) and Palm macros (`tap X Y; wait N; answer N`). `autoplay export --cell
  milestones` writes etalons in edge-port's format (boot script + path,
  recorded by `playthrough.py record` from a cold start), keeps them only if
  their end is the cell and two replays agree; `autoplay edge-check` runs
  `edge-check` of the port on them. See docs/autoplay.md, "Palm".
- `edge-check`: three more actions of the original — `key K` (an arrow key's
  "DoButton!"), `field_tap X Y` (a tap on the world view that turned or moved
  the hero, without a path) and `reload_world` (the world's pictures loaded
  again without a teleport). With `--frames` the port draws the original's
  screen in a run of its own, from the etalon's playthrough (`--original
  NAME.json`), and a port's hashes may start at a later tick
  (`"first_tick"`): the ticks before it are left out.
- `autoplay`: an automatic player for J2ME games that plays for hours without
  a person (Go-Explore). On an Arlecchino port it forks the deterministic run
  at a tick into many branches of keys, reads the port's statics through a
  probe generated from its sources, and keeps an archive of cells (tuples of
  expressions from the game file: map, tile, quests…) with the shortest key
  path to each. The end of the game is an expression; paths are exported as
  the next chapter `pN.json` and kept only if `arlecchino check-chapters`
  replays them in the original. Two more goals: `goal = "coverage"` (new code
  of the port: coverage sites in every method and branch, a report of methods
  never run and stubs reached, `witness --site` for a recording that reaches
  a site) and `mode = "original"` (no port: midp-rt runs with the state
  observer). Hints in a file (`prefer`, `avoid`, `macro`), reports in
  `ХОД.md` / `ход.json`, and a systemd --user service that plays a queue of
  games (installed, not enabled, by `autoplay install-service`). See
  docs/autoplay.md.
- `j2me-check`: J2ME games and their ports in one command. For a corpus
  (`~/.config/brighella/j2me-corpus.toml`, outside git): Arlecchino's
  `decompile` (once), `port-rust` with readable names and without, both
  built, `port-check` of both against every recording, names-check (the
  names must not change a verdict) and `determinism-gate.sh` on the jars; a
  table in `report.md` / `report.json` (game, recording, version, ticks,
  events, `todo_ai`, verdicts, the first divergence with its key and
  pictures), exit code as `port-check`'s. `--scout JAR…` for a game without
  recordings: manifest, classes, the platform API it calls against the
  `port-rust` API table, 3D / network / vendor APIs, a run of the original in
  midp-rt under det-v1 with robot keys (a playthrough, replayed with
  snapshots), a trial `port-rust` and build, its missing API, and the trial
  port against the robot's run; `--scout-catalog` and `--scout-summary` for
  many jars (which API is wanted by how many games). Every run silent and
  offline, every step under a time limit. `--texts`: signs of a story with
  choices in a jar's texts (hero or class choice, several heroes, campaigns
  for sides, class change, choices, endings, unlocks), decoded from UTF-8,
  UTF-16 or Windows-1251, with quotes, in the summary.
- `playthrough`: reads versions 4 (the glyph set in `env` "text"), 5 (pointer
  events with their point) and 6 (`rms`: the file record store and the
  stores a run started with); the report shows them, and the last event
  before a divergence names a pointer event's point.
- `playthrough record`: pointer events in a robot script (`key =
  "POINTER"`, `x`, `y`, a drag with `to`), placed in the window by the facts'
  `screen_origin`.
- `edge-check`: a port of a Palm OS game against every recording of the
  original in a folder (`--etalons`). Reads the `palm-playthrough` format
  (version 1, and the `palm-playthrough-hashes` files of its replays) and
  the timelines of the game's state; extracts what each tap of the original
  meant from its developer journal (walk to a tile, talk, answer) and gives
  it to the port (`--port-bin`), then compares the state step by step (map,
  tile, HP, mana, gold, XP, level, class, stats, name — `--keys`) and the
  events (map, talk, items). With `--frames` and a port that draws the
  original's screen (`--original`) also frame by frame, with the pictures of
  the first differing frame. A table in `report.md` and the same in
  `report.json`; exit code 0 / 3 / 1 — all matched / a divergence / no
  verdict.
- `playthrough`: the pictures of a differing frame (`pair_pictures`) are a
  function of their own, shared with `edge-check`.
- `playthrough compare` names the last recorded key before the first
  differing tick and, when the run's hashes file says so, why the run
  stopped early; with `--frames-recorded DIR --frames-run DIR` it saves the
  differing frame of both sides and a picture of the differing pixels
  (`--out`). For comparing a port of a game with the original's recording.
- `playthrough record|replay|compare`: playthroughs of games. `record` plays
  a robot script of keys with XTest into the application's recording window
  on an X display of its own (with a window manager, so the window takes the
  keys) and stops it; `replay` runs the application's headless replay N
  times and compares every run with the recording, frame by frame, naming
  the first tick that differs; `compare` does that for any hashes file. How
  to record and replay is a fact of the application:
  `App::playthrough_runtime`, or `--runtime FACTS.toml` for the `brighella`
  binary. Reads the `midp-playthrough` format version 2 and reports the
  runtime's `scheduler` with every recording and replay.
- `scroll` (over an element of the tree) turns the wheel over the middle of
  the part of it in view — cut to the window, to its scrolled area and to
  the ancestor that clips it — not over its whole middle: a row whose lower
  part is under the bottom of a 700 px window had its middle below the
  window, and the step failed with "the wheel point … is outside every app
  window". Nothing of it in view fails the step with its place.
- `no_overlap` with `ink`: a row of a line's box that stands out from edge
  to edge is no letter — the bottom of a picture above a title. It parts
  the bands of ink like an empty row, and the plain background is looked
  for in the other rows. The bottom 12 rows of a wide picture glued to a
  Wallhaven tile's title "1920 × 1200" left the card's background under
  half of the box, the box was kept as read (38 px high for a 19 px
  title), and the title was taken for text drawn past its element.
- `no_overlap` with `ink` walks the tree again after reading the screen and
  reads once more (up to four times) while the cards in view changed under
  the read: a grid whose previews were still arriving had the "⏳" of a
  tile in the tree and its picture on the screen, and a word read in the
  picture was taken for text drawn over the "⏳".
- `[[stand.store_item]]` takes `preview` and `file` — files of the tree for the
  item's store picture and its downloadable file. The application stages them
  where a download would have put them, so a store card shows a real picture
  and has a real file with no network (Rexon: a 4K wallpaper with a small
  preview for its large view).
- `[[stand.file]]` may copy a package file of this machine on the ordinary
  stand too: `from = "/usr/lib/…"` or `"/usr/share/…"` (no `..`), read as it
  is there — Wine's own `aero.msstyles` for a Windows style import, without
  a copy of it in the tree. A machine without that file skips the scenario
  (exit code 5), as one without a desktop stand's programs.
- New step `own_pictures`: every card wholly in view shows a picture of its
  own. The application names the files a card's picture may come from
  (`App::card_picture_sources`); the robot matches each card's picture box
  on screen against them. A card showing another card's file fails with both
  names; cards that look alike while each shows its own file are a note (the
  source serves one file for several items, or a series of near twins).
- `[stand.network]`: the window talks through the stand's own CONNECT proxy,
  which holds back, drops or cuts the connections to the named hosts by a
  seeded plan; its log is `network.log` in the report directory. Pictures in
  JPEG, GIF and WebP are decoded too.
- New step `reachable` (`name`/`role` of one element): it is in view, or a
  vertical scroll bar of its window brings it into view. Only the bars are
  moved (their action, else their value), never the wheel: a list without a
  bar, taller than its place, fails with "… is reached only by the mouse
  wheel: its list has no scroll bar" — the lower rows a touchpad without
  scrolling cannot get to, which the other steps reached by turning the
  wheel themselves.
- `no_overlap` with `ink` holds the ink of each line read against its
  element, not the box tesseract drew round it: specks near a title (the
  rounded corner of the button below, the edge of the picture above) no
  longer stretch the line past its element. One line read by several passes
  counts once in its element's allowance.
- `console_user` for a console machine: the agent, `setup` and the robot run
  as that user (sudo without a password, lingering), not root — uwsm refuses
  root. A VM scenario's `[[stand.file]]` may copy a guest's file from
  `/usr/share/` (Hyprland's example config).
- `gpu = "gl"` is `"virgl"`; `render_node = "/dev/dri/renderD129"` picks the
  host's GPU that draws the guest.
- `session = "login:gdm"`: on an installed GNOME machine GDM's own automatic
  login logs the person in; `login:env XDG_SESSION_TYPE=wayland
  gnome-session` is a GNOME desktop, not sway. The getty autologin drop-in
  sorts after a live ISO's own.
- A `session = "here"` notification button without an action is pressed by
  the keyboard, else by the VM host: the guest's channel takes `POST /click`,
  `/keys` and `/click-text` (the host reads the screen with tesseract and
  clicks the phrase).
- A VM run brings back the run user's whole journal of the boot
  (`collected/journal-uid.txt`), where a session's own systemd manager logs.
- `full_text` scrolls a card title cut by the bottom of a small window into
  view before reading it (an item crossing the window's edge, or a scroll
  bar reaching under it, no longer counts as wholly in view).
- `[stand] window_kind = "appimage"` (or `"package"`): a scenario for one kind
  of `--window` only; the other kind skips it.
- OCR reads a window in Polish or Portuguese with tesseract's `pol` or `por`
  (with `eng`), when installed.
- Live OCR: a step with `ocr = true` and `only = "both"` (or `"live"`) runs in
  a `--live` run — it reads only the picture of the application's active
  window, clicks or turns the wheel only while an app window is active and
  the point is inside it (another program in front fails the step, nothing
  is clicked), and clicks only the texts of the scenario's new `live_allow`.
- New step `no_text` (`ocr = true`, stand only): no line on the screen reads
  like the target — every OCR scale, low-confidence lines included, a
  misread letter forgiven ("Untitied"). With `notches` it scrolls the main
  window down after each screen until the screen stops changing (or
  `max_rounds`, default 30): the stand-in title of an empty card nowhere in
  a whole grid.
- OCR reads the screen a fourth way, a white top-hat: light text kept
  against whatever lies under it — a caption over a light preview, a pale
  title over a grey gradient — which the other three missed.
- A `key` step reports where the focus is on the accessibility bus after the
  key (or that no element has it): a Tab walk shows every stop, and a stop a
  screen reader never hears of.
- New step `guest_run` (only with `[stand] vm`): a shell command in the
  guest — exit 0 within the timeout and `contains` in its output, or
  `background = true` to start it for the rest of the run (a screen reader
  whose speech log a later step reads). Outside a guest it is SKIPPED.
- `[stand] env` wins over the application's stand defaults: a scenario that
  sets `REXON_FIRST_RUN = "force"` gets Rexon's first-run wizard (the
  application's `never` used to override it).
- A machine's description takes `cache` (guest folders packed after the
  first `setup` and unpacked before it on later boots: a slow line downloads
  packages once) and `console = true` (a text console with a shell logged
  in, an install ISO). `--vm-console NAME` boots a machine and runs the
  scripts of `<out>/cmd/` in it.
- A session scenario runs in a virtual machine (`--vm NAME` or its
  `[stand] vm`); uwsm and sway-systemd come from the installed packages when
  `BRIGHELLA_SESSION_ASSETS` is not given. Two kinds for a VM guest only:
  `login:<command>` — a real login on a console by autologin (niri-session,
  Hyprland, sway…), and `here` — the guest's own desktop, whose notification
  is found on the screen (accessibility) and whose button (`name`) is pressed.
  `run` takes `program` (another program of the session, `{app}`/`{home}`…
  filled in).
- `--all` exits with 5 when every scenario was skipped: a run that checked
  nothing is not a pass (it was 0).
- `[stand] session = "<kind>"`: a login session of its own instead of the
  window — its own `systemd --user` and session bus, a headless compositor
  started as sway, sway with Arch's systemd snippet, sway-systemd (also with
  a late autostart target), sway under uwsm, sway with `dex -a`, labwc (bare,
  with its session target, under uwsm), Wayfire, river, niri or niri as its
  systemd service. `sync_args` runs the application before the session;
  `beacon` swaps the program of a record and of the application's managed
  block for a beacon. New steps `starts` (how many times, by the unit or
  not), `run` (the application in the session), `notification` (a stand
  notification service; `key` presses a button) and `clipboard`.
- `file` takes `lacks`: texts the file must not hold.
- `[stand] vm = "lmde"`: the scenario runs inside a virtual machine of its
  own (`<vms>/<name>/brighella-vm.toml`: ISO with its sha256, disk with
  `-snapshot`, memory, screen, the terminal keys, `setup`). The robot boots
  it with user networking only, takes it with a `flock` and never touches a
  qemu of somebody else (`--vm-wait` waits, otherwise SKIPPED), starts a
  guest agent through one typed line, delivers itself, the scenario and
  `[stand.deliver]` (`appimage`/`package`, the newest of a `*`, sha256
  checked) and runs the scenario inside (`--vm-guest`: the guest session's
  accessibility bus, its whole screen as the stand's). The guest's output,
  `collect` files and journals come back before the machine goes down.
  `--no-vm` runs such a scenario on this machine's stand; `--all` does so
  unless `--with-vm`.
- A VM machine may have `debs = "folder"`: packages delivered before
  `setup`, for an offline install of the robot's programs. QMP without a
  picture (egl-headless) falls back to the machine's VNC socket.
- A VM machine may have `gpu = "virgl"|"venus"` (virtio-vga-gl through the
  host's GPU, `-display egl-headless`). `[stand.deliver] files`: more files
  next to the scenario delivered beside it. `desktop = "cinnamon"` with
  `[stand] vm`: the guest session's own desktop is the stand — the robot
  inside writes `[[stand.file]]` into the guest's home, sets the session's
  plain `background`, starts the delivered waywallen (an AppImage unpacked)
  and the display client, and runs the desktop steps there.
- The VM stand's package cache, `<vms>/pkg-cache.toml`: apt-cacher-ng in a
  podman container of its own (nothing installed on the host), data in
  `<vms>/.pkg-cache/apt`; the guest's apt goes through it, https sources
  included. `seed` folders of packages the host already has are handed to
  the guest's apt before it downloads.
- A window that never reaches the accessibility bus is reported with the
  reason when its Qt GUI library has no AT-SPI bridge (an AppImage's
  bundled Qt built without it).
- Desktop stand: `[stand] display_spawn = "stand"` — the robot starts the
  display client itself (the manifest says `spawn = "external"`), so it
  outlives the daemon; its output is the new `client` log. `[stand]
  background = "#rrggbb"` sets the desktop's own background as a root pixmap
  (`_XROOTPMAP_ID`; a compositing window manager paints the root black
  without one). New steps `stand_process` (`process = "daemon"|"client"`,
  `stop = "TERM"|"KILL"` to that process only, or `start = true` with the
  same command line and log) and `x_window` (every X window of `x_class` is
  `normal`/`iconic`/`withdrawn` by its `WM_STATE`; a withdrawn one is not
  viewable).
- `[stand] screen = [w, h]` sets the stand's screen, `panel = N` takes a
  panel's strip off its bottom (`_NET_WORKAREA`), `window_manager = "openbox"`
  runs a window manager on the stand; `assert` takes `on_screen = true`: the
  element lies whole inside the free area.
- `color` takes `absent = true`: the colour must stay below `share` of the
  area at every look until the timeout; `not_black` is that for black (a
  black window over the desktop's wallpaper).
- New steps `file` (a path of the window's folders or absolute, `*` in the
  last part: exists with `contains`/`min_count`, or `gone`) and
  `desktop_entry` (keys, their translations for `language`, `Exec` that
  exists, `desktop-file-validate` errors; `except` for known findings).
- `[stand] tray = true` serves a StatusNotifierWatcher on the stand; the
  new step `tray` finds the window's icon (by id, title or tooltip), lists
  its menu, checks entries (`names`), clicks one (`menu`, through the safety
  door) or activates the icon.
- New step `relaunch`: the stand window is closed and started again, in
  another `language` if given, with the profile the first start left (or a
  fresh one, `keep_profile = false`): a cache written in one language and
  read in another shows up.
- Toolkit warnings in the window's output: the step `no_warnings` (since a
  `remember`, `except` for the known ones) and `[stand] warnings = "fail"`
  (or `"report"`) with `warnings_allow` judge `window.log` for binding loops,
  values of the wrong type and script errors. The stand window runs with
  `QT_FORCE_STDERR_LOGGING=1`.
- `[[stand.hold_lock]]`: the stand holds a package manager lock (`fcntl`,
  `flock` or a `file` that exists) at a system path for `seconds`, counted
  from the window's start or from the end of a step (`after`). New step
  `called`: a blocked call with these words came (or not), and with
  `after_lock` only after that lock was released; blocked calls are written
  with their times. `wait` takes `within_seconds`: the element appears at
  most that long after the previous step began.
- `[stand] distro = "debian"` (and `ubuntu`, `mint`, `lmde`, `fedora`,
  `opensuse`, `steamos`, `arch`) or `os_release = '''…'''`: the window reads
  another distribution's `os-release`; `[[stand.system_file]]` puts any file
  at a system path, read-only, through a throw-away overlay where its folder
  does not exist on this machine. Defects of Debian or Fedora are caught on
  an Arch machine.
- `[stand] window_args`: arguments of the window on the stand — `["-reverse"]`
  runs a Qt window right to left without a right-to-left translation.
- `focus` step (stand only): Tab, BackTab or an arrow is pressed until the
  element holds the keyboard focus; the focus must show (its band of the
  screen changes when the focus moves on) and `max_width` caps how wide the
  focus mark is.
- `position` takes `max_gap`: the element stands at most that many pixels
  from the other one — a status or a button next to its label, not pushed to
  the far edge of a wide window.
- `full_text` reads a Latin name with the English model alone and enlarges
  small text (a badge) six times: both were read as nothing or garbage. A crop
  not read whole is read again at other sizes.
- Looking for an element below the fold ends with the mouse wheel over the
  window when no scroll bar helps (a page whose bars have no rectangle): on
  a wait's second search, or on the first when no bar moved.
- `ink` forgives 0.6 of one line of text above or below an element (accents,
  badge edges), not half the element's height.
- New step `no_overlap`: the cards of a page and their parts do not run into
  each other — every part inside its card, no two parts of a card and no two
  cards overlapping (`slack` pixels forgiven); with `ink = true` (the stand)
  the text read off the screen over the cards in view also stays inside the
  rectangles the tree gives, which catches a text squeezed by its layout that
  draws over the element below.
- `rows` takes `slack`, reports a card pushed down within its row (its top
  not on the row's line) and looks again within the step's timeout while a
  grid is still filling.
- `--all` runs the scenarios of the folders one level down too
  (`tools/robot-scenarios/brighella/…`): one run for every scenario.
- A scenario whose `[stand] share` this machine lacks (a missing path, a `*`
  matching nothing) is SKIPPED, not run to fail on "not found".
- `[stand] web_page` on a desktop stand: the application's own wallpaper host
  (`App::web_page_host`) shows a web page instead of the waywallen daemon; its
  output is the new `host` log.
- `WallpaperEngine::fallback_daemons`: daemons tried after `waywallen` in PATH
  (a Flatpak app's launcher), started without `--plugin`.
- New step `accessible`: every control on screen has a role and a name a
  screen reader can say — no nameless sliders, no clickable fillers, no
  symbol-only or code-like names, no English in a translated window.
- The audit walks the keyboard in every section, not only the first: Tab stops
  until the focus comes back, Shift+Tab, controls Tab never reaches, and what
  is clickable but takes no focus. The audit also counts the items of grid
  cards, which Qt marks visible but not showing.
- Steps may press `BackTab` (Shift+Tab).
- `[stand] share` takes a `*` in the last part of a path: every match is shown
  (a cache file named by an account number the scenario does not spell out).
- `script` step: count the elements on screen whose names have letters of a
  writing system (no Cyrillic titles in an English window, and the like).
- `full_text` step: the names of the elements (card titles) are shown whole
  on screen — read with OCR inside each element's rectangle, not cut to "…";
  with `tooltip = true` a cut one passes when hovering shows its whole name.
- `not_blank` step: the picture of an element is really drawn (many colours,
  none covering most of it), not an empty or one-colour frame.
- `position` step: an element stands right of / left of / above / below another
  (side by side, at least `min_gap` apart) and/or wholly inside the window.
- `right_of`/`left_of` are one key for `assert` (the other element's name) and
  `position` (a name or `{ name, role, in }`); `min_count` serves `assert` and
  `script`.
- The accessibility robot of Rexon becomes a library and a program of its own:
  `brighella::run(app)` with one extension point (`App`), and the `brighella`
  binary for projects without their own facts.
- The stand answers `org.a11y.Bus` / `org.a11y.Status`, so applications built
  with AccessKit (egui and others) show up on the accessibility bus.
- Roles are read with `GetRole` when an application has no `GetRoleName`.
- `assert` takes `min_count`: at least that many matching elements on screen
  (every card of a grid, not only the first).
- A desktop stand with `window = true` takes `[stand] share`: the live folders
  are bound read-only into the window's HOME.
- `wait` with `gone = true` takes `seconds`: the element must stay away that
  long (a grid rebuilt on every update is empty for a moment).
- A `scroll` step pauses 15 ms between two wheel notches: notches sent back to
  back reached Qt as one burst and most were lost.
- `click_at` with `ocr = true` clicks `dx`/`dy` pixels from the middle of a text
  read on screen: a control that reads neither over AT-SPI nor with OCR, next to
  a line that does.
- A `scroll` step with `ocr = true` takes `until = "text"`: the wheel turns
  `notches` at a time until a line with that text is on screen.
- Items of a flat accessibility tree (Qt 6.8: list items straight under the
  window) are scrolled to: the window is the clipped area, the wheel turns in
  the item's column.
- New steps for pages of cards: `rows` (the cards of a row have one height
  and their buttons stand on one line), `placeholders` (no card shows the
  stand-in of a missing picture) and `scroll_bars` (every scroll bar in view
  runs along its view, none is left as a small square in a corner).
- The kind of window under test: `--window *.AppImage` is an AppImage. `compare`
  takes `<what>.appimage.png` for it when there is one (`--update-golden`
  writes that file).
- `compare` scrolls an element that is only partly in view into the middle of
  its area first: a wait that scrolled a loading grid could leave the card half
  under the edge, and the picture took the page above it.
- A `home_paths` step: nothing on screen spells out a home path
  (`/home/<name>/…` or the window's HOME) where a person reads `~/…`.
- `assert` takes `right_of` / `left_of`: the element stands beside another
  one (a picture next to the text, not above it).
- New steps `pictures` (every card on screen shows a picture that is not one
  colour, or the stand-in it draws while the picture is made) and `unique` (no
  two cards carry one `AccessibleId`); both take the size limits of `assert`.
- New step `fits`: no scroll bar of the main window can move — the page fits
  without scrolling; `[stand] window_size` gives the window the size of a
  maximized window on a smaller screen, `axis` picks the bars judged.
- The stand extracts an AppImage window into the profile (`TMPDIR`), so no
  `/tmp/appimage_extracted_*` is left behind after a run.
- `[stand] share` takes paths under `$XDG_CACHE_HOME/` and the other XDG
  folders: the stand gives the window XDG folders of its own outside HOME.
- The body text of a pop-up question is not taken for a card title: a button
  is found by the question's title again.
