//! `brighella jar-info` — where a J2ME jar of ours lies and what it is.
//!
//! Jars live in many places: download folders, an old phone's memory card,
//! the corpus of `j2me-check`, the scouting queue. This module keeps an
//! index of all of them and answers, for a name (case-insensitive, a part of
//! the file name, the MIDlet's name or its vendor is enough) or a path:
//!
//! * the path, sha256 and size, other copies of the same bytes;
//! * the manifest (MIDlet-Name/Vendor/Version, MIDlet-1, profile and
//!   configuration), the number of classes and their size;
//! * what made it — MIDletPascal or not is asked of Arlecchino
//!   (`pascal-check`, [`arl`]), Brighella's own check below being the
//!   fallback (see the next item);
//! * Brighella's own check: MIDletPascal (its runtime: `FW` extends `MIDlet`, `M`
//!   extends a `Canvas`, both in the default package; often `S`, `RS`, `P`,
//!   `F`, `H`, `FS`, `Lib_*` too), MobileBASIC (a tokenized program in the
//!   jar), or plain Java; the runtimes and frameworks it carries or calls
//!   (Mobile Processing, Hecl, Kahlua, J2ME Polish, LWUIT, ExEn — see
//!   [`FRAMEWORKS`]); the 3D it uses (M3G, MascotCapsule);
//! * our status: the `j2me-check` corpus entries ([[game]]/[[suite]]) that
//!   name the jar, and our work on it (records, ports, scouting results)
//!   found by name among the entries of the configured work folders.
//!
//! `--risk` tells, without running it, where a jar sends SMS, opens the
//! network, calls or reads personal data ([`risk`]).
//!
//! `--summary` counts the jars of the whole index (one per distinct sha256)
//! by maker, framework and 3D API: which engine to take on next.
//!
//! The roots of the index are in `~/.config/brighella/jar-index.toml`, the
//! index in `~/.cache/brighella/jar-index.json`. Every root is read to a
//! depth of its own and never followed through symlinked folders. A later
//! run reads again only the folders whose mtime changed and analyses again
//! only the jars whose size or mtime changed; `--reindex` rebuilds it all.
//!
//! Nothing is guessed: the manifest alone never decides what made a jar (a
//! `Created-By: MIDletPascal` line without the runtime's classes is plain
//! Java), frameworks are recognised by their package names only, and a jar
//! whose classes are obfuscated and that shows no known package is
//! "undetermined", not "plain Java".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::j2me::{expand, parse_class, parse_manifest};

pub mod arl;
pub mod risk;

const USAGE: &str =
    "usage: brighella jar-info [--reindex] [--json] [--risk] [--config FILE] [ASK] NAME_OR_PATH…
       brighella jar-info [--reindex] [--json] [ASK] --summary
       brighella jar-info --reindex            (only rebuild the index)
  NAME  a part of a jar's file name, MIDlet-Name or MIDlet-Vendor (any case)
  PATH  a jar file (analysed even when it is outside the index)
  --risk  also tell, without running it, where it sends SMS, opens the
          network, calls or reads contacts, files or the location
  ASK   --arlecchino BIN  the arlecchino asked whether a jar is MIDletPascal
                          (default: [tools] arlecchino of the config, of the
                          corpus, then PATH)
        --no-arlecchino   only Brighella's own check (the runtime's class names)";

/// Bumped when the cached analysis changes shape or meaning.
const CACHE_VERSION: u32 = 3;

/// Folders whose insides are never anyone's jars or work.
const SKIP_DIRS: &[&str] = &["target", "node_modules", ".git", "cargo-target"];

/// Runtimes and frameworks recognised by the classes a jar holds or names
/// (dotted, as [`parse_class`] gives them): label, package prefixes, and
/// whether the sign is certain. A label with `certain = false` is shown as
/// "(probably)".
///
/// * Mobile Processing — `processing.core` (`PMIDlet`, `PCanvas`, ...), the
///   runtime the Mobile Processing IDE bundles into every sketch's jar;
/// * Hecl — `org.hecl`; Kahlua (Lua) — `se.krka.kahlua`;
/// * J2ME Polish — `de.enough.polish`; LWUIT — `com.sun.lwuit`;
/// * ExEn (In-Fusio) — no public description of its packages was found, so
///   any class name with `infusio` or an `exen` package is only "probably".
pub const FRAMEWORKS: &[(&str, &[&str], bool)] = &[
    ("Mobile Processing", &["processing.core."], true),
    ("Hecl", &["org.hecl."], true),
    ("Kahlua", &["se.krka.kahlua."], true),
    ("J2ME Polish", &["de.enough.polish."], true),
    ("LWUIT", &["com.sun.lwuit."], true),
];

fn exen_sign(class: &str) -> bool {
    let l = class.to_ascii_lowercase();
    l.contains("infusio") || l.split('.').any(|p| p == "exen")
}

// ─────────────────────────────────────────────────────────────────────────────
// Configuration
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Root {
    /// A folder; `~/` is the home folder; a last component ending in `*`
    /// stands for every folder of the parent that starts with the rest
    /// (`~/build/arlecchino-*`) — one listing of the parent, not a walk.
    pub path: String,
    /// How many folder levels are read: 1 = the folder itself only.
    #[serde(default = "one")]
    pub depth: usize,
}

fn one() -> usize {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct IndexConfig {
    /// Where jars lie.
    #[serde(default, rename = "root")]
    pub roots: Vec<Root>,
    /// Where our work on jars lies (recordings, ports, scouting results):
    /// its entries are matched with a jar by name.
    #[serde(default, rename = "work")]
    pub work: Vec<Root>,
    /// The `j2me-check` corpus: its jars are indexed and its entries are the
    /// jar's corpus status.
    #[serde(default)]
    pub corpus: Option<String>,
    /// A tab-separated catalog (file name, MIDlet-Name, vendor, version,
    /// classes, KB, API): shown as a hint next to a jar of that file name.
    #[serde(default)]
    pub catalog: Option<String>,
    /// The index file (default `~/.cache/brighella/jar-index.json`).
    #[serde(default)]
    pub cache: Option<String>,
    /// The tools asked (`[tools] arlecchino`).
    #[serde(default)]
    pub tools: IndexTools,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct IndexTools {
    /// The `arlecchino` asked whether a jar is a MIDletPascal program
    /// (default: the corpus's `[tools] arlecchino`, then `PATH`).
    #[serde(default)]
    pub arlecchino: Option<String>,
}

impl IndexConfig {
    pub fn parse(text: &str) -> Result<IndexConfig, String> {
        let c: IndexConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        for r in c.roots.iter().chain(&c.work) {
            if r.path.is_empty() || r.depth == 0 {
                return Err(
                    "every [[root]] and [[work]] needs a path and a depth of at least 1".into(),
                );
            }
        }
        Ok(c)
    }

    fn cache_path(&self) -> PathBuf {
        match &self.cache {
            Some(p) => expand(p),
            None => expand("~/.cache/brighella/jar-index.json"),
        }
    }
}

/// `dir/prefix*` → the folders of `dir` starting with `prefix`; anything
/// else → itself.
fn expand_root(path: &str) -> Vec<PathBuf> {
    let p = expand(path);
    let last = p
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some(prefix) = last.strip_suffix('*') else {
        return vec![p];
    };
    let parent = p.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut v: Vec<PathBuf> = std::fs::read_dir(&parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

// ─────────────────────────────────────────────────────────────────────────────
// What a jar is
// ─────────────────────────────────────────────────────────────────────────────

/// What made a jar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Maker {
    #[serde(rename = "MIDletPascal")]
    MidletPascal,
    #[serde(rename = "MobileBASIC")]
    MobileBasic,
    #[default]
    #[serde(rename = "Java")]
    Java,
}

impl Maker {
    pub fn label(self) -> &'static str {
        match self {
            Maker::MidletPascal => "MIDletPascal",
            Maker::MobileBasic => "MobileBASIC",
            Maker::Java => "Java",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JarInfo {
    pub path: String,
    pub size: u64,
    /// Modification time, nanoseconds since the epoch.
    pub mtime: i128,
    pub sha256: String,
    pub manifest: BTreeMap<String, String>,
    pub classes: usize,
    /// Uncompressed size of the classes, KB (rounded).
    pub class_kb: u64,
    pub maker: Maker,
    /// Why `maker` was chosen (the classes and lines seen).
    pub evidence: Vec<String>,
    /// Runtimes and frameworks ("LWUIT", "ExEn (probably)", ...).
    #[serde(default)]
    pub frameworks: Vec<String>,
    /// "M3G", "MascotCapsule".
    pub uses_3d: Vec<String>,
    /// Most of its own classes have one- or two-letter names: an obfuscator
    /// renamed them, and a framework it carries may be hidden too.
    #[serde(default)]
    pub obfuscated: bool,
    /// Set when the jar could not be read; the other fields are then partial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl JarInfo {
    /// The words `--summary` counts this jar under.
    pub fn kinds(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.error.is_some() && self.classes == 0 {
            v.push("unreadable".to_string());
            return v;
        }
        if self.maker != Maker::Java {
            v.push(self.maker.label().to_string());
        }
        v.extend(self.frameworks.iter().cloned());
        v.extend(self.uses_3d.iter().cloned());
        if v.is_empty() {
            v.push(if self.obfuscated {
                "undetermined (obfuscated)".to_string()
            } else {
                "plain Java".to_string()
            });
        }
        v
    }
}

/// Magic numbers of tokenized MobileBASIC programs (1.8 and the 1.9.1 mod).
const MB_MAGICS: [[u8; 4]; 2] = [[0x4D, 0x42, 0x00, 0x01], [0x4D, 0x42, 0x01, 0x91]];

/// The runtime classes of MIDletPascal besides `FW` and `M`.
const MP_RUNTIME: &[&str] = &["S", "RS", "P", "F", "H", "FS"];

/// A manifest attribute by name, in any case: attribute names are
/// case-insensitive (JAR File Specification), and phones accept
/// `MIDlet-name` as well as `MIDlet-Name`.
pub fn manifest_value<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key)
        .or_else(|| {
            m.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v)
        })
        .map(String::as_str)
}

/// The simple name of a dotted class name.
fn simple(c: &str) -> &str {
    c.rsplit('.').next().unwrap_or(c)
}

/// Analyses jar bytes. Pure: the path, size and mtime are left to the caller.
pub fn analyse_bytes(bytes: &[u8]) -> JarInfo {
    let mut info = JarInfo {
        sha256: sha256_hex(bytes),
        size: bytes.len() as u64,
        ..JarInfo::default()
    };
    let mut z = match zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
        Ok(z) => z,
        Err(e) => {
            info.error = Some(format!("not a readable jar: {e}"));
            return info;
        }
    };
    let mut class_bytes = 0u64;
    // default-package class → its super class
    let mut root_classes: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut own: Vec<String> = Vec::new();
    let mut referred: BTreeSet<String> = BTreeSet::new();
    let mut basic: Vec<String> = Vec::new();
    let mut broken = 0usize;
    for i in 0..z.len() {
        let Ok(mut e) = z.by_index(i) else {
            broken += 1;
            continue;
        };
        if e.is_dir() {
            continue;
        }
        let name = e.name().to_string();
        let mut buf = Vec::new();
        if e.read_to_end(&mut buf).is_err() {
            broken += 1;
            continue;
        }
        if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            info.manifest = parse_manifest(&String::from_utf8_lossy(&buf));
        } else if name.ends_with(".class") {
            info.classes += 1;
            class_bytes += buf.len() as u64;
            match parse_class(&buf) {
                Ok(c) => {
                    if !c.name.contains('.') {
                        root_classes.insert(c.name.clone(), c.super_name.clone());
                    }
                    own.push(c.name.clone());
                    referred.extend(c.classes);
                }
                Err(_) => broken += 1,
            }
        } else if buf.len() >= 4 && MB_MAGICS.iter().any(|m| buf[..4] == m[..]) {
            basic.push(name);
        }
    }
    info.class_kb = (class_bytes + 512) / 1024;
    if broken > 0 {
        info.error = Some(format!("{broken} entries could not be read"));
    }
    for (label, prefixes, certain) in FRAMEWORKS {
        if referred
            .iter()
            .any(|c| prefixes.iter().any(|p| c.starts_with(p)))
        {
            info.frameworks.push(if *certain {
                label.to_string()
            } else {
                format!("{label} (probably)")
            });
        }
    }
    if referred.iter().any(|c| exen_sign(c)) {
        info.frameworks.push("ExEn (probably)".into());
    }
    if referred
        .iter()
        .any(|c| c.starts_with("javax.microedition.m3g."))
    {
        info.uses_3d.push("M3G".into());
    }
    if referred
        .iter()
        .any(|c| c.starts_with("com.mascotcapsule.micro3d."))
    {
        info.uses_3d.push("MascotCapsule".into());
    }
    let short = own
        .iter()
        .filter(|c| simple(c).chars().count() <= 2)
        .count();
    info.obfuscated = own.len() >= 3 && short * 2 > own.len();
    let created_by = manifest_value(&info.manifest, "Created-By")
        .unwrap_or_default()
        .to_string();
    let fw_midlet = matches!(root_classes.get("FW"),
        Some(Some(s)) if s == "javax.microedition.midlet.MIDlet");
    let m_canvas = matches!(root_classes.get("M"),
        Some(Some(s)) if s.ends_with("Canvas"));
    if fw_midlet && m_canvas {
        info.maker = Maker::MidletPascal;
        // its own short runtime names are no obfuscation
        info.obfuscated = false;
        info.evidence.push("FW extends MIDlet".into());
        info.evidence.push("M extends a Canvas".into());
        let rt: Vec<&str> = MP_RUNTIME
            .iter()
            .copied()
            .filter(|c| root_classes.contains_key(*c))
            .collect();
        if !rt.is_empty() {
            info.evidence.push(format!("runtime {}", rt.join(" ")));
        }
        let libs: Vec<&str> = root_classes
            .keys()
            .filter(|c| c.starts_with("Lib_"))
            .map(String::as_str)
            .collect();
        if !libs.is_empty() {
            info.evidence.push(format!("libraries {}", libs.join(" ")));
        }
        if created_by.contains("MIDletPascal") {
            info.evidence.push(format!("Created-By: {created_by}"));
        }
    } else if !basic.is_empty() {
        info.maker = Maker::MobileBasic;
        info.evidence
            .push(format!("tokenized program {}", basic.join(" ")));
    } else {
        info.maker = Maker::Java;
        if created_by.contains("MIDletPascal") {
            info.evidence.push(format!(
                "Created-By says MIDletPascal ({created_by}) but its runtime (FW extends MIDlet, M extends a Canvas) is not there"
            ));
        }
    }
    info
}

fn mtime_ns(md: &std::fs::Metadata) -> i128 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

pub fn analyse_file(path: &Path) -> JarInfo {
    let mut info = match std::fs::read(path) {
        Ok(b) => analyse_bytes(&b),
        Err(e) => JarInfo {
            error: Some(e.to_string()),
            ..JarInfo::default()
        },
    };
    info.path = path.to_string_lossy().into_owned();
    if let Ok(md) = std::fs::metadata(path) {
        info.mtime = mtime_ns(&md);
    }
    info
}

// ─────────────────────────────────────────────────────────────────────────────
// SHA-256 (FIPS 180-4), to keep the crate free of a hashing dependency
// ─────────────────────────────────────────────────────────────────────────────

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:08x}");
        s
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// The index
// ─────────────────────────────────────────────────────────────────────────────

/// One folder as last read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    pub mtime: i128,
    /// Names of the files.
    pub files: Vec<String>,
    /// Names of the folders (symlinked folders are not followed nor listed).
    pub dirs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub version: u32,
    /// Every folder read, by path.
    pub dirs: BTreeMap<String, DirEntry>,
    /// Every jar, by path.
    pub jars: BTreeMap<String, JarInfo>,
    /// Every entry (file or folder) of the work folders.
    pub work: Vec<String>,
    /// The work folders themselves (`*` expanded): a hit is shown under
    /// the one it lies in.
    #[serde(default)]
    pub work_roots: Vec<String>,
}

#[derive(Default)]
struct Walk {
    read_dirs: usize,
    reused_dirs: usize,
}

/// Reads `dir` and its folders down to `depth` levels into `new`, reusing a
/// folder of `old` with the same mtime. Calls `entry(path, is_dir)` for every
/// entry met.
fn walk(
    dir: &Path,
    depth: usize,
    old: &Index,
    new: &mut Index,
    stats: &mut Walk,
    entry: &mut dyn FnMut(&Path, bool),
) {
    if depth == 0 {
        return;
    }
    let key = dir.to_string_lossy().into_owned();
    let Ok(md) = std::fs::metadata(dir) else {
        return;
    };
    if !md.is_dir() {
        return;
    }
    let mtime = mtime_ns(&md);
    let d = match (new.dirs.get(&key), old.dirs.get(&key)) {
        (Some(d), _) => d.clone(),
        (None, Some(d)) if d.mtime == mtime => {
            stats.reused_dirs += 1;
            d.clone()
        }
        _ => {
            stats.read_dirs += 1;
            let mut d = DirEntry {
                mtime,
                ..DirEntry::default()
            };
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(t) = e.file_type() else { continue };
                if t.is_dir() {
                    d.dirs.push(name);
                } else if t.is_file() || (t.is_symlink() && e.path().is_file()) {
                    d.files.push(name);
                }
            }
            d.files.sort();
            d.dirs.sort();
            d
        }
    };
    new.dirs.insert(key, d.clone());
    for f in &d.files {
        entry(&dir.join(f), false);
    }
    for s in &d.dirs {
        entry(&dir.join(s), true);
        if !s.starts_with('.') && !SKIP_DIRS.contains(&s.as_str()) {
            walk(&dir.join(s), depth - 1, old, new, stats, entry);
        }
    }
}

fn is_jar_name(p: &Path) -> bool {
    p.extension()
        .map(|e| e.eq_ignore_ascii_case("jar"))
        .unwrap_or(false)
}

/// Every jar path named in a corpus value (strings ending in `.jar`), but
/// the tools' (`[tools]`, any `midp_rt`/`baseline_midp_rt` key): the runtime
/// a game runs in is not one of our games.
fn corpus_jar_paths(corpus: &toml::Value) -> BTreeSet<PathBuf> {
    fn go(v: &toml::Value, out: &mut BTreeSet<PathBuf>) {
        match v {
            toml::Value::String(s) if s.to_ascii_lowercase().ends_with(".jar") => {
                out.insert(expand(s));
            }
            toml::Value::Array(a) => a.iter().for_each(|x| go(x, out)),
            toml::Value::Table(t) => t
                .iter()
                .filter(|(k, _)| k.as_str() != "tools" && !k.ends_with("midp_rt"))
                .for_each(|(_, x)| go(x, out)),
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    go(corpus, &mut out);
    out
}

fn load_corpus(cfg: &IndexConfig) -> Option<toml::Value> {
    let p = expand(cfg.corpus.as_deref()?);
    let t = std::fs::read_to_string(&p).ok()?;
    match t.parse::<toml::Value>() {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("jar-info: {}: {e}", p.display());
            None
        }
    }
}

/// Brings the index up to date (or rebuilds it with `reindex`).
pub fn update_index(cfg: &IndexConfig, old: &Index, reindex: bool, quiet: bool) -> Index {
    let empty = Index::default();
    let old = if reindex || old.version != CACHE_VERSION {
        &empty
    } else {
        old
    };
    let mut new = Index {
        version: CACHE_VERSION,
        ..Index::default()
    };
    let mut stats = Walk::default();
    let mut jar_paths: BTreeSet<PathBuf> = BTreeSet::new();
    for r in &cfg.roots {
        for p in expand_root(&r.path) {
            walk(&p, r.depth, old, &mut new, &mut stats, &mut |e, is_dir| {
                if !is_dir && is_jar_name(e) {
                    jar_paths.insert(e.to_path_buf());
                }
            });
        }
    }
    if let Some(c) = load_corpus(cfg) {
        jar_paths.extend(corpus_jar_paths(&c).into_iter().filter(|p| p.is_file()));
    }
    let mut work = BTreeSet::new();
    for r in &cfg.work {
        for p in expand_root(&r.path) {
            walk(&p, r.depth, old, &mut new, &mut stats, &mut |e, _| {
                work.insert(e.to_string_lossy().into_owned());
            });
            new.work_roots.push(p.to_string_lossy().into_owned());
        }
    }
    new.work = work.into_iter().collect();
    let mut analysed = 0usize;
    for p in jar_paths {
        let key = p.to_string_lossy().into_owned();
        let Ok(md) = std::fs::metadata(&p) else {
            continue;
        };
        let info = match old.jars.get(&key) {
            Some(j) if j.size == md.len() && j.mtime == mtime_ns(&md) => j.clone(),
            _ => {
                analysed += 1;
                analyse_file(&p)
            }
        };
        new.jars.insert(key, info);
    }
    if !quiet {
        eprintln!(
            "jar-info: index: {} jars ({} analysed now), {} folders read, {} unchanged",
            new.jars.len(),
            analysed,
            stats.read_dirs,
            stats.reused_dirs
        );
    }
    new
}

fn load_index(path: &Path) -> Index {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_index(path: &Path, ix: &Index) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string(ix).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Lookup, status, summary
// ─────────────────────────────────────────────────────────────────────────────

/// Lowercase letters and digits only: `"Santa Gomez.jar"` → `"santagomez"`.
pub fn name_key(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((s, ext))
            if !s.is_empty()
                && ext.len() <= 7
                && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            s
        }
        _ => name,
    };
    stem.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The first word of a file stem, when it is long enough to mean something
/// alone: `"Allods_1_2_240x320.jar"` → `"allods"`.
fn first_word_key(name: &str) -> Option<String> {
    let w = name.split(|c: char| !c.is_alphanumeric()).next()?;
    let k = name_key(w);
    (k.chars().count() >= 4).then_some(k)
}

/// The jars a query means. An existing file — `foo.jar` in `cwd` as well as
/// `dir/foo.jar` — is that file: its index entry when it has one, else
/// analysed on the spot. Anything else is a name searched in the index
/// ([`find`]).
pub fn lookup(ix: &Index, query: &str, cwd: &Path) -> Vec<JarInfo> {
    let p = cwd.join(query);
    if p.is_file() {
        let abs = std::fs::canonicalize(&p).unwrap_or(p);
        let key = abs.to_string_lossy().into_owned();
        return vec![ix
            .jars
            .get(&key)
            .cloned()
            .unwrap_or_else(|| analyse_file(&abs))];
    }
    find(ix, query).into_iter().cloned().collect()
}

/// The jars of the index a query names: a path (exact) or a part of the
/// file name, MIDlet-Name or MIDlet-Vendor, case-insensitive.
pub fn find<'a>(ix: &'a Index, query: &str) -> Vec<&'a JarInfo> {
    let q = query.to_lowercase();
    ix.jars
        .values()
        .filter(|j| {
            if j.path == query {
                return true;
            }
            let file = Path::new(&j.path)
                .file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            file.contains(&q)
                || ["MIDlet-Name", "MIDlet-Vendor"]
                    .iter()
                    .filter_map(|k| manifest_value(&j.manifest, k))
                    .any(|v| v.to_lowercase().contains(&q))
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WorkHit {
    pub path: String,
    /// "name" (the whole stem) or "first word".
    pub by: String,
    /// The scouting verdict when the hit holds a `scout.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scout: Option<String>,
    /// The work folder the hit lies in.
    pub root: String,
}

/// Hits of one work folder beyond this many are shown as a count.
const WORK_SHOWN: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Status {
    /// `game:NAME` / `suite:NAME` entries of the corpus naming the jar.
    pub corpus: Vec<String>,
    /// Recordings listed for those games in the corpus.
    pub playthroughs: Vec<String>,
    pub work: Vec<WorkHit>,
    /// Other indexed paths with the same sha256.
    pub copies: Vec<String>,
    /// The catalog's row for this file name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
}

/// Corpus entries ([[game]], [[suite]], any array of tables) naming `jar`.
pub fn corpus_status(corpus: &toml::Value, jar: &Path) -> (Vec<String>, Vec<String>) {
    let mut sets = Vec::new();
    let mut plays = Vec::new();
    let Some(top) = corpus.as_table() else {
        return (sets, plays);
    };
    for (kind, v) in top {
        let Some(arr) = v.as_array() else { continue };
        for t in arr {
            if corpus_jar_paths(t).iter().any(|p| same_file(p, jar)) {
                let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                sets.push(format!("{kind}:{name}"));
                if let Some(ps) = t.get("playthroughs").and_then(|p| p.as_array()) {
                    plays.extend(ps.iter().filter_map(|p| p.as_str()).map(String::from));
                }
            }
        }
    }
    (sets, plays)
}

/// Work entries named like the jar: the whole stem, or its first word.
pub fn work_hits(work: &[String], jar: &Path) -> Vec<WorkHit> {
    let file = jar
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let full = name_key(&file);
    let first = first_word_key(&file).filter(|k| *k != full);
    let mut hits = Vec::new();
    for w in work {
        let wn = Path::new(w)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let k = name_key(&wn);
        let by = if !full.is_empty() && k == full {
            "name"
        } else if first.as_deref() == Some(k.as_str()) {
            "first word"
        } else {
            continue;
        };
        let scout = std::fs::read_to_string(Path::new(w).join("scout.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .map(|v| {
                let f = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("?").to_string();
                format!(
                    "{}, build {}, replay {}",
                    f("category"),
                    f("build"),
                    f("replay")
                )
            });
        hits.push(WorkHit {
            path: w.clone(),
            by: by.into(),
            scout,
            root: String::new(),
        });
    }
    hits
}

fn load_catalog(cfg: &IndexConfig) -> BTreeMap<String, String> {
    let Some(p) = cfg.catalog.as_deref() else {
        return BTreeMap::new();
    };
    let text = std::fs::read_to_string(expand(p)).unwrap_or_default();
    parse_catalog(&text)
}

/// `file → "name / vendor / version / N classes / K KB / API: …"`, by the
/// lowercase file name.
pub fn parse_catalog(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 || f[0].is_empty() {
            continue;
        }
        let api = f.get(6).map(|a| a.trim_end_matches(',')).unwrap_or("");
        m.insert(
            f[0].to_lowercase(),
            format!(
                "{} / {} / {} / {} classes / {} KB / API: {}",
                f[1].trim(),
                f[2].trim(),
                f[3].trim(),
                f[4],
                f[5],
                if api.is_empty() { "-" } else { api }
            ),
        );
    }
    m
}

fn status_of(
    j: &JarInfo,
    ix: &Index,
    corpus: Option<&toml::Value>,
    catalog: &BTreeMap<String, String>,
) -> Status {
    let p = Path::new(&j.path);
    let copies: Vec<String> = ix
        .jars
        .values()
        .filter(|o| o.path != j.path && !j.sha256.is_empty() && o.sha256 == j.sha256)
        .map(|o| o.path.clone())
        .collect();
    // the corpus may name another copy of the same bytes
    let mut sets = BTreeSet::new();
    let mut plays = BTreeSet::new();
    if let Some(c) = corpus {
        for q in std::iter::once(j.path.as_str()).chain(copies.iter().map(String::as_str)) {
            let (s, pl) = corpus_status(c, Path::new(q));
            sets.extend(s);
            plays.extend(pl);
        }
    }
    let file = p
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut work = work_hits(&ix.work, p);
    for w in &mut work {
        w.root = ix
            .work_roots
            .iter()
            .filter(|r| Path::new(&w.path).starts_with(r))
            .max_by_key(|r| r.len())
            .cloned()
            .unwrap_or_default();
    }
    Status {
        corpus: sets.into_iter().collect(),
        playthroughs: plays.into_iter().collect(),
        work,
        copies,
        catalog: catalog.get(&file).cloned(),
    }
}

/// Kind → file names of the jars under it, one jar per distinct sha256 (the
/// first path in order stands for its copies).
pub fn summary(ix: &Index) -> BTreeMap<String, Vec<String>> {
    summary_with(ix, &BTreeMap::new())
}

/// The jars `--summary` counts: one per distinct sha256, the first path in
/// order standing for its copies.
pub fn distinct_jars(ix: &Index) -> Vec<&JarInfo> {
    let mut seen = BTreeSet::new();
    ix.jars
        .values()
        .filter(|j| j.sha256.is_empty() || seen.insert(j.sha256.clone()))
        .collect()
}

/// [`summary`] with Arlecchino's answers (by path) deciding MIDletPascal.
pub fn summary_with(
    ix: &Index,
    answers: &BTreeMap<String, arl::Answer>,
) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for own in distinct_jars(ix) {
        let applied = answers.get(&own.path).map(|a| arl::apply(own, a));
        let j = applied.as_ref().unwrap_or(own);
        let file = Path::new(&j.path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        for k in j.kinds() {
            m.entry(k).or_default().push(file.clone());
        }
    }
    m
}

pub fn render_summary(s: &BTreeMap<String, Vec<String>>, distinct: usize) -> String {
    let mut rows: Vec<(&String, &Vec<String>)> = s.iter().collect();
    rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(b.0)));
    let mut o = format!("{distinct} distinct jars (copies counted once)\n");
    for (k, names) in rows {
        let _ = writeln!(o, "{:>5}  {k}", names.len());
        // plain and undetermined Java are the bulk: their names say nothing
        if k != "plain Java" && !k.starts_with("undetermined") {
            let _ = writeln!(o, "       {}", names.join(", "));
        }
    }
    o
}

const MANIFEST_KEYS: &[&str] = &[
    "MIDlet-Name",
    "MIDlet-Vendor",
    "MIDlet-Version",
    "MIDlet-1",
    "MicroEdition-Profile",
    "MicroEdition-Configuration",
];

pub fn render(j: &JarInfo, s: &Status) -> String {
    let mut o = String::new();
    let file = Path::new(&j.path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let _ = writeln!(o, "{file}");
    let _ = writeln!(o, "  path      {}", j.path);
    let _ = writeln!(o, "  sha256    {}", j.sha256);
    let _ = writeln!(o, "  size      {} bytes", j.size);
    for k in MANIFEST_KEYS {
        if let Some(v) = manifest_value(&j.manifest, k) {
            let _ = writeln!(o, "  {k:<27}{v}");
        }
    }
    let _ = writeln!(o, "  classes   {} ({} KB)", j.classes, j.class_kb);
    let ev = if j.evidence.is_empty() {
        String::new()
    } else {
        format!(" — {}", j.evidence.join("; "))
    };
    let made = if j.maker == Maker::Java && j.obfuscated && j.frameworks.is_empty() {
        "Java, obfuscated: maker and frameworks undetermined".to_string()
    } else {
        j.maker.label().to_string()
    };
    let _ = writeln!(o, "  made with {made}{ev}");
    if !j.frameworks.is_empty() {
        let _ = writeln!(o, "  framework {}", j.frameworks.join(", "));
    }
    if !j.uses_3d.is_empty() {
        let _ = writeln!(o, "  3D        {}", j.uses_3d.join(", "));
    }
    if let Some(e) = &j.error {
        let _ = writeln!(o, "  error     {e}");
    }
    if let Some(c) = &s.catalog {
        let _ = writeln!(o, "  catalog   {c}");
    }
    if s.corpus.is_empty() {
        let _ = writeln!(o, "  corpus    -");
    } else {
        let _ = writeln!(o, "  corpus    {}", s.corpus.join(", "));
    }
    for p in &s.playthroughs {
        let _ = writeln!(o, "  recording {p}");
    }
    if s.work.is_empty() {
        let _ = writeln!(o, "  work      -");
    }
    // a few hits of a folder one by one, many as a count: a game worked on
    // for weeks leaves dozens of logs and maps in one folder
    let mut by_root: BTreeMap<&str, Vec<&WorkHit>> = BTreeMap::new();
    for w in &s.work {
        by_root.entry(w.root.as_str()).or_default().push(w);
    }
    for (root, hits) in by_root {
        if hits.len() > WORK_SHOWN && hits.iter().all(|w| w.scout.is_none()) {
            let first = hits[0].path.strip_prefix(root).unwrap_or(&hits[0].path);
            let _ = writeln!(
                o,
                "  work      {root}: {} entries (e.g. …{first})",
                hits.len()
            );
            continue;
        }
        for w in hits {
            let by = if w.by == "name" {
                String::new()
            } else {
                format!(" (by {})", w.by)
            };
            let sc = w
                .scout
                .as_ref()
                .map(|x| format!(" [scout: {x}]"))
                .unwrap_or_default();
            let _ = writeln!(o, "  work      {}{by}{sc}", w.path);
        }
    }
    for c in &s.copies {
        let _ = writeln!(o, "  copy      {c}");
    }
    o
}

// ─────────────────────────────────────────────────────────────────────────────
// Command line
// ─────────────────────────────────────────────────────────────────────────────

pub fn main(args: &[String]) -> i32 {
    let mut reindex = false;
    let mut json = false;
    let mut want_summary = false;
    let mut want_risk = false;
    let mut no_arl = false;
    let mut given_arl: Option<String> = None;
    let mut config = expand("~/.config/brighella/jar-index.toml");
    let mut queries = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--reindex" => reindex = true,
            "--json" => json = true,
            "--summary" => want_summary = true,
            "--risk" => want_risk = true,
            "--no-arlecchino" => no_arl = true,
            "--arlecchino" => match it.next() {
                Some(p) => given_arl = Some(p.clone()),
                None => {
                    eprintln!("jar-info: --arlecchino needs a file\n{USAGE}");
                    return 2;
                }
            },
            "--config" => match it.next() {
                Some(p) => config = expand(p),
                None => {
                    eprintln!("jar-info: --config needs a file\n{USAGE}");
                    return 2;
                }
            },
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                return 0;
            }
            s if s.starts_with("--") => {
                eprintln!("jar-info: unknown option {s}\n{USAGE}");
                return 2;
            }
            s => queries.push(s.to_string()),
        }
    }
    if queries.is_empty() && !reindex && !want_summary {
        eprintln!("{USAGE}");
        return 2;
    }
    let cfg = match std::fs::read_to_string(&config) {
        Ok(t) => match IndexConfig::parse(&t) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("jar-info: {}: {e}", config.display());
                return 2;
            }
        },
        Err(e) => {
            eprintln!(
                "jar-info: {}: {e} (see docs/jar-info.md for its form)",
                config.display()
            );
            return 2;
        }
    };
    let cache = cfg.cache_path();
    let old = load_index(&cache);
    let ix = update_index(&cfg, &old, reindex, json);
    if ix != old {
        if let Err(e) = save_index(&cache, &ix) {
            eprintln!("jar-info: {e}");
        }
    }
    let corpus = load_corpus(&cfg);
    let tool = if no_arl {
        None
    } else {
        arl::find(
            given_arl.as_deref(),
            cfg.tools.arlecchino.as_deref(),
            corpus.as_ref(),
            std::env::var_os("PATH").as_deref(),
        )
    };
    let scratch = cache
        .parent()
        .map(|p| p.join("jar-info-arl"))
        .unwrap_or_else(|| expand("~/.cache/brighella/jar-info-arl"));
    let ask = |paths: Vec<String>| answers(tool.as_ref(), no_arl, &paths, &scratch);
    if want_summary {
        let own = distinct_jars(&ix);
        let distinct = own.len();
        let answers = ask(own.iter().map(|j| j.path.clone()).collect());
        let s = summary_with(&ix, &answers);
        let by = answered_by(&answers, tool.as_ref());
        let disagree: Vec<String> = own
            .iter()
            .filter_map(|j| {
                let d = arl::disagreement(j, answers.get(&j.path)?)?;
                let file = Path::new(&j.path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Some(format!("{file}: {d}"))
            })
            .collect();
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "distinct": distinct, "kinds": s,
                    "midletpascal_answered_by": by, "disagreements": disagree,
                }))
                .unwrap_or_default()
            );
        } else {
            print!("{}", render_summary(&s, distinct));
            println!("MIDletPascal answered by {by}");
            for d in &disagree {
                println!("  disagree  {d}");
            }
        }
        if queries.is_empty() {
            return 0;
        }
    }
    let catalog = load_catalog(&cfg);
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut found_all = true;
    let mut out_json = Vec::new();
    // every jar of every query first: Arlecchino is asked once
    let mut found: Vec<(&String, Vec<JarInfo>)> = Vec::new();
    for q in &queries {
        let mut shown = BTreeSet::new();
        // a copy of a jar already shown is one of its `copy` lines
        let hits: Vec<JarInfo> = lookup(&ix, q, &cwd)
            .into_iter()
            .filter(|j| j.sha256.is_empty() || shown.insert(j.sha256.clone()))
            .collect();
        found.push((q, hits));
    }
    let answers = ask(found
        .iter()
        .flat_map(|(_, h)| h.iter().map(|j| j.path.clone()))
        .collect());
    for (q, hits) in &found {
        if hits.is_empty() {
            found_all = false;
            if json {
                out_json.push(serde_json::json!({"query": q, "found": false}));
            } else {
                println!("{q}: not found in the index ({} jars)\n", ix.jars.len());
            }
            continue;
        }
        for own in hits {
            // found but not readable (cut short, not a zip): no answer, not 0
            if own.error.is_some() {
                found_all = false;
            }
            let a = answers
                .get(&own.path)
                .cloned()
                .unwrap_or_else(|| arl::Answer::Own("not asked".into()));
            let j = &arl::apply(own, &a);
            let s = status_of(j, &ix, corpus.as_ref(), &catalog);
            // read from the file when asked: the index keeps no bytecode
            let rk = want_risk.then(|| match std::fs::read(&j.path) {
                Ok(b) => risk::analyse(&b, j.maker == Maker::MidletPascal),
                Err(e) => risk::Risk {
                    error: Some(e.to_string()),
                    summary: "unreadable".into(),
                    ..risk::Risk::default()
                },
            });
            if json {
                let mut v = serde_json::json!({"query": q, "found": true, "jar": j, "status": s});
                match &a {
                    arl::Answer::Arlecchino(verdict) => {
                        v["answered_by"] = serde_json::json!({"arlecchino": tool});
                        v["arlecchino"] = serde_json::json!(verdict);
                    }
                    arl::Answer::Own(why) => {
                        v["answered_by"] = serde_json::json!({"own_check": why});
                    }
                }
                if let Some(d) = arl::disagreement(own, &a) {
                    v["disagreement"] = serde_json::json!(d);
                }
                if let Some(r) = &rk {
                    v["risk"] = serde_json::json!(r);
                }
                out_json.push(v);
            } else {
                let mut text = render(own, &s);
                text = with_answer(&text, own, &a, tool.as_ref());
                if let Some(r) = &rk {
                    text.push_str(&risk::render(r));
                }
                println!("{text}");
            }
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&out_json).unwrap_or_default()
        );
    }
    if found_all {
        0
    } else {
        1
    }
}

/// Who answers whether each jar is MIDletPascal: Arlecchino's verdict, or
/// Brighella's own check with the reason Arlecchino did not answer.
fn answers(
    tool: Option<&arl::Tool>,
    no_arl: bool,
    paths: &[String],
    scratch: &Path,
) -> BTreeMap<String, arl::Answer> {
    let own = |why: String| -> BTreeMap<String, arl::Answer> {
        paths
            .iter()
            .map(|p| (p.clone(), arl::Answer::Own(why.clone())))
            .collect()
    };
    if paths.is_empty() {
        return BTreeMap::new();
    }
    let Some(t) = tool else {
        return own(if no_arl {
            "--no-arlecchino".into()
        } else {
            "no arlecchino (none in --arlecchino, [tools] of the config or of the corpus, or PATH)"
                .into()
        });
    };
    match arl::ask(&t.bin, paths, scratch) {
        Err(e) => own(format!("arlecchino did not answer: {e}")),
        Ok(v) => paths
            .iter()
            .map(|p| {
                let a = match v.get(p) {
                    Some(x) => arl::Answer::Arlecchino(x.clone()),
                    None => arl::Answer::Own("arlecchino gave no verdict on this jar".into()),
                };
                (p.clone(), a)
            })
            .collect(),
    }
}

/// "Arlecchino: BIN (from)", the own check with its reason, or both counted.
fn answered_by(answers: &BTreeMap<String, arl::Answer>, tool: Option<&arl::Tool>) -> String {
    let by_arl = answers
        .values()
        .filter(|a| matches!(a, arl::Answer::Arlecchino(_)))
        .count();
    let own_why = answers.values().find_map(|a| match a {
        arl::Answer::Own(w) => Some(w.as_str()),
        arl::Answer::Arlecchino(_) => None,
    });
    let arl_name = tool
        .map(|t| format!("Arlecchino: {} ({})", t.bin, t.from))
        .unwrap_or_else(|| "Arlecchino".into());
    match own_why {
        None => arl_name,
        Some(w) if by_arl == 0 => format!("Brighella's own check (runtime class names): {w}"),
        Some(w) => format!(
            "{arl_name} for {by_arl} jars, Brighella's own check for {} ({w})",
            answers.len() - by_arl
        ),
    }
}

/// The text of [`render`] with who answered on MIDletPascal: when
/// Arlecchino's verdict changes the maker, `made with` is its verdict and the
/// own check's line follows as `own check`.
pub fn with_answer(text: &str, own: &JarInfo, a: &arl::Answer, tool: Option<&arl::Tool>) -> String {
    let applied = arl::apply(own, a);
    let mut o = String::new();
    for line in text.lines() {
        match line.strip_prefix("  made with ") {
            Some(rest) if applied.maker != own.maker => {
                let _ = writeln!(o, "  made with {}", applied.maker.label());
                let _ = writeln!(o, "  own check {rest}");
                o.push_str(&arl::render(own, a, tool));
            }
            Some(_) => {
                let _ = writeln!(o, "{line}");
                o.push_str(&arl::render(own, a, tool));
            }
            None => {
                let _ = writeln!(o, "{line}");
            }
        }
    }
    o
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A minimal class file: `this` extends `sup`, with extra class names in
    /// its constant pool.
    fn class(this: &str, sup: &str, refs: &[&str]) -> Vec<u8> {
        let mut cp: Vec<u8> = Vec::new();
        let mut n = 1u16;
        let mut add_class = |name: &str, cp: &mut Vec<u8>| -> u16 {
            cp.push(1);
            cp.extend_from_slice(&(name.len() as u16).to_be_bytes());
            cp.extend_from_slice(name.as_bytes());
            cp.push(7);
            cp.extend_from_slice(&n.to_be_bytes());
            n += 2;
            n - 1
        };
        let t = add_class(this, &mut cp);
        let s = add_class(sup, &mut cp);
        for r in refs {
            add_class(r, &mut cp);
        }
        let mut b = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 46];
        b.extend_from_slice(&n.to_be_bytes());
        b.extend_from_slice(&cp);
        b.extend_from_slice(&0x21u16.to_be_bytes());
        b.extend_from_slice(&t.to_be_bytes());
        b.extend_from_slice(&s.to_be_bytes());
        // interfaces, fields, methods, attributes: none
        b.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn jar(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (n, b) in entries {
            w.start_file(*n, o).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn manifest(created_by: &str) -> (&'static str, Vec<u8>) {
        (
            "META-INF/MANIFEST.MF",
            format!(
                "Manifest-Version: 1.0\r\nMIDlet-1: kisa, /icon.png, FW\r\nMIDlet-Name: kisa\r\n\
                 MIDlet-Vendor: MYMIDlet\r\nMIDlet-Version: 1.0.0\r\nMicroEdition-Profile: MIDP-1.0\r\n\
                 Created-By: {created_by}\r\n"
            )
            .into_bytes(),
        )
    }

    const MIDLET: &str = "javax/microedition/midlet/MIDlet";
    const CANVAS: &str = "javax/microedition/lcdui/Canvas";
    const OBJECT: &str = "java/lang/Object";

    fn pascal_runtime() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("FW.class", class("FW", MIDLET, &[])),
            ("M.class", class("M", CANVAS, &[])),
            ("S.class", class("S", OBJECT, &[])),
            ("FS.class", class("FS", OBJECT, &[])),
            ("Lib_vibra.class", class("Lib_vibra", OBJECT, &[])),
        ]
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // two blocks
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn midletpascal_runtime_is_recognised() {
        let mut e = pascal_runtime();
        e.push(manifest("1.1.0_00 (MIDletPascal)"));
        let j = analyse_bytes(&jar(&e));
        assert_eq!(j.maker, Maker::MidletPascal, "{:?}", j.evidence);
        assert_eq!(j.classes, 5);
        assert_eq!(j.manifest["MIDlet-Name"], "kisa");
        let ev = j.evidence.join("; ");
        assert!(ev.contains("runtime S FS"), "{ev}");
        assert!(ev.contains("libraries Lib_vibra"), "{ev}");
        assert!(ev.contains("Created-By: 1.1.0_00 (MIDletPascal)"), "{ev}");
        assert!(j.uses_3d.is_empty() && j.frameworks.is_empty());
        // its short runtime names are not obfuscation
        assert!(!j.obfuscated);
        assert_eq!(j.kinds(), ["MIDletPascal"]);
        assert!(j.error.is_none());
        // the runtime alone is enough: the manifest may say anything
        let mut e = pascal_runtime();
        e.push(manifest("JavaME"));
        assert_eq!(analyse_bytes(&jar(&e)).maker, Maker::MidletPascal);
    }

    #[test]
    fn a_wrong_midletpascal_guess_is_caught() {
        // the manifest says MIDletPascal, the classes are plain Java
        let j = analyse_bytes(&jar(&[
            manifest("1.1.0_00 (MIDletPascal)"),
            ("Main.class", class("Main", MIDLET, &[])),
            ("Game.class", class("Game", CANVAS, &[])),
        ]));
        assert_eq!(j.maker, Maker::Java);
        assert!(j.evidence[0].contains("not there"), "{:?}", j.evidence);
        // FW that is no MIDlet
        let j = analyse_bytes(&jar(&[
            ("FW.class", class("FW", OBJECT, &[])),
            ("M.class", class("M", CANVAS, &[])),
        ]));
        assert_eq!(j.maker, Maker::Java);
        // M that is no Canvas, even with the manifest's word for it
        let j = analyse_bytes(&jar(&[
            manifest("1.1.0_00 (MIDletPascal)"),
            ("FW.class", class("FW", MIDLET, &[])),
            ("M.class", class("M", OBJECT, &[])),
        ]));
        assert_eq!(j.maker, Maker::Java);
        // no M
        let j = analyse_bytes(&jar(&[("FW.class", class("FW", MIDLET, &[]))]));
        assert_eq!(j.maker, Maker::Java);
        // FW and M inside a package are someone else's classes
        let j = analyse_bytes(&jar(&[
            ("a/FW.class", class("a/FW", MIDLET, &[])),
            ("a/M.class", class("a/M", CANVAS, &[])),
        ]));
        assert_eq!(j.maker, Maker::Java);
    }

    #[test]
    fn mobilebasic_program_is_recognised() {
        let j = analyse_bytes(&jar(&[
            ("Main.class", class("Main", MIDLET, &[])),
            ("Autorun.bas", vec![0x4D, 0x42, 0x00, 0x01, 0, 0]),
        ]));
        assert_eq!(j.maker, Maker::MobileBasic);
        assert!(j.evidence[0].contains("Autorun.bas"));
        let j = analyse_bytes(&jar(&[("p.bas", vec![0x4D, 0x42, 0x01, 0x91])]));
        assert_eq!(j.maker, Maker::MobileBasic);
        // "MB" alone, or another format number, is not a program
        let j = analyse_bytes(&jar(&[
            ("a.bas", b"MB".to_vec()),
            ("b.bin", vec![0x4D, 0x42, 0x00, 0x02]),
        ]));
        assert_eq!(j.maker, Maker::Java);
    }

    #[test]
    fn three_d_apis_are_seen() {
        let j = analyse_bytes(&jar(&[(
            "G.class",
            class("G", CANVAS, &["javax/microedition/m3g/Graphics3D"]),
        )]));
        assert_eq!(j.uses_3d, ["M3G"]);
        let j = analyse_bytes(&jar(&[(
            "G.class",
            class("G", CANVAS, &["com/mascotcapsule/micro3d/v3/Graphics3D"]),
        )]));
        assert_eq!(j.uses_3d, ["MascotCapsule"]);
        // a class merely named like the package is not M3G
        let j = analyse_bytes(&jar(&[(
            "G.class",
            class("G", CANVAS, &["javax/microedition/m3gx", "m3g/Graphics3D"]),
        )]));
        assert!(j.uses_3d.is_empty(), "{:?}", j.uses_3d);
    }

    #[test]
    fn every_framework_is_recognised() {
        let cases: &[(&str, &str, &str)] = &[
            ("Mobile Processing", "Sketch", "processing/core/PMIDlet"),
            ("Hecl", "Main", "org/hecl/Interp"),
            ("Kahlua", "Main", "se/krka/kahlua/vm/LuaState"),
            ("J2ME Polish", "Main", "de/enough/polish/ui/Screen"),
            ("LWUIT", "Main", "com/sun/lwuit/Form"),
            ("ExEn (probably)", "Main", "com/infusio/Game"),
            ("ExEn (probably)", "Main", "exen/Game"),
        ];
        for (label, this, sup) in cases {
            let j = analyse_bytes(&jar(&[(
                "Main.class",
                class(this, sup, &["javax/microedition/lcdui/Display"]),
            )]));
            assert_eq!(j.frameworks, [*label], "{sup}");
            assert_eq!(j.kinds(), [*label]);
        }
        // a bundled framework: its classes are in the jar itself
        let j = analyse_bytes(&jar(&[(
            "com/sun/lwuit/Form.class",
            class("com/sun/lwuit/Form", OBJECT, &[]),
        )]));
        assert_eq!(j.frameworks, ["LWUIT"]);
    }

    #[test]
    fn a_wrong_framework_guess_is_caught() {
        // names that merely look alike are no framework
        let j = analyse_bytes(&jar(&[(
            "Main.class",
            class(
                "Main",
                MIDLET,
                &[
                    "processing/Core",
                    "org/heclx/Interp",
                    "se/krka/Other",
                    "de/enough/Polished",
                    "com/sun/lwuitx/Form",
                    "a/exenta/B",
                ],
            ),
        )]));
        assert!(j.frameworks.is_empty(), "{:?}", j.frameworks);
        assert_eq!(j.kinds(), ["plain Java"]);
        // an obfuscated jar with no known package is undetermined, not guessed
        let j = analyse_bytes(&jar(&[
            ("a.class", class("a", MIDLET, &[])),
            ("b.class", class("b", CANVAS, &[])),
            ("c.class", class("c", OBJECT, &[])),
            ("Main.class", class("Main", OBJECT, &[])),
        ]));
        assert!(j.obfuscated);
        assert!(j.frameworks.is_empty());
        assert_eq!(j.kinds(), ["undetermined (obfuscated)"]);
        // an obfuscated jar that still names a framework's package keeps it
        let j = analyse_bytes(&jar(&[
            ("a.class", class("a", "com/sun/lwuit/Form", &[])),
            ("b.class", class("b", OBJECT, &[])),
            ("c.class", class("c", OBJECT, &[])),
        ]));
        assert_eq!(j.kinds(), ["LWUIT"]);
    }

    #[test]
    fn broken_jar_is_reported_not_guessed() {
        let j = analyse_bytes(b"PK\x03\x04 not really");
        assert!(j.error.is_some());
        assert_eq!(j.maker, Maker::Java);
        assert!(j.evidence.is_empty());
        assert_eq!(j.kinds(), ["unreadable"]);
    }

    #[test]
    fn names_match_by_key_and_first_word() {
        assert_eq!(name_key("Santa Gomez.jar"), "santagomez");
        assert_eq!(name_key("X-COM.jar"), "xcom");
        assert_eq!(name_key("KISA.JAR"), "kisa");
        assert_eq!(name_key("allods.replays"), "allods");
        let work = vec![
            "/w/scout/KISA".to_string(),
            "/w/robot/allods.json".to_string(),
            "/w/robot/allodsx.json".to_string(),
            "/w/robot/kisa2".to_string(),
        ];
        let h = work_hits(&work, Path::new("/j/KISA.JAR"));
        assert_eq!(h.len(), 1, "{h:?}");
        assert_eq!(h[0].by, "name");
        let h = work_hits(&work, Path::new("/j/Allods_1_2_240x320.jar"));
        assert_eq!(h.len(), 1, "{h:?}");
        assert_eq!(
            (h[0].path.as_str(), h[0].by.as_str()),
            ("/w/robot/allods.json", "first word")
        );
        // a short first word matches nothing alone
        assert!(work_hits(&["/w/x".to_string()], Path::new("/j/X-COM.jar")).is_empty());
    }

    #[test]
    fn corpus_status_names_games_suites_and_recordings() {
        let c: toml::Value = r#"
            [tools]
            midp_rt = "/t/midp-rt.jar"
            [[game]]
            name = "Liftboy"
            jar = "/j/Liftboy.jar"
            playthroughs = ["/r/lift.json"]
            [[game]]
            name = "Other"
            jar = "/j/Other.jar"
            [[suite]]
            name = "stale"
            argv = ["arl", "replay", "--jar", "/j/Liftboy.jar"]
        "#
        .parse()
        .unwrap();
        let (sets, plays) = corpus_status(&c, Path::new("/j/Liftboy.jar"));
        assert_eq!(sets, ["game:Liftboy", "suite:stale"]);
        assert_eq!(plays, ["/r/lift.json"]);
        let (sets, _) = corpus_status(&c, Path::new("/j/Nothing.jar"));
        assert!(sets.is_empty());
        // tools are no corpus entry, nor are they indexed as our jars
        assert!(corpus_status(&c, Path::new("/t/midp-rt.jar")).0.is_empty());
        assert_eq!(
            corpus_jar_paths(&c).into_iter().collect::<Vec<_>>(),
            [
                PathBuf::from("/j/Liftboy.jar"),
                PathBuf::from("/j/Other.jar")
            ]
        );
    }

    #[test]
    fn a_bare_file_name_is_a_path() {
        let dir =
            std::env::temp_dir().join(format!("brighella-jarinfo-bare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = pascal_runtime();
        e.push(manifest("1.1.0_00 (MIDletPascal)"));
        std::fs::write(dir.join("foo.jar"), jar(&e)).unwrap();
        // not in the index, no slash in the argument: still that file
        let hits = lookup(&Index::default(), "foo.jar", &dir);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].path.ends_with("/foo.jar"), "{}", hits[0].path);
        assert_eq!(hits[0].maker, Maker::MidletPascal);
        // an indexed copy of that file is its index entry
        let abs = std::fs::canonicalize(dir.join("foo.jar")).unwrap();
        let mut ix = Index::default();
        let mut cached = hits[0].clone();
        cached.evidence = vec!["from the index".into()];
        ix.jars.insert(abs.to_string_lossy().into_owned(), cached);
        assert_eq!(lookup(&ix, "foo.jar", &dir)[0].evidence, ["from the index"]);
        // no such file: a name searched in the index, as before
        assert!(lookup(&Index::default(), "bar.jar", &dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_attribute_names_ignore_case() {
        let mut e = pascal_runtime();
        e.push((
            "META-INF/MANIFEST.MF",
            b"Manifest-Version: 1.0\r\nmidlet-name: Kisa\r\nMIDLET-VENDOR: Danil\r\n\
              MIDlet-version: 1.0.0\r\ncreated-by: 1.1.0_00 (MIDletPascal)\r\n"
                .to_vec(),
        ));
        let mut j = analyse_bytes(&jar(&e));
        j.path = "/j/k.jar".into();
        assert_eq!(manifest_value(&j.manifest, "MIDlet-Name"), Some("Kisa"));
        assert!(j
            .evidence
            .iter()
            .any(|x| x == "Created-By: 1.1.0_00 (MIDletPascal)"));
        let mut ix = Index::default();
        ix.jars.insert(j.path.clone(), j.clone());
        assert_eq!(find(&ix, "kisa").len(), 1);
        assert_eq!(find(&ix, "danil").len(), 1);
        let text = render(&j, &Status::default());
        assert!(text.contains("MIDlet-Name"), "{text}");
        assert!(text.contains("Kisa"), "{text}");
        assert!(text.contains("1.0.0"), "{text}");
        // the exact spelling wins when both are there
        let m: BTreeMap<String, String> = [
            ("midlet-name".to_string(), "low".to_string()),
            ("MIDlet-Name".to_string(), "exact".to_string()),
        ]
        .into();
        assert_eq!(manifest_value(&m, "MIDlet-Name"), Some("exact"));
        assert_eq!(manifest_value(&m, "MIDlet-Vendor"), None);
    }

    #[test]
    fn catalog_rows_become_hints() {
        let m = parse_catalog(
            "KISA.JAR\tkisa\tMYMIDlet\t1.0.0\t4\t43\t\nX.jar\tX\tV\t1\t3\t7\tmedia,\nbad\n",
        );
        assert_eq!(
            m["kisa.jar"],
            "kisa / MYMIDlet / 1.0.0 / 4 classes / 43 KB / API: -"
        );
        assert!(m["x.jar"].ends_with("API: media"));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn index_finds_jars_and_rereads_only_changed_folders() {
        let root = std::env::temp_dir().join(format!("brighella-jarinfo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let jars = root.join("jars");
        std::fs::create_dir_all(jars.join("deep/deeper")).unwrap();
        std::fs::create_dir_all(root.join("work/scout/KISA")).unwrap();
        let mut e = pascal_runtime();
        e.push(manifest("1.1.0_00 (MIDletPascal)"));
        let k = jar(&e);
        std::fs::write(jars.join("KISA.JAR"), &k).unwrap();
        std::fs::write(jars.join("deep/copy.jar"), &k).unwrap();
        // below the depth: never seen
        std::fs::write(jars.join("deep/deeper/hidden.jar"), &k).unwrap();
        let lw = jar(&[("Main.class", class("Main", MIDLET, &["com/sun/lwuit/Form"]))]);
        std::fs::write(jars.join("lw.jar"), &lw).unwrap();
        std::fs::write(
            root.join("work/scout/KISA/scout.json"),
            r#"{"category":"no-start","build":"failed","replay":"diverged"}"#,
        )
        .unwrap();
        let cfg = IndexConfig::parse(&format!(
            "[[root]]\npath = \"{}\"\ndepth = 2\n[[work]]\npath = \"{}/wor*\"\ndepth = 2\n",
            jars.display(),
            root.display()
        ))
        .unwrap();
        let ix = update_index(&cfg, &Index::default(), false, true);
        assert_eq!(ix.jars.len(), 3, "{:?}", ix.jars.keys());
        // by file name and by MIDlet-Name: both copies carry "kisa"
        assert_eq!(find(&ix, "kisa").len(), 2);
        assert_eq!(find(&ix, "MYMIDLET").len(), 2);
        let main = ix.jars[&jars.join("KISA.JAR").to_string_lossy().into_owned()].clone();
        assert_eq!(main.maker, Maker::MidletPascal);
        let s = status_of(&main, &ix, None, &BTreeMap::new());
        assert_eq!(s.copies.len(), 1);
        assert_eq!(s.work.len(), 1, "{:?}", s.work);
        assert_eq!(
            s.work[0].scout.as_deref(),
            Some("no-start, build failed, replay diverged")
        );
        let text = render(&main, &s);
        assert!(text.contains("made with MIDletPascal"), "{text}");
        assert!(find(&ix, "nothing-like-this").is_empty());
        // the corpus names the other copy: the status is the same bytes'
        let corpus: toml::Value = format!(
            "[[game]]\nname = \"Kisa\"\njar = \"{}\"\nplaythroughs = [\"/r/k.json\"]\n",
            jars.join("deep/copy.jar").display()
        )
        .parse()
        .unwrap();
        let s = status_of(&main, &ix, Some(&corpus), &BTreeMap::new());
        assert_eq!(s.corpus, ["game:Kisa"]);
        assert_eq!(s.playthroughs, ["/r/k.json"]);
        assert_eq!(s.work[0].root, root.join("work").to_string_lossy());
        // many hits in one work folder are a count, a few are listed
        let many = Status {
            work: (0..5)
                .map(|i| WorkHit {
                    path: format!("/w/logs/kisa{i}"),
                    by: "name".into(),
                    scout: None,
                    root: "/w".into(),
                })
                .chain(std::iter::once(WorkHit {
                    path: "/s/KISA".into(),
                    by: "name".into(),
                    scout: Some("no-start, build failed, replay diverged".into()),
                    root: "/s".into(),
                }))
                .collect(),
            ..Status::default()
        };
        let text = render(&main, &many);
        assert!(
            text.contains("  work      /s/KISA [scout: no-start"),
            "{text}"
        );
        assert!(
            text.contains("  work      /w: 5 entries (e.g. …/logs/kisa0)"),
            "{text}"
        );
        assert!(!text.contains("/w/logs/kisa1"), "{text}");
        // the summary counts copies once
        let sum = summary(&ix);
        assert_eq!(sum["MIDletPascal"].len(), 1);
        assert_eq!(sum["LWUIT"], ["lw.jar"]);
        let shown = render_summary(&sum, 2);
        assert!(shown.contains("    1  LWUIT\n       lw.jar"), "{shown}");
        // a second run changes nothing
        let mut ix2 = update_index(&cfg, &ix, false, true);
        assert_eq!(ix2, ix);
        // a cached entry is trusted while size and mtime hold; --reindex
        // must not keep a spoiled analysis
        ix2.jars.values_mut().for_each(|j| j.maker = Maker::Java);
        let kept = update_index(&cfg, &ix2, false, true);
        assert!(kept.jars.values().all(|j| j.maker == Maker::Java));
        let rebuilt = update_index(&cfg, &ix2, true, true);
        assert_eq!(
            rebuilt
                .jars
                .values()
                .filter(|j| j.maker == Maker::MidletPascal)
                .count(),
            2
        );
        // a new jar changes its folder's mtime: found without --reindex
        std::fs::write(jars.join("new.jar"), &k).unwrap();
        let ix3 = update_index(&cfg, &ix, false, true);
        assert_eq!(ix3.jars.len(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The index with an obfuscated MIDletPascal program (no `FW`/`M`
    /// runtime names: Brighella's own check cannot tell) and a plain one.
    fn arl_index(root: &Path) -> (Index, String, String) {
        std::fs::create_dir_all(root).unwrap();
        let obf = jar(&[
            ("FW.class", class("FW", MIDLET, &["g"])),
            ("g.class", class("g", CANVAS, &[])),
            ("a.class", class("a", OBJECT, &[])),
            ("b.class", class("b", OBJECT, &[])),
            manifest("1.1.0_00 (MIDletPascal)"),
        ]);
        let kaleo = root.join("kaleostra.jar");
        std::fs::write(&kaleo, &obf).unwrap();
        let mut e = pascal_runtime();
        e.push(manifest("JavaME"));
        let kisa = root.join("KISA.JAR");
        std::fs::write(&kisa, jar(&e)).unwrap();
        let cfg =
            IndexConfig::parse(&format!("[[root]]\npath = \"{}\"\n", root.display())).unwrap();
        let ix = update_index(&cfg, &Index::default(), false, true);
        (
            ix,
            kaleo.to_string_lossy().into_owned(),
            kisa.to_string_lossy().into_owned(),
        )
    }

    /// A fake `pascal-check --json FILE`: a jar named `*kaleo*` is an
    /// obfuscated program, every other one is not MIDletPascal at all (so
    /// it disagrees with the own check on KISA).
    const FAKE_ARL: &str = r#"#!/bin/sh
[ "$1" = pascal-check ] || exit 9
shift
out=""; sep=""; json=""
while [ $# -gt 0 ]; do
  case "$1" in
    --json) json="$2"; shift 2; continue ;;
    *kaleo*) out="$out$sep{\"path\":\"$1\",\"pascal\":true,\"version\":\"2.0x\",\"obfuscated\":true,\"classes\":{\"FW\":\"midlet\",\"g\":\"program\"}}" ;;
    *) out="$out$sep{\"path\":\"$1\",\"pascal\":false,\"why\":\"no fixed frame\"}" ;;
  esac
  sep=","; shift
done
echo "[$out]" > "$json"
"#;

    #[test]
    fn arlecchino_answers_the_summary_and_the_report() {
        let root =
            std::env::temp_dir().join(format!("brighella-jarinfo-arl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (ix, kaleo, kisa) = arl_index(&root.join("jars"));
        // the own check: KISA yes, the obfuscated one undetermined
        let own = summary(&ix);
        assert_eq!(own["MIDletPascal"], ["KISA.JAR"]);
        assert_eq!(own["undetermined (obfuscated)"], ["kaleostra.jar"]);

        let bin = root.join("arlecchino");
        crate::test_support::write_script(&bin, FAKE_ARL);
        let tool = arl::Tool {
            bin: bin.to_string_lossy().into_owned(),
            from: "jar-index [tools]".into(),
        };
        let paths = vec![kaleo.clone(), kisa.clone()];
        let a = answers(Some(&tool), false, &paths, &root.join("scratch"));
        let s = summary_with(&ix, &a);
        assert_eq!(s["MIDletPascal"], ["kaleostra.jar"]);
        assert!(s["plain Java"].contains(&"KISA.JAR".to_string()), "{s:?}");
        assert!(answered_by(&a, Some(&tool)).starts_with("Arlecchino: "));

        let j = &ix.jars[&kaleo];
        let text = with_answer(&render(j, &Status::default()), j, &a[&kaleo], Some(&tool));
        assert!(text.contains("  made with MIDletPascal\n"), "{text}");
        assert!(text.contains("  own check Java, obfuscated"), "{text}");
        assert!(text.contains("  answered  by Arlecchino: "), "{text}");
        assert!(text.contains("  roles     FW midlet, g program"), "{text}");
        assert!(text.contains("  disagree  "), "{text}");
        // the order of the report stays: made with, then the corpus
        assert!(text.find("made with").unwrap() < text.find("corpus").unwrap());

        // no arlecchino: the own check answers and says so
        let none = answers(None, false, &paths, &root.join("scratch"));
        assert_eq!(summary_with(&ix, &none), own);
        let by = answered_by(&none, None);
        assert!(
            by.starts_with("Brighella's own check") && by.contains("no arlecchino"),
            "{by}"
        );
        let off = answers(None, true, &paths, &root.join("scratch"));
        assert_eq!(off[&kisa], arl::Answer::Own("--no-arlecchino".into()));
        // an arlecchino that fails: the own check, with its error
        let bad = arl::Tool {
            bin: root.join("missing").to_string_lossy().into_owned(),
            from: "PATH".into(),
        };
        let failed = answers(Some(&bad), false, &paths, &root.join("scratch"));
        assert_eq!(summary_with(&ix, &failed), own);
        assert!(answered_by(&failed, Some(&bad)).contains("did not answer"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `faults` on #65: a jar cut short printed «not a readable jar … Could
    /// not find EOCD» and exited 0, a false "fine" for scripts. Found but
    /// unreadable is exit 1, like not found; a good jar stays 0.
    #[test]
    fn an_unreadable_jar_is_exit_1() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("jar-info-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("jars")).unwrap();
        let good = jar(&[("Main.class", class("Main", MIDLET, &[]))]);
        std::fs::write(root.join("jars/good.jar"), &good).unwrap();
        std::fs::write(root.join("jars/cut.jar"), &good[..good.len() / 2]).unwrap();
        let cfg = root.join("jar-index.toml");
        std::fs::write(
            &cfg,
            format!(
                "cache = {:?}\n[[root]]\npath = {:?}\n",
                root.join("index.json").display().to_string(),
                root.join("jars").display().to_string()
            ),
        )
        .unwrap();
        let run = |q: &str| {
            let args: Vec<String> = [
                "--config",
                &cfg.display().to_string(),
                "--no-arlecchino",
                "--json",
                q,
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            main(&args)
        };
        assert_eq!(run(&root.join("jars/good.jar").display().to_string()), 0);
        assert_eq!(run(&root.join("jars/cut.jar").display().to_string()), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
