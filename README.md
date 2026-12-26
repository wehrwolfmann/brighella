<img src="assets/icon-512.png" width="96" align="right" alt="">

# Brighella

**English** · [Русский](README.ru.md)

**Brighella walks through programs with a graphical interface.** It opens the
program's window and goes through it the way a person would: it switches
tabs, presses buttons, ticks check boxes, types, scrolls and looks at what
happened. When something breaks, it notices and shows exactly where.

## Why

A large program can't be rechecked by hand after every change: there are
hundreds of buttons, and any of them can quietly stop working. Brighella does
that work instead of a person. Every fix and every new feature gets its own
scenario, and Brighella runs all of them before a release. A broken button
is found right away, not in a user's report.

There is a second benefit. Brighella sees the window the same way the Orca
screen reader does, the one blind people use. If Brighella can't find a
button, neither can Orca. So every check also makes sure the program can be
used without sight and without a mouse.

## How it works

Brighella doesn't look into the program's code. It looks at the program from
the outside, through the accessibility tree (AT-SPI): it sees the same
buttons and labels a person sees and presses them the same way. That's why it
doesn't matter what the program is written with: Qt, GTK or egui.

Checks are written as scenarios: short files like "open the tab, press the
button, make sure the label appeared". A scenario can also take a screenshot:
Brighella compares it with a reference picture and shows the differences.

Usually everything happens on an invisible stand: a separate screen with a
separate, temporary home folder. Brighella doesn't get in the way of your
work and doesn't touch your settings. It can also run in the live session
when needed.

## Where it came from

Brighella appeared on 24 November 2026 inside
[Rexon](https://github.com/wehrwolfmann/rexon), a desktop customization
manager for Linux, and within two weeks learned to check almost all of its
window. When other projects needed it too,
[Arlecchino](https://github.com/wehrwolfmann/arlecchino) and the game ports,
it became a project of its own on 6 December 2026.

The name comes from the Italian commedia dell'arte: Brighella is
Arlecchino's companion. Arlecchino ports games, and Brighella checks them.

## One place for every ability

Everything Brighella can do lives here and only here. The projects that use
it keep just their own scenarios and a few facts about themselves: which
program to start and how to prepare a clean profile for it. When a scenario
needs something Brighella can't do yet, the new ability is added here, with
tests, and every project gets it at once. More in
[CONTRIBUTING.md](CONTRIBUTING.md).

## Using it

**If the program needs facts of its own** (like Rexon), use Brighella as a
library pinned to a commit:

```toml
[dependencies]
brighella = { git = "https://github.com/wehrwolfmann/brighella", rev = "<commit>" }
```

```rust
struct MyApp;
impl brighella::App for MyApp {
    fn name(&self) -> &str { "MyApp" }
    fn window_exe(&self) -> &str { "myapp" }
}
fn main() { brighella::run(Box::new(MyApp)) }
```

**If it doesn't** (like Arlecchino), the ready-made program is enough:

```bash
cargo install --git https://github.com/wehrwolfmann/brighella --rev <commit> brighella
brighella --window target/release/myapp                      # walk the window
brighella --window target/release/myapp --scenario tools/robot-scenarios/x.toml
brighella --window target/release/myapp --all                # every scenario
```

## What the system needs

Brighella installs nothing itself and takes the programs it needs from the
system: `Xvfb`, `dbus-daemon` and at-spi2-core for the stand, `bwrap` to keep
your home folder untouched, ImageMagick for screenshots and `xdotool` for the
live session.

## Documentation

Everything in detail is in [docs/robot.md](docs/robot.md): how to run it, how
to write scenarios, how stands and picture comparison work, and what the exit
codes mean. The automatic player for J2ME games is described in
[docs/autoplay.md](docs/autoplay.md). Re-running the checks that wait for a
package update (`brighella package-watch`) is in
[docs/package-watch.md](docs/package-watch.md).
Checking that changes merged into other projects are still in their branches,
and work there, is in [docs/upstream-main.md](docs/upstream-main.md).
What people wait for from us in our own repositories (`brighella inbox`) is
in [docs/inbox.md](docs/inbox.md); the traces of a conflict merged badly
(`brighella merge-sanity`) in [docs/merge-sanity.md](docs/merge-sanity.md).
The facts and numbers for an answer to a person, and a draft checked
against them (`brighella reply-facts`), are in [docs/reply-facts.md](docs/reply-facts.md).
Which items of a work queue are already done — pull requests, branches,
commits, files — before one is offered again (`brighella queue-check`) is
in [docs/queue-check.md](docs/queue-check.md); which background runs have
finished, and with what code (`brighella agents`, run logs), in
[docs/agents.md](docs/agents.md#run-logs-finished-and-stuck-runs).
Everything to check before a release, one command for every project
(`brighella release-check`), is in [docs/release-check.md](docs/release-check.md);
the state of the translations of a gettext catalog and the suspicious ones
(`brighella po-status`) in [docs/po-status.md](docs/po-status.md).

Tests that depend on the name of their folder: [docs/path-robust.md](docs/path-robust.md);
bringing the installed Arlecchino tools up to its main:
[docs/tools-refresh.md](docs/tools-refresh.md); checking the CI workflow files
before a push: [docs/ci-lint.md](docs/ci-lint.md).

## License

Apache-2.0, see [LICENSE](LICENSE).
