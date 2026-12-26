# Where the dependencies of a Cargo project can be cut: `brighella deps-diet`

A `Cargo.lock` with hundreds of packages builds slowly, and most of them came
with a few lines of `Cargo.toml`. `deps-diet` reads a package or a workspace
and says which lines bring what: dependencies the code never names, packages
built in two versions and who holds the old one, the dependencies that bring
the most, and default features one may not need.

```text
brighella deps-diet [--repo DIR] [--timings FILE | --build [-- CARGO_BUILD_ARGS…]]
                    [--top N] [--no-metadata] [--json]
```

```bash
brighella deps-diet --repo ~/Projects/rexon/rust
brighella deps-diet --timings target/cargo-timings/cargo-timing.html
brighella deps-diet --build -- --release -p app   # runs the build itself
brighella deps-diet --json | jq '.duplicates[].name'
```

`--repo` is the folder of the `Cargo.toml` (the workspace root, or the
package); the default is the current folder. `Cargo.lock` must be there.

## What it reports

| section | what | a finding? |
|---|---|---|
| `UNUSED` | a dependency of a workspace member whose crate name is not found in that member's Rust code | yes |
| `MISPLACED` | a normal dependency found only in the build script (→ `[build-dependencies]`) or only in `tests/`, `benches/`, `examples/` (→ `[dev-dependencies]`); found in both, it goes to both tables | hint |
| `DUPLICATES` | a package built in two or more versions (`Cargo.lock`, and with `cargo metadata` only the versions built on this machine); for every version the packages that depend on it and one shortest chain from a member. Packages whose other versions are only for other platforms (`windows-sys` on Linux) are one line, `in the lock only` | yes (`in the lock only`: no) |
| `HEAVY` | for every direct dependency: `reach` (packages it brings, itself counted), `gone` (packages that leave the lock without that line: nothing else reaches them), `gone built` (of those, built on this machine), `gone secs` (the build time of their units summed, with a timings report: CPU-side seconds, not the wall time a parallel build saves; `-` when the report built none of them) | info |
| `BUILD TIME` | the slowest units of the timings report | info |
| `DEFAULT FEATURES ON` | a direct dependency with its default features on that has some, and the other packages that turn them on anyway, by the edges of the resolved graph (an optional dependency nobody turned on does not count); then switching them off wins nothing | hint |

### How a dependency is found in code

The name the code uses is the key of the table when `package = "…"` renames
it; otherwise the name of the dependency's library target, from `cargo
metadata` (`md-5` is `md5` in code), and the package name with `-` as `_` or
dropped. It counts as used when a Rust file of the member has `name::`
(`#[name::attr]`, `name::f()`, `use x::{name::y}`), `use name` or `extern
crate name`. Comment lines (`//`, `///`, `//!`) are not code. The member's
files are everything under its folder except `target/`, hidden folders and
nested packages; build dependencies are looked for in the build script (and
its folder, when it lives in one of its own), the others in the rest.

Some dependencies are needed without being named: the generated code of
another crate's macros (`cxx` behind `#[cxx_qt::bridge]`), a crate linked
only for its native library, a crate listed to turn a feature on. When the
unnamed dependency is the prefix of a used one (`gen` next to `gen-derive`),
the finding is marked `check` instead of `likely`. A name a project keeps
on purpose goes to the member's `Cargo.toml`:

```toml
[package.metadata.cargo-machete]   # the list cargo-machete reads too
ignored = ["cxx"]
# or
[package.metadata.deps-diet]
ignored = ["cxx"]
```

### The counts

`Cargo.lock` lists the packages of every platform (Windows-only crates on
Linux too) and the dev-dependencies of the members. `cargo metadata
--offline --locked --filter-platform HOST` says which of them this machine
builds: the first line of the report gives both numbers, `gone built` the
second kind. Without it (`--no-metadata`, or the dependencies not downloaded:
the note says why) library names are guessed and there are no default
feature hints. The lock is never written.

### Build time

`--timings FILE` reads what `cargo build --timings` wrote
(`target/cargo-timings/cargo-timing.html`, its `UNIT_DATA`), or the JSON
lines of `cargo build --timings=json -Zunstable-options`. Every unit of a
package (library, build script, its run) is summed. `--build` runs `cargo
build --timings` with the arguments after `--` in the project, through
`heavy-run` when it is on `PATH`, and reads the report it wrote: under the
`--target-dir` of those arguments, else `CARGO_TARGET_DIR`, else `target/`
(relative to the project). A report older than the build is an error, not
taken for this build's. Without `--build` nothing is built.

A build from scratch is what the numbers mean: with a warm `target/` the
report has only what was rebuilt.

## Exit codes

0 — no findings; 3 — an unused dependency or a duplicated package; 1 — the
project could not be read (no `Cargo.toml`, no `Cargo.lock`, the build of
`--build` failed); 2 — bad arguments. Hints and info never change the code.

## Tests

`tests/deps_diet.rs` runs it on the workspace of
`tests/fixtures/deps-diet/ws` (path dependencies only, so `cargo metadata
--offline` works anywhere): an unused line, one named only in a comment, a
rename, a library name that differs from the package, a macro companion, the
cargo-machete list, a build-only normal dependency, dev and build
dependencies in their places, one package in two versions, defaults turned
on by one member and off by the other, a timings report.
