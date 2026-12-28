use super::*;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// What the server does with the next request for a file's bytes.
#[derive(Clone, Copy, Debug)]
enum Act {
    /// Answers as asked.
    Serve,
    /// Answers with this status and no body.
    Status(u16),
    /// Promises the range, sends this many bytes and closes.
    Cut(usize),
    /// Answers 200 with the whole file, whatever the range.
    IgnoreRange,
}

struct Server {
    base: String,
    /// The `Range` header of every request for bytes (`-` without one).
    ranges: Arc<Mutex<Vec<String>>>,
    /// Bytes of files sent.
    sent: Arc<AtomicU64>,
}

fn serve(files: Vec<(&str, Vec<u8>)>, meta: String, plan: Vec<Act>) -> Server {
    serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), files, meta, plan)
}

fn serve_on(l: TcpListener, files: Vec<(&str, Vec<u8>)>, meta: String, plan: Vec<Act>) -> Server {
    let base = format!("http://{}", l.local_addr().unwrap());
    let files: Arc<BTreeMap<String, Vec<u8>>> = Arc::new(
        files
            .into_iter()
            .map(|(n, b)| (format!("/download/item/{}", url_path(n)), b))
            .collect(),
    );
    let plan = Arc::new(Mutex::new(VecDeque::from(plan)));
    let ranges = Arc::new(Mutex::new(Vec::new()));
    let sent = Arc::new(AtomicU64::new(0));
    let (r2, s2) = (ranges.clone(), sent.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            let (files, plan, meta, r2, s2) = (
                files.clone(),
                plan.clone(),
                meta.clone(),
                r2.clone(),
                s2.clone(),
            );
            std::thread::spawn(move || answer(s, &files, &plan, &meta, &r2, &s2));
        }
    });
    Server { base, ranges, sent }
}

fn answer(
    mut s: TcpStream,
    files: &BTreeMap<String, Vec<u8>>,
    plan: &Mutex<VecDeque<Act>>,
    meta: &str,
    ranges: &Mutex<Vec<String>>,
    sent: &AtomicU64,
) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut range = None;
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
        if let Some(v) = l.to_ascii_lowercase().strip_prefix("range: bytes=") {
            range = Some(v.trim().to_string());
        }
    }
    let head = |code: u16, extra: &str, len: usize| {
        format!(
            "HTTP/1.1 {code} X\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\n{extra}Connection: close\r\n\r\n"
        )
    };
    if path == "/metadata/item" {
        let _ = s.write_all(head(200, "", meta.len()).as_bytes());
        let _ = s.write_all(meta.as_bytes());
        return;
    }
    let Some(body) = files.get(&path) else {
        let _ = s.write_all(head(404, "", 0).as_bytes());
        return;
    };
    ranges
        .lock()
        .unwrap()
        .push(range.clone().unwrap_or_else(|| "-".into()));
    let act = plan.lock().unwrap().pop_front().unwrap_or(Act::Serve);
    let n = body.len();
    let (a, b) = match &range {
        Some(v) => {
            let (x, y) = v.split_once('-').unwrap();
            let a: usize = x.parse().unwrap();
            let b: usize = if y.is_empty() {
                n - 1
            } else {
                y.parse().unwrap()
            };
            (a, b.min(n - 1))
        }
        None => (0, n - 1),
    };
    let part = &body[a..=b];
    let send = |s: &mut TcpStream, bytes: &[u8]| {
        sent.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        let _ = s.write_all(bytes);
    };
    match act {
        Act::Status(c) => {
            let _ = s.write_all(head(c, "", 0).as_bytes());
        }
        Act::IgnoreRange => {
            let _ = s.write_all(head(200, "", n).as_bytes());
            send(&mut s, body);
        }
        Act::Cut(k) => {
            let cr = format!("Content-Range: bytes {a}-{b}/{n}\r\n");
            let _ = s.write_all(head(206, &cr, part.len()).as_bytes());
            send(&mut s, &part[..k.min(part.len())]);
            let _ = s.flush();
            // Close only our side and wait for the client to hang up: closing
            // both at once can reset the connection, and a reset throws away
            // what the client had not read yet, so it would get fewer than k.
            let _ = s.shutdown(std::net::Shutdown::Write);
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut sink = [0u8; 4096];
            while matches!(std::io::Read::read(&mut s, &mut sink), Ok(n) if n > 0) {}
        }
        Act::Serve => {
            if range.is_some() {
                let cr = format!("Content-Range: bytes {a}-{b}/{n}\r\n");
                let _ = s.write_all(head(206, &cr, part.len()).as_bytes());
            } else {
                let _ = s.write_all(head(200, "", n).as_bytes());
            }
            send(&mut s, part);
        }
    }
}

/// Bytes that do not compress (an LCG), so that 7z blocks keep their size.
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    (0..n)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 56) as u8
        })
        .collect()
}

fn meta_of(files: &[(&str, &[u8])]) -> String {
    let fs: Vec<serde_json::Value> = files
        .iter()
        .map(|(n, b)| {
            let (s1, m5) = {
                use md5::Digest as _;
                (sha1_bytes(b), hex(&md5::Md5::digest(b)))
            };
            serde_json::json!({"name": n, "size": b.len().to_string(), "sha1": s1, "md5": m5})
        })
        .collect();
    serde_json::json!({"files": fs}).to_string()
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("brighella-fetch-ia-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn args(base: &str, dest: &Path, rest: &[&str]) -> Vec<String> {
    let mut v = vec!["item".to_string()];
    v.extend(rest.iter().map(|s| s.to_string()));
    v.extend([
        "--dest".into(),
        dest.display().to_string(),
        "--base".into(),
        base.to_string(),
        "--retry-wait".into(),
        "0".into(),
        "--progress-every".into(),
        "0".into(),
        "--json".into(),
    ]);
    v
}

fn have_7z() -> bool {
    let ok = which("7z").is_some();
    if !ok {
        eprintln!("7z is not installed: the archive test is not run");
    }
    ok
}

#[test]
fn a_cut_connection_is_resumed_where_it_broke() {
    let data = noise(300_000, 1);
    let meta = meta_of(&[("a b(1).bin", &data)]);
    let srv = serve(
        vec![("a b(1).bin", data.clone())],
        meta,
        vec![Act::Cut(100_000)],
    );
    let d = tmp("cut");
    assert_eq!(main(&args(&srv.base, &d, &["a b(1).bin"])), 0);
    assert_eq!(std::fs::read(d.join("a b(1).bin")).unwrap(), data);
    assert!(!d.join("a b(1).bin.part").exists());
    assert!(!d.join("a b(1).bin.fetch-state").exists());
    let r = srv.ranges.lock().unwrap().clone();
    assert_eq!(r, vec!["0-299999", "100000-299999"]);
    let src = std::fs::read_to_string(d.join("SOURCE.txt")).unwrap();
    assert!(src.contains("verdict: OK (sha1, size, md5)"), "{src}");
    let sums = std::fs::read_to_string(d.join("SHA1SUMS")).unwrap();
    assert_eq!(sums, format!("{}  a b(1).bin\n", sha1_bytes(&data)));
}

#[test]
fn a_run_that_gave_up_is_resumed_by_the_next_one() {
    let data = noise(200_000, 2);
    let meta = meta_of(&[("f.bin", &data)]);
    // The first run: cut at 50 000, then 503 until it gives up.
    let srv = serve(
        vec![("f.bin", data.clone())],
        meta,
        vec![Act::Cut(50_000), Act::Status(503), Act::Status(503)],
    );
    let d = tmp("resume");
    let mut a = args(&srv.base, &d, &["f.bin", "--retries", "1"]);
    assert_eq!(main(&a), 1);
    assert!(d.join("f.bin.part").exists());
    assert!(!d.join("f.bin").exists());
    let st = read_state(&d.join("f.bin.fetch-state")).unwrap();
    assert_eq!(st.ranges, Ranges(vec![(0, 50_000)]));
    // The second run asks only for the rest.
    a.retain(|x| x != "--retries" && x != "1");
    assert_eq!(main(&a), 0);
    assert_eq!(std::fs::read(d.join("f.bin")).unwrap(), data);
    let r = srv.ranges.lock().unwrap().clone();
    assert_eq!(r.last().unwrap(), "50000-199999");
}

#[test]
fn server_errors_are_tried_again() {
    let data = noise(10_000, 3);
    let meta = meta_of(&[("f.bin", &data)]);
    let srv = serve(
        vec![("f.bin", data.clone())],
        meta,
        vec![Act::Status(500), Act::Status(502), Act::Status(302)],
    );
    let d = tmp("5xx");
    assert_eq!(main(&args(&srv.base, &d, &["f.bin"])), 0);
    assert_eq!(srv.ranges.lock().unwrap().len(), 4);
    assert_eq!(std::fs::read(d.join("f.bin")).unwrap(), data);
}

#[test]
fn a_missing_file_is_not_tried_again() {
    let data = noise(1000, 4);
    let meta = meta_of(&[("f.bin", &data)]);
    let srv = serve(vec![("f.bin", data)], meta, vec![Act::Status(404)]);
    let d = tmp("404");
    assert_eq!(main(&args(&srv.base, &d, &["f.bin"])), 1);
    assert_eq!(srv.ranges.lock().unwrap().len(), 1);
}

#[test]
fn a_server_ignoring_the_range_does_not_spoil_the_part() {
    let data = noise(100_000, 5);
    let meta = meta_of(&[("f.bin", &data)]);
    let srv = serve(
        vec![("f.bin", data.clone())],
        meta,
        vec![Act::Cut(30_000), Act::IgnoreRange],
    );
    let d = tmp("norange");
    assert_eq!(main(&args(&srv.base, &d, &["f.bin"])), 1);
    let st = read_state(&d.join("f.bin.fetch-state")).unwrap();
    assert_eq!(st.ranges, Ranges(vec![(0, 30_000)]));
    let part = std::fs::read(d.join("f.bin.part")).unwrap();
    assert_eq!(part[..30_000], data[..30_000]);
}

#[test]
fn a_wrong_sha1_is_not_accepted() {
    let data = noise(5000, 6);
    let mut other = data.clone();
    other[100] ^= 1;
    // The metadata describes `other`; the server sends `data`.
    let meta = meta_of(&[("f.bin", &other)]);
    let srv = serve(vec![("f.bin", data)], meta, vec![]);
    let d = tmp("sha1");
    assert_eq!(main(&args(&srv.base, &d, &["f.bin"])), 3);
    assert!(!d.join("f.bin").exists());
    assert!(!d.join("f.bin.part").exists());
    assert!(d.join("f.bin.bad").exists());
    let src = std::fs::read_to_string(d.join("SOURCE.txt")).unwrap();
    assert!(src.contains("verdict: MISMATCH (sha1"), "{src}");
}

#[test]
fn an_unknown_file_or_bad_arguments_fail_early() {
    let data = noise(10, 7);
    let srv = serve(
        vec![("f.bin", data.clone())],
        meta_of(&[("f.bin", &data)]),
        vec![],
    );
    let d = tmp("args");
    assert_eq!(main(&args(&srv.base, &d, &["nope.bin"])), 3);
    assert_eq!(main(&["item".to_string()]), 2);
    assert_eq!(
        main(&args(&srv.base, &d, &["f.bin", "--limit-rate", "fast"])),
        2
    );
    assert_eq!(main(&args(&srv.base, &d, &["f.bin", "--remote"])), 2);
}

#[test]
fn ranges_merge_and_find_their_gaps() {
    let mut r = Ranges::default();
    r.add(10, 20);
    r.add(30, 40);
    r.add(20, 25);
    assert_eq!(r.0, vec![(10, 25), (30, 40)]);
    assert_eq!(r.first_gap(0, 100), Some((0, 10)));
    assert_eq!(r.first_gap(10, 100), Some((25, 30)));
    assert_eq!(r.first_gap(30, 40), None);
    assert_eq!(r.first_gap(35, 50), Some((40, 50)));
    assert_eq!(r.covered(0, 35), 20);
    r.add(0, 100);
    assert_eq!(r.0, vec![(0, 100)]);
}

#[test]
fn globs_and_member_patterns() {
    assert!(glob_match("j2me-good(*).7z", "j2me-good(552639).7z"));
    assert!(glob_match(
        "*{cpu}*.jar",
        "HexCalc [x] (v1.0) {cpu} DF547BDA.jar"
    ));
    assert!(!glob_match("*.jar", "a.jad"));
    assert!(glob_match("a?c", "abc"));
    assert!(member_match("*.jar", "dir/sub/x.jar"));
    assert!(!member_match("dir/*.jad", "dir/sub/x.jar"));
    assert!(member_match("dir/*", "dir/sub/x.jar"));
    assert_eq!(url_path("j2me-good(552639).7z"), "j2me-good%28552639%29.7z");
    assert_eq!(url_path("a b/ü"), "a%20b/%C3%BC");
}

#[test]
fn seven_zip_numbers_and_the_encoded_header() {
    // The end header of j2me-good(552639).7z (largest-j2me-and-symbian-collection).
    let end = [
        0x17, 0x06, 0xf8, 0x71, 0x0d, 0xd5, 0x44, 0x11, 0x01, 0x09, 0xe0, 0x90, 0xcd, 0xad, 0x00,
        0x07, 0x0b, 0x01, 0x00, 0x01, 0x23, 0x03, 0x01, 0x01, 0x05, 0x5d, 0x00, 0x00, 0x10, 0x00,
        0x0c, 0xe7, 0x1e, 0x27, 0x09, 0x0a, 0x01, 0x90, 0xae, 0x71, 0xe9, 0x00, 0x00,
    ];
    let (a, b) = seven_zip_packed_header(&end).unwrap().unwrap();
    assert_eq!(a, 32 + 74_169_257_329);
    assert_eq!(b - a, 11_390_352);
    let mut i = 0;
    assert_eq!(read_number(&[0x7f], &mut i), Some(0x7f));
    i = 0;
    assert_eq!(read_number(&[0x81, 0x02], &mut i), Some(0x102));
    assert_eq!(seven_zip_packed_header(&[0x01]).unwrap(), None);
    assert!(seven_zip_header_ranges(b"PK\x03\x04").is_err());
}

#[test]
fn prefixes_stop_short_of_the_block_end() {
    let b = Block {
        index: 0,
        start: 32,
        packed: 1_000_000_000,
        unpacked: 4_000_000_000,
    };
    let p = prefix_of(&b, 1_000_000_000, 8 << 20);
    assert_eq!(p, 250_000_000 + 12_500_000 + (8 << 20));
    assert_eq!(prefix_of(&b, 4_000_000_000, 8 << 20), 1_000_000_000);
}

fn jar(manifest: &str, classes: &[&str]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    w.start_file("META-INF/MANIFEST.MF", o).unwrap();
    w.write_all(manifest.as_bytes()).unwrap();
    for c in classes {
        w.start_file(format!("{c}.class"), o).unwrap();
        w.write_all(&noise(3000, c.len() as u64)).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn mb_manifest(name: &str, version: &str, class: &str) -> String {
    format!("Manifest-Version: 1.0\r\nMIDlet-Name: {name}\r\nMIDlet-Version: {version}\r\nMIDlet-1: {name},,{class}\r\n")
}

#[test]
fn a_jad_finds_its_jar_by_size_and_name() {
    let m = |p: &str, size: u64| Member {
        path: p.into(),
        size,
        ..Default::default()
    };
    let members = vec![
        m("H/HexCalc/HexCalc [b] (v1.0.0) {cpu} DF547BDA.jar", 35306),
        m("O/Other/Other (v1) {Main} 0000.jar", 35306),
        m("Z/Zed {cpu} 1.jar", 999),
    ];
    let jad = "MIDlet-Name: HexCalc\nMIDlet-1: HexCalc,,cpu\nMIDlet-Version: 1.0.0\nMIDlet-Jar-Size: 35306\n";
    let j = match_jad("HexCalc.jad", jad, &members);
    assert_eq!(j.verdict, "FOUND");
    assert_eq!(j.member.as_deref(), Some(members[0].path.as_str()));
    assert_eq!(j.note, "size, name, class");
    let j = match_jad("x.jad", "MIDlet-Name: Q\nMIDlet-Jar-Size: 5\n", &members);
    assert!(j.verdict.starts_with("NOT-FOUND"), "{}", j.verdict);
    let j = match_jad(
        "y.jad",
        "MIDlet-Name: Q\nMIDlet-Jar-Size: 35306\n",
        &members,
    );
    assert!(j.verdict.starts_with("AMBIGUOUS"), "{}", j.verdict);
    // A name in another encoding: one jar of that size is enough.
    let j = match_jad("z.jad", "MIDlet-Name: Р§\nMIDlet-Jar-Size: 999\n", &members);
    assert_eq!(j.note, "size only");
}

#[test]
fn slt_output_is_read() {
    let t = "7-Zip\n\n--\nPath = a.7z\nType = 7z\n\n----------\nPath = d\nSize = 0\nAttributes = D drwx\nBlock = \n\n\
             Path = d/x.jar\nSize = 10\nPacked Size = 7\nAttributes = A\nCRC = 0000ABCD\nBlock = 0\n\n\
             Path = d/y.jar\nSize = 5\nPacked Size = \nCRC = 00000001\nBlock = 0\n\n\
             Path = d/z.jar\nSize = 4\nPacked Size = 3\nCRC = 00000002\nBlock = 1\n";
    let m = parse_slt(t);
    assert_eq!(m.len(), 3);
    assert_eq!(m[0].crc, Some(0xABCD));
    let b = blocks_of(&m);
    assert_eq!((b[0].start, b[0].packed, b[0].unpacked), (32, 7, 15));
    assert_eq!((b[1].start, b[1].packed), (39, 3));
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

/// A 7z of blocks of two members each: jars of MobileBASIC (class `cpu`),
/// another jar, a broken jar and filler.
fn build_7z(dir: &Path) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let src = dir.join("src");
    let mut files = vec![
        ("p/00-fill.bin".to_string(), noise(400_000, 10)),
        (
            "p/01-HexCalc {cpu} AA.jar".to_string(),
            jar(&mb_manifest("HexCalc", "1.0.0", "cpu"), &["cpu", "a"]),
        ),
        ("p/02-fill.bin".to_string(), noise(400_000, 11)),
        ("p/03-fill.bin".to_string(), noise(400_000, 12)),
        (
            "p/04-Other {Main} BB.jar".to_string(),
            jar(&mb_manifest("Other", "2", "Main"), &["Main"]),
        ),
        ("p/05-broken.jar".to_string(), noise(5000, 13)),
        ("p/06-fill.bin".to_string(), noise(400_000, 14)),
        ("p/07-fill.bin".to_string(), noise(400_000, 15)),
        (
            "p/08-NoCls {cpu} CC.jar".to_string(),
            jar(&mb_manifest("NoCls", "1", "cpu"), &["a"]),
        ),
        ("p/09-fill.bin".to_string(), noise(400_000, 16)),
        ("p/10-want.bin".to_string(), noise(400_000, 17)),
        ("p/11-zeros.bin".to_string(), vec![0u8; 4_000_000]),
    ];
    for (n, b) in &files {
        let p = src.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    }
    let out = dir.join("a.7z");
    let ok = Command::new("7z")
        .args(["a", "-t7z", "-mx=1", "-ms=2f", "-bd"])
        .arg(&out)
        .arg("p")
        .current_dir(&src)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    files.sort();
    (std::fs::read(out).unwrap(), files)
}

#[test]
fn a_remote_7z_gives_its_members_without_the_whole_archive() {
    if !have_7z() {
        return;
    }
    let work = tmp("remote-src");
    let (arch, files) = build_7z(&work);
    let meta = meta_of(&[("big(10).7z", &arch)]);
    let srv = serve(vec![("big(10).7z", arch.clone())], meta, vec![]);
    let d = tmp("remote");
    let code = main(&args(
        &srv.base,
        &d,
        &[
            "big(10).7z",
            "--remote",
            "--list",
            "--extract",
            "*{cpu}*.jar",
            "--midlet-class",
            "cpu",
        ],
    ));
    // NoCls has no cpu.class: rejected by the filter, not a failure.
    assert_eq!(code, 0);
    let hex = d.join("extracted/p/01-HexCalc {cpu} AA.jar");
    assert_eq!(std::fs::read(&hex).unwrap(), files[1].1);
    assert!(!d.join("extracted/p/08-NoCls {cpu} CC.jar").exists());
    let sent = srv.sent.load(Ordering::SeqCst);
    assert!(
        sent < arch.len() as u64 / 2,
        "{sent} of {} bytes sent",
        arch.len()
    );
    let listing = std::fs::read_to_string(d.join("big(10).7z.listing.tsv")).unwrap();
    assert_eq!(listing.lines().count(), 13);
    let sums = std::fs::read_to_string(d.join("SHA1SUMS")).unwrap();
    assert!(sums.contains(&sha1_bytes(&files[1].1)), "{sums}");
    // A second run fetches nothing new.
    let before = srv.sent.load(Ordering::SeqCst);
    assert_eq!(
        main(&args(
            &srv.base,
            &d,
            &["big(10).7z", "--remote", "--extract", "01-*"]
        )),
        0
    );
    assert_eq!(srv.sent.load(Ordering::SeqCst), before);
}

#[test]
fn a_short_prefix_is_widened_to_the_whole_block() {
    if !have_7z() {
        return;
    }
    let work = tmp("widen-src");
    let (arch, files) = build_7z(&work);
    let meta = meta_of(&[("a.7z", &arch)]);
    let srv = serve(vec![("a.7z", arch.clone())], meta, vec![]);
    let d = tmp("widen");
    // 10-want.bin does not compress, the 4 MB of zeros after it in its block
    // do: the estimate in proportion ends inside 10-want.bin.
    let args_v = args(
        &srv.base,
        &d,
        &[
            "a.7z",
            "--remote",
            "--extract",
            "10-want.bin",
            "--prefix-margin",
            "0",
        ],
    );
    assert_eq!(main(&args_v), 0);
    // three header ranges, the short prefix, the rest of the block
    assert!(srv.ranges.lock().unwrap().len() >= 5);
    assert_eq!(
        std::fs::read(d.join("extracted/p/10-want.bin")).unwrap(),
        files[10].1
    );
}

#[test]
fn a_whole_archive_is_checked_and_its_members_taken_out_by_jad() {
    if !have_7z() {
        return;
    }
    let work = tmp("local-src");
    let (arch, files) = build_7z(&work);
    let meta = meta_of(&[("a.7z", &arch)]);
    let srv = serve(vec![("a.7z", arch.clone())], meta, vec![]);
    let d = tmp("local");
    let jads = d.join("jads");
    std::fs::create_dir_all(&jads).unwrap();
    let hex = &files[1].1;
    std::fs::write(
        jads.join("HexCalc.jad"),
        format!(
            "MIDlet-Name: HexCalc\r\nMIDlet-1: HexCalc,,cpu\r\nMIDlet-Version: 1.0.0\r\nMIDlet-Jar-Size: {}\r\n",
            hex.len()
        ),
    )
    .unwrap();
    // A JAD whose version is not the jar's: found by size, then DIFFERS.
    let other = &files[4].1;
    std::fs::write(
        jads.join("Other.jad"),
        format!(
            "MIDlet-Name: Other\r\nMIDlet-1: Other,,Main\r\nMIDlet-Version: 9\r\nMIDlet-Jar-Size: {}\r\n",
            other.len()
        ),
    )
    .unwrap();
    let code = main(&args(
        &srv.base,
        &d,
        &[
            "a.7z",
            "--match-jad",
            jads.to_str().unwrap(),
            "--extract",
            "05-broken.jar",
        ],
    ));
    assert_eq!(code, 3);
    assert_eq!(std::fs::read(d.join("a.7z")).unwrap(), arch);
    assert_eq!(
        std::fs::read(d.join("extracted/p/01-HexCalc {cpu} AA.jar")).unwrap(),
        *hex
    );
    let src = std::fs::read_to_string(d.join("SOURCE.txt")).unwrap();
    assert!(src.contains("HexCalc.jad  OK"), "{src}");
    assert!(src.contains("Other.jad  DIFFERS (version 2 ≠ 9)"), "{src}");
    assert!(src.contains("05-broken.jar  5000"), "{src}");
    assert!(src.contains("BROKEN (not a readable zip"), "{src}");
}

#[test]
fn a_lost_network_is_waited_out() {
    let data = noise(20_000, 8);
    let meta = meta_of(&[("f.bin", &data)]);
    // A port nobody listens on yet: curl 7, as with no network at all.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("http://127.0.0.1:{port}");
    let d = tmp("offline");
    // Given up when the network stays away longer than --offline-wait,
    // whatever --retries says.
    let mut a = args(
        &base,
        &d,
        &["f.bin", "--retries", "0", "--offline-wait", "0.0003"],
    );
    assert_eq!(main(&a), 1);
    // Back after two seconds: the run that waits gets the file.
    let (d2, data2) = (data.clone(), meta.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let _srv = serve_on(l, vec![("f.bin", d2)], data2, vec![]);
        std::thread::sleep(Duration::from_secs(60));
    });
    let pos = a.iter().position(|x| x == "--offline-wait").unwrap();
    a[pos + 1] = "1".into();
    let rw = a.iter().position(|x| x == "--retry-wait").unwrap();
    a[rw + 1] = "1".into();
    assert_eq!(main(&a), 0);
    assert_eq!(std::fs::read(d.join("f.bin")).unwrap(), data);
}

#[test]
fn pieces_come_over_several_connections() {
    let data = noise(1_000_000, 9);
    let meta = meta_of(&[("f.bin", &data)]);
    let srv = serve(
        vec![("f.bin", data.clone())],
        meta,
        vec![Act::Cut(20_000), Act::Status(503)],
    );
    let d = tmp("pieces");
    let a = args(
        &srv.base,
        &d,
        &["f.bin", "--chunk", "100000", "--connections", "4"],
    );
    assert_eq!(main(&a), 0);
    assert_eq!(std::fs::read(d.join("f.bin")).unwrap(), data);
    // ten pieces, one cut and resumed, one refused and asked again
    assert_eq!(srv.ranges.lock().unwrap().len(), 12);
}
