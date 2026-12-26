//! `brighella arc` — opens a game's data archive and takes the texts and
//! names out of it, for the name tables of twins (a J2ME game whose names
//! are guessed and the same game's data from another platform).
//!
//! * `arc ls FILE` — the entries: name, offset, size, what the bytes are;
//!   `--chunks` adds the stream chunks and embedded assets of each.
//! * `arc extract FILE --out DIR` — every entry (or `--entry NAME`) as a
//!   file; `--assets` also every embedded asset of a stream.
//! * `arc strings FILE` — printable ASCII and UTF-16LE strings of every
//!   entry, `--zlib` also inside the zlib streams found.
//! * `arc names FILE` — the name table: every text of the string database
//!   with its id, names by kind (characters, places, items, spells, races…)
//!   as TSV or `--json`.
//! * `arc diff OLD.tsv NEW.tsv` — what changed between two name tables.
//! * `arc match NAMES.tsv REF…` — which words of a name table are in the
//!   identifiers of other files (a rename map, sources): the vocabulary a
//!   name guesser could use.
//!
//! A file that is no archive is read as one entry (strings and zlib
//! streams work on any file). The formats are in [`format`], the scans in
//! [`scan`], the table in [`names`]: pure code without the rest of
//! Brighella, see `docs/arc.md`.
//!
//! Exit codes: 0 done, 1 a file could not be read or is broken, 2 bad
//! arguments.

pub mod format;
pub mod names;
pub mod scan;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use format::{Archive, Entry, Kind, Layout};

const USAGE: &str = "usage: brighella arc ls FILE [--chunks] [--json]
       brighella arc extract FILE --out DIR [--entry NAME]… [--assets]
       brighella arc strings FILE [--entry NAME]… [--min N] [--enc ascii|utf16|all] [--zlib] [--json]
       brighella arc names FILE [--lang PART] [--ids FILE]… [--zlib] [--kind KIND]… [--json] [-o OUT]
       brighella arc diff OLD.tsv NEW.tsv [--json]
       brighella arc match NAMES.tsv REF… [--texts] [--json]";

fn usage(why: &str) -> i32 {
    eprintln!("arc: {why}\n{USAGE}\n(see docs/arc.md)");
    2
}

fn fail(why: &str) -> i32 {
    eprintln!("arc: {why}");
    1
}

/// An opened file: its bytes and table (a one-entry table when it is no
/// archive).
struct Opened {
    data: Vec<u8>,
    table: Archive,
    raw: bool,
}

fn open(path: &str) -> Result<Opened, String> {
    let data = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    match format::parse_archive(&data) {
        Ok(table) => Ok(Opened {
            data,
            table,
            raw: false,
        }),
        Err(e) if data.starts_with(format::ARC_MAGIC) => {
            Err(format!("{path}: a broken A2.0 archive {e}"))
        }
        Err(_) => {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string());
            let entry = Entry {
                index: 0,
                name,
                offset: 0,
                size: data.len(),
                flags: 0,
            };
            let table = Archive {
                layout: Layout::V1,
                data_start: 0,
                names_at: 0,
                names_len: 0,
                entries: vec![entry],
            };
            Ok(Opened {
                data,
                table,
                raw: true,
            })
        }
    }
}

/// The parsed flags of a subcommand: positional arguments and options.
#[derive(Default)]
struct Args {
    pos: Vec<String>,
    json: bool,
    chunks: bool,
    assets: bool,
    zlib: bool,
    texts: bool,
    out: Option<PathBuf>,
    entries: Vec<String>,
    ids: Vec<String>,
    kinds: Vec<names::NameKind>,
    lang: Option<String>,
    min: Option<usize>,
    enc: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = |what: &str| {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{key} needs {what}"))
        };
        match key {
            "--json" => a.json = true,
            "--chunks" => a.chunks = true,
            "--assets" => a.assets = true,
            "--zlib" => a.zlib = true,
            "--texts" => a.texts = true,
            "--out" | "-o" => a.out = Some(PathBuf::from(value("a path")?)),
            "--entry" => a.entries.push(value("an entry name")?),
            "--ids" => a.ids.push(value("a file")?),
            "--lang" => a.lang = Some(value("a part of a string database's name")?),
            "--kind" => {
                let v = value("a kind")?;
                let k = names::NameKind::parse(&v).ok_or(format!(
                    "unknown kind {v:?} (one of {})",
                    names::NameKind::ALL.map(|k| k.label()).join(", ")
                ))?;
                a.kinds.push(k);
            }
            "--min" => {
                a.min = Some(
                    value("a number")?
                        .parse()
                        .map_err(|_| "--min needs a number".to_string())?,
                )
            }
            "--enc" => {
                let v = value("ascii, utf16 or all")?;
                if !matches!(v.as_str(), "ascii" | "utf16" | "all") {
                    return Err(format!("--enc {v:?}: one of ascii, utf16, all"));
                }
                a.enc = Some(v);
            }
            k if k.starts_with('-') && k.len() > 1 => {
                return Err(format!("unknown argument {k:?}"))
            }
            _ => a.pos.push(arg.clone()),
        }
    }
    Ok(a)
}

/// `brighella arc …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let Some(sub) = args.first() else {
        return usage("a subcommand is needed");
    };
    if matches!(sub.as_str(), "-h" | "--help") {
        println!("{USAGE}\n(see docs/arc.md)");
        return 0;
    }
    let a = match parse_args(&args[1..]) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    match sub.as_str() {
        "ls" => cmd_ls(&a),
        "extract" => cmd_extract(&a),
        "strings" => cmd_strings(&a),
        "names" => cmd_names(&a),
        "diff" => cmd_diff(&a),
        "match" => cmd_match(&a),
        other => usage(&format!("unknown subcommand {other:?}")),
    }
}

fn one_file(a: &Args) -> Result<Opened, i32> {
    match a.pos.as_slice() {
        [f] => open(f).map_err(|e| fail(&e)),
        [] => Err(usage("FILE is needed")),
        _ => Err(usage(&format!("one FILE, got {}", a.pos.len()))),
    }
}

/// The entries `--entry` names (all without it); an unknown name is an error.
fn selected<'a>(o: &'a Opened, wanted: &[String]) -> Result<Vec<&'a Entry>, String> {
    if wanted.is_empty() {
        return Ok(o.table.entries.iter().collect());
    }
    wanted
        .iter()
        .map(|w| {
            o.table
                .entries
                .iter()
                .find(|e| &e.name == w)
                .ok_or(format!("no entry {w:?}"))
        })
        .collect()
}

fn cmd_ls(a: &Args) -> i32 {
    let o = match one_file(a) {
        Ok(o) => o,
        Err(c) => return c,
    };
    let mut rows = Vec::new();
    for e in &o.table.entries {
        let bytes = e.bytes(&o.data);
        let kind = format::detect_kind(&e.name, bytes);
        let mut chunks = Vec::new();
        if a.chunks && kind == Kind::Stream {
            for c in format::walk_chunks(bytes).unwrap_or_default() {
                let mut what =
                    json!({"offset": c.offset, "type": format!("{:#x}", c.kind), "size": c.size});
                match c.kind {
                    format::CHUNK_ASSET => {
                        if let Ok(asset) = format::parse_asset(c.payload(bytes)) {
                            what["asset"] = json!({"type": asset.asset_type, "file": asset.file_name, "name": asset.name, "guid": format::guid_text(&asset.guid), "data_size": asset.data_len});
                        }
                    }
                    format::CHUNK_ENTITY => {
                        if let Ok(ent) = format::parse_entity(c.payload(bytes)) {
                            let strings: Vec<String> = ent
                                .attributes
                                .iter()
                                .filter_map(|p| format::attribute_string(&p.data))
                                .collect();
                            what["entity"] = json!({"class": ent.class, "behaviour": ent.behaviour, "attributes": ent.attributes.len(), "strings": strings});
                        }
                    }
                    format::CHUNK_STREAM_HEADER => {
                        what["strings"] = json!(format::parse_stream_header(c.payload(bytes)))
                    }
                    _ => {}
                }
                chunks.push(what);
            }
        }
        rows.push((e, kind, chunks));
    }
    let layout = if o.raw { "raw" } else { o.table.layout.label() };
    if a.json {
        let entries: Vec<_> = rows
            .iter()
            .map(|(e, k, c)| {
                let mut v = json!({"index": e.index, "name": e.name, "offset": e.offset, "size": e.size, "flags": e.flags, "kind": k.label()});
                if a.chunks {
                    v["chunks"] = json!(c);
                }
                v
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"layout": layout, "entries": entries}))
                .expect("JSON")
        );
        return 0;
    }
    println!("# {layout}, {} entries", rows.len());
    for (e, k, c) in &rows {
        println!(
            "{:4}  {:>10x}  {:>10}  {:<10}  {}",
            e.index,
            e.offset,
            e.size,
            k.label(),
            e.name
        );
        for ch in c {
            let detail = ch
                .get("asset")
                .map(|x| {
                    format!(
                        "{} {}",
                        x["type"].as_str().unwrap_or(""),
                        x["file"].as_str().unwrap_or("")
                    )
                })
                .or_else(|| {
                    ch.get("entity").map(|x| {
                        format!(
                            "entity {} / {}",
                            x["class"].as_str().unwrap_or(""),
                            x["behaviour"].as_str().unwrap_or("")
                        )
                    })
                })
                .or_else(|| ch.get("strings").map(|x| format!("header {x}")))
                .unwrap_or_default();
            println!(
                "        {:>8}  {:>6}  {:>8}  {detail}",
                ch["offset"],
                ch["type"].as_str().unwrap_or(""),
                ch["size"]
            );
        }
    }
    0
}

/// A file name for an entry or asset: path separators and `..` cannot get
/// out of the folder.
fn safe_name(s: &str) -> String {
    let mut n: String = s
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c == ':' {
                '_'
            } else {
                c
            }
        })
        .collect();
    if n.is_empty() || n == "." || n == ".." {
        n = format!("_{n}");
    }
    n
}

fn cmd_extract(a: &Args) -> i32 {
    let o = match one_file(a) {
        Ok(o) => o,
        Err(c) => return c,
    };
    let Some(out) = &a.out else {
        return usage("extract needs --out DIR");
    };
    let entries = match selected(&o, &a.entries) {
        Ok(e) => e,
        Err(e) => return usage(&e),
    };
    if let Err(e) = fs::create_dir_all(out) {
        return fail(&format!("{}: {e}", out.display()));
    }
    let (mut files, mut assets) = (0, 0);
    for e in entries {
        let bytes = e.bytes(&o.data);
        let path = out.join(safe_name(&e.name));
        if let Err(err) = fs::write(&path, bytes) {
            return fail(&format!("{}: {err}", path.display()));
        }
        files += 1;
        if a.assets && format::detect_kind(&e.name, bytes) == Kind::Stream {
            let dir = out.join(format!("{}.assets", safe_name(&e.name)));
            for (n, c) in format::walk_chunks(bytes)
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                if c.kind != format::CHUNK_ASSET {
                    continue;
                }
                let payload = c.payload(bytes);
                let Ok(asset) = format::parse_asset(payload) else {
                    continue;
                };
                let stem = Path::new(&asset.file_name.replace('\\', "/"))
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let ty = asset
                    .asset_type
                    .trim_start_matches("rwID_")
                    .trim_start_matches("rwaID_")
                    .trim_start_matches("rwpID_")
                    .to_ascii_lowercase();
                let name = safe_name(&format!("{n:04}-{ty}-{stem}"));
                if let Err(err) = fs::create_dir_all(&dir).and_then(|_| {
                    fs::write(
                        dir.join(&name),
                        &payload[asset.data_at..asset.data_at + asset.data_len],
                    )
                }) {
                    return fail(&format!("{}: {err}", dir.join(&name).display()));
                }
                assets += 1;
            }
        }
    }
    eprintln!(
        "arc: {files} entries{} written to {}",
        if a.assets {
            format!(", {assets} assets")
        } else {
            String::new()
        },
        out.display()
    );
    0
}

fn cmd_strings(a: &Args) -> i32 {
    let o = match one_file(a) {
        Ok(o) => o,
        Err(c) => return c,
    };
    let entries = match selected(&o, &a.entries) {
        Ok(e) => e,
        Err(e) => return usage(&e),
    };
    let min = a.min.unwrap_or(4).max(1);
    let enc = a.enc.as_deref().unwrap_or("all");
    let mut found = Vec::new();
    let scan_into =
        |entry: &str, place: &str, bytes: &[u8], found: &mut Vec<(String, String, scan::Found)>| {
            let mut v = Vec::new();
            if enc != "utf16" {
                v.extend(scan::ascii_strings(bytes, min));
            }
            if enc != "ascii" {
                v.extend(scan::utf16_strings(bytes, min));
            }
            v.sort_by_key(|f| f.offset);
            found.extend(
                v.into_iter()
                    .map(|f| (entry.to_string(), place.to_string(), f)),
            );
        };
    for e in entries {
        let bytes = e.bytes(&o.data);
        if format::detect_kind(&e.name, bytes) == Kind::StringDb {
            // The texts in their order, not a scan of the bytes.
            if let Ok(db) = format::parse_sdb(bytes) {
                for (h, t) in db.texts {
                    if t.chars().count() >= min && enc != "ascii" {
                        found.push((
                            e.name.clone(),
                            format!("#{h:08x}"),
                            scan::Found {
                                offset: 0,
                                encoding: scan::Encoding::Utf16le,
                                text: t,
                            },
                        ));
                    }
                }
                continue;
            }
        }
        scan_into(&e.name, "", bytes, &mut found);
        if a.zlib {
            for z in scan::zlib_streams(bytes, 16, 64 << 20) {
                scan_into(&e.name, &format!("z@{:x}", z.offset), &z.data, &mut found);
            }
        }
    }
    if a.json {
        let v: Vec<_> = found.iter().map(|(e, p, f)| json!({"entry": e, "in": p, "offset": f.offset, "encoding": f.encoding.label(), "text": f.text})).collect();
        println!("{}", serde_json::to_string_pretty(&v).expect("JSON"));
    } else {
        println!("entry\tin\toffset\tencoding\ttext");
        for (e, p, f) in &found {
            println!(
                "{}\t{p}\t{:x}\t{}\t{}",
                names::tsv_escape(e),
                f.offset,
                f.encoding.label(),
                names::tsv_escape(&f.text)
            );
        }
    }
    0
}

fn cmd_names(a: &Args) -> i32 {
    let o = match one_file(a) {
        Ok(o) => o,
        Err(c) => return c,
    };
    let mut extra = Vec::new();
    for f in &a.ids {
        match fs::read(f) {
            Ok(b) => extra.push(b),
            Err(e) => return fail(&format!("{f}: {e}")),
        }
    }
    let opts = names::Options {
        lang: a.lang.clone(),
        extra_ids: extra,
        zlib: a.zlib,
    };
    let mut table = names::build(&o.data, &o.table, &opts);
    if table.summary.string_db.is_none() && a.lang.is_some() {
        return fail(&format!(
            "no string database matches --lang {:?} (there are: {})",
            a.lang.as_deref().unwrap_or(""),
            table.summary.string_dbs.join(", ")
        ));
    }
    if !a.kinds.is_empty() {
        table.rows.retain(|r| a.kinds.contains(&r.kind));
    }
    let text = if a.json {
        serde_json::to_string_pretty(&table).expect("JSON") + "\n"
    } else {
        names::to_tsv(&table)
    };
    match &a.out {
        Some(p) => {
            if let Err(e) = fs::write(p, text) {
                return fail(&format!("{}: {e}", p.display()));
            }
            let s = &table.summary;
            eprintln!(
                "arc: {} rows → {} ({} texts, {} with an id; {})",
                table.rows.len(),
                p.display(),
                s.texts,
                s.texts_with_id,
                s.kinds
                    .iter()
                    .map(|(k, n)| format!("{k} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        None => print!("{text}"),
    }
    0
}

fn read_table(path: &str) -> Result<Vec<names::NameRow>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    if text.trim_start().starts_with('{') {
        let t: names::NameTable =
            serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
        return Ok(t.rows);
    }
    names::from_tsv(&text).map_err(|e| format!("{path}: {e}"))
}

fn cmd_diff(a: &Args) -> i32 {
    let [old, new] = a.pos.as_slice() else {
        return usage("diff needs OLD and NEW tables");
    };
    let (o, n) = match (read_table(old), read_table(new)) {
        (Ok(o), Ok(n)) => (o, n),
        (Err(e), _) | (_, Err(e)) => return fail(&e),
    };
    let d = names::diff(&o, &n);
    if a.json {
        println!("{}", serde_json::to_string_pretty(&d).expect("JSON"));
        return 0;
    }
    let mut per: BTreeMap<&str, [usize; 3]> = BTreeMap::new();
    d.added
        .iter()
        .for_each(|r| per.entry(&r.0).or_default()[0] += 1);
    d.removed
        .iter()
        .for_each(|r| per.entry(&r.0).or_default()[1] += 1);
    d.changed
        .iter()
        .for_each(|r| per.entry(&r.0).or_default()[2] += 1);
    println!("kind\tadded\tremoved\tchanged");
    for (k, [x, y, z]) in &per {
        println!("{k}\t{x}\t{y}\t{z}");
    }
    for (k, id, name) in &d.added {
        println!("+ {k}\t{id}\t{}", names::tsv_escape(name));
    }
    for (k, id, name) in &d.removed {
        println!("- {k}\t{id}\t{}", names::tsv_escape(name));
    }
    for (k, id, old, new) in &d.changed {
        println!(
            "~ {k}\t{id}\t{}\t→\t{}",
            names::tsv_escape(old),
            names::tsv_escape(new)
        );
    }
    0
}

fn cmd_match(a: &Args) -> i32 {
    let Some((table, refs)) = a.pos.split_first() else {
        return usage("match needs NAMES.tsv and at least one REF file");
    };
    if refs.is_empty() {
        return usage("match needs at least one REF file");
    }
    let rows = match read_table(table) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    // Words of the table: of every id and name that is no text (and of the
    // texts with --texts), each with one example.
    let mut ours: BTreeMap<String, String> = BTreeMap::new();
    let mut whole: BTreeSet<String> = BTreeSet::new();
    for r in &rows {
        if r.kind == names::NameKind::Text && !a.texts {
            continue;
        }
        for s in [&r.id, &r.name] {
            whole.insert(s.to_ascii_lowercase().replace([' ', '_'], ""));
            for w in names::words(s) {
                ours.entry(w).or_insert_with(|| {
                    if r.id.is_empty() {
                        r.name.clone()
                    } else {
                        r.id.clone()
                    }
                });
            }
        }
    }
    let mut theirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut idents: BTreeSet<String> = BTreeSet::new();
    let mut all_text = String::new();
    for f in refs {
        let text = match fs::read(f) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return fail(&format!("{f}: {e}")),
        };
        all_text.push_str(&text);
        all_text.push('\n');
        for tok in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if tok.len() < 3 || tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            idents.insert(tok.to_string());
            for w in names::words(tok) {
                *theirs.entry(w).or_default() += 1;
            }
        }
    }
    let shared: Vec<(&String, &usize, &String)> = theirs
        .iter()
        .filter_map(|(w, n)| ours.get(w).map(|ex| (w, n, ex)))
        .collect();
    let same: Vec<&String> = idents
        .iter()
        .filter(|i| whole.contains(&i.to_ascii_lowercase().replace('_', "")))
        .collect();
    let phrases = names::names_in_text(&rows, &all_text);
    if a.json {
        let v = json!({
            "table_words": ours.len(),
            "ref_words": theirs.len(),
            "shared_words": shared.iter().map(|(w, n, ex)| json!({"word": w, "ref_count": n, "example": ex})).collect::<Vec<_>>(),
            "same_identifiers": same,
            "names_in_refs": phrases.iter().map(|(k, n)| json!({"kind": k.label(), "name": n})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).expect("JSON"));
        return 0;
    }
    println!("# table words {}, reference words {}, shared {}, identifiers equal to a name {}, names found in the references {}", ours.len(), theirs.len(), shared.len(), same.len(), phrases.len());
    let mut by_count = shared.clone();
    by_count.sort_by(|x, y| y.1.cmp(x.1).then(x.0.cmp(y.0)));
    println!("word\tref_count\texample");
    for (w, n, ex) in by_count {
        println!("{w}\t{n}\t{}", names::tsv_escape(ex));
    }
    for s in same {
        println!("= {s}");
    }
    for (k, n) in &phrases {
        println!("@ {}\t{}", k.label(), names::tsv_escape(n));
    }
    0
}

#[cfg(test)]
mod tests;
