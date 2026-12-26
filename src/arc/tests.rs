//! Tests on archives built here: no bytes of any game are in the tree.

use super::format::{self, Kind, Layout};
use super::names::{self, NameKind};
use super::scan;

/// A small stream: a header chunk, an asset with a conversation that holds
/// hashed ids, an entity with string attributes.
fn stream() -> Vec<u8> {
    let mut header = 1u32.to_le_bytes().to_vec();
    header.extend(b"CQuestLoader\0\xbf\xbf\xbf");
    header.extend(1u32.to_le_bytes());
    header.extend(b"\0\xbf\xbf\xbf");
    let mut conv = Vec::new();
    for id in ["Town1_Mira_s1", "Town1_Mira_PC1", "Choice_Town1_Mira_A"] {
        conv.extend(format::text_hash(id).to_le_bytes());
        conv.extend(id.as_bytes());
        conv.extend([0u8; 6]);
    }
    let mut out = format::build_chunk(format::CHUNK_STREAM_HEADER, &header);
    out.extend(format::build_chunk(
        format::CHUNK_ASSET,
        &format::build_asset("rwID_CONVERSATION", "z:\\src\\a.con", &conv),
    ));
    out.extend(format::build_chunk(
        format::CHUNK_ENTITY,
        &format::build_entity("CItem", "Pickup", &["wpn_silverblade", "MSG_TAKE"]),
    ));
    out
}

fn sdb() -> Vec<u8> {
    format::build_sdb(&[
        ("wpn_silverblade", "Silver Blade"),
        ("Town1_Mira_s1", "Welcome, traveller."),
        ("Town1_Mira_PC1", "Who are you?"),
        ("Choice_Town1_Mira_A", "Nobody."),
        ("CC_Race_Elf", "Elf"),
        ("CC_Race_Elf_Description", "Tall and old."),
        ("spell_Firebolt", "Firebolt"),
        ("Q1_TITLE", "The Lost Ring"),
        ("unseen_id_nowhere", "A text whose id is in no string"),
        ("blank_one", ""),
    ])
}

fn archive(layout: Layout) -> Vec<u8> {
    let s = stream();
    let db = sdb();
    let fr = format::build_sdb(&[("wpn_silverblade", "Lame d'argent")]);
    let xml =
        b"<ITEMS><ITEM name=\"ring_gold\" desc=\"CC_Race_Elf_Description\"/></ITEMS>".to_vec();
    format::build_archive(
        &[
            ("CEnemyBehaviourLoot.Bandit", &s),
            ("English__United_States_.sdb", &db),
            ("French__Standard_.sdb", &fr),
            ("items.xml", &xml),
            ("picture.png", b"\x89PNG\r\n\x1a\nrest"),
        ],
        layout,
    )
}

#[test]
fn archive_round_trip_both_layouts() {
    for layout in [Layout::V2, Layout::V1] {
        let data = archive(layout);
        let a = format::parse_archive(&data).unwrap();
        assert_eq!(a.layout, layout);
        assert_eq!(a.entries.len(), 5);
        assert_eq!(a.entries[1].name, "English__United_States_.sdb");
        assert_eq!(a.entries[1].bytes(&data), &sdb()[..]);
        assert_eq!(a.entries[0].bytes(&data), &stream()[..]);
        if layout == Layout::V2 {
            assert!(a.entries.iter().all(|e| e.offset % 32 == 0));
        }
    }
}

#[test]
fn broken_archives_say_where() {
    let mut data = archive(Layout::V2);
    // Entry 2's size runs past the end.
    let row = 4 + 16 + 2 * 16 + 8;
    data[row..row + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let e = format::parse_archive(&data).unwrap_err();
    assert_eq!(e.offset, row - 4);
    assert!(e.what.contains("entry 2"), "{e}");
    assert!(format::parse_archive(b"A2.0\x01").is_err());
    assert!(format::parse_archive(b"").is_err());
    // Random bytes are no old-layout archive.
    let junk: Vec<u8> = (0..4096u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    assert!(format::parse_archive(&junk).is_err());
}

#[test]
fn kinds_of_entries() {
    let data = archive(Layout::V2);
    let a = format::parse_archive(&data).unwrap();
    let kinds: Vec<Kind> = a
        .entries
        .iter()
        .map(|e| format::detect_kind(&e.name, e.bytes(&data)))
        .collect();
    assert_eq!(
        kinds,
        [
            Kind::Stream,
            Kind::StringDb,
            Kind::StringDb,
            Kind::Xml,
            Kind::Png
        ]
    );
    assert_eq!(
        format::detect_kind("x", &[0xff, 0xd8, 0xff, 0xe0]),
        Kind::Jpeg
    );
    let utf16: Vec<u8> = "P_4_6 text"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    assert_eq!(format::detect_kind("x.xml", &utf16), Kind::Utf16Text);
    assert_eq!(format::detect_kind("x", &[1, 2, 3, 0xfe]), Kind::Unknown);
}

#[test]
fn text_hash_is_times_33_masked() {
    assert_eq!(format::text_hash(""), 0);
    assert_eq!(format::text_hash("a"), 97);
    assert_eq!(format::text_hash("ab"), 97 * 33 + 98);
    // Ids that differ in their last byte differ by that byte.
    assert_eq!(format::text_hash("Conv_2") - format::text_hash("Conv_1"), 1);
    // Wrapping, then the top bit cleared.
    let long = "x".repeat(64);
    assert!(format::text_hash(&long) < 0x8000_0000);
}

#[test]
fn sdb_round_trip_and_errors() {
    let db = format::parse_sdb(&sdb()).unwrap();
    assert_eq!(db.version, 2);
    assert_eq!(db.texts.len(), 10);
    let fire = db
        .texts
        .iter()
        .find(|t| t.0 == format::text_hash("spell_Firebolt"))
        .unwrap();
    assert_eq!(fire.1, "Firebolt");
    assert!(db.texts.iter().any(|t| t.1.is_empty()));
    assert!(db.texts.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(db.sorted);
    // Hashes out of order: still a database, not a sorted one.
    let mut unsorted = sdb();
    unsorted[8..12].copy_from_slice(&0x7fff_fff0u32.to_le_bytes());
    assert!(!format::parse_sdb(&unsorted).unwrap().sorted);
    // An index past the text.
    let mut bad = sdb();
    bad[12..16].copy_from_slice(&0x00ff_ffffu32.to_le_bytes());
    assert!(format::parse_sdb(&bad)
        .unwrap_err()
        .what
        .contains("outside"));
    assert!(format::parse_sdb(b"\x02\0\0\0").is_err());
}

#[test]
fn stream_chunks_assets_entities() {
    let s = stream();
    let chunks = format::walk_chunks(&s).unwrap();
    assert_eq!(
        chunks.iter().map(|c| c.kind).collect::<Vec<_>>(),
        [0x71c, 0x716, 0x704]
    );
    assert_eq!(
        format::parse_stream_header(chunks[0].payload(&s)),
        ["CQuestLoader"]
    );
    let asset = format::parse_asset(chunks[1].payload(&s)).unwrap();
    assert_eq!(asset.asset_type, "rwID_CONVERSATION");
    assert_eq!(asset.file_name, "z:\\src\\a.con");
    assert_eq!(
        format::guid_text(&asset.guid),
        "11111111-1111-1111-1111-111111111111"
    );
    let data = &chunks[1].payload(&s)[asset.data_at..asset.data_at + asset.data_len];
    assert_eq!(
        &data[..4],
        &format::text_hash("Town1_Mira_s1").to_le_bytes()
    );
    let ent = format::parse_entity(chunks[2].payload(&s)).unwrap();
    assert_eq!(
        (ent.class.as_str(), ent.behaviour.as_str()),
        ("CItem", "Pickup")
    );
    let strings: Vec<_> = ent
        .attributes
        .iter()
        .filter_map(|p| format::attribute_string(&p.data))
        .collect();
    assert_eq!(strings, ["wpn_silverblade", "MSG_TAKE"]);
    // A chunk that runs past the end, and a foreign library id.
    let mut cut = s.clone();
    cut.truncate(s.len() - 3);
    assert!(format::walk_chunks(&cut).is_err());
    let mut foreign = s.clone();
    foreign[8..12].copy_from_slice(&0xdead_0000u32.to_le_bytes());
    assert!(format::walk_chunks(&foreign).is_err());
}

#[test]
fn ascii_and_utf16_strings() {
    let mut b = b"\x01\x02hello\x00ab\x00\x01".to_vec();
    b.extend("Dialogue line".encode_utf16().flat_map(|u| u.to_le_bytes()));
    b.extend([0, 0, 7]);
    b.extend("odd".encode_utf16().flat_map(|u| u.to_le_bytes()));
    let a = scan::ascii_strings(&b, 4);
    assert_eq!(a[0].text, "hello");
    assert_eq!(a[0].offset, 2);
    let u = scan::utf16_strings(&b, 4);
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!(u[0].text, "Dialogue line");
    assert_eq!(u[0].offset, 12);
    // A run of digits only is no text.
    let digits: Vec<u8> = "123456"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    assert!(scan::utf16_strings(&digits, 4).is_empty());
}

#[test]
fn zlib_streams_found_and_checked() {
    let inner = b"quest_id_one quest_id_two ".repeat(8);
    let z = scan::deflate(&inner);
    let mut b = vec![0x78, 0x9c, 0, 0, 0];
    b.extend(&z);
    b.extend([0x78, 0xda, 1, 2, 3]);
    let found = scan::zlib_streams(&b, 16, 1 << 20);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].offset, 5);
    assert_eq!(found[0].data, inner);
    assert_eq!(found[0].compressed, z.len());
    // A damaged checksum is refused.
    let mut bad = z.clone();
    let n = bad.len();
    bad[n - 1] ^= 0xff;
    assert!(scan::inflate(&bad, 1 << 20).is_none());
    // More than allowed is refused.
    assert!(scan::inflate(&z, 10).is_none());
    assert!(
        scan::zlib_header(0x78, 0x9c)
            && scan::zlib_header(0x78, 0x01)
            && !scan::zlib_header(0x78, 0x00)
    );
}

#[test]
fn id_tokens_strip_length_bytes() {
    let t = scan::id_tokens("lV;1D2_A1_x_Conv");
    assert!(t.contains(&"D2_A1_x_Conv".to_string()), "{t:?}");
    assert!(t.contains(&"lV;1D2_A1_x_Conv".to_string()));
    assert!(scan::id_tokens("ab").is_empty());
}

#[test]
fn classify_by_prefix() {
    assert_eq!(names::classify("CC_Race_Elf"), Some(NameKind::Race));
    assert_eq!(names::classify("CC_Race_Elf_Description"), None);
    assert_eq!(names::classify("wpn_silverblade"), Some(NameKind::Item));
    assert_eq!(names::classify("MGK_FIREDAMAGE"), Some(NameKind::Spell));
    assert_eq!(names::classify("birthsign_tower_descr"), None);
    assert_eq!(names::classify("Q1_TITLE"), Some(NameKind::Quest));
    assert_eq!(names::classify("char_name_mira"), Some(NameKind::Character));
    assert_eq!(names::classify("wpn_"), None);
    assert_eq!(names::classify("random"), None);
    assert_eq!(
        names::dialogue_parts("Hub5_Mira_s2"),
        Some(("Mira".into(), "Hub".into()))
    );
    assert_eq!(
        names::dialogue_parts("Choice_PortCity1_Corin_A"),
        Some(("Corin".into(), "PortCity".into()))
    );
    assert_eq!(names::dialogue_parts("D2_A1_Guard_Conversation_1"), None);
    assert_eq!(names::dialogue_parts("Hub5_Guard_s1"), None);
    assert_eq!(names::name_from_id("CEnemyBehaviourLoot.Bandit"), "Bandit");
    assert_eq!(names::name_from_id("wpn_silverblade"), "silverblade");
}

#[test]
fn name_table_of_a_built_archive() {
    let data = archive(Layout::V2);
    let a = format::parse_archive(&data).unwrap();
    let t = names::build(&data, &a, &names::Options::default());
    let s = &t.summary;
    assert_eq!(s.string_db.as_deref(), Some("English__United_States_.sdb"));
    assert_eq!(s.string_dbs.len(), 2);
    assert_eq!(s.texts, 10);
    assert_eq!(s.empty_texts, 1);
    // Every id but `unseen_id_nowhere` and `blank_one` is a string somewhere
    // in the archive (the stream, the entity, the XML); Q1_TITLE and
    // spell_Firebolt and CC_Race_Elf are not, so they stay unnamed.
    let with_id: Vec<&str> = t
        .rows
        .iter()
        .filter(|r| !r.hash.is_empty() && !r.id.is_empty())
        .map(|r| r.id.as_str())
        .collect();
    assert!(with_id.contains(&"wpn_silverblade"), "{with_id:?}");
    assert!(with_id.contains(&"Town1_Mira_s1"));
    assert!(with_id.contains(&"Choice_Town1_Mira_A"));
    assert!(with_id.contains(&"CC_Race_Elf_Description"));
    assert!(!with_id.contains(&"spell_Firebolt"));
    assert_eq!(s.texts_with_id, with_id.len());
    let row = |kind: NameKind, id: &str| t.rows.iter().find(|r| r.kind == kind && r.id == id);
    assert_eq!(
        row(NameKind::Item, "wpn_silverblade").unwrap().name,
        "Silver Blade"
    );
    assert_eq!(
        row(NameKind::Text, "Town1_Mira_s1").unwrap().name,
        "Welcome, traveller."
    );
    assert_eq!(row(NameKind::Character, "Mira").unwrap().source, "speaker");
    assert_eq!(row(NameKind::Place, "Town").unwrap().source, "area");
    assert_eq!(
        row(NameKind::Character, "CEnemyBehaviourLoot.Bandit")
            .unwrap()
            .name,
        "Bandit"
    );
    assert_eq!(row(NameKind::Item, "ring_gold").unwrap().source, "id");
    // An unknown id keeps its hash.
    let unseen = format!("{:08x}", format::text_hash("unseen_id_nowhere"));
    assert!(t.rows.iter().any(|r| r.hash == unseen && r.id.is_empty()));
    assert_eq!(s.assets, 1);
    assert_eq!(s.entities, 1);
    // Another language, and an extra file of ids.
    let fr = names::build(
        &data,
        &a,
        &names::Options {
            lang: Some("french".into()),
            ..Default::default()
        },
    );
    assert_eq!(fr.summary.texts, 1);
    assert_eq!(
        fr.rows
            .iter()
            .find(|r| r.kind == NameKind::Item && !r.hash.is_empty())
            .unwrap()
            .name,
        "Lame d'argent"
    );
    let extra = names::build(
        &data,
        &a,
        &names::Options {
            extra_ids: vec![b"\0spell_Firebolt\0Q1_TITLE\0wpn_onlyelsewhere\0".to_vec()],
            ..Default::default()
        },
    );
    assert_eq!(
        extra
            .rows
            .iter()
            .find(|r| r.id == "spell_Firebolt")
            .unwrap()
            .kind,
        NameKind::Spell
    );
    // A string only in an --ids file finds text ids but is no name here.
    assert!(!extra.rows.iter().any(|r| r.id == "wpn_onlyelsewhere"));
    assert_eq!(
        extra.rows.iter().find(|r| r.id == "Q1_TITLE").unwrap().name,
        "The Lost Ring"
    );
}

#[test]
fn tsv_round_trip_and_diff() {
    let data = archive(Layout::V2);
    let a = format::parse_archive(&data).unwrap();
    let t = names::build(&data, &a, &names::Options::default());
    let tsv = names::to_tsv(&t);
    assert!(tsv.starts_with("# brighella-arc-names/1\nkind\tid\thash\tname\tsource\n"));
    assert!(tsv.lines().skip(2).all(|l| l.split('\t').count() == 5));
    let back = names::from_tsv(&tsv).unwrap();
    assert_eq!(back, t.rows);
    assert_eq!(
        names::tsv_unescape(&names::tsv_escape("a\tb\nc\\d")),
        "a\tb\nc\\d"
    );
    assert!(names::from_tsv("kind\tid\n").is_err());
    assert!(
        names::from_tsv("# x\nkind\tid\thash\tname\tsource\nweird\ta\t\tb\tc\n")
            .unwrap_err()
            .contains("unknown kind")
    );

    let mut newer = back.clone();
    newer.retain(|r| r.id != "Town1_Mira_PC1");
    newer
        .iter_mut()
        .find(|r| r.id == "wpn_silverblade" && !r.hash.is_empty())
        .unwrap()
        .name = "Silver Sword".into();
    newer.push(names::NameRow {
        kind: NameKind::Place,
        id: "Harbour".into(),
        hash: String::new(),
        name: "Harbour".into(),
        source: "area".into(),
    });
    let d = names::diff(&back, &newer);
    assert_eq!(
        d.added,
        [("place".into(), "Harbour".into(), "Harbour".into())]
    );
    assert_eq!(d.removed.len(), 1);
    assert_eq!(d.removed[0].1, "Town1_Mira_PC1");
    assert_eq!(
        d.changed,
        [(
            "item".into(),
            "wpn_silverblade".into(),
            "Silver Blade".into(),
            "Silver Sword".into()
        )]
    );
}

#[test]
fn words_split_identifiers() {
    assert_eq!(names::words("setDoorScript"), ["set", "door", "script"]);
    assert_eq!(names::words("HTTPServer_x2"), ["http", "server"]);
    assert_eq!(
        names::words("CC_Race_Lowlander"),
        ["cc", "race", "lowlander"]
    );
    assert_eq!(names::words("Silver Blade"), ["silver", "blade"]);
}

#[test]
fn pick_string_db_prefers_us_english() {
    let dbs = [
        "German.sdb",
        "English__Britain_.sdb",
        "English__United_States_.sdb",
    ];
    assert_eq!(
        names::pick_string_db(&dbs, None),
        Some("English__United_States_.sdb")
    );
    assert_eq!(
        names::pick_string_db(&dbs[..2], None),
        Some("English__Britain_.sdb")
    );
    assert_eq!(
        names::pick_string_db(&dbs, Some("GERMAN")),
        Some("German.sdb")
    );
    assert_eq!(names::pick_string_db(&dbs, Some("klingon")), None);
    assert_eq!(names::pick_string_db(&[], None), None);
}

/// The command end to end on files in a scratch folder.
#[test]
fn command_exit_codes_and_files() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("test-arc-cmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let arc = dir.join("t.arc");
    std::fs::write(&arc, archive(Layout::V2)).unwrap();
    let p = |x: &std::path::Path| x.to_string_lossy().into_owned();
    let run = |v: &[&str]| super::main(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(run(&["ls", &p(&arc), "--chunks"]), 0);
    assert_eq!(run(&["ls", &p(&arc), "--json"]), 0);
    let out = dir.join("out");
    assert_eq!(
        run(&["extract", &p(&arc), "--out", &p(&out), "--assets"]),
        0
    );
    assert_eq!(
        std::fs::read(out.join("items.xml")).unwrap()[..7],
        *b"<ITEMS>"
    );
    let assets: Vec<_> = std::fs::read_dir(out.join("CEnemyBehaviourLoot.Bandit.assets"))
        .unwrap()
        .collect();
    assert_eq!(assets.len(), 1);
    assert_eq!(
        run(&["strings", &p(&arc), "--zlib", "--entry", "items.xml"]),
        0
    );
    let tsv = dir.join("n.tsv");
    assert_eq!(run(&["names", &p(&arc), "-o", &p(&tsv)]), 0);
    assert!(names::from_tsv(&std::fs::read_to_string(&tsv).unwrap()).is_ok());
    let json = dir.join("n.json");
    assert_eq!(
        run(&[
            "names",
            &p(&arc),
            "--json",
            "--kind",
            "item",
            "-o",
            &p(&json)
        ]),
        0
    );
    let t: names::NameTable =
        serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    assert!(t.rows.iter().all(|r| r.kind == NameKind::Item));
    assert_eq!(t.format, names::TABLE_FORMAT);
    assert_eq!(run(&["diff", &p(&tsv), &p(&tsv)]), 0);
    let reff = dir.join("ref.map");
    std::fs::write(&reff, "a.b silverBlade\nc.d raceTable\n").unwrap();
    assert_eq!(run(&["match", &p(&tsv), &p(&reff)]), 0);
    // A file that is no archive is one entry.
    let plain = dir.join("plain.bin");
    std::fs::write(&plain, b"\x00\x01some_identifier_here\x00").unwrap();
    assert_eq!(run(&["strings", &p(&plain)]), 0);
    // Errors: 2 for arguments, 1 for files.
    assert_eq!(run(&[]), 2);
    assert_eq!(run(&["fly"]), 2);
    assert_eq!(run(&["ls"]), 2);
    assert_eq!(run(&["ls", &p(&arc), "--bogus"]), 2);
    assert_eq!(run(&["extract", &p(&arc)]), 2);
    assert_eq!(run(&["names", &p(&arc), "--kind", "dragon"]), 2);
    assert_eq!(run(&["strings", &p(&arc), "--entry", "nope"]), 2);
    assert_eq!(run(&["ls", &p(&dir.join("missing.arc"))]), 1);
    let broken = dir.join("broken.arc");
    std::fs::write(&broken, b"A2.0\xff\xff\xff\xff").unwrap();
    assert_eq!(run(&["ls", &p(&broken)]), 1);
    assert_eq!(run(&["names", &p(&arc), "--lang", "klingon"]), 1);
    assert_eq!(run(&["diff", &p(&tsv), &p(&reff)]), 1);
    assert_eq!(run(&["names", &p(&arc), "--ids", &p(&dir.join("none"))]), 1);
}

#[test]
fn earliest_string_db_xor_hash_unsorted() {
    let texts = [
        ("menu_start_title", "Start"),
        ("char_name_zed", "Zed"),
        ("alpha", "First"),
    ];
    let db = format::build_sdb_with(&texts, format::TextHash::Xor32);
    let parsed = format::parse_sdb(&db).unwrap();
    assert!(!parsed.sorted || parsed.texts.windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(
        parsed.texts[1],
        (
            format::TextHash::Xor32.of("char_name_zed"),
            "Zed".to_string()
        )
    );
    assert_eq!(format::TextHash::Xor32.of("ab"), (97 * 33) ^ 98);
    let stream = format::build_chunk(
        format::CHUNK_ENTITY,
        &format::build_entity("CMenu", "Menu", &["menu_start_title", "char_name_zed"]),
    );
    let data = format::build_archive(&[("String.db", &db), ("menu.stream", &stream)], Layout::V1);
    let a = format::parse_archive(&data).unwrap();
    let t = names::build(&data, &a, &names::Options::default());
    assert_eq!(t.summary.hash.as_deref(), Some("x33-xor-32"));
    assert_eq!(t.summary.texts_with_id, 2);
    let zed = t.rows.iter().find(|r| r.id == "char_name_zed").unwrap();
    assert_eq!((zed.kind, zed.name.as_str()), (NameKind::Character, "Zed"));
    // An index inside a string is no string database.
    let mut bad = db.clone();
    bad[12..16].copy_from_slice(&2u32.to_le_bytes());
    assert!(format::parse_sdb(&bad)
        .unwrap_err()
        .what
        .contains("inside a string"));
}

#[test]
fn chunk_whose_size_counts_from_the_type_word() {
    // Payload of 12 bytes, size field 20 (payload + the size and library words).
    let mut odd = Vec::new();
    for v in [
        0x1300u32,
        20,
        format::STUDIO_LIBRARY,
        1,
        4,
        u32::from_le_bytes(*b"AB1\0"),
    ] {
        odd.extend(v.to_le_bytes());
    }
    let mut s = stream();
    s.extend(&odd);
    s.extend(&odd);
    let chunks = format::walk_chunks(&s).unwrap();
    assert_eq!(chunks.len(), 5);
    assert_eq!(chunks[3].kind, 0x1300);
    assert_eq!(chunks[3].size, 12);
    assert_eq!(chunks[4].payload(&s)[8..11], *b"AB1");
}

#[test]
fn places_from_entry_names_and_quest_titles() {
    assert_eq!(names::place_of_entry("Hub_1").as_deref(), Some("Hub"));
    assert_eq!(
        names::place_of_entry("Demo3_Town_1a").as_deref(),
        Some("Town")
    );
    assert_eq!(names::place_of_entry("1_2_Crypt").as_deref(), Some("Crypt"));
    assert_eq!(names::place_of_entry("CEnemyBehaviour.Scamp"), None);
    assert_eq!(names::place_of_entry("ARM_HEAVYIRON"), None);
    assert_eq!(names::place_of_entry("GlobalStream"), None);
    assert_eq!(names::classify("RP1_PQ5_TITLE"), Some(NameKind::Quest));
    assert_eq!(names::classify("QUEST2_TITLE"), Some(NameKind::Quest));
    assert_eq!(names::classify("options_title"), None);
    assert_eq!(names::classify("race_start_line_trigger"), None);
    assert_eq!(names::classify("Race_DarkElf"), Some(NameKind::Race));
    assert_eq!(names::classify("inv_attrib_luck"), None);
    assert_eq!(names::classify("inv_item_apple"), Some(NameKind::Item));
}

#[test]
fn names_found_in_reference_text() {
    let row = |kind, name: &str| names::NameRow {
        kind,
        id: String::new(),
        hash: String::new(),
        name: name.into(),
        source: "id".into(),
    };
    let rows = [
        row(NameKind::Item, "Silver Blade"),
        row(NameKind::Character, "Mira"),
        row(NameKind::Text, "Mira"),
        row(NameKind::Place, "Ox"),
        row(NameKind::Spell, "Fire"),
    ];
    let found = names::names_in_text(&rows, "12 The silver-blade of MIRA|\n13 Firebolt|");
    assert_eq!(
        found,
        [
            (NameKind::Character, "Mira".to_string()),
            (NameKind::Item, "Silver Blade".to_string())
        ]
    );
    assert_eq!(names::normalize_phrase("A--b  C!"), " a b c ");
}
