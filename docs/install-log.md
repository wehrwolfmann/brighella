# Reading an installation window: `brighella install-log`, `do = "install_log"`

A desktop installer shows two layers of text in its operation window: its
**own lines** in the interface language — the steps (`🔍 Checking: 43
packages + 9 from the AUR`), their results (`✅`, `⚠️`, `❌`), the summaries
(`⚠️ Some AUR packages didn't install (6 of 9): …` and, indented under it,
`✅ Installed: …`, `Reason: …`) — and, indented by four spaces, the **output
of the programs** it runs (pacman, makepkg, the AUR helper), in whatever
language they print. To see what went wrong somebody had to copy that text
by hand. `install-log` reads it into a structure and finds the problems by
itself; a scenario step does the same after an installation in a virtual
machine, with nobody watching.

```text
brighella install-log FILE|DIR|- [--journal FILE]… [--lang CODE] [--app NAME]
                      [--outcome ok|warnings|partial|failed|any] [--allow TEXT]… [--json]
```

* `FILE` — a transcript the application wrote, or text copied from the
  window («Details»); `DIR` — its newest `*.log`; `-` — the standard input.
* `--journal FILE` — the journal of the privileged helper
  (`journalctl -b -t rexon-priv-helper -o short-iso > helper.txt`) and/or
  the application's own log; the reasons of the window are checked against
  it. May repeat.
* `--lang` — the interface language when the text does not say it (a
  transcript does; copied text is guessed: mostly Cyrillic → `ru`).
* `--app` — whose lines may stand inside the program output (`==> Rexon:
  …`); by default the transcript's header, else `Rexon`.
* `--outcome` — the worst outcome that passes (default `ok`), `--allow` —
  a text of a finding (its summary or its line) that passes.
* `--json` — the whole report as JSON.

Exit code: 0 — passes, 1 — it does not (the reasons on the last line), 2 —
a usage error or a file that cannot be read.

## Where the text comes from

Rexon (since 29.12.2026, `rexon-core/src/op_transcript.rs`) writes every
line its operation window gets — the steps and the program output alike,
exactly as «Details» shows them — into
`$XDG_STATE_HOME/rexon/operations/YYYYMMDD-HHMMSS-<title>.log`, next to
`rexon.log`; the newest 30 stay:

```text
# Rexon operation: Checking and repairing MATE
# language: ru
# started: 2026-12-29 11:45:20
# version: Rexon 0.1.5 (git …)
🔍 Проверка: 43 пакета + 9 из AUR
    ==> Making package: vala-panel-appmenu 25.04-1 (…)
⚠️ Не установились AUR (6 из 9): …
✅ Готово
# finished: Готово ✅
```

`# `-lines are the application's (a repeated operation in the same window
adds `# continued: TITLE`). The window itself keeps only the tail of
«Details» and `rexon.log` only the warnings of the areas, so the transcript
is the one complete source. Text copied from the window reads the same,
without the header.

## What it finds

| kind | what |
|---|---|
| `not_installed` | the packages of a summary `⚠️ … (N of M): a, b, c`, with the `Reason:` line under it |
| `error` | `❌` lines and the errors of the program output (`==> ERROR:`, `error:`, `failed to commit transaction`); one finding per text, with every line and step it came in |
| `warning` | the application's own `⚠️` lines (not those a contradiction or repeat already tells about) |
| `contradiction` | `✅ already installed` about X (the name after `:`, else the names in the parentheses of its step: `🎨 Checking themes (Yaru-MATE)…`), later `⚠️ «X-dark» is not on the system`; a package built (`Finished making`, «the built package could not be installed») but left out; a window that ends with `✅` although packages were left out |
| `repeated` | the same error twice or more (with how many times the package was built: nothing changed between the tries); packages tried again after the summary said they had failed — and whether they failed again |
| `reason_mismatch` | the summary blames the rights not given (`administrator`, `password`, `права администратора`, `не дали`, …) while the helper's journal refused for another reason: `Refused("refused.conflict")` with its detail lines, `invalid request: 5 files exceed the limit 4` |
| `foreign_language` | an own line not in the interface language: an own line at the left edge with no Cyrillic and two English words in a Russian window, or any `==> Rexon: …` line inside the program output with an English word (`==> Rexon: fetching the AUR recipe of …`); in a language written in Latin letters, two common English words |

The program output itself is **never** judged for its language: pacman,
makepkg and compilers run under `LC_ALL=C` and print English by design.
Their own warnings (`==> WARNING: Skipping verification of source file PGP
signatures`, a meson notice, `warning: … is up to date -- reinstalling`) are
listed as notes, not as defects. Package names, paths, `${…}` and quoted
names are not words.

The **outcome**, from best to worst: `ok` (✅, nothing found), `warnings`
(✅, with findings), `partial` (the window ended, but packages were left out
or «couldn't install»), `failed` (`❌` at the end, or `# finished:` without
✅), `unknown` (no outcome at all: the window was cut off).

## In a scenario

```toml
# after the installation's Close is enabled
[[step]]
do = "install_log"
label = "the installation window has nothing wrong"
path = "$XDG_STATE_HOME/rexon/operations/*.log"                 # the newest of them
command = "journalctl -b -t rexon-priv-helper -o short-iso --no-pager"  # optional: the helper's journal
outcome = "ok"                                                   # default; warnings | partial | failed | any
except = ["«Показать в папке»"]                                  # findings that may stay
timeout = 120                                                    # waits for "# finished:"
```

* `path` as for `file` (`~/…`, `$XDG_*_HOME/…` of the window, an absolute
  path, a `*` in the last part); the newest match by time, read once it
  holds `# finished:` (at the timeout: as it is, outcome `unknown` if it
  never ended);
* `command` runs with `sh -c` where the robot runs (in a VM: the guest)
  and only reads; its output is the journal; a journal
  with no entries, or one the user may not read, is told in the step's line
  and in the report (the reasons were then checked against nothing);
* `language` — the scenario's (top-level) one unless the step gives its
  own; the transcript's header wins over both;
* into the output folder: `NN-<step>-install-log.txt` (the window's text),
  `NN-<step>-helper-journal.txt`, `NN-<step>-install-log-report.txt` and
  `.json`. A VM run brings them back with the guest's output folder, and a
  scenario with `collect = ["~/.local/state/rexon"]` also brings the
  operation files themselves.

Rexon: `tools/robot-scenarios/brighella/vm-kinoite-mate-install.toml` and
`vm-lmde-deb-smoke.toml` judge their installation windows this way.

## Examples

The MATE repair on CachyOS of 29.12.2026 (`tests/fixtures/install-log/
mate-cachyos-partial.log` with its helper journal): outcome `partial`, six
AUR packages left out, the summary's «no administrator rights» against the
helper's `refused.conflict` (appmenu-glib-translator is an official
repository package) and `invalid request: 5 files exceed the limit 4`,
vala-panel-appmenu-mate built twice and failing the same way, Ayatana tried
again after it had failed, «✅ already installed» for Yaru-MATE but
«Yaru-MATE-dark» missing, `✅ Done` at the end of a partial install, four
English `==> Rexon:` lines in a Russian window. `mate-good.log` and
`treeland-rebuild-good.log` (English makepkg and pacman output, their
warnings) have no findings.
