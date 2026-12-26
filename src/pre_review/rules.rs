//! The rules of `pre-review`: each looks at one added line of a Rust file,
//! with the file around it (its function, its loop, its neighbours), and
//! names a kind of mistake Codex found in our pull requests before.

use super::lex::{fn_spans, lex, loop_spans, test_spans, Lexed};
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

/// A kind of mistake: its name (used in `allow` comments), what it is, and
/// where Codex found one in our pull requests.
pub struct Kind {
    pub id: &'static str,
    pub what: &'static str,
    pub example: &'static str,
}

/// Every kind the rules know, in the order of docs/pre-review.md.
pub const KINDS: &[Kind] = &[
    Kind { id: "first-page", what: "only the first page of a list is read (a page size, --limit, first:/last: N, a capped page loop) and nothing tells the list was cut", example: "#58 src/land.rs «Search beyond the first 30 merged PRs»; #37 upstream_status.rs; #44 land.rs; #59 inbox.rs" },
    Kind { id: "incomplete-as-complete", what: "a cut or partial result is known but the verdict says complete", example: "#49 src/upstream_dupes.rs «Treat truncated search results as incomplete»" },
    Kind { id: "unknown-as-zero", what: "an unknown value becomes 0 and then passes for a measured 0", example: "#39 src/agents.rs «Avoid treating an unknown base as zero»; #47 machine_health.rs" },
    Kind { id: "swallowed-error", what: "the error of a write is thrown away (let _ = / .ok())", example: "#52 src/load_watch.rs «Surface log write failures»" },
    Kind { id: "stale-state", what: "state that outlives what it describes: an «inside a region» flag set while reading lines and never cleared, a «completed» verdict taken without checking it is for the current commit", example: "#59 src/merge_sanity.rs «Reset conflict-marker state at the closing marker»; #58 src/land/review.rs «Require the Codex state to match the current head»" },
    Kind { id: "look-alike", what: "two things are taken for one because they look alike (headline/date instead of identity, whitespace-blind patch-id, case of header names, integers through f64)", example: "#58 src/land.rs «Verify commit identity…», «Use whitespace-preserving identity…»; #40 jar_info.rs; #36 j2me_parity.rs" },
    Kind { id: "relative-cwd", what: "a relative path is handed to a program that runs in another directory", example: "#36 src/j2me_parity.rs, #51 src/j2me_twins.rs «Resolve … paths before changing cwd»" },
    Kind { id: "path-by-slash", what: "a path is told from a name by a '/' in it: a bare file name or ./relative path is missed", example: "#40 src/jar_info.rs «Treat a bare filename as a direct path»; #38 upstream_main.rs" },
    Kind { id: "name-collision", what: "a file name or stem becomes a key or an output path: two inputs with the same name overwrite each other", example: "#34 src/j2me_suite.rs «Give same-named jars distinct result keys»; #55 j2me_twins.rs" },
    Kind { id: "non-atomic-replace", what: "an existing file is written over in place (copy/write/install straight to its path), not through a temporary file and rename", example: "#60 src/tools_refresh.rs «Restore the destination when its install fails»" },
    Kind { id: "env-vs-config", what: "a variable is removed from a child's environment, but the same setting can come from a config file", example: "#60 src/path_robust.rs «Override Cargo's configured target directory» (CARGO_TARGET_DIR / [build] target-dir)" },
    Kind { id: "overwrite-key", what: "insert into a map in a loop, the old value thrown away: two different things with the same key, the later wins silently", example: "#60 src/path_robust.rs «Keep the workspace package in each test key»" },
    Kind { id: "shell-quote", what: "a value goes into a generated shell script by format! in hand-made '…' quotes or none at all", example: "path-robust on main: fake scripts in j2me_parity, land, notifications, upstream_status, weblate_watch tests; vm_stand.rs has shell_quote" },
    Kind { id: "guessed-parse", what: "another program's output is cut by a guess (a marker prefix, the last ' (') where the content can hold the same", example: "#58 src/land/resolve.rs «Match the actual conflict delimiter»; #60 path_robust.rs test-line parsing" },
    Kind { id: "exec-busy", what: "a test writes a script, makes it executable and runs it at once with no retry on ETXTBSY: a parallel test that forks while the file is open for writing keeps a write descriptor until its child execs, and exec answers «Text file busy»", example: "Rexon rexon-core/src/conky_procs.rs failed_start_tells_the_reason_from_log (fell in a full test-core under load); right: tests/sudo_shim.rs spawn_retry_busy" },
];

pub fn kind(id: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.id == id)
}

/// One finding: an added line that looks like a known kind of mistake.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    /// 1-based.
    pub line: usize,
    pub kind: &'static str,
    pub why: String,
    pub example: &'static str,
    pub text: String,
}

/// A file with what the rules need to know around a line.
pub struct Source {
    pub path: String,
    pub lx: Lexed,
    pub fns: Vec<(usize, usize)>,
    pub loops: Vec<(usize, usize)>,
    pub tests: Vec<(usize, usize)>,
    pub test_file: bool,
}

impl Source {
    pub fn new(path: &str, text: &str) -> Source {
        let lx = lex(text);
        Source {
            path: path.to_string(),
            fns: fn_spans(&lx.code),
            loops: loop_spans(&lx.code),
            tests: test_spans(&lx.code),
            test_file: path.starts_with("tests/")
                || path.contains("/tests/")
                || path.ends_with("/tests.rs"),
            lx,
        }
    }

    /// The innermost function around 0-based line `l`, if there is one.
    pub fn fn_span(&self, l: usize) -> Option<(usize, usize)> {
        self.fns
            .iter()
            .filter(|(a, b)| *a <= l && l <= *b)
            .min_by_key(|(a, b)| b - a)
            .copied()
    }

    /// The innermost function around 0-based line `l`, or the whole file.
    pub fn fn_of(&self, l: usize) -> (usize, usize) {
        self.fn_span(l)
            .unwrap_or((0, self.lx.raw.len().saturating_sub(1)))
    }

    pub fn in_test(&self, l: usize) -> bool {
        self.test_file || self.tests.iter().any(|(a, b)| *a <= l && l <= *b)
    }

    fn in_loop(&self, l: usize) -> bool {
        let f = self.fn_of(l);
        self.loops
            .iter()
            .any(|(a, b)| *a < l && l <= *b && *a >= f.0)
    }

    fn join(v: &[String], (a, b): (usize, usize)) -> String {
        v.get(a..=b.min(v.len().saturating_sub(1)))
            .map(|s| s.join("\n"))
            .unwrap_or_default()
    }

    /// Code and strings of a span, comments blanked.
    fn clean(&self, s: (usize, usize)) -> String {
        Self::join(&self.lx.clean, s)
    }

    fn code(&self, s: (usize, usize)) -> String {
        Self::join(&self.lx.code, s)
    }

    fn near(&self, l: usize, n: usize) -> (usize, usize) {
        (l.saturating_sub(n), l + n)
    }
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

macro_rules! pat {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($p));
    };
}

pat!(PER_PAGE, r"per_page\s*=");
pat!(GQL_N, r"\b(first|last)\s*:\s*(\d+)");
pat!(LIMIT_FLAG, r"(^|\s)--limit(\s|=|$)");
pat!(PAGE_LOOP, r"\bfor\s+_?\w*page\w*\s+in\b");
pat!(
    PAGED,
    r"api_pages|paginate|hasNextPage|pageInfo|endCursor|truncat|[Ii]ncomplete|INCOMPLETE|more than|is_full|\.len\(\)\s*>="
);
pat!(
    CUT_SAID,
    r"truncat|[Ii]ncomplete|INCOMPLETE|more than|Cut\b"
);
pat!(
    ZERO_LET,
    r"let\s+(?:mut\s+)?(\w+)\s*(?::[^=]+)?=\s*[^;]*\.unwrap_or\(\s*0(?:\.0)?\s*\)\s*;"
);
pat!(
    CUT_VAR,
    r"let\s+(?:mut\s+)?(\w*(?:truncat|partial|capped|incomplete|cut)\w*)\b"
);
pat!(COMPLETE, r"::Complete\b|\bcomplete\s*[:=]\s*true");
pat!(
    SWALLOW_LET,
    r"let\s+_\s*=\s*(?:writeln!|write!|[\w:.()&\[\]]*\b(?:write_all|write|flush|sync_all|rename|copy|set_permissions|hard_link)\s*\()"
);
pat!(
    SWALLOW_OK,
    r"(?:\b(?:writeln|write)!\(|\.(?:write_all|flush|sync_all)\(|fs::(?:write|rename|copy)\()[^;]*\)\.ok\(\)\s*;"
);
pat!(TO_STD, r"stderr\(\)|stdout\(\)|eprint");
pat!(
    REGION_FLAG,
    r"let\s+mut\s+(open|opened|inside|within|active|in_\w+|\w+_open)\s*(?::\s*bool\s*)?=\s*false"
);
pat!(
    SAME_META,
    r"\.(headline|subject|title|authored|author_date|authoredDate|date)\s*==\s*[\w.]*\.(headline|subject|title|authored|author_date|authoredDate|date)\b"
);
pat!(HEADERISH, r"^[A-Z][A-Za-z0-9]*(-[A-Z][A-Za-z0-9]*)+$");
pat!(F64_PARSE, r"parse::<f64>\(\)|f64::NAN");
pat!(TOLERANCE, r"toleran");
pat!(
    CWD_CHANGE,
    r"\.current_dir\(|\bcwd\b|run_split\(|\.run\([^;]*Some\("
);
pat!(ABSOLUTE, r"canonicalize|absolute");
pat!(
    PATH_TO_STR,
    r"to_string_lossy\(\)|\.display\(\)|\.to_str\(\)"
);
pat!(
    SLASH_TEST,
    r#"\.(contains|starts_with)\(\s*(?:'/'|"/"|"~/")\s*\)"#
);
pat!(PATHISH_NEAR, r"is_file|is_dir|exists\(|Path::new|file://");
pat!(
    STEM_LET,
    r"let\s+(?:mut\s+)?(\w+)\s*=\s*[^;]*(?:file_stem\(\)|file_name\(\)|\bstem_of\()"
);
pat!(
    REPLACE_CALL,
    r"\b(?:fs::copy|fs::write|File::create|install)\s*\(([^;]*)"
);
pat!(DESTISH, r"\b(dest|target|installed|dst)\w*\b");
pat!(TEMPISH, r"rename\(|tmp|temp|\.part\b|persist");
pat!(ENV_REMOVE, r#"env_remove\(\s*"(\w+)"\s*\)"#);
pat!(INSERT_STMT, r"^\s*(\w+)\.insert\(.*\)\s*;\s*$");
pat!(
    MAP_ALIAS,
    r"type\s+(\w+)\s*=\s*(?:std::collections::)?(?:HashMap|BTreeMap)\b"
);
pat!(
    FMT_OPEN,
    r"\b(?:format|write|writeln|print|println)!\(\s*(?:[\w.&()\[\]]+\s*,\s*)?$"
);
pat!(
    SHELLISH,
    r"#!/bin/\w*sh|(?:^|[\n;|&]\s*|\)\s+)(?:cd|exec|echo|mkdir|cp|mv|rm|cat|printf|exit|test|chmod|touch|sh|bash)\s|\$\(|\$\{|\$[0-9@*]"
);
pat!(PLACEHOLDER, r"\{(\w*)(?::[^}]*)?\}");
pat!(
    PATHY_NAME,
    r"dir|path|home|file|out|bin|log|tmp|root|exe|prog|script|work|dest|src"
);
pat!(
    MARKER_PREFIX,
    r#"\.(?:starts_with|strip_prefix)\(\s*"(?:<{7}|={7}|>{7}|\|{7})"\s*\)"#
);
pat!(
    LAST_PAREN,
    r#"\.(?:rfind|rsplit_once|split_once|find)\(\s*(?:" \("|'\('|"\(")"#
);
pat!(
    OUTPUT_TEXT,
    r"\b(log|out|stdout|stderr|output|text)\b[^;]*\.lines\(\)|\.lines\(\)"
);
pat!(OWN_CLI, r"=>|eprintln!|println!|usage|USAGE|Usage");
pat!(
    INTO_ARGS,
    r"\binsert\(|\bpush\(|\.args?\(|\bargv\b|vec!\[|format!\(\s*.-"
);
pat!(MESSAGE, r"eprintln!|println!|map_err|Err\(|\{e\}|\{err\}");
pat!(
    API_LIST,
    r"(?:^|/)(?:comments|check-runs|statuses|status|commits|files|reviews|events|timeline|labels|notifications|requested_reviewers)(?:$|[?\s])|/(?:pulls|issues)(?:$|[?\s])|^search/"
);
pat!(
    VERDICT_DONE,
    r#"Some\(\s*"(?:completed|success)"\s*\)\s*=>|==\s*"completed""#
);
pat!(COMMIT_READ, r"commit_sha|commit_id|head_sha|\bsha\b");
pat!(
    HEAD_CMP,
    r"==\s*\w*head|head\w*\s*==|!=\s*\w*head|head\w*\s*!="
);
pat!(
    STR_BUF,
    r"String::new\(\)|String::from\(|\.to_string\(\)|String::with_capacity|:\s*&mut\s+String|format!\("
);

/// The findings for 0-based line `l` of `src` (an added line).
pub fn check_line(src: &Source, l: usize) -> Vec<Finding> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let code = src.lx.code.get(l).map(String::as_str).unwrap_or("");
    let strs = src.lx.strs.get(l).map(String::as_str).unwrap_or("");
    let cl = src.lx.clean.get(l).map(String::as_str).unwrap_or("");
    let in_test = src.in_test(l);
    let f = src.fn_of(l);
    let fclean = src.clean(f);
    let fcode = src.code(f);

    // kind 11 looks into tests too: their fake scripts broke on odd paths
    out.extend(shell_quote(src, l));
    if in_test {
        out.extend(exec_busy(src, l));
        return finish(src, l, out);
    }

    // first-page
    if PER_PAGE.is_match(strs) && !PAGED.is_match(&fclean) {
        out.push(("first-page", "a page size in the request, but the function neither reads further pages nor tells the list may be cut".into()));
    }
    if let Some(c) = GQL_N.captures(strs) {
        let n: u64 = c[2].parse().unwrap_or(0);
        let q = src.clean(src.near(l, 3));
        if n > 1 && !q.contains("pageInfo") && !q.contains("hasNextPage") {
            out.push(("first-page", format!("GraphQL `{}: {n}` without pageInfo/hasNextPage, and totalCount is not compared: what is past {n} is silently missing", &c[1])));
        }
    }
    if LIMIT_FLAG.is_match(strs) && !OWN_CLI.is_match(code) && !PAGED.is_match(&fclean) {
        out.push(("first-page", "`--limit` caps the list, and nothing checks whether it was full (fail closed or read on)".into()));
    }
    if PAGE_LOOP.is_match(code) && !CUT_SAID.is_match(&fclean) {
        out.push(("first-page", "a capped page loop: after the last allowed page the result is taken as whole; say it was cut".into()));
    }
    if API_LIST.is_match(strs) && !PER_PAGE.is_match(strs) && one_call(src, l) {
        out.push(("first-page", "a GitHub list endpoint read with one call: it answers one page (30 by default); read it page by page (api_pages)".into()));
    }

    // stale-verdict: a finished review/check taken without asking for which commit
    if VERDICT_DONE.is_match(cl) && COMMIT_READ.is_match(&fclean) && !HEAD_CMP.is_match(&fclean) {
        out.push(("stale-state", "a «completed» verdict accepted without comparing its commit with the current head: it may be about an older commit".into()));
    }

    // incomplete-as-complete
    if COMPLETE.is_match(code) {
        let vars: Vec<String> = CUT_VAR
            .captures_iter(&fcode)
            .map(|c| c[1].to_string())
            .collect();
        let before = src.code((l.saturating_sub(8).max(f.0), l));
        for v in vars {
            if !Regex::new(&format!(r"\b{}\b", regex::escape(&v)))
                .map(|r| r.is_match(&before))
                .unwrap_or(true)
            {
                out.push((
                    "incomplete-as-complete",
                    format!(
                        "`{v}` is known in this function but not weighed before this «complete»"
                    ),
                ));
                break;
            }
        }
    }

    // unknown-as-zero
    if let Some(c) = ZERO_LET.captures(code) {
        let name = regex::escape(&c[1]);
        let rest = src.code((l + 1, f.1));
        let cmp = Regex::new(&format!(
            r"\b{name}\s*(==|!=|>|<=)\s*0\b|\b0\s*(==|!=|<|>=)\s*{name}\b"
        ));
        if cmp.map(|r| r.is_match(&rest)).unwrap_or(false) {
            out.push(("unknown-as-zero", format!("`{}` is 0 when unknown and then compared as if measured; keep the Option (or a «?» state)", &c[1])));
        }
    }

    // swallowed-error
    if (SWALLOW_LET.is_match(code) || SWALLOW_OK.is_match(code))
        && !TO_STD.is_match(code)
        && !to_string_buf(src, f, l)
    {
        out.push(("swallowed-error", "the error of a write is thrown away: report it (a full disk leaves a short file and a quiet run)".into()));
    }

    // stale-flag
    if fcode.contains(".lines()") {
        for c in REGION_FLAG.captures_iter(&fcode) {
            let name = &c[1];
            let set = Regex::new(&format!(r"\b{}\s*=\s*true\b", regex::escape(name)));
            let unset = Regex::new(&format!(r"\b{}\s*=\s*false\b", regex::escape(name)));
            if let (Ok(set), Ok(unset)) = (set, unset) {
                if set.is_match(code) && unset.find_iter(&fcode).count() < 2 {
                    out.push(("stale-state", format!("`{name}` is set and never cleared: after the region closes every later line still counts as inside")));
                }
            }
        }
    }

    // look-alike
    if SAME_META.is_match(code) {
        out.push(("look-alike", "identity by headline/date: two different commits can share them; compare the oid or the patch".into()));
    }
    let lit_is = |at: usize, t: &str| src.lx.lits.iter().any(|x| x.line == at && x.text == t);
    // pre-review: allow look-alike — these are the words the rule looks for
    if lit_is(l, "--stable") && (l.saturating_sub(5)..=l + 5).any(|k| lit_is(k, "patch-id")) {
        out.push(("look-alike", "`patch-id --stable` ignores whitespace: two different patches can match; `--verbatim` keeps it".into()));
    }
    for lit in src.lx.lits.iter().filter(|x| x.line == l) {
        if HEADERISH.is_match(&lit.text) {
            let around = src.clean(src.near(l, 2));
            if around.contains(".get(")
                && !around.contains("eq_ignore_ascii_case")
                && !around.contains("to_ascii_lowercase")
            {
                out.push(("look-alike", format!("`{}` looked up by its exact case: header/manifest names are case-insensitive", lit.text)));
                break;
            }
        }
    }
    if F64_PARSE.is_match(code) && TOLERANCE.is_match(&src.clean((0, src.lx.raw.len()))) {
        out.push(("look-alike", "numbers compared through f64: integers above 2^53 become equal; compare integers as integers".into()));
    }

    // relative-cwd
    if PATH_TO_STR.is_match(code)
        && INTO_ARGS.is_match(cl)
        && !MESSAGE.is_match(cl)
        && CWD_CHANGE.is_match(&fcode)
        && !ABSOLUTE.is_match(&fclean)
    {
        out.push(("relative-cwd", "a path becomes an argument of a program started in another directory: make it absolute first".into()));
    }

    // path-by-slash
    if SLASH_TEST.is_match(cl)
        && (code.contains("if ") || code.contains("&&") || code.contains("||"))
        && PATHISH_NEAR.is_match(&src.clean(src.near(l, 2)))
    {
        out.push((
            "path-by-slash",
            "a path told by its '/': `foo.jar` or `./dir` is a path too; ask the file system"
                .into(),
        ));
    }

    // name-collision
    if let Some(c) = STEM_LET.captures(code) {
        let name = regex::escape(&c[1]);
        let rest = src.code((l + 1, f.1));
        let used = Regex::new(&format!(
            r"\.join\(\s*&?{name}\b|\.insert\(\s*&?{name}\b|\{{{name}\}}"
        ));
        if src.in_loop(l) && used.map(|r| r.is_match(&rest)).unwrap_or(false) {
            out.push((
                "name-collision",
                format!(
                    "`{}` (a file name) keys a result or an output path: `a/x` and `b/x` collide",
                    &c[1]
                ),
            ));
        }
    }

    // non-atomic-replace
    if let Some(c) = REPLACE_CALL.captures(code) {
        if DESTISH.is_match(&c[1]) && !TEMPISH.is_match(&fclean) {
            out.push(("non-atomic-replace", "written straight over the destination: a failure half-way leaves it broken; write a temporary file beside it and rename".into()));
        }
    }

    // env-vs-config
    if let Some(c) = ENV_REMOVE.captures(cl) {
        let v = &c[1];
        if !fclean.contains(&format!(".env(\"{v}\"")) {
            let hint = if v.starts_with("CARGO_") {
                " (Cargo also reads it from .cargo/config.toml)"
            } else {
                ""
            };
            out.push(("env-vs-config", format!("`{v}` removed but not set: a config file can still set the same{hint}; give the value explicitly")));
        }
    }

    // overwrite-key
    if let Some(c) = INSERT_STMT.captures(code) {
        let name = &c[1];
        if src.in_loop(l) && is_map(src, f, name) && composite_key(&fcode, code) {
            let checked = fcode.contains("contains_key(")
                || fcode.contains(&format!("{name}.get("))
                || fcode.contains(&format!("{name}.entry("));
            if !checked {
                out.push(("overwrite-key", format!("`{name}.insert` in a loop drops the old value: two things with the same key, the later wins; check or make the key unique")));
            }
        }
    }

    // guessed-parse
    if MARKER_PREFIX.is_match(cl) {
        out.push(("guessed-parse", "a conflict marker taken by its prefix: content can begin with the same characters; match the whole delimiter".into()));
    }
    if LAST_PAREN.is_match(cl) && OUTPUT_TEXT.is_match(&fcode) {
        out.push(("guessed-parse", "another program's line cut at a guessed ' (': the content may hold one too; parse the format it promises".into()));
    }

    finish(src, l, out)
}

fn is_map(src: &Source, f: (usize, usize), name: &str) -> bool {
    let decl = Regex::new(&format!(r"let\s+mut\s+{}\b[^;]*", regex::escape(name)));
    let Ok(decl) = decl else { return false };
    let fcode = src.clean(f);
    let whole = src.clean((0, src.lx.raw.len()));
    let aliases: Vec<String> = MAP_ALIAS
        .captures_iter(&whole)
        .map(|c| c[1].to_string())
        .collect();
    let found = decl.find_iter(&fcode).any(|m| {
        let d = m.as_str();
        d.contains("Map") || aliases.iter().any(|a| d.contains(a.as_str()))
    });
    found
}

pat!(EXEC_MODE, r"\b0o[0-7]?[1357][0-7]{2}\b");
pat!(
    BUSY_HANDLED,
    r"ExecutableFileBusy|ETXTBSY|Text file busy|\w*_busy\s*\("
);
pat!(
    NOT_A_RUN,
    r"\bfs::|set_permissions|remove_file|remove_dir|read_to_string|metadata\(|exists\(|\.join\(|File::|Path::new|PathBuf|^\s*(?:assert\w*|println|eprintln|panic|format|write|writeln)!\("
);

/// `exec-busy`: on the `set_permissions(E, …0o7xx…)` line of a test, the
/// file `E` written in the same function before it (`fs::write(E, …)`,
/// `File::create(E)`) and run after it — `Command::new(E)`; a script (`#!`
/// in the write) handed to a call that is no file operation; a script in
/// `B.join(…)` with `B` put into PATH — or a script written by a helper
/// (a closure, or a function that is not a test) for its callers to run;
/// with nothing in the file that waits out ETXTBSY.
fn exec_busy(src: &Source, l: usize) -> Vec<(&'static str, String)> {
    let cl = src.lx.clean.get(l).map(String::as_str).unwrap_or("");
    let Some(e) = perms_target(src, l) else {
        return Vec::new();
    };
    if !EXEC_MODE.is_match(&src.clean((l.saturating_sub(3), l + 1))) || cl.is_empty() {
        return Vec::new();
    }
    let whole = src.lx.raw.join("\n");
    if BUSY_HANDLED.is_match(&whole) {
        return Vec::new();
    }
    let f = src.fn_of(l);
    let ee = regex::escape(&e);
    let Ok(written) = Regex::new(&format!(
        r"(?:\bwrite\(\s*&?{ee}\s*,|File::create\(\s*&?{ee}\s*\))"
    )) else {
        return Vec::new();
    };
    // the code before the line, with the strings: a write with `#!` in it
    // (up to its `;`) writes a script
    let before = src.clean((f.0, l.saturating_sub(1).max(f.0)));
    let Some(w) = written.find_iter(&before).last() else {
        return Vec::new();
    };
    let call = &before[w.start()..];
    let script = call[..call.find(';').unwrap_or(call.len())].contains("#!");
    let simple = e.chars().all(|c| c.is_alphanumeric() || c == '_');
    let base: String = e
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let (Ok(word), Ok(command), Ok(arg_line), Ok(base_word)) = (
        Regex::new(&format!(r"\b{ee}\b")),
        Regex::new(&format!(r"Command::new\(\s*&?{ee}")),
        Regex::new(&format!(r"^\s*&?{ee}\b[^;]*,\s*$")),
        Regex::new(&format!(r"\b{}\b", regex::escape(&base))),
    ) else {
        return Vec::new();
    };
    let run = ((l + 1)..=f.1).find(|&k| {
        let code = src.lx.code.get(k).map(String::as_str).unwrap_or("");
        let clean = src.lx.clean.get(k).map(String::as_str).unwrap_or("");
        if command.is_match(code) {
            return true;
        }
        if !script {
            return false;
        }
        if !simple {
            // a fake tool found through PATH
            return clean.contains("\"PATH\"") && base_word.is_match(code);
        }
        let Some(at) = word.find(code) else {
            return false;
        };
        if NOT_A_RUN.is_match(code) || code.contains(&format!("let {e}")) {
            return false;
        }
        // an argument of a call on this line, or of a call split over lines
        code[..at.start()].contains('(') || arg_line.is_match(code)
    });
    let how = match run {
        Some(k) => format!(
            "is written, made executable and run (line {}) at once",
            k + 1
        ),
        None if script && helper(src, f, l) => {
            "is written as a script and made executable for the callers to run".to_string()
        }
        None => return Vec::new(),
    };
    vec![(
        "exec-busy",
        format!(
            "`{e}` {how}: when a parallel test forks while the file is still open for writing, its child holds a write descriptor until it execs, and the exec fails with «Text file busy» — flaky under load; retry while the error is ErrorKind::ExecutableFileBusy (a few seconds, like spawn_retry_busy in Rexon's tests/sudo_shim.rs), or write the file out of process (install -m 755, like test_support::write_script)"
        ),
    )]
}

/// The first argument of `set_permissions(` on line `l` (or the line after
/// it, when the call is split), `&` dropped: `fake`, `bin.join("conky")`.
fn perms_target(src: &Source, l: usize) -> Option<String> {
    let cl = src.lx.clean.get(l)?;
    let k = cl.find("set_permissions(")? + "set_permissions(".len();
    let mut rest = cl[k..].to_string();
    if rest.trim().is_empty() {
        rest = src.lx.clean.get(l + 1)?.to_string();
    }
    let mut depth = 0i32;
    let mut arg = String::new();
    for c in rest.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth == 0 => break,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => break,
            _ => {}
        }
        arg.push(c);
    }
    let arg = arg.trim().trim_start_matches('&').trim().to_string();
    (!arg.is_empty() && arg.starts_with(|c: char| c.is_alphabetic() || c == '_')).then_some(arg)
}

/// Whether line `l` is in a helper that makes files for others: a closure,
/// or a function with no test attribute above it.
fn helper(src: &Source, f: (usize, usize), l: usize) -> bool {
    static CLOSURE: LazyLock<Regex> = LazyLock::new(|| re(r"\|[^|]*\|\s*(?:->\s*[^{]+)?\{\s*$"));
    if src.fn_span(l).is_none() {
        return false;
    }
    let closure = ((f.0 + 1)..l).any(|k| src.lx.code.get(k).is_some_and(|c| CLOSURE.is_match(c)));
    let test_fn = (f.0.saturating_sub(3)..f.0).any(|k| {
        src.lx
            .code
            .get(k)
            .is_some_and(|c| c.contains("#[test]") || c.contains("::test]"))
    });
    closure || !test_fn
}

fn shell_quote(src: &Source, l: usize) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    // Every literal that line `l` is part of: a multi-line shell template
    // gets an added line in its middle too. The literal is judged as a whole
    // (opened by format!, a shell script), its placeholders on line `l` only.
    for lit in src.lx.lits.iter() {
        let last = lit.line + lit.text.matches('\n').count();
        if !(lit.line..=last).contains(&l) {
            continue;
        }
        let first = lit.line;
        let code = &src.lx.code[first];
        let before: String = code.chars().take(lit.col).collect();
        let before = if before.trim().is_empty() && first > 0 {
            src.lx.code[first - 1].clone()
        } else {
            before
        };
        let b = before.trim_end().trim_end_matches(['r', '#']);
        let text = unescape(&lit.text);
        if !FMT_OPEN.is_match(b) || !SHELLISH.is_match(&text) {
            continue;
        }
        let call = src.clean((first.saturating_sub(3), last + 3));
        if call.contains("shell_quote")
            || call.contains("sh_quote")
            || call.contains("replace('\\''")
        {
            continue;
        }
        let own = lit.text.split('\n').nth(l - first).unwrap_or("");
        let own = unescape(own.strip_suffix('\\').unwrap_or(own));
        let t = &own;
        for m in PLACEHOLDER.captures_iter(t) {
            let all = m.get(0).map(|x| (x.start(), x.end())).unwrap_or((0, 0));
            let name = &m[1];
            if name.chars().all(|c| c.is_ascii_digit()) && !name.is_empty() {
                continue;
            }
            let pre = t[..all.0].chars().last();
            let post = t[all.1..].chars().next();
            if pre == Some('\'') && post == Some('\'') {
                out.push(("shell-quote", format!("`'{{{name}}}'` quoted by hand: a ' in the value breaks out; use shell_quote")));
                break;
            }
            let quoted = matches!(pre, Some('"') | Some('\'') | Some('='));
            let pathy = if name.is_empty() {
                call.contains(".display()")
            } else {
                PATHY_NAME.is_match(&name.to_lowercase())
            };
            if !quoted && pathy {
                out.push(("shell-quote", format!("`{{{name}}}` put into a shell script without quotes: a space in the path splits it; use shell_quote")));
                break;
            }
        }
    }
    out
}

/// Kinds silenced on line `l` by `// pre-review: allow KIND[, KIND] — reason`
/// on the line itself or in the comment lines right above it, and whether
/// an allow without a reason was met.
pub fn allowed(raw: &[String], l: usize) -> (Vec<String>, bool) {
    let mut kinds = Vec::new();
    let mut bare = false;
    let mut look = |s: &str| {
        if let Some(i) = s.find("pre-review: allow") {
            let rest = &s[i + "pre-review: allow".len()..];
            let cut = ["—", " -- ", " - ", ":"]
                .iter()
                .filter_map(|sep| rest.find(sep).map(|k| (k, sep.len())))
                .min();
            let (ks, reason) = match cut {
                Some((k, n)) => (&rest[..k], &rest[k + n..]),
                None => (rest, ""),
            };
            let ks: Vec<String> = ks
                .split([',', ' '])
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_string)
                .collect();
            if reason.trim().is_empty() {
                bare = true;
            } else {
                kinds.extend(ks);
            }
        }
    };
    if let Some(s) = raw.get(l) {
        look(s);
    }
    let mut k = l;
    while k > 0 {
        k -= 1;
        let t = raw[k].trim_start();
        if !t.starts_with("//") {
            break;
        }
        look(t);
    }
    (kinds, bare)
}

fn finish(src: &Source, l: usize, found: Vec<(&'static str, String)>) -> Vec<Finding> {
    let (ok, _) = allowed(&src.lx.raw, l);
    let mut out: Vec<Finding> = Vec::new();
    for (k, why) in found {
        if ok.iter().any(|a| a == k) || out.iter().any(|f| f.kind == k) {
            continue;
        }
        out.push(Finding {
            file: src.path.clone(),
            line: l + 1,
            kind: k,
            why,
            example: kind(k).map(|x| x.example).unwrap_or(""),
            text: src
                .lx
                .raw
                .get(l)
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
        });
    }
    out
}

/// Whether the key of `NAME.insert(KEY, …)` on `line` is pieced together
/// from text (format!, slices, trims, splits): then two different things
/// can end up with the same key.
fn composite_key(fcode: &str, line: &str) -> bool {
    static PIECED: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"format!\(|\[\.\.|\.\.\]|\.trim|split|strip_prefix|strip_suffix|rfind|file_name|file_stem",
        )
    });
    let Some(open) = line.find(".insert(") else {
        return false;
    };
    let args = &line[open + ".insert(".len()..];
    let key = args
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches('&');
    if PIECED.is_match(key) {
        return true;
    }
    if !key.chars().all(|c| c.is_alphanumeric() || c == '_') || key.is_empty() {
        return false;
    }
    let Ok(decl) = Regex::new(&format!(r"let\s+(?:mut\s+)?{}\b[^;]*;", regex::escape(key))) else {
        return false;
    };
    let found = decl.find_iter(fcode).any(|m| PIECED.is_match(m.as_str()));
    found
}

/// Whether a write goes into a String (it cannot fail): `write!(buf, …)`
/// where `buf` is a String of this function.
fn to_string_buf(src: &Source, f: (usize, usize), l: usize) -> bool {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| re(r"write(?:ln)?!\(\s*&?(?:mut\s+)?(\w+)"));
    let next = src.lx.code.get(l + 1).map(String::as_str).unwrap_or("");
    let code = format!("{} {}", src.lx.code[l], next.trim());
    let Some(c) = TARGET.captures(&code) else {
        return false;
    };
    let name = regex::escape(&c[1]);
    let Ok(decl) = Regex::new(&format!(
        r"\b{name}\s*(?::[^=;]*)?=\s*[^;]*|\b{name}\s*:\s*&mut\s+String|String::new\(\),\s*\|mut\s+{name}\b"
    )) else {
        return false;
    };
    let fcode = src.clean(f);
    let found = decl.find_iter(&fcode).any(|m| STR_BUF.is_match(m.as_str()));
    found
}

/// Whether line `l` calls a single `.api(` (on it or the line before), not
/// a paged read.
fn one_call(src: &Source, l: usize) -> bool {
    let here = src.lx.code.get(l).map(String::as_str).unwrap_or("");
    let before = if l > 0 {
        src.lx.code[l - 1].as_str()
    } else {
        ""
    };
    let before2 = if l > 1 {
        src.lx.code[l - 2].as_str()
    } else {
        ""
    };
    let call = |s: &str| s.contains(".api(") || s.contains(" api(");
    ((call(here) || call(before) || (before.trim().starts_with("format!(") && call(before2)))
        && !here.contains("api_pages"))
        || bound_then_called(src, l)
}

/// Whether the endpoint on line `l` is bound to a variable (`let path =
/// format!(…)`, on it or up to two lines before) that a single `api(` call
/// later in the same function reads.
fn bound_then_called(src: &Source, l: usize) -> bool {
    static LET: LazyLock<Regex> =
        LazyLock::new(|| re(r"\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=]*)?=\s*"));
    let Some(name) = (l.saturating_sub(2)..=l)
        .rev()
        .filter_map(|k| src.lx.code.get(k))
        .find_map(|c| LET.captures(c).map(|m| m[1].to_string()))
    else {
        return false;
    };
    let (_, end) = src.fn_of(l);
    Regex::new(&format!(r"\bapi\(\s*&?{}\b", regex::escape(&name))).is_ok_and(|use_| {
        ((l + 1)..=end).any(|k| src.lx.code.get(k).is_some_and(|c| use_.is_match(c)))
    })
}

/// A string literal's text with its common escapes decoded.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            // a line continuation: the newline and the indent after it go
            Some('\n') => {
                let rest: String = it.clone().collect();
                let skip = rest.len() - rest.trim_start().len();
                for _ in 0..rest[..skip].chars().count() {
                    it.next();
                }
            }
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}
