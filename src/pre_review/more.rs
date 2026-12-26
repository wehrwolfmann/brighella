//! The kinds of `pre-review` that came from Codex's notes on #65–#74 (the
//! night of 25–26.12.2026): failures that quietly become «nothing», a
//! child's pipe read only after it exits, a list cut without saying so, a
//! report read without asking whether the run renewed it, `origin` taken
//! for every remote, a process per item before the list is cut, a tree
//! walk that meets a symlink without a decision, a rectangle held to one
//! axis only.
//!
//! Like the rules of [`super::rules`], each looks at one added line with
//! the file around it, and only at code outside tests.

use super::lex::block_from;
use super::rules::Source;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

macro_rules! pat {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($p));
    };
}

pat!(LET_OK, r"\blet\s+Ok\s*\(");
pat!(LET_SOME_OK, r"\blet\s+Some\s*\(");
pat!(IF_LET_OK, r"\b(?:if|while)\s+let\s+(?:Ok|Some)\s*\(");
pat!(
    IO_CALL,
    r"\bfs::\w+\(|\bread_dir\(|\bread_to_string\(|\bread_to_end\(|File::open\(|\bmetadata\(|\.output\(\)|\.status\(\)|\.spawn\(\)|Command::new\("
);
pat!(
    EMPTY_DEFAULT,
    r#"\.unwrap_or_default\(\)|\.unwrap_or\(\s*(?:String::new\(\)|Vec::new\(\)|""|0)\s*\)|\.unwrap_or_else\(\s*(?:\|_\|\s*(?:String::new\(\)|Vec::new\(\)|""\.into\(\)|"".to_string\(\)|0)|String::new|Vec::new)\s*\)"#
);
pat!(
    SAID,
    r"Err\(|format!\(|\babort\(|\berrors?\.push|\bproblems?\.push|\bwarn\w*\.push|eprintln!|panic!|unreachable!|\bbail\b|\bnote\w*\s*=|\bskipped\w*\.push|\bmissing\w*\.push"
);
pat!(
    EMPTY_LEAVE,
    r"\b(?:continue|break)\b|\breturn\s*(?:;|\}|None\b|Vec::new\(\)|String::new\(\)|Default::default\(\)|Ok\(\(\)\)|out\b|\w+::new\(\)|vec!\[\])"
);
pat!(KEPT, r"KEEP|HISTORY|WINDOW|keep|history|window");
pat!(
    PIPED,
    r"\.std(?:out|err)\(\s*(?:std::process::)?Stdio::piped\(\)\s*\)"
);
pat!(WAITS, r"\.try_wait\(\)|\.wait\(\)");
pat!(
    DRAINS,
    r"\.std(?:out|err)\.take\(\)|\.std(?:out|err)\.as_mut\(\)|thread::spawn|\bspawn_reader|wait_with_output|\.output\(\)"
);
pat!(
    CAP,
    r"\.(take|truncate)\(\s*([A-Z][A-Z0-9_]*|\d+|\w*(?:max|limit|cap|shown|show|keep)\w*)\s*\)"
);
pat!(
    TEXTY,
    r"\.read_to_\w+\(|File::open\(|\.chars\(\)|\.bytes\(\)|char_indices|graphemes|split_whitespace\(\)"
);
pat!(
    CAP_SAID,
    r"truncated|truncation|omitted|left out|more than|shown|showing|\bcut\b|capped|incomplete|saturating_sub|\.len\(\)\s*>|total|\bof \{|\{\w*\} of"
);
pat!(
    SORTS,
    r"\.sort\w*\(|\.max_by\w*\(|\.min_by\w*\(|\.reverse\(\)|BinaryHeap"
);
pat!(
    LAUNCH,
    r"Command::new\(|\.status\(\)|\.output\(\)|\.spawn\(\)|\brun_in\(|\brun_cmd\("
);
pat!(
    READ_FILE,
    r"\bread_to_string\(|\bfs::read\(|File::open\(|\bread_summary\(|\bparse_\w+\(\s*&?\w*(?:path|file|summary|report|out)\w*"
);
pat!(
    FRESH,
    r"\bmtime\b|\.modified\(\)|remove_file\(|File::create\(|SystemTime|\bfresh\w*\b|\bstale\b|\bnewer\b"
);
pat!(
    FRESH_LET,
    r"let\s+(\w*fresh\w*|\w*renewed\w*|\w*newer\w*)\s*(?::[^=]+)?="
);
pat!(ORIGIN_LIT, r"^(?:refs/remotes/origin/|origin/\{)");
pat!(SPLITN_SLASH, r#"splitn\(\s*\d+\s*,\s*(?:'/'|"/")\s*\)"#);
pat!(REMOTEISH, r"refs/remotes|remote");
pat!(
    ALL_REMOTES,
    r#"for\s+\w+\s+in\s+[^{]*remotes|"remote"\s*\]|\[\s*"remote"|for-each-ref"#
);
pat!(
    OWN_CLI,
    r"USAGE|usage|println!|eprintln!|=>|--base|--since|\bhelp\b"
);
pat!(
    CLI_DEFAULT,
    r#"let\s+mut\s+\w+\s*(?::[^=]+)?=\s*"origin/[\w./-]*"\s*\.(?:to_string|into|to_owned)\(\)"#
);
pat!(SYMLINK_TEST, r"is_symlink\(\)");
pat!(
    WALKS,
    r"\bstack\.(?:push|extend|pop)\(|\bqueue\.(?:push|extend|pop)|\bwalk\w*\(|\bvisit\w*\("
);
pat!(
    SYMLINK_ANY,
    r"symlink|file_type\(\)|follow_links|canonicalize"
);
pat!(CMP, r"\s(?:<=|>=|<|>)\s");

/// The findings of the kinds in this file for 0-based line `l` (outside
/// tests).
pub fn check(src: &Source, l: usize) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let code = src.lx.code.get(l).map(String::as_str).unwrap_or("");
    if code.trim().is_empty() {
        return out;
    }
    let f = src.fn_of(l);
    let wrappers = &src.procs;
    if let Some(why) = swallowed_failure(src, l, wrappers) {
        out.push(("swallowed-failure", why));
    }
    if pipe_wait(src, l, f) {
        out.push(("pipe-wait", "the child's stdout/stderr is a pipe and nothing reads it while this waits for the exit: a big output fills the pipe, the child blocks on its write and the wait never ends (or times out); read the pipe in a thread before waiting, or use wait_with_output".into()));
    }
    if let Some(why) = silent_cap(src, l, f) {
        out.push(("silent-cap", why));
    }
    if let Some(why) = stale_output(src, l, f) {
        out.push(("stale-output", why));
    }
    if let Some(why) = origin_only(src, l) {
        out.push(("origin-only", why));
    }
    if let Some(why) = process_per_item(src, l, f, wrappers) {
        out.push(("process-per-item", why));
    }
    if let Some(why) = symlink_walk(src, l, f) {
        out.push(("symlink-walk", why));
    }
    if let Some(why) = one_axis(src, l, f) {
        out.push(("one-axis", why));
    }
    out
}

fn line(src: &Source, l: usize) -> &str {
    src.lx.code.get(l).map(String::as_str).unwrap_or("")
}

fn span_code(src: &Source, (a, b): (usize, usize)) -> String {
    (a..=b.min(src.lx.code.len().saturating_sub(1)))
        .map(|k| line(src, k))
        .collect::<Vec<_>>()
        .join("\n")
}

fn span_clean(src: &Source, (a, b): (usize, usize)) -> String {
    let v = &src.lx.clean;
    (a..=b.min(v.len().saturating_sub(1)))
        .map(|k| v[k].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The statement line `l` is part of: back to the line after one that ends
/// with `;`, `{` or `}`, forward to the line that ends it (at most 12 lines
/// either way, never out of the function).
fn stmt(src: &Source, l: usize, f: (usize, usize)) -> (usize, usize) {
    let ends = |k: usize| {
        let t = line(src, k).trim_end();
        t.ends_with(';') || t.ends_with('{') || t.ends_with('}')
    };
    let mut a = l;
    while a > f.0 && l - a < 12 && !ends(a - 1) {
        a -= 1;
    }
    let mut b = l;
    while b < f.1 && b - l < 12 && !ends(b) {
        b += 1;
    }
    (a, b)
}

/// The innermost block (`{` … `}`) around line `l`, as lines.
fn block_around(src: &Source, l: usize) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut k = l;
    loop {
        let chars: Vec<char> = line(src, k).chars().collect();
        // on line `l` itself only what comes before the line's own text counts
        let upto = if k == l { 0 } else { chars.len() };
        for c in (0..upto).rev() {
            match chars[c] {
                '}' => depth += 1,
                '{' if depth == 0 => return block_from(&src.lx.code, k, c),
                '{' => depth -= 1,
                _ => {}
            }
        }
        if k == 0 {
            return None;
        }
        k -= 1;
    }
}

/// The names of this file's functions that start a process, or call one
/// that does (`fn run`, `fn git`, `fn pushed` that calls `self.run`).
pub fn process_fns(src: &Source) -> BTreeSet<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\bfn\s+(\w+)"));
    static STARTS: LazyLock<Regex> =
        LazyLock::new(|| re(r"Command::new\(|\.output\(\)|\.status\(\)|\.spawn\(\)|run_once\("));
    let fns: Vec<(String, String)> = src
        .fns
        .iter()
        .filter(|&&(a, _)| !src.in_test(a))
        .filter_map(|&(a, b)| {
            let name = NAME.captures(line(src, a))?[1].to_string();
            Some((name, span_code(src, (a + 1, b))))
        })
        .collect();
    let mut set: BTreeSet<String> = fns
        .iter()
        .filter(|(n, body)| !NOT_WRAPPERS.contains(&n.as_str()) && STARTS.is_match(body))
        .map(|(n, _)| n.clone())
        .collect();
    for _ in 0..3 {
        let more: Vec<String> = fns
            .iter()
            .filter(|(n, body)| {
                !NOT_WRAPPERS.contains(&n.as_str())
                    && !set.contains(n)
                    && set.iter().any(|w| calls(body, w))
            })
            .map(|(n, _)| n.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        set.extend(more);
    }
    set
}

/// Names too common to tell a wrapper of ours from a method of std.
const NOT_WRAPPERS: &[&str] = &[
    "main", "new", "output", "status", "spawn", "wait", "from", "default", "fmt", "drop", "read",
    "write", "check", "test", "collect", "map", "filter", "iter", "get", "find", "push", "insert",
    "len", "parse", "clone", "join", "split", "lines", "contains", "render", "repo", "key", "name",
    "path", "value", "text", "build", "apply", "args", "arg", "env", "kind", "line", "next",
    "take", "sort", "show", "put", "load", "open", "close", "start", "stop",
];

/// Whether `text` calls `name(` (a function or a method).
fn calls(text: &str, name: &str) -> bool {
    Regex::new(&format!(
        r"(?:^|[^\w:])(?:self\.|\w+\.)?{}\s*\(",
        regex::escape(name)
    ))
    .is_ok_and(|r| {
        r.find_iter(text).any(|m| {
            // not its own definition
            !text[..m.start()].trim_end().ends_with("fn")
        })
    })
}

fn calls_any(text: &str, names: &BTreeSet<String>) -> Option<String> {
    names.iter().find(|n| calls(text, n)).cloned()
}

// ------------------------------------------------------- swallowed-failure

fn swallowed_failure(src: &Source, l: usize, wrappers: &BTreeSet<String>) -> Option<String> {
    let code = line(src, l);
    let f = src.fn_of(l);
    let io = |t: &str| IO_CALL.is_match(t) || calls_any(t, wrappers).is_some();
    // let Ok(x) = … else { continue };
    if LET_OK.is_match(code) || (LET_SOME_OK.is_match(code) && code.contains(".ok()")) {
        let (_, b) = stmt(src, l, f);
        let head = span_code(src, (l, b));
        let expr = head.split("else").next().unwrap_or("");
        if let Some(i) = head.find("else").filter(|_| io(expr)) {
            let at = l + head[..i].matches('\n').count();
            let col = line(src, at).find("else").unwrap_or(0);
            if let Some(blk) = block_from(&src.lx.code, at, col) {
                let body = span_code(src, blk);
                let body = &body[body.find("else").map(|k| k + 4).unwrap_or(0)..];
                let commented = (blk.0..=blk.1).any(|k| src.lx.raw[k].contains("//"));
                if EMPTY_LEAVE.is_match(body)
                    && !SAID.is_match(body)
                    && !commented
                    && !noted_above(src, l)
                {
                    return Some("a failure leaves quietly (`let Ok(..) = … else { continue/return }`): the caller sees «nothing there» where something could not be read; return or record the error, or say why skipping is right".into());
                }
            }
        }
    }
    // if let Ok(rd) = fs::read_dir(..) { … } with no else
    if IF_LET_OK.is_match(code) {
        let (_, b) = stmt(src, l, f);
        let head = span_code(src, (l, b));
        let cond = head.split('{').next().unwrap_or("");
        let is_ok = cond.contains("Ok(") || cond.contains(".ok()");
        if is_ok
            && io(cond)
            && !cond.contains("canonicalize")
            && !noted_above(src, l)
            && !log_read(cond)
            && !retried(src, l, f)
        {
            let col = IF_LET_OK.find(code).map(|m| m.start()).unwrap_or(0);
            if let Some((_, end)) = block_from(&src.lx.code, l, col) {
                let after_close = {
                    let t = line(src, end);
                    t[t.rfind('}').map(|k| k + 1).unwrap_or(t.len())..].to_string()
                };
                let next = (end + 1..=f.1)
                    .map(|k| line(src, k).trim())
                    .find(|t| !t.is_empty())
                    .unwrap_or("");
                if !after_close.trim_start().starts_with("else") && !next.starts_with("else") {
                    return Some("`if let Ok(..) = <read/run>` with no `else`: when it fails the code goes on as if there were nothing; handle the Err (return it, record it) or say why it may be skipped".into());
                }
            }
        }
    }
    // ….output().ok().map(..).unwrap_or_default()
    if let Some(m) = EMPTY_DEFAULT.find(code) {
        let recv = receiver(src, l, code[..m.start()].chars().count(), f);
        if io(&recv) && !log_read(&recv) {
            return Some("the failure of a read or a process becomes an empty/zero value (`unwrap_or_default`): a missing git or an unreadable file looks like «no changes»; propagate the error (`?`, map_err) or keep it as an Option the caller must weigh".into());
        }
    }
    None
}

// --------------------------------------------------------------- pipe-wait

fn pipe_wait(src: &Source, l: usize, f: (usize, usize)) -> bool {
    let code = line(src, l);
    if !WAITS.is_match(code) || code.contains("wait_with_output") {
        return false;
    }
    let before = span_code(src, (f.0, l.saturating_sub(1)));
    if !PIPED.is_match(&before) {
        return false;
    }
    // after a kill the child writes no more
    let near = span_code(src, (l.saturating_sub(2), l));
    if near.contains(".kill()") {
        return false;
    }
    // drained before the wait: nothing to fear
    let from_spawn = before.rfind(".spawn()").unwrap_or(0);
    !DRAINS.is_match(&before[from_spawn..])
}

// -------------------------------------------------------------- silent-cap

fn silent_cap(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let code = line(src, l);
    let c = CAP.captures(code)?;
    let (method, n) = (&c[1], &c[2]);
    // a few (the first three fields of a signature) are a shape, not a cut list;
    // a window, what is kept of a history, a reader's `self.take(n)` neither
    if n.parse::<u32>().is_ok_and(|k| k < 10) || KEPT.is_match(n) || code.contains("self.take(") {
        return None;
    }
    let s = stmt(src, l, f);
    let st = span_code(src, s);
    if TEXTY.is_match(&st) {
        return None;
    }
    // a loop that looks at the first N (a window back, a search) and keeps
    // nothing is a bound, not a cut list
    if code.trim_start().starts_with("for ") {
        let col = code.find("for").unwrap_or(0);
        let keeps =
            block_from(&src.lx.code, l, col).is_some_and(|b| span_code(src, b).contains(".push("));
        if !keeps {
            return None;
        }
    }
    let fclean = span_clean(src, f);
    let after = span_code(src, (l + 1, f.1));
    if SORTS.is_match(&after) && !SORTS.is_match(&span_code(src, (f.0, l))) {
        return Some(format!(
            "`.{method}({n})` cuts the list before it is sorted: what matters most may be what was cut; sort (by importance) first, then cut, and say how many were left out"
        ));
    }
    if !CAP_SAID.is_match(&fclean.to_lowercase()) {
        return Some(format!(
            "`.{method}({n})` cuts the list and nothing says so: keep the count of what was left out («showing {n} of M») or mark the list incomplete"
        ));
    }
    None
}

// ------------------------------------------------------------ stale-output

fn stale_output(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let code = line(src, l);
    if !LAUNCH.is_match(code) {
        return None;
    }
    let fcode = span_code(src, f);
    // a freshness check that only the failure path weighs
    if let Some(c) = FRESH_LET.captures(&fcode) {
        let name = c[1].to_string();
        let use_ = Regex::new(&format!(r"\b{}\b", regex::escape(&name))).ok()?;
        let uses: Vec<&str> = fcode
            .lines()
            .filter(|t| use_.is_match(t) && !FRESH_LET.is_match(t))
            .collect();
        if !uses.is_empty() && uses.iter().all(|t| t.contains("Err")) {
            return Some(format!(
                "`{name}` (is the output renewed?) is weighed only when the run fails: a run that exits 0 without writing it passes off the old file as this run's result; check it on success too"
            ));
        }
        return None;
    }
    let after = span_code(src, (l, f.1));
    if READ_FILE.is_match(&after) && !FRESH.is_match(&fcode) && !after.contains(".stdout") {
        return Some("a program is run and then a file is read as its result, with nothing telling that this run wrote it: a run that skipped the write leaves the old file to pass for new; remove it before the run or compare its mtime before and after".into());
    }
    None
}

// ------------------------------------------------------------- origin-only

fn origin_only(src: &Source, l: usize) -> Option<String> {
    let cl = src.lx.clean.get(l).map(String::as_str).unwrap_or("");
    let f = src.fn_of(l);
    let fclean = span_clean(src, f);
    if SPLITN_SLASH.is_match(cl)
        && REMOTEISH.is_match(
            &src.lx.raw[l.saturating_sub(3)..=(l + 1).min(src.lx.raw.len() - 1)].join("\n"),
        )
    {
        return Some("a ref cut at '/' as if the remote's name were one word: `team/fork` holds a '/' too; match the known remote names as prefixes".into());
    }
    if ALL_REMOTES.is_match(&fclean) {
        return None;
    }
    // a file that fetches `origin` itself chose the remote: its refs are there
    static FETCHES_ORIGIN: LazyLock<Regex> = LazyLock::new(|| re(r#""fetch"[^;]{0,80}?"origin""#));
    if FETCHES_ORIGIN.is_match(&span_clean(src, (0, src.lx.clean.len()))) {
        return None;
    }
    let lit = src
        .lx
        .lits
        .iter()
        .filter(|x| x.line == l)
        .any(|x| ORIGIN_LIT.is_match(&x.text));
    if lit && !OWN_CLI.is_match(cl) && !CLI_DEFAULT.is_match(cl) {
        return Some("`origin` taken for the remote: a branch pushed to a fork or a remote of another name is missed; ask every remote (`git remote`, `for-each-ref refs/remotes`) or the branch's upstream".into());
    }
    None
}

// -------------------------------------------------------- process-per-item

fn process_per_item(
    src: &Source,
    l: usize,
    f: (usize, usize),
    wrappers: &BTreeSet<String>,
) -> Option<String> {
    let code = line(src, l);
    if let Some(why) = cut_after_processes(src, l, f, wrappers) {
        return Some(why);
    }
    let starts = if code.contains("Command::new(") {
        Some("Command::new".to_string())
    } else {
        calls_any(code, wrappers)
    }?;
    // the innermost loop around the line, in this function
    let lp = src
        .loops
        .iter()
        .filter(|(a, b)| *a >= f.0 && *a < l && l <= *b)
        .min_by_key(|(a, b)| b - a)
        .copied()?;
    if line(src, lp.0).contains(".take(") {
        return None;
    }
    let after = span_code(src, (lp.1 + 1, f.1));
    // the list this loop fills, cut or filtered after it
    static PUSH: LazyLock<Regex> = LazyLock::new(|| re(r"([\w.]+)\.push\("));
    let body = span_code(src, lp);
    let filled: BTreeSet<String> = PUSH
        .captures_iter(&body)
        .map(|c| c[1].to_string())
        .collect();
    let cut = filled.iter().find(|v| {
        Regex::new(&format!(
            r"\b{v}\s*\.\s*(?:truncate|drain|retain|dedup\w*)\(|\b{v}\s*\.\s*(?:into_)?iter\(\)\s*\.\s*take\(",
            v = regex::escape(v)
        ))
        .is_ok_and(|r| r.is_match(&after))
    });
    if let Some(v) = cut {
        return Some(format!(
            "`{starts}` starts a process for every item of this loop, and `{v}` is cut or filtered after it: hundreds of processes for what is then thrown away; cut first, then run it for the items that stay"
        ));
    }
    None
}

// ------------------------------------------------------------ symlink-walk

fn symlink_walk(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let code = line(src, l);
    let fcode = span_code(src, f);
    let walking = fcode.contains("read_dir") && (WALKS.is_match(&fcode) || recursive(src, f));
    if !walking {
        return None;
    }
    if SYMLINK_TEST.is_match(code) {
        let next = span_code(src, (l, (l + 3).min(f.1)));
        let blk = next.split('}').next().unwrap_or("");
        if blk.contains("continue") && !SAID.is_match(blk) {
            return Some("a symlink met in the walk is skipped with `continue`: what it points to is neither checked nor changed, and the result passes for the whole tree; decide (an error, or follow it on purpose) and say so".into());
        }
    }
    if code.contains("read_dir(") && !SYMLINK_ANY.is_match(&fcode) {
        return Some("a tree walked with no word about symlinks: `is_dir()`/`metadata()` follow them, into a loop or out of the tree; use symlink_metadata and decide what a link means here".into());
    }
    None
}

fn recursive(src: &Source, f: (usize, usize)) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\bfn\s+(\w+)"));
    let Some(c) = NAME.captures(line(src, f.0)) else {
        return false;
    };
    calls(&span_code(src, (f.0 + 1, f.1)), &c[1])
}

// ---------------------------------------------------------------- one-axis

#[derive(PartialEq, Clone, Copy)]
enum Axis {
    X,
    Y,
}

fn axis_of(word: &str) -> Option<Axis> {
    let w = word.to_ascii_lowercase();
    let base = w.rsplit('_').next().unwrap_or(&w);
    match base {
        "y" | "top" | "bottom" | "h" | "height" | "rows" => return Some(Axis::Y),
        "x" | "left" | "right" | "w" | "width" | "cols" => return Some(Axis::X),
        _ => {}
    }
    // ay, wy, ah, wh / ax, wx, aw, ww: one letter of whose, one of what
    if base.len() == 2 && base.chars().all(|c| c.is_ascii_lowercase()) {
        return match base.as_bytes()[1] {
            b'y' | b'h' => Some(Axis::Y),
            b'x' | b'w' => Some(Axis::X),
            _ => None,
        };
    }
    None
}

/// The axes of the coordinate words in `text`, and whether a core word
/// (x, y, top, bottom, left, right) is among them.
fn axes(text: &str) -> (bool, bool, bool) {
    let (mut x, mut y, mut core) = (false, false, false);
    for w in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if w.is_empty() {
            continue;
        }
        let base = w.rsplit('_').next().unwrap_or(w).to_ascii_lowercase();
        match axis_of(w) {
            Some(Axis::X) => x = true,
            Some(Axis::Y) => y = true,
            None => continue,
        }
        if matches!(
            base.as_str(),
            "x" | "y" | "top" | "bottom" | "left" | "right"
        ) {
            core = true;
        }
    }
    (x, y, core)
}

fn one_axis(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let code = line(src, l);
    let t = code.trim_start();
    if !(t.starts_with("if ")
        || t.starts_with("} else if ")
        || t.starts_with("&&")
        || t.starts_with("||")
        || t.starts_with("return ")
        || t.contains(".filter("))
    {
        return None;
    }
    let cond = code.split('{').next().unwrap_or(code);
    if !CMP.is_match(cond) {
        return None;
    }
    // closure parameters (`|x| x.abs()`) are no coordinates
    let cond = &strip_closure_params(cond);
    let (x, y, core) = axes(cond);
    if x == y || !core {
        return None;
    }
    let (one, other) = if y {
        ("vertical", "x/left/right")
    } else {
        ("horizontal", "y/top/bottom")
    };
    // the function must deal in rectangles: the other axis is known here
    let fcode = span_code(src, f);
    let (fx, fy) = core_axes(&fcode);
    if !(fx && fy) {
        return None;
    }
    // a containment test (both sides on one line) with no word of the other axis
    let n_cmp = CMP.find_iter(cond).count();
    let containment = n_cmp >= 2 && (cond.contains("&&") || cond.contains("||"));
    // or a block whose every comparison is on the same axis
    let blk = block_around(src, l).unwrap_or(f);
    let other_in_block = span_code(src, blk).lines().any(|t| {
        let c = t.split('{').next().unwrap_or(t);
        CMP.is_match(c) && {
            let (bx, by) = core_axes(&strip_closure_params(c));
            if y {
                bx
            } else {
                by
            }
        }
    });
    // a containment test answered by the other axis close by is whole
    let other_near = (l.saturating_sub(3)..=(l + 3).min(f.1)).any(|k| {
        let t = line(src, k);
        let c = t.split('{').next().unwrap_or(t);
        CMP.is_match(c) && {
            let (bx, by) = core_axes(&strip_closure_params(c));
            if y {
                bx
            } else {
                by
            }
        }
    });
    // the same area held on the other axis elsewhere in the function (its
    // own block `if let Some((left, right)) = port_x`): both are checked
    let twins: Vec<String> = cond
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter_map(counterpart)
        .collect();
    let twin_checked = !twins.is_empty()
        && fcode.lines().any(|t| {
            let c = t.split('{').next().unwrap_or(t);
            CMP.is_match(c)
                && c.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .any(|w| twins.iter().any(|x| x == w))
        });
    if twin_checked {
        return None;
    }
    if (containment && !other_near) || !other_in_block {
        return Some(format!(
            "a rectangle held to its area on the {one} axis only: one off to the side on {other} still passes; compare both axes"
        ));
    }
    None
}

/// The expression a method call at `(l, col)` applies to: back over the
/// chain (lines that begin with `.`, calls with their arguments) up to the
/// `=`, `,`, `;`, `|`, or the open bracket that holds it.
fn receiver(src: &Source, l: usize, col: usize, f: (usize, usize)) -> String {
    let mut text: Vec<char> = Vec::new();
    for k in f.0..l {
        text.extend(line(src, k).chars());
        text.push('\n');
    }
    text.extend(line(src, l).chars().take(col));
    let mut depth = 0i32;
    let mut i = text.len();
    while i > 0 {
        let c = text[i - 1];
        match c {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            ';' | ',' | '|' if depth == 0 => break,
            '=' if depth == 0 => {
                let prev = if i >= 2 { text[i - 2] } else { ' ' };
                let next = text.get(i).copied().unwrap_or(' ');
                if !matches!(prev, '=' | '!' | '<' | '>') && next != '=' && next != '>' {
                    break;
                }
            }
            _ => {}
        }
        i -= 1;
    }
    text[i..].iter().collect()
}

/// Whether `text` names each axis by a core word (x, left, right / y, top,
/// bottom, also as a suffix: `port_x`), not by a lone `w` or `h`.
fn core_axes(text: &str) -> (bool, bool) {
    let (mut x, mut y) = (false, false);
    for w in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        let base = w.rsplit('_').next().unwrap_or(w).to_ascii_lowercase();
        match base.as_str() {
            "x" | "left" | "right" => x = true,
            "y" | "top" | "bottom" => y = true,
            _ => {}
        }
    }
    (x, y)
}

/// Whether the line above `l` is a comment: a decision said in words.
fn noted_above(src: &Source, l: usize) -> bool {
    l > 0 && src.lx.raw[l - 1].trim_start().starts_with("//")
}

/// Whether `text` reads a log (`log`, `…_log`, `log_path`): a log is read
/// to be shown, and a missing one shows as nothing.
fn log_read(text: &str) -> bool {
    static LOG: LazyLock<Regex> =
        LazyLock::new(|| re(r"\bread\w*\(\s*&?(?:\w+\.)*\w*log\w*\s*[),]"));
    LOG.is_match(text)
}

/// `cond` with the parameters of its closures blanked: `|x| x.abs() >= 2`
/// holds no coordinate `x`.
fn strip_closure_params(cond: &str) -> String {
    static PARAMS: LazyLock<Regex> = LazyLock::new(|| re(r"\|([\w\s,&():]*)\|"));
    let mut out = cond.to_string();
    for c in PARAMS.captures_iter(cond) {
        for p in c[1].split(|ch: char| !(ch.is_alphanumeric() || ch == '_')) {
            if p.is_empty() {
                continue;
            }
            if let Ok(r) = Regex::new(&format!(r"\b{}\b", regex::escape(p))) {
                out = r.replace_all(&out, "_").into_owned();
            }
        }
    }
    out
}

/// Whether line `l` is in a loop that tries again (it sleeps or watches the
/// clock): a failed look there is retried, not lost.
fn retried(src: &Source, l: usize, f: (usize, usize)) -> bool {
    src.loops
        .iter()
        .filter(|(a, b)| *a >= f.0 && *a < l && l <= *b)
        .any(|&s| {
            let body = span_code(src, s);
            body.contains("sleep(") || body.contains(".elapsed()")
        })
}

/// The same seen from the cut: line `l` truncates (drains, retains) a list
/// that a loop earlier in the function filled while starting a process per
/// item.
fn cut_after_processes(
    src: &Source,
    l: usize,
    f: (usize, usize),
    wrappers: &BTreeSet<String>,
) -> Option<String> {
    static CUT_AT: LazyLock<Regex> =
        LazyLock::new(|| re(r"([\w.]+)\s*\.\s*(?:truncate|drain|retain)\("));
    let v = CUT_AT.captures(line(src, l))?[1].to_string();
    let push = Regex::new(&format!(r"\b{}\s*\.\s*push\(", regex::escape(&v))).ok()?;
    let lp = src
        .loops
        .iter()
        .filter(|(a, b)| *a >= f.0 && *b < l)
        .find(|&&s| push.is_match(&span_code(src, s)))?;
    let body = span_code(src, (lp.0 + 1, lp.1));
    let starts = if body.contains("Command::new(") {
        Some("Command::new".to_string())
    } else {
        calls_any(&body, wrappers)
    }?;
    Some(format!(
        "`{v}` is cut here, after the loop above started a process (`{starts}`) for every item of it: run the process for the items that stay, after the cut"
    ))
}

/// The word for the same edge of an area on the other axis: `top` →
/// `left`, `bottom` → `right`, `ay` → `ax`, `port_y` → `port_x`. The
/// element's own `x`/`y` and sizes have none.
fn counterpart(w: &str) -> Option<String> {
    let swap = |b: &str| -> Option<&'static str> {
        Some(match b {
            "top" => "left",
            "bottom" => "right",
            "left" => "top",
            "right" => "bottom",
            _ => return None,
        })
    };
    if let Some(s) = swap(w) {
        return Some(s.to_string());
    }
    if let Some((head, tail)) = w.rsplit_once('_') {
        if let Some(s) = swap(tail) {
            return Some(format!("{head}_{s}"));
        }
        return match tail {
            "y" => Some(format!("{head}_x")),
            "x" => Some(format!("{head}_y")),
            _ => None,
        };
    }
    let b = w.as_bytes();
    if b.len() == 2 && b[0].is_ascii_lowercase() {
        return match b[1] {
            b'y' => Some(format!("{}x", b[0] as char)),
            b'x' => Some(format!("{}y", b[0] as char)),
            _ => None,
        };
    }
    None
}
