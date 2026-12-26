//! The name table of an archive: every text of its string database with
//! the id it was hashed from (when some string of the archive, or of an
//! extra file, hashes to it), and the names of things by kind. Pure
//! functions over the archive's bytes; the TSV and JSON forms are the
//! stable format described in `docs/arc.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::format::{self, Archive, Kind};
use super::scan;

/// The format name written into the JSON and the TSV header.
pub const TABLE_FORMAT: &str = "brighella-arc-names/1";

/// The TSV header row (after the `#` comment line).
pub const TSV_COLUMNS: &str = "kind\tid\thash\tname\tsource";

/// What a row names. `Text` is a text that names nothing (a line of
/// dialogue, a description, a menu label).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NameKind {
    Character,
    Place,
    Item,
    Spell,
    Race,
    Birthsign,
    Class,
    Skill,
    Quest,
    Text,
}

impl NameKind {
    pub const ALL: [NameKind; 10] = [
        NameKind::Character,
        NameKind::Place,
        NameKind::Item,
        NameKind::Spell,
        NameKind::Race,
        NameKind::Birthsign,
        NameKind::Class,
        NameKind::Skill,
        NameKind::Quest,
        NameKind::Text,
    ];

    pub fn label(self) -> &'static str {
        match self {
            NameKind::Character => "character",
            NameKind::Place => "place",
            NameKind::Item => "item",
            NameKind::Spell => "spell",
            NameKind::Race => "race",
            NameKind::Birthsign => "birthsign",
            NameKind::Class => "class",
            NameKind::Skill => "skill",
            NameKind::Quest => "quest",
            NameKind::Text => "text",
        }
    }

    pub fn parse(s: &str) -> Option<NameKind> {
        NameKind::ALL.into_iter().find(|k| k.label() == s)
    }
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NameRow {
    pub kind: NameKind,
    /// The id (a text id, an entity or entry name); empty when a text's
    /// hash matched no known string.
    pub id: String,
    /// The text id's hash as 8 hex digits; empty for a row that is no text.
    pub hash: String,
    /// The text, or for a row that is no text the name taken from the id.
    pub name: String,
    /// Where it came from: `text:ENTRY` (the string database), `entry`
    /// (an archive entry's name), `speaker` / `area` (parts of dialogue
    /// ids), `entity:CLASS` (a string attribute of an entity), `id` (a
    /// string of the archive whose prefix tells its kind).
    pub source: String,
}

/// Counts for the summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub entries: usize,
    /// Entries per kind of bytes (`string-db`, `rw-stream`, …).
    pub entry_kinds: BTreeMap<String, usize>,
    /// The string database read and the others there were.
    pub string_db: Option<String>,
    pub string_dbs: Vec<String>,
    pub texts: usize,
    /// Texts whose id was found (some string hashes to it).
    pub texts_with_id: usize,
    pub empty_texts: usize,
    /// Rows per kind (`text` included).
    pub kinds: BTreeMap<String, usize>,
    pub assets: usize,
    pub entities: usize,
    pub zlib_streams: usize,
    /// How text ids were hashed (`x33-add-31`, `x33-xor-32`).
    #[serde(default)]
    pub hash: Option<String>,
}

/// The whole result of `arc names`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NameTable {
    pub format: String,
    pub summary: Summary,
    pub rows: Vec<NameRow>,
}

/// What `build` is asked.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// A part of the string database's entry name to prefer (any case);
    /// default: the first whose name has `english` and `united`, else
    /// `english`, else the first.
    pub lang: Option<String>,
    /// Bytes of extra files whose strings may be text ids (an executable).
    pub extra_ids: Vec<Vec<u8>>,
    /// Look for zlib streams in entries of unknown kind.
    pub zlib: bool,
}

/// Picks the string database entry.
pub fn pick_string_db<'a>(dbs: &[&'a str], lang: Option<&str>) -> Option<&'a str> {
    let low = |s: &str| s.to_ascii_lowercase();
    if let Some(l) = lang {
        let l = low(l);
        return dbs.iter().copied().find(|d| low(d).contains(&l));
    }
    dbs.iter()
        .copied()
        .find(|d| low(d).contains("english") && low(d).contains("united"))
        .or_else(|| dbs.iter().copied().find(|d| low(d).contains("english")))
        .or_else(|| dbs.first().copied())
}

/// Ends of ids that mark a description or a variant, never a name.
const NOT_A_NAME: &[&str] = &[
    "_descr",
    "_desc",
    "_description",
    "_info",
    "_help",
    "_tip",
    "_msg",
];

/// Prefix rules: `(prefix, kind)`, matched against the id in lower case.
/// The first that matches wins; the rest of the id after the prefix must
/// not be empty.
const PREFIXES: &[(&str, NameKind)] = &[
    ("cc_race_", NameKind::Race),
    ("race_", NameKind::Race),
    ("birthsign_", NameKind::Birthsign),
    ("class_", NameKind::Class),
    ("psp_skill_", NameKind::Skill),
    ("psp_att_", NameKind::Skill),
    ("skill_", NameKind::Skill),
    ("spell_", NameKind::Spell),
    ("spl_", NameKind::Spell),
    ("mgk_", NameKind::Spell),
    ("power_", NameKind::Spell),
    ("char_name_", NameKind::Character),
    ("npc_name_", NameKind::Character),
    ("wpn_", NameKind::Item),
    ("arm_", NameKind::Item),
    ("shield_", NameKind::Item),
    ("cuirass_", NameKind::Item),
    ("helmet_", NameKind::Item),
    ("boots_", NameKind::Item),
    ("gauntlets_", NameKind::Item),
    ("greaves_", NameKind::Item),
    ("ring_", NameKind::Item),
    ("amulet_", NameKind::Item),
    ("pot_", NameKind::Item),
    ("scr_", NameKind::Item),
    ("inc_", NameKind::Item),
    ("inv_item_", NameKind::Item),
    ("itm_", NameKind::Item),
    ("item_", NameKind::Item),
    ("psp_item_", NameKind::Item),
    ("key_", NameKind::Item),
    ("loc_", NameKind::Place),
    ("place_", NameKind::Place),
    ("map_", NameKind::Place),
];

/// The kind an id names by its prefix or suffix, if any.
pub fn classify(id: &str) -> Option<NameKind> {
    let low = id.to_ascii_lowercase();
    if NOT_A_NAME.iter().any(|s| low.ends_with(s)) {
        return None;
    }
    if low.ends_with("_title") {
        return quest_title(&low).then_some(NameKind::Quest);
    }
    let (prefix, kind) = PREFIXES
        .iter()
        .find(|(p, _)| low.starts_with(p) && low.len() > p.len())?;
    // A race is one word (`CC_Race_DarkElf`), not `race_start_trigger`.
    if *kind == NameKind::Race && !low[prefix.len()..].chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(*kind)
}

/// Whether a lower-case id ending in `_title` is a quest's: one of its
/// parts is `q1`, `pq5`, `sq2` or `quest1` (menu titles such as
/// `options_title` are not).
fn quest_title(low: &str) -> bool {
    low.split('_').any(|p| {
        let digits = p.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let letters = &p[..p.len() - digits.len()];
        matches!(letters, "q" | "pq" | "sq" | "quest")
            && !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit())
    })
}

/// An area token of a dialogue id: letters then digits, or letters with a
/// known area word (`Hub1`, `PortCity3`, `PortOb`).
fn area_token(t: &str) -> bool {
    let letters = t.trim_end_matches(|c: char| c.is_ascii_digit());
    letters != "Demo"
        && letters.len() >= 2
        && letters.chars().all(|c| c.is_ascii_alphabetic())
        && (letters.len() < t.len() || letters.ends_with("Ob") || letters.ends_with("City"))
}

/// A personal name token: capitalised, letters only, 3+ letters, not all
/// capitals, not a dialogue word.
fn person_token(t: &str) -> bool {
    const WORDS: &[&str] = &[
        "Guard",
        "Test",
        "Conversation",
        "Choice",
        "Start",
        "Started",
        "Part",
        "Conv",
        "Npc",
        "Demo",
        "Give",
        "Item",
        "Set",
        "Cutscene",
        "End",
        "Quest",
    ];
    let mut cs = t.chars();
    t.len() >= 3
        && cs.next().is_some_and(|c| c.is_ascii_uppercase())
        && cs.all(|c| c.is_ascii_lowercase())
        && !WORDS.contains(&t)
}

/// The speaker and area a dialogue id names: `Hub5_Mira_s2`,
/// `Choice_Hub1_Mira_A`, `PortCity1_Corin_PC1` → (Mira, Hub). None
/// for ids of another shape.
pub fn dialogue_parts(id: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = id.split('_').collect();
    let parts = if parts.first() == Some(&"Choice") {
        &parts[1..]
    } else {
        &parts[..]
    };
    if parts.len() < 3 || !area_token(parts[0]) || !person_token(parts[1]) {
        return None;
    }
    let area = parts[0]
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string();
    Some((parts[1].to_string(), area))
}

/// The place an entry of a level is named after: `Hub_1`, `PortOb_2` →
/// Hub, PortOb; `Demo3_Town_1a`, `1_2_Crypt` → Town, Crypt.
pub fn place_of_entry(name: &str) -> Option<String> {
    if name.contains('.') {
        return None;
    }
    let parts: Vec<&str> = name.split('_').collect();
    let word = |t: &str| {
        t.len() >= 3
            && t.chars().all(|c| c.is_ascii_alphabetic())
            && t.starts_with(|c: char| c.is_ascii_uppercase())
            && t.chars().any(|c| c.is_ascii_lowercase())
    };
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    match parts.as_slice() {
        [x, n] if word(x) && digits(n) => Some(x.to_string()),
        [a, b, c] if digits(a) && digits(b) && word(c) => Some(c.to_string()),
        [a, x, rest @ ..]
            if !rest.is_empty()
                && a.chars().any(|c| c.is_ascii_digit())
                && a.starts_with(|c: char| c.is_ascii_alphabetic())
                && word(x)
                && person_token(x) =>
        {
            Some(x.to_string())
        }
        _ => None,
    }
}

/// The name an id gives when there is no text: the part after the rule's
/// prefix (or after the last `.` of `Class.Name`).
pub fn name_from_id(id: &str) -> String {
    if let Some((_, tail)) = id.rsplit_once('.') {
        if !tail.is_empty() && !tail.contains(['\\', '/']) {
            return tail.to_string();
        }
    }
    let low = id.to_ascii_lowercase();
    for (p, _) in PREFIXES {
        if low.starts_with(p) && low.len() > p.len() {
            return id[p.len()..].to_string();
        }
    }
    id.to_string()
}

/// Every printable string an entry holds, as candidate ids, plus counts.
struct Gathered {
    ids: BTreeSet<String>,
    /// Strings of the `--ids` files: used to find text ids only, never
    /// listed as names of this archive.
    extra: BTreeSet<String>,
    assets: usize,
    entities: usize,
    zlib: usize,
    /// `(class, attribute string)` of entities.
    entity_strings: Vec<(String, String)>,
}

fn gather(archive: &[u8], table: &Archive, opts: &Options) -> Gathered {
    let mut g = Gathered {
        ids: BTreeSet::new(),
        extra: BTreeSet::new(),
        assets: 0,
        entities: 0,
        zlib: 0,
        entity_strings: Vec::new(),
    };
    let add_strings = |ids: &mut BTreeSet<String>, bytes: &[u8]| {
        for f in scan::ascii_strings(bytes, 3) {
            ids.extend(scan::id_tokens(&f.text));
        }
    };
    for e in &table.entries {
        let bytes = e.bytes(archive);
        g.ids.extend(scan::id_tokens(&e.name));
        match format::detect_kind(&e.name, bytes) {
            Kind::StringDb | Kind::Jpeg | Kind::Png => continue,
            Kind::Stream => {
                if let Ok(chunks) = format::walk_chunks(bytes) {
                    for c in chunks {
                        match c.kind {
                            format::CHUNK_ASSET => g.assets += 1,
                            format::CHUNK_ENTITY => {
                                if let Ok(ent) = format::parse_entity(c.payload(bytes)) {
                                    g.entities += 1;
                                    for a in &ent.attributes {
                                        if let Some(s) = format::attribute_string(&a.data) {
                                            g.entity_strings.push((ent.class.clone(), s));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Kind::Unknown if opts.zlib => {
                for z in scan::zlib_streams(bytes, 16, 64 << 20) {
                    g.zlib += 1;
                    add_strings(&mut g.ids, &z.data);
                }
            }
            _ => {}
        }
        add_strings(&mut g.ids, bytes);
    }
    for extra in &opts.extra_ids {
        add_strings(&mut g.extra, extra);
    }
    g
}

/// Builds the name table of an archive.
pub fn build(archive: &[u8], table: &Archive, opts: &Options) -> NameTable {
    let mut summary = Summary {
        entries: table.entries.len(),
        ..Summary::default()
    };
    let mut dbs = Vec::new();
    for e in &table.entries {
        let k = format::detect_kind(&e.name, e.bytes(archive));
        *summary
            .entry_kinds
            .entry(k.label().to_string())
            .or_default() += 1;
        if k == Kind::StringDb {
            dbs.push(e.name.as_str());
        }
    }
    summary.string_dbs = dbs.iter().map(|s| s.to_string()).collect();
    let g = gather(archive, table, opts);
    summary.assets = g.assets;
    summary.entities = g.entities;
    summary.zlib_streams = g.zlib;

    let index = |hash: format::TextHash| -> HashMap<u32, &str> {
        let mut m = HashMap::new();
        for id in g.ids.iter().chain(&g.extra) {
            m.entry(hash.of(id)).or_insert(id.as_str());
        }
        m
    };

    let mut rows: BTreeSet<NameRow> = BTreeSet::new();
    let mut named_ids: BTreeSet<String> = BTreeSet::new();
    let picked = pick_string_db(&dbs, opts.lang.as_deref());
    if let Some(db_name) = picked {
        summary.string_db = Some(db_name.to_string());
        let entry = table
            .entries
            .iter()
            .find(|e| e.name == db_name)
            .expect("picked from the entries");
        if let Ok(db) = format::parse_sdb(entry.bytes(archive)) {
            // The hash that names more texts (the layout tells it too: sorted
            // rows are Add31).
            let (hash_kind, by_hash) = format::TextHash::ALL
                .into_iter()
                .map(|k| (k, index(k)))
                .max_by_key(|(k, m)| {
                    (
                        db.texts.iter().filter(|t| m.contains_key(&t.0)).count(),
                        (*k == format::TextHash::Add31) == db.sorted,
                    )
                })
                .expect("two hashes");
            summary.hash = Some(hash_kind.label().to_string());
            let source = format!("text:{db_name}");
            for (hash, text) in &db.texts {
                summary.texts += 1;
                if text.is_empty() {
                    summary.empty_texts += 1;
                }
                let id = by_hash.get(hash).copied().unwrap_or("");
                if !id.is_empty() {
                    summary.texts_with_id += 1;
                    named_ids.insert(id.to_string());
                }
                let kind = classify(id)
                    .filter(|_| {
                        !text.is_empty() && !text.contains('\n') && text.chars().count() <= 48
                    })
                    .unwrap_or(NameKind::Text);
                rows.insert(NameRow {
                    kind,
                    id: id.to_string(),
                    hash: format!("{hash:08x}"),
                    name: text.clone(),
                    source: source.clone(),
                });
                if let Some((speaker, area)) = dialogue_parts(id) {
                    rows.insert(NameRow {
                        kind: NameKind::Character,
                        id: speaker.clone(),
                        hash: String::new(),
                        name: speaker,
                        source: "speaker".into(),
                    });
                    rows.insert(NameRow {
                        kind: NameKind::Place,
                        id: area.clone(),
                        hash: String::new(),
                        name: area,
                        source: "area".into(),
                    });
                }
            }
        }
    }
    // Entries named `Behaviour.Name`: a character (enemy, loot table) or a
    // container.
    for e in &table.entries {
        if let Some((class, who)) = e.name.split_once('.') {
            if class.contains("Enemy") && !who.is_empty() && !who.contains('.') {
                rows.insert(NameRow {
                    kind: NameKind::Character,
                    id: e.name.clone(),
                    hash: String::new(),
                    name: who.to_string(),
                    source: "entry".into(),
                });
            }
        }
        if let Some(place) = place_of_entry(&e.name) {
            rows.insert(NameRow {
                kind: NameKind::Place,
                id: e.name.clone(),
                hash: String::new(),
                name: place,
                source: "entry".into(),
            });
        }
    }
    // Strings of the archive (and of entity attributes) whose prefix tells
    // their kind, when they are no text id already listed.
    let mut from_entities: HashMap<&str, &str> = HashMap::new();
    for (class, s) in &g.entity_strings {
        from_entities.entry(s.as_str()).or_insert(class.as_str());
    }
    for id in &g.ids {
        if named_ids.contains(id) || id.contains(' ') {
            continue;
        }
        if let Some(kind) = classify(id) {
            if kind == NameKind::Quest {
                continue;
            }
            let source = match from_entities.get(id.as_str()) {
                Some(class) => format!("entity:{class}"),
                None => "id".to_string(),
            };
            rows.insert(NameRow {
                kind,
                id: id.clone(),
                hash: String::new(),
                name: name_from_id(id),
                source,
            });
        }
    }
    let rows: Vec<NameRow> = dedup_rows(rows.into_iter().collect());
    for r in &rows {
        *summary.kinds.entry(r.kind.label().to_string()).or_default() += 1;
    }
    NameTable {
        format: TABLE_FORMAT.to_string(),
        summary,
        rows,
    }
}

/// Keeps one row per (kind, id) for rows that are no text (the first
/// source in order wins), all text rows.
fn dedup_rows(rows: Vec<NameRow>) -> Vec<NameRow> {
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .filter(|r| !r.hash.is_empty() || seen.insert((r.kind, r.id.clone())))
        .collect()
}

/// A TSV field: tabs, line breaks and backslashes escaped (`\t`, `\n`,
/// `\r`, `\\`), so that every row is one line.
pub fn tsv_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// The inverse of [`tsv_escape`].
pub fn tsv_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// The table as TSV: a `# brighella-arc-names/1` line, the column row,
/// one row per line.
pub fn to_tsv(t: &NameTable) -> String {
    let mut out = format!("# {}\n{TSV_COLUMNS}\n", t.format);
    for r in &t.rows {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            r.kind.label(),
            tsv_escape(&r.id),
            r.hash,
            tsv_escape(&r.name),
            tsv_escape(&r.source)
        ));
    }
    out
}

/// Reads a TSV written by [`to_tsv`]: the rows, or what line is wrong.
pub fn from_tsv(text: &str) -> Result<Vec<NameRow>, String> {
    let mut rows = Vec::new();
    let mut header = false;
    for (n, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !header {
            if line != TSV_COLUMNS {
                return Err(format!(
                    "line {}: expected the column row {TSV_COLUMNS:?}",
                    n + 1
                ));
            }
            header = true;
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 5 {
            return Err(format!("line {}: {} fields, expected 5", n + 1, f.len()));
        }
        let Some(kind) = NameKind::parse(f[0]) else {
            return Err(format!("line {}: unknown kind {:?}", n + 1, f[0]));
        };
        rows.push(NameRow {
            kind,
            id: tsv_unescape(f[1]),
            hash: f[2].to_string(),
            name: tsv_unescape(f[3]),
            source: tsv_unescape(f[4]),
        });
    }
    if !header {
        return Err("no column row".into());
    }
    Ok(rows)
}

/// What changed from one table to another, per kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    /// `(kind, key)` only in the new table; the key is the id, or `#hash`
    /// for a text whose id is unknown.
    pub added: Vec<(String, String, String)>,
    pub removed: Vec<(String, String, String)>,
    /// `(kind, key, old name, new name)`.
    pub changed: Vec<(String, String, String, String)>,
}

fn row_key(r: &NameRow) -> (String, String) {
    let key = if !r.id.is_empty() {
        r.id.clone()
    } else {
        format!("#{}", r.hash)
    };
    (r.kind.label().to_string(), key)
}

/// Compares two tables row by row on (kind, id-or-hash).
pub fn diff(old: &[NameRow], new: &[NameRow]) -> Diff {
    let index = |rows: &[NameRow]| -> BTreeMap<(String, String), String> {
        rows.iter().map(|r| (row_key(r), r.name.clone())).collect()
    };
    let (a, b) = (index(old), index(new));
    let mut d = Diff::default();
    for (k, v) in &b {
        match a.get(k) {
            None => d.added.push((k.0.clone(), k.1.clone(), v.clone())),
            Some(o) if o != v => d
                .changed
                .push((k.0.clone(), k.1.clone(), o.clone(), v.clone())),
            _ => {}
        }
    }
    for (k, v) in &a {
        if !b.contains_key(k) {
            d.removed.push((k.0.clone(), k.1.clone(), v.clone()));
        }
    }
    d
}

/// Splits an identifier or a name into lower-case words: `_`, spaces,
/// digits and camelCase boundaries (`setDoorScript` → set, door,
/// script; `HTTPServer` → http, server).
pub fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphabetic() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let boundary = c.is_uppercase()
            && !cur.is_empty()
            && (chars[i - 1].is_lowercase()
                || chars.get(i + 1).is_some_and(|n| n.is_lowercase())
                    && chars[i - 1].is_uppercase());
        if boundary {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|w| w.chars().count() >= 2);
    out
}

/// Lower case, every run of non-alphanumeric characters one space, a space
/// at both ends: text where whole words and phrases are found by `contains`.
pub fn normalize_phrase(s: &str) -> String {
    let mut out = String::from(" ");
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// The names of rows that are no text (three letters or more) found as
/// whole words or phrases in `text`: `(kind, name)`, sorted, each once.
pub fn names_in_text(rows: &[NameRow], text: &str) -> Vec<(NameKind, String)> {
    let hay = normalize_phrase(text);
    let mut out: BTreeSet<(NameKind, String)> = BTreeSet::new();
    for r in rows.iter().filter(|r| r.kind != NameKind::Text) {
        let needle = normalize_phrase(&r.name);
        if needle.trim().chars().filter(|c| c.is_alphabetic()).count() >= 3 && hay.contains(&needle)
        {
            out.insert((r.kind, r.name.clone()));
        }
    }
    out.into_iter().collect()
}
