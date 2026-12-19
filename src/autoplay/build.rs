//! `brighella autoplay build`: the explore build of a port (see [`super::probe`]).

use std::path::{Path, PathBuf};

use super::probe::{self, Site};
use super::sh;

/// What a build made.
pub struct Built {
    /// The `explore` binary.
    pub bin: PathBuf,
    /// The coverage sites, by id (`sites.tsv` next to the crate).
    pub sites: Vec<Site>,
    pub names: usize,
}

/// Copies the crate `port` (as `port-rust` wrote it) to `work/crate`, adds the
/// probe, the counters and the `explore` binary, points it at `jrt`, and
/// builds it (`cargo build --release` through `runner`).
pub fn build(
    port: &Path,
    jrt: &Path,
    work: &Path,
    cargo_target: &Path,
    runner: &[String],
) -> Result<Built, String> {
    let dst = work.join("crate");
    let _ = std::fs::remove_dir_all(&dst);
    std::fs::create_dir_all(dst.join("src/bin")).map_err(|e| format!("{}: {e}", dst.display()))?;
    let toml = std::fs::read_to_string(port.join("Cargo.toml"))
        .map_err(|e| format!("{}/Cargo.toml: {e}", port.display()))?;
    let toml = retarget_jrt(&toml, jrt)?;
    let lib_name = crate_lib_name(&toml).ok_or("Cargo.toml: no package name")?;
    std::fs::write(dst.join("Cargo.toml"), toml).map_err(|e| e.to_string())?;
    if port.join("Cargo.lock").exists() {
        let _ = std::fs::copy(port.join("Cargo.lock"), dst.join("Cargo.lock"));
    }
    let mut statics = vec![];
    let mut fields = vec![];
    let mut sites = vec![];
    let mut next = 0u32;
    let mut modules: Vec<PathBuf> = std::fs::read_dir(port.join("src"))
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    modules.sort();
    for p in &modules {
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        let src = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let out = if name == "lib" {
            format!("{src}\npub mod probe;\n")
        } else {
            statics.extend(probe::statics_of(&name, &src));
            fields.extend(probe::struct_fields(&name, &src));
            probe::instrument(&name, &src, &mut next, &mut sites)
        };
        std::fs::write(dst.join("src").join(format!("{name}.rs")), out)
            .map_err(|e| e.to_string())?;
    }
    let statics = probe::expand_refs(statics, &fields);
    std::fs::write(dst.join("src/probe.rs"), probe::probe_source(&statics))
        .map_err(|e| e.to_string())?;
    std::fs::write(
        dst.join("src/bin/explore.rs"),
        probe::explore_main(&lib_name),
    )
    .map_err(|e| e.to_string())?;
    let mut tsv = String::from("id\tkind\tmethod\tjava_line\trust_line\ttodo\n");
    for s in &sites {
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            s.id,
            s.kind,
            s.method,
            s.java_line.map(|l| l.to_string()).unwrap_or_default(),
            s.rust_line,
            s.todo as u8
        ));
    }
    std::fs::write(work.join("sites.tsv"), tsv).map_err(|e| e.to_string())?;
    let log = work.join("build.log");
    let mut argv: Vec<String> = runner.to_vec();
    argv.extend(["cargo", "build", "--release", "--bin", "explore"].map(String::from));
    let code = sh::run_logged(
        &argv,
        Some(&dst),
        &[(
            "CARGO_TARGET_DIR",
            cargo_target.to_string_lossy().into_owned(),
        )],
        &log,
        std::time::Duration::from_secs(3600),
    );
    if code != Some(0) {
        return Err(format!("the explore build failed: {}", log.display()));
    }
    let bin = work.join("explore");
    std::fs::copy(cargo_target.join("release/explore"), &bin).map_err(|e| e.to_string())?;
    Ok(Built {
        bin,
        names: statics.len(),
        sites,
    })
}

/// The `jrt = { …, path = "…" }` dependency, pointed at `jrt`.
pub fn retarget_jrt(toml: &str, jrt: &Path) -> Result<String, String> {
    let mut out = String::new();
    let mut done = false;
    for line in toml.lines() {
        if line.trim_start().starts_with("jrt ") || line.trim_start().starts_with("jrt=") {
            out.push_str(&format!(
                "jrt = {{ package = \"arlecchino-jrt\", path = \"{}\" }}\n",
                jrt.display()
            ));
            done = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if done {
        Ok(out)
    } else {
        Err("Cargo.toml of the port has no `jrt` dependency".into())
    }
}

/// The library's name: the package name with `-` as `_`.
pub fn crate_lib_name(toml: &str) -> Option<String> {
    toml.lines()
        .find_map(|l| l.trim().strip_prefix("name = \""))
        .and_then(|r| r.strip_suffix('"'))
        .map(|n| n.replace('-', "_"))
}

/// Reads `sites.tsv`.
pub fn read_sites(path: &Path) -> Vec<Site> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 6 {
                return None;
            }
            Some(Site {
                id: f[0].parse().ok()?,
                kind: if f[1] == "method" { "method" } else { "branch" },
                method: f[2].to_string(),
                java_line: f[3].parse().ok(),
                rust_line: f[4].parse().ok()?,
                todo: f[5] == "1",
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jrt_dependency_is_pointed_elsewhere_and_the_lib_name_read() {
        let t = "[package]\nname = \"port-g\"\n\n[dependencies]\njrt = { package = \"arlecchino-jrt\", path = \"/old/jrt\" }\n";
        let r = retarget_jrt(t, Path::new("/new/jrt")).unwrap();
        assert!(r.contains("path = \"/new/jrt\""));
        assert!(!r.contains("/old/jrt"));
        assert_eq!(crate_lib_name(t).as_deref(), Some("port_g"));
        assert!(retarget_jrt("[package]\n", Path::new("/x")).is_err());
    }
}
