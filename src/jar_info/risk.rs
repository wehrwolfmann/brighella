//! `jar-info --risk`: what a J2ME program could do to its owner's phone
//! bill or privacy, read from its class files without running anything.
//!
//! Every call of a risky platform API is a *site*: the class and method
//! calling it, the API, and the string constants pushed just before the call
//! (its arguments when they are constants: an SMS number and text, a URL).
//! The categories:
//!
//! * **SMS** — `javax.wireless.messaging` (`MessageConnection.send`,
//!   `newMessage`, `TextMessage.setPayloadText`, `setAddress`, ...),
//!   `Connector.open("sms://…")`, the Siemens and Samsung SMS classes, and
//!   MIDletPascal's `SM.send` (its `smsStartSend`);
//! * **network** — `Connector.open` and its stream variants with any other
//!   address (`http://`, `https://`, `socket://`, `datagram://`, ...), and
//!   MIDletPascal's `H.L` (its `openHttp`);
//! * **calls/links** — `MIDlet.platformRequest` (`tel:` calls a number, a
//!   URL opens the browser) and the Siemens `Call.start`;
//! * **personal data** — `javax.microedition.pim` (contacts, calendar),
//!   `javax.microedition.io.file` and `Connector.open("file://…")`,
//!   `javax.microedition.location`, the Siemens phone book.
//!
//! A call on a class of the jar goes up its supers to the platform class
//! that declares the method (`MyMidlet.platformRequest` is
//! `MIDlet.platformRequest`); a method the jar declares itself is its own.
//! In a MIDletPascal jar the runtime's own classes (`SM`, `H`, `FW`, ...)
//! are marked "runtime": the program's call of `SM.send` is the site that
//! counts, `SM.run`'s `MessageConnection.send` is how the runtime does it.
//!
//! Addresses written in any string constant (`sms://`, `http://`, `tel:`,
//! `+7…`) that no site pushes are listed too, as are manifest attributes
//! that look like an SMS number (`SMS-Number: 1171`): many paid-SMS
//! "unlocks" read their number with `getAppProperty`.
//!
//! A call inside a loop of its method (between a backward jump and its
//! target) is marked: a send in a loop sends again and again. The
//! manifest's `MIDlet-Permissions` are set against what the calls need: a
//! MIDP 2.0 suite that sends SMS without asking for
//! `javax.wireless.messaging.sms.send` says nothing of what it does.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read as _;

use serde::Serialize;

use crate::j2me::{parse_class, ClassInfo, CodeOp};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Category {
    #[serde(rename = "sms")]
    Sms,
    #[serde(rename = "network")]
    Network,
    #[serde(rename = "call")]
    Call,
    #[serde(rename = "personal")]
    Personal,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Sms => "SMS",
            Category::Network => "network",
            Category::Call => "calls/links",
            Category::Personal => "personal data",
        }
    }
}

/// One call of a risky API.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Site {
    pub category: Category,
    /// `Class.method` of the caller.
    pub at: String,
    /// The API called, `MessageConnection.send`, `SM.send (smsStartSend)`.
    pub api: String,
    /// Inside the MIDletPascal runtime or one of its libraries, not the
    /// program: shown, not counted.
    pub runtime: bool,
    /// Constant addresses pushed before the call: numbers, URLs.
    pub addresses: Vec<String>,
    /// When no constant address is pushed: the addresses written in the same
    /// method, which the program completes at run time
    /// (`http://…?name=` + the player's name).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    /// Other constant strings pushed before an SMS call: its text.
    pub texts: Vec<String>,
    /// A call inside a loop of its method (between a backward jump and its
    /// target): it may run many times in a row.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_loop: bool,
    /// The calling method: class, name, descriptor.
    #[serde(skip)]
    key: (String, String, String),
    #[serde(skip)]
    kind: Kind,
}

/// An address in a string constant that no site pushes.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Loose {
    pub address: String,
    /// `Class.method`, or `Class` for a constant outside any method.
    pub at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Risk {
    pub sites: Vec<Site>,
    pub loose: Vec<Loose>,
    /// Manifest attributes that look like an SMS number or a call.
    pub manifest: Vec<String>,
    /// The permissions the manifest asks for (`MIDlet-Permissions` and
    /// `MIDlet-Permissions-Opt`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// The MIDP 2.0 permissions the program's calls need that the manifest
    /// does not ask for: `javax.wireless.messaging.sms.send` of a program
    /// that sends SMS and says nothing about it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub undeclared: Vec<String>,
    /// SMS numbers, as written (without `sms://`).
    pub sms_numbers: Vec<String>,
    /// URLs opened or passed to the browser.
    pub urls: Vec<String>,
    /// Numbers called (without `tel:`).
    pub calls: Vec<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What an API does with the address it gets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Always this category.
    Fixed(Category),
    /// `Connector.open`: the category goes by the address's scheme.
    Open,
    /// `platformRequest`: `tel:` calls, a URL opens the browser.
    Request,
}

/// Risky platform APIs: owner (exact, or a package prefix ending in `.`),
/// method name (`*` = any), what it does, its label.
const APIS: &[(&str, &str, Kind, &str)] = &[
    (
        "javax.wireless.messaging.MessageConnection",
        "send",
        Kind::Fixed(Category::Sms),
        "MessageConnection.send",
    ),
    (
        "javax.wireless.messaging.MessageConnection",
        "newMessage",
        Kind::Fixed(Category::Sms),
        "MessageConnection.newMessage",
    ),
    (
        "javax.wireless.messaging.TextMessage",
        "setPayloadText",
        Kind::Fixed(Category::Sms),
        "TextMessage.setPayloadText",
    ),
    (
        "javax.wireless.messaging.BinaryMessage",
        "setPayloadData",
        Kind::Fixed(Category::Sms),
        "BinaryMessage.setPayloadData",
    ),
    (
        "javax.wireless.messaging.TextMessage",
        "setAddress",
        Kind::Fixed(Category::Sms),
        "TextMessage.setAddress",
    ),
    (
        "javax.wireless.messaging.BinaryMessage",
        "setAddress",
        Kind::Fixed(Category::Sms),
        "BinaryMessage.setAddress",
    ),
    (
        "javax.wireless.messaging.Message",
        "setAddress",
        Kind::Fixed(Category::Sms),
        "Message.setAddress",
    ),
    (
        "javax.wireless.messaging.MultipartMessage",
        "*",
        Kind::Fixed(Category::Sms),
        "MultipartMessage (MMS)",
    ),
    (
        "com.siemens.mp.gsm.SMS",
        "send",
        Kind::Fixed(Category::Sms),
        "Siemens SMS.send",
    ),
    (
        "com.samsung.util.SMS",
        "send",
        Kind::Fixed(Category::Sms),
        "Samsung SMS.send",
    ),
    (
        "javax.microedition.io.Connector",
        "open",
        Kind::Open,
        "Connector.open",
    ),
    (
        "javax.microedition.io.Connector",
        "openInputStream",
        Kind::Open,
        "Connector.openInputStream",
    ),
    (
        "javax.microedition.io.Connector",
        "openDataInputStream",
        Kind::Open,
        "Connector.openDataInputStream",
    ),
    (
        "javax.microedition.io.Connector",
        "openOutputStream",
        Kind::Open,
        "Connector.openOutputStream",
    ),
    (
        "javax.microedition.io.Connector",
        "openDataOutputStream",
        Kind::Open,
        "Connector.openDataOutputStream",
    ),
    (
        "javax.microedition.midlet.MIDlet",
        "platformRequest",
        Kind::Request,
        "MIDlet.platformRequest",
    ),
    (
        "com.siemens.mp.gsm.Call",
        "start",
        Kind::Fixed(Category::Call),
        "Siemens Call.start",
    ),
    (
        "javax.microedition.pim.",
        "*",
        Kind::Fixed(Category::Personal),
        "PIM (contacts, calendar)",
    ),
    (
        "javax.microedition.io.file.",
        "*",
        Kind::Fixed(Category::Personal),
        "FileConnection (files)",
    ),
    (
        "javax.microedition.location.",
        "*",
        Kind::Fixed(Category::Personal),
        "Location",
    ),
    (
        "com.siemens.mp.gsm.PhoneBook",
        "*",
        Kind::Fixed(Category::Personal),
        "Siemens PhoneBook (contacts)",
    ),
];

/// MIDletPascal's runtime calls, matched only in a MIDletPascal jar (their
/// owners are one-letter classes of the default package): owner, name,
/// descriptor, category, label (with the Pascal function's name).
const PASCAL_APIS: &[(&str, &str, &str, Category, &str)] = &[
    (
        "SM",
        "send",
        "(Ljava/lang/String;Ljava/lang/String;)I",
        Category::Sms,
        "SM.send (smsStartSend)",
    ),
    (
        "H",
        "L",
        "(Ljava/lang/String;)I",
        Category::Network,
        "H.L (openHttp)",
    ),
];

/// The classes of MIDletPascal's runtime (the program is `M` and its units).
const PASCAL_RUNTIME: &[&str] = &["FW", "S", "RS", "P", "F", "FS", "H", "SM", "Real"];

/// How far back from a call its constant arguments are looked for, in
/// strings and calls of the method body.
const WINDOW: usize = 12;

const SCHEMES: &[(&str, Category)] = &[
    ("sms://", Category::Sms),
    ("mms://", Category::Sms),
    ("cbs://", Category::Sms),
    ("http://", Category::Network),
    ("https://", Category::Network),
    ("socket://", Category::Network),
    ("datagram://", Category::Network),
    ("ssl://", Category::Network),
    ("btspp://", Category::Network),
    ("btl2cap://", Category::Network),
    ("tel:", Category::Call),
    ("wtai://", Category::Call),
    ("file://", Category::Personal),
];

/// The category of an address by its scheme.
fn scheme_of(s: &str) -> Option<Category> {
    let l = s.trim().to_ascii_lowercase();
    SCHEMES
        .iter()
        .find(|(p, _)| l.starts_with(p))
        .map(|(_, c)| *c)
}

/// A phone number standing alone: `+` and 10–15 digits, 11 digits starting
/// with 7 or 8; with `short`, also a short number of 4–6 digits (only
/// taken next to an SMS or call API, where a bare `1171` is a number).
pub fn is_phone(s: &str, short: bool) -> bool {
    let s = s.trim();
    let (plus, rest) = match s.strip_prefix('+') {
        Some(r) => (true, r),
        None => (false, s),
    };
    if rest.is_empty()
        || !rest
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ' ' | '-' | '(' | ')'))
        || !rest.starts_with(|c: char| c.is_ascii_digit() || c == '(')
    {
        return false;
    }
    let digits: String = rest.chars().filter(char::is_ascii_digit).collect();
    let n = digits.len();
    if plus {
        (10..=15).contains(&n)
    } else {
        (n == 11 && (digits.starts_with('7') || digits.starts_with('8')))
            || (short && (4..=6).contains(&n) && rest == digits)
    }
}

/// The addresses written inside a string: URLs by their schemes at a word
/// start (to the next blank), and the whole string if it is a phone number.
fn addresses_in(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let low = s.to_ascii_lowercase();
    for (p, _) in SCHEMES {
        let mut from = 0;
        while let Some(k) = low[from..].find(p) {
            let at = from + k;
            let starts_word = low[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
            if starts_word {
                let end = s[at..]
                    .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                    .map_or(s.len(), |e| at + e);
                // the punctuation of the sentence around it is not its part
                let url =
                    s[at..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '»']);
                if url.len() > p.len() {
                    v.push(url.to_string());
                }
            }
            from = at + p.len();
        }
    }
    if v.is_empty() && is_phone(s, false) {
        v.push(s.trim().to_string());
    }
    v
}

/// The platform class that declares a method called on `owner`: up the
/// supers of the jar's classes; `None` when a class of the jar declares it.
fn platform_owner<'a>(
    by_name: &BTreeMap<&str, &'a ClassInfo>,
    owner: &'a str,
    name: &str,
    desc: &str,
) -> Option<&'a str> {
    let sig = format!("{name}{desc}");
    let mut o = owner;
    for _ in 0..32 {
        match by_name.get(o) {
            None => return Some(o),
            Some(c) if c.methods.contains(&sig) => return None,
            Some(c) => o = c.super_name.as_deref().unwrap_or("java.lang.Object"),
        }
    }
    None
}

/// The risky API a call is, with its kind and label.
fn api_of(
    by_name: &BTreeMap<&str, &ClassInfo>,
    pascal: bool,
    owner: &str,
    name: &str,
    desc: &str,
) -> Option<(Kind, &'static str)> {
    if pascal {
        if let Some(p) = PASCAL_APIS
            .iter()
            .find(|p| p.0 == owner && p.1 == name && p.2 == desc)
        {
            return Some((Kind::Fixed(p.3), p.4));
        }
    }
    let o = platform_owner(by_name, owner, name, desc)?;
    APIS.iter()
        .find(|(ow, m, _, _)| {
            let owner_ok = if ow.ends_with('.') {
                o.starts_with(ow)
            } else {
                o == *ow
            };
            owner_ok && (*m == "*" || *m == name)
        })
        .map(|(_, _, k, l)| (*k, *l))
}

/// The risk of jar bytes; `pascal` = made with MIDletPascal (its runtime
/// calls are matched, its runtime classes marked).
pub fn analyse(bytes: &[u8], pascal: bool) -> Risk {
    let mut z = match zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
        Ok(z) => z,
        Err(e) => {
            return Risk {
                error: Some(format!("not a readable jar: {e}")),
                summary: "unreadable".into(),
                ..Risk::default()
            }
        }
    };
    let mut classes = Vec::new();
    let mut manifest = String::new();
    for i in 0..z.len() {
        let Ok(mut e) = z.by_index(i) else { continue };
        let name = e.name().to_string();
        let mut buf = Vec::new();
        if e.read_to_end(&mut buf).is_err() {
            continue;
        }
        if name.ends_with(".class") {
            if let Ok(c) = parse_class(&buf) {
                classes.push(c);
            }
        } else if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            manifest = String::from_utf8_lossy(&buf).into_owned();
        }
    }
    let mut r = from_classes(&classes, pascal);
    let m = crate::j2me::parse_manifest(&manifest);
    r.manifest = manifest_hints(&m);
    r.permissions = declared_permissions(&m);
    // MIDP 1.0 has no permissions to ask for, and a jar without a manifest
    // is no MIDlet suite to judge
    let midp1 = m
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("MicroEdition-Profile"))
        .is_some_and(|(_, v)| !v.contains("MIDP-2") && !v.contains("MIDP-3"));
    if !m.is_empty() && !midp1 {
        r.undeclared = needed_permissions(&r)
            .into_iter()
            .filter(|p| !r.permissions.contains(p))
            .collect();
    }
    r.summary = summary(&r);
    r
}

/// The permissions a manifest asks for: `MIDlet-Permissions` and
/// `MIDlet-Permissions-Opt`, comma-separated.
pub fn declared_permissions(m: &BTreeMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (k, v) in m {
        if k.eq_ignore_ascii_case("MIDlet-Permissions")
            || k.eq_ignore_ascii_case("MIDlet-Permissions-Opt")
        {
            for p in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                if !out.iter().any(|o| o == p) {
                    out.push(p.to_string());
                }
            }
        }
    }
    out
}

/// The platform API under a MIDletPascal library's label:
/// `Lib_geo.loc (library: Location)` is `Location`; any other label is itself.
pub fn base_api(api: &str) -> &str {
    api.rsplit_once("(library: ")
        .and_then(|(_, b)| b.strip_suffix(')'))
        .unwrap_or(api)
}

/// A site that sends the message, not one that only composes it
/// (`newMessage`, `setPayloadText`, `setAddress`): `MessageConnection.send`,
/// MIDletPascal's `SM.send`, the vendors' `SMS.send`, and a MIDletPascal
/// library function wrapping one of them.
pub fn is_send(s: &Site) -> bool {
    let base = base_api(&s.api);
    s.category == Category::Sms
        && (base == "MessageConnection.send"
            || base.starts_with("SM.send")
            || base == "Siemens SMS.send"
            || base == "Samsung SMS.send")
}

/// The MIDP 2.0 permissions the program's sites need, as far as their API
/// and constant addresses tell (the WMA and GCF permission tables):
///
/// * a message connection (`sms://`, `mms://`, `cbs://` in a constant of an
///   SMS site, or of the program when it sends) needs
///   `javax.microedition.io.Connector.sms` (`.mms`, `.cbs`); a `cbs://` one
///   only receives: `javax.wireless.messaging.cbs.receive`;
/// * only a real send needs `javax.wireless.messaging.sms.send` (or
///   `mms.send` on an `mms://` connection or with a multipart message);
///   composing a message needs nothing more; MIDletPascal's `SM.send` opens
///   `sms://` itself; a send also needs its connection's permission
///   (`Connector.sms` with `sms.send`, `Connector.mms` with `mms.send`),
///   even when its address is built at run time: WMA's
///   `MessageConnection.send` only exists on a connection `Connector.open`
///   gave for `sms://` or `mms://`;
/// * a connection opened through `Connector` (or a MIDletPascal call that
///   opens one) with a constant `http://`, `https://`, `socket://`, `ssl://`
///   or `datagram://` address needs that `Connector` permission; a URL given
///   to `platformRequest` opens the browser, no connection of the program;
/// * the location API needs `javax.microedition.location.Location`.
///
/// The vendors' own SMS and call classes (Siemens, Samsung) have no MIDP
/// permission and need none here.
pub fn needed_permissions(r: &Risk) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !out.iter().any(|o| o == p) {
            out.push(p.to_string());
        }
    };
    let program: Vec<&Site> = r.sites.iter().filter(|s| !s.runtime).collect();
    let vendor = |s: &Site| {
        let b = base_api(&s.api);
        b.starts_with("Siemens ") || b.starts_with("Samsung ")
    };
    let sends: Vec<&&Site> = program
        .iter()
        .filter(|s| is_send(s) && !vendor(s))
        .collect();
    // the message schemes written: in SMS sites, and (when it sends) anywhere
    let mut schemes: BTreeSet<&str> = BTreeSet::new();
    let mut note = |a: &str| {
        let l = a.trim().to_ascii_lowercase();
        for s in ["sms", "mms", "cbs"] {
            if l.starts_with(&format!("{s}://")) {
                schemes.insert(s);
            }
        }
    };
    for s in program
        .iter()
        .filter(|s| s.category == Category::Sms && !vendor(s))
    {
        s.addresses.iter().chain(&s.prefixes).for_each(|a| note(a));
    }
    if !sends.is_empty() {
        r.loose.iter().for_each(|l| note(&l.address));
    }
    let pascal_send = sends
        .iter()
        .any(|s| base_api(&s.api).starts_with("SM.send"));
    if pascal_send {
        schemes.insert("sms");
    }
    for s in &schemes {
        add(&format!("javax.microedition.io.Connector.{s}"));
    }
    if schemes.contains("cbs") {
        add("javax.wireless.messaging.cbs.receive");
    }
    // the send permission goes by the connection of each send: the message
    // schemes written in its own method (its Connector.open, setAddress) or
    // a multipart message there; a send whose address the constants do not
    // tell needs sms.send (and mms.send when the program writes mms://).
    // Each send permission comes with its connection's: WMA hands out a
    // MessageConnection only from Connector.open on sms:// or mms:// (a
    // cbs:// one cannot send), so a send on an address built at run time
    // still opened sms:// (or mms://, only told apart by a multipart
    // message or an mms:// constant in the send's method; a program that
    // writes mms:// elsewhere gets both, as for the send permission).
    let mut add_send = |k: &str| {
        add(&format!("javax.microedition.io.Connector.{k}"));
        add(&format!("javax.wireless.messaging.{k}.send"));
    };
    for s in &sends {
        if base_api(&s.api).starts_with("SM.send") {
            add_send("sms");
            continue;
        }
        let mut own: BTreeSet<&str> = BTreeSet::new();
        let mut multipart = false;
        for o in program.iter().filter(|o| o.at == s.at) {
            multipart |= base_api(&o.api).starts_with("MultipartMessage");
            if o.category != Category::Sms {
                continue;
            }
            for a in o.addresses.iter().chain(&o.prefixes) {
                let l = a.trim().to_ascii_lowercase();
                for k in ["sms", "mms", "cbs"] {
                    if l.starts_with(&format!("{k}://")) {
                        own.insert(k);
                    }
                }
            }
        }
        if own.contains("mms") || multipart {
            add_send("mms");
        }
        if own.contains("sms") {
            add_send("sms");
        }
        // A cbs:// connection only receives: it never tells what a send
        // goes through. A send whose own connection is not sms:// or
        // mms:// still needs sms.send.
        if !own.contains("sms") && !own.contains("mms") && !multipart {
            add_send("sms");
            if schemes.contains("mms") {
                add_send("mms");
            }
        }
    }
    for s in &program {
        match s.category {
            Category::Network
                if s.kind != Kind::Request && !base_api(&s.api).contains("platformRequest") =>
            {
                for a in s.addresses.iter().chain(&s.prefixes) {
                    let l = a.trim().to_ascii_lowercase();
                    for scheme in ["http", "https", "socket", "ssl", "datagram"] {
                        if l.starts_with(&format!("{scheme}://")) {
                            add(&format!("javax.microedition.io.Connector.{scheme}"));
                        }
                    }
                }
            }
            Category::Personal if base_api(&s.api) == "Location" => {
                add("javax.microedition.location.Location");
            }
            _ => {}
        }
    }
    out
}

/// Manifest attributes that look like an SMS number or a call: a name with
/// `sms`, `phone` or `number`, or a value with `sms://` or `tel:`.
pub fn manifest_hints(m: &BTreeMap<String, String>) -> Vec<String> {
    m.iter()
        .filter(|(k, v)| {
            let k = k.to_ascii_lowercase();
            k.contains("sms")
                || k.contains("phone")
                || k.contains("number")
                || matches!(scheme_of(v), Some(Category::Sms | Category::Call))
        })
        .map(|(k, v)| format!("{k}: {v}"))
        .collect()
}

/// A method of the jar: class, name, descriptor.
type MethodKey = (String, String, String);

/// The sites and loose addresses of parsed classes (no summary).
pub fn from_classes(classes: &[ClassInfo], pascal: bool) -> Risk {
    let by_name: BTreeMap<&str, &ClassInfo> =
        classes.iter().map(|c| (c.name.as_str(), c)).collect();
    // MIDletPascal's libraries (`Lib_m2.platform_request`) wrap risky APIs:
    // a library function holding a site is a risky API for its callers, so
    // the program's call and its constants are found (a few rounds for a
    // library calling another)
    let mut wrappers: BTreeMap<MethodKey, (Kind, String)> = BTreeMap::new();
    let mut found = scan(classes, &by_name, pascal, &wrappers);
    for _ in 0..4 {
        if !pascal {
            break;
        }
        let before = wrappers.len();
        for s in &found.0 {
            if s.key.0.starts_with("Lib_") {
                // name the platform API at the bottom of the libraries
                let base = s
                    .api
                    .rsplit_once("(library: ")
                    .map_or(s.api.as_str(), |(_, b)| b.trim_end_matches(')'));
                let label = format!("{}.{} (library: {base})", s.key.0, s.key.1);
                // a constant address inside the library decides its category
                let kind = if s.addresses.is_empty() {
                    s.kind
                } else {
                    Kind::Fixed(s.category)
                };
                wrappers.entry(s.key.clone()).or_insert((kind, label));
            }
        }
        if wrappers.len() == before {
            break;
        }
        found = scan(classes, &by_name, pascal, &wrappers);
    }
    let (mut sites, mut loose) = found;
    // a URL or number written in the method of a site that pushes no
    // constant address is the start of the address it builds at run time
    for s in &mut sites {
        if !s.addresses.is_empty() || s.category == Category::Personal {
            continue;
        }
        let fits = |a: &str| match (s.category, scheme_of(a)) {
            (c, Some(k)) if c == k => true,
            (Category::Call, Some(Category::Network)) => true,
            (Category::Sms, None) => true,
            _ => false,
        };
        let (mine, rest): (Vec<Loose>, Vec<Loose>) = loose
            .into_iter()
            .partition(|l| l.at == s.at && fits(&l.address));
        loose = rest;
        s.prefixes = mine.into_iter().map(|l| l.address).collect();
    }
    // a Connector.open of a run-time address in a method that composes or
    // sends a message opens the message connection
    let sms_at: BTreeSet<String> = sites
        .iter()
        .filter(|s| s.category == Category::Sms)
        .map(|s| s.at.clone())
        .collect();
    for s in &mut sites {
        if base_api(&s.api).starts_with("Connector.")
            && s.addresses.is_empty()
            && s.prefixes.is_empty()
            && sms_at.contains(&s.at)
        {
            s.category = Category::Sms;
        }
    }
    sites.sort_by(|a, b| (a.category, a.runtime, &a.at).cmp(&(b.category, b.runtime, &b.at)));
    let mut r = Risk {
        sites,
        loose,
        ..Risk::default()
    };
    let program: Vec<&Site> = r.sites.iter().filter(|s| !s.runtime).collect();
    let sends_sms = program.iter().any(|s| s.category == Category::Sms);
    let add = |v: &mut Vec<String>, a: String| {
        if !v.contains(&a) {
            v.push(a);
        }
    };
    for s in &program {
        for a in s.addresses.iter().chain(&s.prefixes) {
            match (s.category, scheme_of(a)) {
                (Category::Sms, _) => add(&mut r.sms_numbers, strip(a, "sms://")),
                (Category::Call, Some(Category::Call) | None) => {
                    add(&mut r.calls, strip(a, "tel:"))
                }
                (_, Some(Category::Network)) => add(&mut r.urls, a.clone()),
                _ => {}
            }
        }
    }
    // a program that sends SMS sends them to the sms:// of its constants too
    if sends_sms {
        for l in &r.loose {
            if scheme_of(&l.address) == Some(Category::Sms) {
                add(&mut r.sms_numbers, strip(&l.address, "sms://"));
            }
        }
    }
    r
}

/// One pass over the classes: the sites (one per caller and API) and the
/// addresses of string constants no site pushes.
fn scan(
    classes: &[ClassInfo],
    by_name: &BTreeMap<&str, &ClassInfo>,
    pascal: bool,
    wrappers: &BTreeMap<MethodKey, (Kind, String)>,
) -> (Vec<Site>, Vec<Loose>) {
    // (at, api) → site, in a stable order
    // One site per method, API and category: calls of one method with
    // different schemes (http:// and sms://) stay apart.
    let mut sites: BTreeMap<(String, String, Category), Site> = BTreeMap::new();
    let mut pushed: BTreeSet<String> = BTreeSet::new();
    let mut loose: Vec<Loose> = Vec::new();
    let risky = |op: &CodeOp| -> Option<(Kind, String)> {
        let CodeOp::Call(o, n, d) = op else {
            return None;
        };
        if let Some(w) = wrappers.get(&(o.clone(), n.clone(), d.clone())) {
            return Some(w.clone());
        }
        api_of(by_name, pascal, o, n, d).map(|(k, l)| (k, l.to_string()))
    };
    for c in classes {
        let runtime =
            pascal && (PASCAL_RUNTIME.contains(&c.name.as_str()) || c.name.starts_with("Lib_"));
        let mut in_code: BTreeSet<&str> = BTreeSet::new();
        for m in &c.code {
            let at = format!("{}.{}", c.name, m.name);
            for (k, op) in m.ops.iter().enumerate() {
                if let CodeOp::Str(s) = op {
                    in_code.insert(s);
                    for a in addresses_in(s) {
                        loose.push(Loose {
                            address: a,
                            at: at.clone(),
                        });
                    }
                    continue;
                }
                let Some((kind, label)) = risky(op) else {
                    continue;
                };
                let CodeOp::Call(_, name, _) = op else {
                    continue;
                };
                // the constants pushed since the last call that could not
                // have left them on the stack for this one
                let mut strs = Vec::new();
                for prev in m.ops[..k].iter().rev().take(WINDOW) {
                    match prev {
                        CodeOp::Str(s) => strs.push(s.clone()),
                        CodeOp::Call(_, _, d) => {
                            if d.ends_with(")V") || risky(prev).is_some() {
                                break;
                            }
                        }
                    }
                }
                strs.reverse();
                if name == "newMessage" {
                    // MessageConnection.TEXT_MESSAGE and the like
                    strs.retain(|s| !matches!(s.as_str(), "text" | "binary" | "multipart"));
                }
                let fixed = match kind {
                    Kind::Fixed(c) => Some(c),
                    _ => None,
                };
                let short = matches!(fixed, Some(Category::Sms | Category::Call));
                let mut addresses = Vec::new();
                let mut texts = Vec::new();
                for s in strs {
                    if scheme_of(&s).is_some() || is_phone(&s, short) {
                        addresses.push(s.trim().to_string());
                    } else if fixed == Some(Category::Sms) {
                        texts.push(s);
                    }
                }
                let schemes: Vec<Option<Category>> =
                    addresses.iter().map(|a| scheme_of(a)).collect();
                let category = match kind {
                    Kind::Fixed(c) => c,
                    Kind::Open => match schemes.iter().flatten().next() {
                        Some(Category::Call) | None => Category::Network,
                        Some(c) => *c,
                    },
                    Kind::Request => {
                        if !schemes.is_empty() && !schemes.contains(&Some(Category::Call)) {
                            Category::Network
                        } else {
                            Category::Call
                        }
                    }
                };
                pushed.extend(addresses.iter().cloned());
                let site = sites
                    .entry((at.clone(), label.clone(), category))
                    .or_insert_with(|| Site {
                        category,
                        at: at.clone(),
                        api: label,
                        runtime,
                        addresses: Vec::new(),
                        prefixes: Vec::new(),
                        texts: Vec::new(),
                        in_loop: false,
                        key: (c.name.clone(), m.name.clone(), m.desc.clone()),
                        kind,
                    });
                site.in_loop |= m.loops.iter().any(|&(a, b)| (a..=b).contains(&k));
                for a in addresses {
                    if !site.addresses.contains(&a) {
                        site.addresses.push(a);
                    }
                }
                for t in texts {
                    if !site.texts.contains(&t) {
                        site.texts.push(t);
                    }
                }
            }
        }
        // constants of the class no method pushes (a field's ConstantValue)
        for s in &c.strings {
            if !in_code.contains(s.as_str()) {
                for a in addresses_in(s) {
                    loose.push(Loose {
                        address: a,
                        at: c.name.clone(),
                    });
                }
            }
        }
    }
    let mut seen = BTreeSet::new();
    loose.retain(|l| !pushed.contains(&l.address) && seen.insert(l.address.clone()));
    (sites.into_values().collect(), loose)
}

fn strip(a: &str, scheme: &str) -> String {
    let t = a.trim();
    if t.get(..scheme.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
    {
        t[scheme.len()..].to_string()
    } else {
        t.to_string()
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// One line: "sends SMS to 1 number (1171), opens 2 URLs, reads contacts"
/// or "no risky API".
pub fn summary(r: &Risk) -> String {
    let program: Vec<&Site> = r.sites.iter().filter(|s| !s.runtime).collect();
    let has = |c: Category| program.iter().any(|s| s.category == c);
    let mut parts = Vec::new();
    if has(Category::Sms) {
        let mut sms = if r.sms_numbers.is_empty() {
            "sends SMS (number not a constant)".to_string()
        } else {
            format!(
                "sends SMS to {} ({})",
                plural(r.sms_numbers.len(), "number", "numbers"),
                r.sms_numbers.join(", ")
            )
        };
        if program.iter().any(|s| is_send(s) && s.in_loop) {
            sms.push_str(" in a loop");
        }
        parts.push(sms);
    }
    let opens = program.iter().any(|s| s.category == Category::Network);
    if !r.urls.is_empty() {
        parts.push(format!("opens {}", plural(r.urls.len(), "URL", "URLs")));
    } else if opens {
        let written = r
            .loose
            .iter()
            .filter(|l| scheme_of(&l.address) == Some(Category::Network))
            .count();
        parts.push(if written == 0 {
            "opens connections (address not a constant)".to_string()
        } else {
            format!(
                "opens connections (address not a constant; {} in strings)",
                plural(written, "URL", "URLs")
            )
        });
    }
    if has(Category::Call) {
        parts.push(if r.calls.is_empty() {
            if program.iter().any(|s| {
                s.category == Category::Call && !(s.addresses.is_empty() && s.prefixes.is_empty())
            }) {
                "opens links".to_string()
            } else {
                "calls or opens links (address not a constant)".to_string()
            }
        } else {
            format!(
                "calls {} ({})",
                plural(r.calls.len(), "number", "numbers"),
                r.calls.join(", ")
            )
        });
    }
    let personal: BTreeSet<&str> = program
        .iter()
        .filter(|s| s.category == Category::Personal)
        .map(|s| match s.api.as_str() {
            a if a.starts_with("PIM") || a.contains("PhoneBook") => "reads contacts/calendar",
            "Location" => "asks for the location",
            _ => "reads or writes files",
        })
        .collect();
    parts.extend(personal.iter().map(|s| s.to_string()));
    if parts.is_empty() {
        let rt: BTreeSet<&str> = r
            .sites
            .iter()
            .filter(|s| s.runtime)
            .map(|s| s.category.label())
            .collect();
        if rt.is_empty() {
            "no risky API".to_string()
        } else {
            format!(
                "no risky API called; carries MIDletPascal runtime or library code for {}",
                rt.into_iter().collect::<Vec<_>>().join(", ")
            )
        }
    } else {
        parts.join(", ")
    }
}

/// The `risk` lines of the report.
pub fn render(r: &Risk) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "  risk      {}", r.summary);
    if let Some(e) = &r.error {
        let _ = writeln!(o, "    error     {e}");
    }
    for s in &r.sites {
        let mut line = format!("{} → {}", s.at, s.api);
        if s.runtime {
            line.push_str(if s.at.starts_with("Lib_") {
                " [MIDletPascal library]"
            } else {
                " [MIDletPascal runtime]"
            });
        }
        if s.in_loop {
            line.push_str(" [in a loop]");
        }
        if !s.addresses.is_empty() {
            let _ = write!(line, "  {}", s.addresses.join(", "));
        }
        for p in &s.prefixes {
            let _ = write!(line, "  {p}… (completed at run time)");
        }
        for t in &s.texts {
            let _ = write!(line, "  text {t:?}");
        }
        let _ = writeln!(o, "    {:<13} {line}", s.category.label());
    }
    for l in &r.loose {
        let _ = writeln!(o, "    {:<13} {} ({})", "in strings", l.address, l.at);
    }
    for m in &r.manifest {
        let _ = writeln!(o, "    {:<13} {m}", "manifest");
    }
    if !r.permissions.is_empty() {
        let _ = writeln!(
            o,
            "    {:<13} asks for {}",
            "permissions",
            r.permissions.join(", ")
        );
    }
    if !r.undeclared.is_empty() {
        let _ = writeln!(
            o,
            "    {:<13} needs, does not ask for {}",
            "permissions",
            r.undeclared.join(", ")
        );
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

    /// An instruction of a synthetic method body.
    enum Op<'a> {
        Ldc(&'a str),
        /// invokevirtual/invokestatic owner (slashed), name, descriptor.
        Call(&'a str, &'a str, &'a str),
        /// invokeinterface owner, name, descriptor.
        ICall(&'a str, &'a str, &'a str),
        /// Raw bytes (other instructions, to check the walk over them).
        Raw(Vec<u8>),
    }

    #[derive(Default)]
    struct Pool {
        bytes: Vec<u8>,
        n: u16,
        utf: BTreeMap<String, u16>,
    }

    impl Pool {
        fn next(&mut self) -> u16 {
            if self.n == 0 {
                self.n = 1;
            }
            self.n += 1;
            self.n - 1
        }
        fn utf8(&mut self, s: &str) -> u16 {
            if let Some(i) = self.utf.get(s) {
                return *i;
            }
            let i = self.next();
            self.bytes.push(1);
            self.bytes
                .extend_from_slice(&(s.len() as u16).to_be_bytes());
            self.bytes.extend_from_slice(s.as_bytes());
            self.utf.insert(s.to_string(), i);
            i
        }
        fn two(&mut self, tag: u8, a: u16, b: Option<u16>) -> u16 {
            let i = self.next();
            self.bytes.push(tag);
            self.bytes.extend_from_slice(&a.to_be_bytes());
            if let Some(b) = b {
                self.bytes.extend_from_slice(&b.to_be_bytes());
            }
            i
        }
        fn class(&mut self, name: &str) -> u16 {
            let u = self.utf8(name);
            self.two(7, u, None)
        }
        fn string(&mut self, s: &str) -> u16 {
            let u = self.utf8(s);
            self.two(8, u, None)
        }
        fn method(&mut self, tag: u8, owner: &str, name: &str, desc: &str) -> u16 {
            let c = self.class(owner);
            let (n, d) = (self.utf8(name), self.utf8(desc));
            let nt = self.two(12, n, Some(d));
            self.two(tag, c, Some(nt))
        }
    }

    /// A class `this` extending `sup` with methods `(name, descriptor, body)`.
    fn class(this: &str, sup: &str, methods: &[(&str, &str, Vec<Op>)]) -> Vec<u8> {
        let mut p = Pool::default();
        let t = p.class(this);
        let s = p.class(sup);
        let code_name = p.utf8("Code");
        let mut ms = Vec::new();
        for (name, desc, body) in methods {
            let mut code = Vec::new();
            for op in body {
                match op {
                    Op::Ldc(x) => {
                        let i = p.string(x);
                        code.push(0x13);
                        code.extend_from_slice(&i.to_be_bytes());
                    }
                    Op::Call(o, n, d) => {
                        let i = p.method(10, o, n, d);
                        code.push(0xb6);
                        code.extend_from_slice(&i.to_be_bytes());
                    }
                    Op::ICall(o, n, d) => {
                        let i = p.method(11, o, n, d);
                        code.push(0xb9);
                        code.extend_from_slice(&i.to_be_bytes());
                        code.extend_from_slice(&[1, 0]);
                    }
                    Op::Raw(b) => code.extend_from_slice(b),
                }
            }
            code.push(0xb1); // return
            let (n, d) = (p.utf8(name), p.utf8(desc));
            let mut m = Vec::new();
            m.extend_from_slice(&1u16.to_be_bytes()); // public
            m.extend_from_slice(&n.to_be_bytes());
            m.extend_from_slice(&d.to_be_bytes());
            m.extend_from_slice(&1u16.to_be_bytes()); // one attribute
            m.extend_from_slice(&code_name.to_be_bytes());
            m.extend_from_slice(&((12 + code.len()) as u32).to_be_bytes());
            m.extend_from_slice(&[0, 8, 0, 8]);
            m.extend_from_slice(&(code.len() as u32).to_be_bytes());
            m.extend_from_slice(&code);
            m.extend_from_slice(&[0, 0, 0, 0]); // exceptions, attributes
            ms.push(m);
        }
        let mut b = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 46];
        b.extend_from_slice(&p.n.max(1).to_be_bytes());
        b.extend_from_slice(&p.bytes);
        b.extend_from_slice(&0x21u16.to_be_bytes());
        b.extend_from_slice(&t.to_be_bytes());
        b.extend_from_slice(&s.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 0]); // interfaces, fields
        b.extend_from_slice(&(ms.len() as u16).to_be_bytes());
        for m in ms {
            b.extend_from_slice(&m);
        }
        b.extend_from_slice(&[0, 0]);
        b
    }

    fn jar(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        for (n, b) in entries {
            w.start_file(*n, o).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    const MIDLET: &str = "javax/microedition/midlet/MIDlet";
    const OBJECT: &str = "java/lang/Object";
    const CONNECTOR: &str = "javax/microedition/io/Connector";
    const OPEN: &str = "(Ljava/lang/String;)Ljavax/microedition/io/Connection;";
    const MC: &str = "javax/wireless/messaging/MessageConnection";
    const TM: &str = "javax/wireless/messaging/TextMessage";

    #[test]
    fn an_sms_with_its_number_and_text_is_found() {
        let body = vec![
            // a switch and a wide iinc before: the walk keeps its footing
            Op::Raw(vec![
                0x03, 0xab, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0,
            ]),
            Op::Raw(vec![0xc4, 0x84, 0, 1, 0, 1]),
            Op::Ldc("sms://+79161234567"),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Ldc("text"),
            Op::ICall(
                MC,
                "newMessage",
                "(Ljava/lang/String;)Ljavax/wireless/messaging/Message;",
            ),
            Op::Ldc("UNLOCK 42"),
            Op::ICall(TM, "setPayloadText", "(Ljava/lang/String;)V"),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
        ];
        let j = jar(&[("Game.class", class("Game", MIDLET, &[("buy", "()V", body)]))]);
        let r = analyse(&j, false);
        assert!(r.error.is_none());
        let apis: Vec<(&str, &str, Category)> = r
            .sites
            .iter()
            .map(|s| (s.at.as_str(), s.api.as_str(), s.category))
            .collect();
        assert!(
            apis.contains(&("Game.buy", "Connector.open", Category::Sms)),
            "{apis:?}"
        );
        assert!(apis.contains(&("Game.buy", "MessageConnection.send", Category::Sms)));
        let text = r
            .sites
            .iter()
            .find(|s| s.api == "TextMessage.setPayloadText")
            .unwrap();
        assert_eq!(text.texts, ["UNLOCK 42"]);
        // the message type is no text
        let nm = r
            .sites
            .iter()
            .find(|s| s.api == "MessageConnection.newMessage")
            .unwrap();
        assert!(nm.texts.is_empty(), "{:?}", nm.texts);
        assert_eq!(r.sms_numbers, ["+79161234567"]);
        assert_eq!(r.summary, "sends SMS to 1 number (+79161234567)");
        assert!(r.loose.is_empty(), "{:?}", r.loose);
        let out = render(&r);
        assert!(out.contains("text \"UNLOCK 42\""), "{out}");
        assert!(
            out.contains("Game.buy → Connector.open  sms://+79161234567"),
            "{out}"
        );
    }

    #[test]
    fn urls_opened_are_listed() {
        let body = vec![
            Op::Ldc("http://example.com/score?id="),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Ldc("socket://10.0.0.1:5000"),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Ldc("Visit https://author.example/ for more"),
            Op::Call("Net", "show", "(Ljava/lang/String;)V"),
        ];
        let j = jar(&[("Net.class", class("Net", OBJECT, &[("send", "()V", body)]))]);
        let r = analyse(&j, false);
        assert_eq!(
            r.urls,
            ["http://example.com/score?id=", "socket://10.0.0.1:5000"]
        );
        assert!(r.sites.iter().all(|s| s.category == Category::Network));
        assert_eq!(r.summary, "opens 2 URLs");
        // an address only shown as text is listed apart, not counted
        assert_eq!(r.loose.len(), 1);
        assert_eq!(r.loose[0].address, "https://author.example/");
        assert_eq!(r.loose[0].at, "Net.send");
    }

    /// One method opening an http:// and an sms:// address: two sites, each
    /// with its own category (not the first call's for both).
    #[test]
    fn one_method_opening_http_and_sms_keeps_both_categories() {
        for (first, second) in [
            ("http://example.com/top", "sms://+79161234567"),
            ("sms://+79161234567", "http://example.com/top"),
        ] {
            let body = vec![
                Op::Ldc(first),
                Op::Call(CONNECTOR, "open", OPEN),
                Op::Ldc(second),
                Op::Call(CONNECTOR, "open", OPEN),
            ];
            let j = jar(&[("Net.class", class("Net", OBJECT, &[("go", "()V", body)]))]);
            let r = analyse(&j, false);
            assert_eq!(
                r.sms_numbers,
                ["+79161234567"],
                "{first} first: {:?}",
                r.sites
            );
            assert_eq!(r.urls, ["http://example.com/top"], "{first} first");
            assert_eq!(r.sites.len(), 2, "{:?}", r.sites);
        }
    }

    #[test]
    fn a_tel_platform_request_through_the_midlet_subclass_is_a_call() {
        let body = vec![
            Op::Ldc("tel:+74951234567"),
            Op::Call("Main", "platformRequest", "(Ljava/lang/String;)Z"),
        ];
        let j = jar(&[(
            "Main.class",
            class("Main", MIDLET, &[("dial", "()V", body)]),
        )]);
        let r = analyse(&j, false);
        assert_eq!(r.sites.len(), 1, "{:?}", r.sites);
        assert_eq!(r.sites[0].api, "MIDlet.platformRequest");
        assert_eq!(r.sites[0].category, Category::Call);
        assert_eq!(r.calls, ["+74951234567"]);
        assert_eq!(r.summary, "calls 1 number (+74951234567)");
        // a method of the same name the jar declares itself is no API
        let own = vec![
            ("platformRequest", "(Ljava/lang/String;)Z", vec![]),
            (
                "dial",
                "()V",
                vec![
                    Op::Ldc("tel:+74951234567"),
                    Op::Call("Main", "platformRequest", "(Ljava/lang/String;)Z"),
                ],
            ),
        ];
        let j = jar(&[("Main.class", class("Main", OBJECT, &own))]);
        let r = analyse(&j, false);
        assert!(r.sites.is_empty(), "{:?}", r.sites);
    }

    #[test]
    fn a_clean_jar_has_no_risky_api() {
        let body = vec![
            Op::Ldc("Score: "),
            Op::Call(
                "java/lang/StringBuffer",
                "append",
                "(Ljava/lang/String;)Ljava/lang/StringBuffer;",
            ),
            Op::Ldc("1000"),
            Op::Call(
                "javax/microedition/lcdui/Graphics",
                "drawString",
                "(Ljava/lang/String;III)V",
            ),
        ];
        let j = jar(&[
            (
                "G.class",
                class(
                    "G",
                    "javax/microedition/lcdui/Canvas",
                    &[("paint", "()V", body)],
                ),
            ),
            (
                "META-INF/MANIFEST.MF",
                b"MIDlet-Name: g\r\nMIDlet-Info-URL: http://g.example/\r\n".to_vec(),
            ),
        ]);
        let r = analyse(&j, false);
        assert_eq!(r.summary, "no risky API");
        assert!(r.sites.is_empty() && r.loose.is_empty() && r.manifest.is_empty());
        assert!(render(&r).starts_with("  risk      no risky API\n"));
    }

    #[test]
    fn personal_data_apis_are_seen() {
        let body = vec![
            Op::Call("javax/microedition/pim/PIM", "getInstance", "()Ljavax/microedition/pim/PIM;"),
            Op::Ldc("file:///e:/photos/"),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Call("javax/microedition/location/LocationProvider", "getInstance", "(Ljavax/microedition/location/Criteria;)Ljavax/microedition/location/LocationProvider;"),
        ];
        let j = jar(&[("Spy.class", class("Spy", OBJECT, &[("go", "()V", body)]))]);
        let r = analyse(&j, false);
        assert!(
            r.sites.iter().all(|s| s.category == Category::Personal),
            "{:?}",
            r.sites
        );
        assert_eq!(
            r.summary,
            "asks for the location, reads contacts/calendar, reads or writes files"
        );
    }

    /// MIDletPascal's runtime: the program `M` calls `SM.send` (its
    /// `smsStartSend`), and `SM.run` does the sending with WMA.
    fn pascal_sms(number: &str) -> Vec<u8> {
        let send = "(Ljava/lang/String;Ljava/lang/String;)I";
        let m = vec![
            Op::Ldc("Thank you!"),
            Op::Call("M", "show", "(Ljava/lang/String;)V"),
            Op::Ldc(number),
            Op::Ldc("ACTIVATE 7"),
            Op::Call("SM", "send", send),
        ];
        let sm_run = vec![
            Op::Call(CONNECTOR, "open", OPEN),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
        ];
        jar(&[
            ("FW.class", class("FW", MIDLET, &[])),
            (
                "M.class",
                class(
                    "M",
                    "javax/microedition/lcdui/Canvas",
                    &[("R", "()V", m), ("show", "(Ljava/lang/String;)V", vec![])],
                ),
            ),
            (
                "SM.class",
                class(
                    "SM",
                    OBJECT,
                    &[("send", send, vec![]), ("run", "()V", sm_run)],
                ),
            ),
            (
                "META-INF/MANIFEST.MF",
                b"MIDlet-Name: p\r\nSMS-Number: 1171\r\n".to_vec(),
            ),
        ])
    }

    #[test]
    fn midletpascal_sms_runtime_is_followed() {
        let r = analyse(&pascal_sms("sms://1171"), true);
        let site = r.sites.iter().find(|s| !s.runtime).unwrap();
        assert_eq!(site.at, "M.R");
        assert_eq!(site.api, "SM.send (smsStartSend)");
        assert_eq!(site.category, Category::Sms);
        assert_eq!(site.addresses, ["sms://1171"]);
        // the text shown before (a void call between) is not the SMS
        assert_eq!(site.texts, ["ACTIVATE 7"]);
        // the runtime's own calls are marked, not counted
        assert!(r
            .sites
            .iter()
            .filter(|s| s.runtime)
            .all(|s| s.at.starts_with("SM.")));
        assert!(r.sites.iter().any(|s| s.runtime));
        assert_eq!(r.sms_numbers, ["1171"]);
        assert_eq!(r.summary, "sends SMS to 1 number (1171)");
        assert_eq!(r.manifest, ["SMS-Number: 1171"]);
        // a bare short number next to the call is a number too
        let r = analyse(&pascal_sms("4460"), true);
        assert_eq!(r.sms_numbers, ["4460"]);
        // not a MIDletPascal jar: SM.send is the jar's own method
        let r = analyse(&pascal_sms("sms://1171"), false);
        assert!(
            r.sites.iter().all(|s| s.at.starts_with("SM.")),
            "{:?}",
            r.sites
        );
    }

    #[test]
    fn midletpascal_runtime_never_called_is_said_so() {
        let sm_run = vec![
            Op::Call(CONNECTOR, "open", OPEN),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
        ];
        let j = jar(&[
            ("FW.class", class("FW", MIDLET, &[])),
            ("SM.class", class("SM", OBJECT, &[("run", "()V", sm_run)])),
        ]);
        let r = analyse(&j, true);
        assert_eq!(
            r.summary,
            "no risky API called; carries MIDletPascal runtime or library code for SMS"
        );
    }

    #[test]
    fn midletpascal_libraries_and_built_addresses_lead_to_the_program() {
        let req = "(Ljava/lang/String;)Z";
        let lib = vec![Op::Call("FW", "platformRequest", req)];
        let m = vec![
            Op::Ldc("tel:0611"),
            Op::Call("Lib_m2", "platform_request", "(Ljava/lang/String;)V"),
        ];
        // `url := 'http://…?say=' + name; openHttp(url)`: the constant is
        // stored before the call, not pushed for it
        let chat = vec![
            Op::Ldc("http://chat.example/say.php?text="),
            Op::Call("M", "keep", "(Ljava/lang/String;)V"),
            Op::Call("M", "url", "()Ljava/lang/String;"),
            Op::Call("H", "L", "(Ljava/lang/String;)I"),
        ];
        let j = jar(&[
            ("FW.class", class("FW", MIDLET, &[])),
            (
                "M.class",
                class(
                    "M",
                    "javax/microedition/lcdui/Canvas",
                    &[
                        ("R", "()V", m),
                        ("chat", "()V", chat),
                        (
                            "save",
                            "()V",
                            vec![Op::Call("Lib_f", "read", "(Ljava/lang/String;)V")],
                        ),
                        ("keep", "(Ljava/lang/String;)V", vec![]),
                        ("url", "()Ljava/lang/String;", vec![]),
                    ],
                ),
            ),
            (
                "Lib_m2.class",
                class(
                    "Lib_m2",
                    OBJECT,
                    &[("platform_request", "(Ljava/lang/String;)V", lib)],
                ),
            ),
            (
                "Lib_f.class",
                class(
                    "Lib_f",
                    OBJECT,
                    &[(
                        "read",
                        "(Ljava/lang/String;)V",
                        vec![Op::Ldc("file:///"), Op::Call(CONNECTOR, "open", OPEN)],
                    )],
                ),
            ),
        ]);
        let r = analyse(&j, true);
        let call = r
            .sites
            .iter()
            .find(|s| s.at == "M.R")
            .expect("the program's call");
        assert_eq!(
            call.api,
            "Lib_m2.platform_request (library: MIDlet.platformRequest)"
        );
        assert_eq!(call.category, Category::Call);
        assert_eq!(call.addresses, ["tel:0611"]);
        // the library's own call is shown as such, not counted
        let inner = r
            .sites
            .iter()
            .find(|s| s.at == "Lib_m2.platform_request")
            .unwrap();
        assert!(inner.runtime);
        assert!(render(&r).contains("[MIDletPascal library]"));
        let http = r.sites.iter().find(|s| s.at == "M.chat").unwrap();
        assert!(http.addresses.is_empty());
        assert_eq!(http.prefixes, ["http://chat.example/say.php?text="]);
        assert!(r.loose.is_empty(), "{:?}", r.loose);
        // a library opening a file:// is personal data at its caller too
        let save = r.sites.iter().find(|s| s.at == "M.save").unwrap();
        assert_eq!(save.category, Category::Personal, "{save:?}");
        assert_eq!(save.api, "Lib_f.read (library: Connector.open)");
        assert_eq!(
            r.summary,
            "opens 1 URL, calls 1 number (0611), reads or writes files"
        );
        assert!(render(&r).contains("say.php?text=… (completed at run time)"));
    }

    #[test]
    fn phone_numbers_are_told_from_other_digits() {
        assert!(is_phone("+79161234567", false));
        assert!(is_phone("+7 (916) 123-45-67", false));
        assert!(is_phone("89161234567", false));
        assert!(!is_phone("1171", false));
        assert!(is_phone("1171", true));
        assert!(!is_phone("123", true));
        assert!(!is_phone("1234567", true));
        assert!(!is_phone("12a4", true));
        assert!(!is_phone("+", false));
        assert_eq!(addresses_in("hotel: http://x.ru/a b"), ["http://x.ru/a"]);
        assert!(addresses_in("Hotel:5").is_empty());
    }

    /// A MIDlet that sends one SMS, with `tail` after the send: 27 bytes of
    /// code before it (ldc 3, invokevirtual 3, invokeinterface 5).
    fn sender(tail: Vec<u8>) -> Vec<Op<'static>> {
        vec![
            Op::Ldc("sms://1234"),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Ldc("text"),
            Op::ICall(
                MC,
                "newMessage",
                "(Ljava/lang/String;)Ljavax/wireless/messaging/Message;",
            ),
            Op::Ldc("HELLO"),
            Op::ICall(TM, "setPayloadText", "(Ljava/lang/String;)V"),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
            Op::Raw(tail),
        ]
    }

    /// A MIDletPascal library's `Connector.open` of a run-time address, in a
    /// method that sends a message, opens the message connection — as the
    /// platform call does: the library's label must not hide it.
    #[test]
    fn a_library_connector_open_in_a_sending_method_is_the_sms_connection() {
        let send = vec![
            Op::Call("M", "addr", "()Ljava/lang/String;"),
            Op::Call("Lib_c", "open", "(Ljava/lang/String;)V"),
            Op::Ldc("text"),
            Op::ICall(
                MC,
                "newMessage",
                "(Ljava/lang/String;)Ljavax/wireless/messaging/Message;",
            ),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
        ];
        let j = jar(&[
            (
                "M.class",
                class(
                    "M",
                    MIDLET,
                    &[
                        ("send", "()V", send),
                        ("addr", "()Ljava/lang/String;", vec![]),
                    ],
                ),
            ),
            (
                "Lib_c.class",
                class(
                    "Lib_c",
                    OBJECT,
                    &[(
                        "open",
                        "(Ljava/lang/String;)V",
                        vec![
                            Op::Call("M", "addr", "()Ljava/lang/String;"),
                            Op::Call(CONNECTOR, "open", OPEN),
                        ],
                    )],
                ),
            ),
        ]);
        let r = analyse(&j, true);
        let open = r
            .sites
            .iter()
            .find(|s| s.at == "M.send" && s.api.starts_with("Lib_c.open"))
            .unwrap_or_else(|| panic!("the library's open at its caller: {:?}", r.sites));
        assert_eq!(open.api, "Lib_c.open (library: Connector.open)");
        assert_eq!(open.category, Category::Sms, "{open:?}");
    }

    fn send_site(r: &Risk) -> &Site {
        r.sites
            .iter()
            .find(|s| s.api == "MessageConnection.send")
            .expect("the send is found")
    }

    #[test]
    fn an_sms_sent_in_a_loop_is_marked() {
        // goto -27: back to the first ldc, the send runs again and again
        let j = jar(&[(
            "Spam.class",
            class(
                "Spam",
                MIDLET,
                &[("run", "()V", sender(vec![0xa7, 0xff, 0xe5]))],
            ),
        )]);
        let r = analyse(&j, false);
        assert!(send_site(&r).in_loop, "{:?}", r.sites);
        assert_eq!(r.summary, "sends SMS to 1 number (1234) in a loop");
        let out = render(&r);
        assert!(
            out.contains("Spam.run → MessageConnection.send [in a loop]"),
            "{out}"
        );
        let v = serde_json::to_value(&r).unwrap();
        assert!(v["sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["in_loop"] == true));
    }

    #[test]
    fn a_jump_forward_or_a_loop_after_the_send_is_no_loop_of_it() {
        // goto +4 (over a nop): forward, no loop
        let forward = sender(vec![0xa7, 0x00, 0x04, 0x00]);
        // a loop of its own after the send: nop; goto -1
        let after = sender(vec![0x00, 0xa7, 0xff, 0xff]);
        // aconst_null; ifnull -28: a conditional jump back is a loop too
        let cond = sender(vec![0x01, 0xc6, 0xff, 0xe4]);
        for (name, body, looped) in [
            ("forward", forward, false),
            ("after", after, false),
            ("cond", cond, true),
        ] {
            let j = jar(&[("Once.class", class("Once", MIDLET, &[("run", "()V", body)]))]);
            let r = analyse(&j, false);
            assert_eq!(send_site(&r).in_loop, looped, "{name}: {:?}", r.sites);
            assert_eq!(
                r.summary.ends_with(" in a loop"),
                looped,
                "{name}: {}",
                r.summary
            );
        }
    }

    #[test]
    fn an_sms_sender_that_does_not_ask_for_the_permission_is_shown() {
        let class_bytes = class("Spam", MIDLET, &[("run", "()V", sender(vec![]))]);
        let with = |manifest: &str| {
            analyse(
                &jar(&[
                    ("META-INF/MANIFEST.MF", manifest.as_bytes().to_vec()),
                    ("Spam.class", class_bytes.clone()),
                ]),
                false,
            )
        };
        // MIDP 2.0, asks only for HTTP: the SMS permission is missing
        let r = with(
            "Manifest-Version: 1.0\nMicroEdition-Profile: MIDP-2.0\n\
             MIDlet-Permissions: javax.microedition.io.Connector.http\n",
        );
        assert_eq!(r.permissions, ["javax.microedition.io.Connector.http"]);
        assert_eq!(
            r.undeclared,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        let out = render(&r);
        assert!(
            out.contains("asks for javax.microedition.io.Connector.http"),
            "{out}"
        );
        assert!(
            out.contains(
                "needs, does not ask for javax.microedition.io.Connector.sms, \
                 javax.wireless.messaging.sms.send"
            ),
            "{out}"
        );
        // asked for (optionally): nothing missing
        let r = with(
            "MicroEdition-Profile: MIDP-2.0\n\
             MIDlet-Permissions-Opt: javax.microedition.io.Connector.sms, javax.wireless.messaging.sms.send\n",
        );
        assert_eq!(
            r.permissions,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        assert!(r.undeclared.is_empty(), "{:?}", r.undeclared);
        assert!(!render(&r).contains("does not ask"));
        // MIDP 1.0 has no permissions; no manifest is no suite
        assert!(with("MicroEdition-Profile: MIDP-1.0\n")
            .undeclared
            .is_empty());
        let bare = analyse(&jar(&[("Spam.class", class_bytes.clone())]), false);
        assert!(bare.undeclared.is_empty());
        assert!(bare.permissions.is_empty());
    }

    /// A site of the program, for the permission table.
    fn site(category: Category, api: &str, addresses: &[&str], kind: Kind) -> Site {
        Site {
            category,
            at: "M.m".into(),
            api: api.into(),
            runtime: false,
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
            prefixes: vec![],
            texts: vec![],
            in_loop: false,
            key: Default::default(),
            kind,
        }
    }

    fn needs(sites: Vec<Site>) -> Vec<String> {
        needed_permissions(&Risk {
            sites,
            ..Risk::default()
        })
    }

    const SMS: Kind = Kind::Fixed(Category::Sms);

    #[test]
    fn needed_permissions_follow_the_api_and_the_scheme() {
        assert_eq!(
            needs(vec![
                site(Category::Sms, "Siemens SMS.send", &["1234"], SMS),
                site(
                    Category::Sms,
                    "Connector.open",
                    &["mms://+79161234567"],
                    Kind::Open
                ),
                site(Category::Sms, "MessageConnection.send", &[], SMS),
                site(
                    Category::Network,
                    "Connector.open",
                    &["https://a.example/", "socket://1.2.3.4:5"],
                    Kind::Open
                ),
                site(
                    Category::Personal,
                    "Location",
                    &[],
                    Kind::Fixed(Category::Personal)
                ),
                Site {
                    runtime: true,
                    ..site(
                        Category::Network,
                        "Connector.open",
                        &["http://x.example/"],
                        Kind::Open
                    )
                },
            ]),
            [
                "javax.microedition.io.Connector.mms",
                "javax.wireless.messaging.mms.send",
                "javax.microedition.io.Connector.https",
                "javax.microedition.io.Connector.socket",
                "javax.microedition.location.Location",
            ]
        );
    }

    /// WMA: opening `sms://` needs `Connector.sms` besides the send permission.
    #[test]
    fn an_sms_connection_needs_its_connector_permission() {
        let p = needs(vec![
            site(Category::Sms, "Connector.open", &["sms://1234"], Kind::Open),
            site(Category::Sms, "MessageConnection.send", &[], SMS),
        ]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        // MIDletPascal's SM.send opens sms:// itself
        let p = needs(vec![site(
            Category::Sms,
            "SM.send (smsStartSend)",
            &["1234"],
            SMS,
        )]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
    }

    /// Composing a message is no send; a cbs:// connection only receives.
    #[test]
    fn composing_or_a_broadcast_connection_needs_no_send_permission() {
        let p = needs(vec![
            site(Category::Sms, "Connector.open", &["sms://1234"], Kind::Open),
            site(Category::Sms, "MessageConnection.newMessage", &[], SMS),
            site(Category::Sms, "TextMessage.setPayloadText", &[], SMS),
            site(
                Category::Sms,
                "TextMessage.setAddress",
                &["sms://1234"],
                SMS,
            ),
        ]);
        assert_eq!(p, ["javax.microedition.io.Connector.sms"]);
        let p = needs(vec![site(
            Category::Sms,
            "Connector.open",
            &["cbs://:50"],
            Kind::Open,
        )]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.cbs",
                "javax.wireless.messaging.cbs.receive"
            ]
        );
    }

    /// A URL given to platformRequest opens the browser: no GCF connection.
    #[test]
    fn a_url_for_the_browser_needs_no_connector_permission() {
        let p = needs(vec![
            site(
                Category::Network,
                "MIDlet.platformRequest",
                &["http://shop.example/"],
                Kind::Request,
            ),
            site(
                Category::Network,
                "M.R (library: MIDlet.platformRequest)",
                &["http://shop.example/2"],
                Kind::Fixed(Category::Network),
            ),
        ]);
        assert!(p.is_empty(), "{p:?}");
        let p = needs(vec![site(
            Category::Network,
            "H.L (openHttp)",
            &["http://score.example/"],
            Kind::Fixed(Category::Network),
        )]);
        assert_eq!(p, ["javax.microedition.io.Connector.http"]);
    }

    /// A message composed in a loop and sent once is no SMS sent in a loop.
    #[test]
    fn only_a_send_in_a_loop_makes_the_summary_say_so() {
        // ldc 3 + invokevirtual 3 + ldc 3 + invokeinterface 5 = 14: the loop
        // is ldc "HELLO" (14), setPayloadText (17), goto -8 (22); send at 25
        let body = vec![
            Op::Ldc("sms://1234"),
            Op::Call(CONNECTOR, "open", OPEN),
            Op::Ldc("text"),
            Op::ICall(
                MC,
                "newMessage",
                "(Ljava/lang/String;)Ljavax/wireless/messaging/Message;",
            ),
            Op::Ldc("HELLO"),
            Op::ICall(TM, "setPayloadText", "(Ljava/lang/String;)V"),
            Op::Raw(vec![0xa7, 0xff, 0xf8]),
            Op::ICall(MC, "send", "(Ljavax/wireless/messaging/Message;)V"),
        ];
        let j = jar(&[("Once.class", class("Once", MIDLET, &[("run", "()V", body)]))]);
        let r = analyse(&j, false);
        let text = r
            .sites
            .iter()
            .find(|s| s.api == "TextMessage.setPayloadText")
            .unwrap();
        assert!(text.in_loop, "{:?}", r.sites);
        assert!(!send_site(&r).in_loop, "{:?}", r.sites);
        assert_eq!(r.summary, "sends SMS to 1 number (1234)");
    }

    /// A MIDletPascal library wrapping a vendor's SMS class needs no MIDP
    /// permission, as the vendor's class itself.
    #[test]
    fn a_library_wrapping_a_vendor_send_needs_no_permission() {
        let p = needs(vec![
            site(
                Category::Sms,
                "Lib_sie.sms (library: Siemens SMS.send)",
                &["1234"],
                SMS,
            ),
            site(
                Category::Sms,
                "Lib_sam.sms (library: Samsung SMS.send)",
                &["1234"],
                SMS,
            ),
        ]);
        assert!(p.is_empty(), "{p:?}");
        // a library wrapping SM.send is MIDletPascal's own WMA send
        let p = needs(vec![site(
            Category::Sms,
            "Lib_m2.f (library: SM.send (smsStartSend))",
            &["1234"],
            SMS,
        )]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
    }

    /// The location asked through a MIDletPascal library needs its permission.
    #[test]
    fn a_library_wrapping_the_location_needs_its_permission() {
        let p = needs(vec![site(
            Category::Personal,
            "Lib_geo.loc (library: Location)",
            &[],
            Kind::Fixed(Category::Personal),
        )]);
        assert_eq!(p, ["javax.microedition.location.Location"]);
        assert_eq!(base_api("Lib_geo.loc (library: Location)"), "Location");
        assert_eq!(base_api("MessageConnection.send"), "MessageConnection.send");
    }

    /// A switch that jumps back closes a loop: its default or one of its
    /// cases. After the 27 bytes of the send: iconst_0 (27), the switch at
    /// 28, padded to 32, 20 bytes long; the return at 48.
    #[test]
    fn a_switch_jumping_back_is_a_loop() {
        let table_default_back = vec![
            0x03, 0xaa, 0, 0, 0, // iconst_0, tableswitch, padding
            0xff, 0xff, 0xff, 0xe4, // default -28: back to the first ldc
            0, 0, 0, 0, 0, 0, 0, 0, // low 0, high 0
            0, 0, 0, 0x14, // case 0: +20, the return
        ];
        let lookup_case_back = vec![
            0x03, 0xab, 0, 0, 0, // iconst_0, lookupswitch, padding
            0, 0, 0, 0x14, // default +20
            0, 0, 0, 1, // one pair
            0, 0, 0, 0, 0xff, 0xff, 0xff, 0xe4, // case 0: -28
        ];
        let forward = vec![
            0x03, 0xaa, 0, 0, 0, 0, 0, 0, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x14,
        ];
        for (name, tail, looped) in [
            ("tableswitch default", table_default_back, true),
            ("lookupswitch case", lookup_case_back, true),
            ("forward switch", forward, false),
        ] {
            let j = jar(&[(
                "Spam.class",
                class("Spam", MIDLET, &[("run", "()V", sender(tail))]),
            )]);
            let r = analyse(&j, false);
            assert_eq!(send_site(&r).in_loop, looped, "{name}: {:?}", r.sites);
        }
    }

    /// A cbs:// connection elsewhere in the program does not make a send on
    /// an unknown address need no send permission.
    #[test]
    fn a_broadcast_connection_elsewhere_leaves_the_send_needing_sms_send() {
        let p = needs(vec![
            site(Category::Sms, "MessageConnection.send", &[], SMS),
            Site {
                at: "Listen.run".into(),
                ..site(Category::Sms, "Connector.open", &["cbs://:50"], Kind::Open)
            },
        ]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.cbs",
                "javax.wireless.messaging.cbs.receive",
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        // a cbs:// connection cannot send: a send in the same method goes
        // through another connection, one the constants do not tell
        let p = needs(vec![
            site(Category::Sms, "Connector.open", &["cbs://:50"], Kind::Open),
            site(Category::Sms, "MessageConnection.send", &[], SMS),
        ]);
        assert!(
            p.iter().any(|x| x == "javax.wireless.messaging.sms.send"),
            "a cbs:// listener hid the send: {p:?}"
        );
    }

    /// WMA: `MessageConnection.send` needs a connection `Connector.open`
    /// gave for `sms://` (or `mms://`): a send on an address built at run
    /// time still needs the connection's permission with the send one.
    #[test]
    fn a_send_on_an_unknown_address_needs_the_connection_permission() {
        let p = needs(vec![
            site(Category::Sms, "Connector.open", &[], Kind::Open),
            site(Category::Sms, "MessageConnection.send", &[], SMS),
        ]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        // a MIDletPascal library function wrapping the send
        let p = needs(vec![site(
            Category::Sms,
            "Lib_sms.send (library: MessageConnection.send)",
            &[],
            SMS,
        )]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.sms",
                "javax.wireless.messaging.sms.send"
            ]
        );
        // a multipart message goes only through mms://
        let p = needs(vec![
            site(Category::Sms, "MultipartMessage.addMessagePart", &[], SMS),
            site(Category::Sms, "MessageConnection.send", &[], SMS),
        ]);
        assert_eq!(
            p,
            [
                "javax.microedition.io.Connector.mms",
                "javax.wireless.messaging.mms.send"
            ]
        );
        // the vendors' SMS classes still need no MIDP permission
        let p = needs(vec![site(Category::Sms, "Siemens SMS.send", &[], SMS)]);
        assert!(p.is_empty(), "{p:?}");
    }
}
