# Brighella

Brighella drives a desktop application from the outside, through the
accessibility tree (AT-SPI2 over D-Bus). It sees the same tree a screen reader
(Orca) sees, and it acts the way a person does: it switches tabs, presses
buttons, chooses in windows, types, scrolls, waits, checks what is on screen,
and takes and compares screenshots. It runs on an invisible stand of its own
(Xvfb, private session and accessibility buses, a throwaway HOME) or on the
live session.

It is shared by [Rexon](https://github.com/wehrwolfmann/rexon),
[Arlecchino](https://github.com/wehrwolfmann/arlecchino) and the game ports.

## One source of truth

**Every ability of the robot lives here and only here.** That covers AT-SPI
access, clicks and keys, scrolling, screenshots, picture comparison, stands
(plain and desktop), the scenario format, safety rules, reports and `--all`.
A project that uses Brighella keeps:

* its scenarios (`tools/robot-scenarios/*.toml`, with their golden pictures
  and media);
* if it needs them, a few *facts* about itself in an implementation of
  [`App`](src/app.rs): the window binary, how to prepare a fresh profile,
  how to read its journals, its own protocols.

A project never keeps a copy of the engine, and it never teaches the robot a
new trick in its own tree. When a scenario needs something the robot cannot
do yet (a new step, a new check, a new kind of stand), add it here, with
tests. Then move the project's pin forward, and every project gets the new
ability at the same time. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Using it

### With facts of its own (Rexon)

Add Brighella as a git dependency pinned to a commit, implement `App` and
build a small binary:

```toml
[dependencies]
brighella = { git = "https://github.com/wehrwolfmann/brighella", rev = "<commit>" }
```

```rust
struct MyApp;
impl brighella::App for MyApp {
    fn name(&self) -> &str { "MyApp" }
    fn window_exe(&self) -> &str { "myapp" }
    // other hooks only when a scenario needs them
}
fn main() { brighella::run(Box::new(MyApp)) }
```

### Without any (Arlecchino, game ports)

Install the binary and point it at the window:

```bash
cargo install --git https://github.com/wehrwolfmann/brighella --rev <commit> brighella
brighella --window target/release/myapp                      # audit
brighella --window target/release/myapp --scenario tools/robot-scenarios/x.toml
brighella --window target/release/myapp --all                # every scenario
```

## Requirements

Brighella looks up the programs it needs in PATH and installs nothing:
`Xvfb`, `dbus-daemon`, and at-spi2-core (`at-spi2-registryd`) for the stand.
It also uses `bwrap` to make the live HOME read-only, `import` (ImageMagick)
for screenshots, and `xdotool` for live runs. A desktop stand also needs the
desktop's programs (Marco, Caja) and waywallen.

## Documentation

[docs/robot.md](docs/robot.md) explains how to run the robot, its output and
exit codes, the scenario format, stands, visual comparison, `--all`, and the
safety rules.

## License

Apache-2.0, see [LICENSE](LICENSE).
