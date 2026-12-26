# `brighella jar-info` — where a J2ME jar lies and what it is

```
brighella jar-info [--reindex] [--json] [--risk] [--config FILE] [--arlecchino BIN | --no-arlecchino] NAME_OR_PATH…
brighella jar-info [--reindex] [--json] [--arlecchino BIN | --no-arlecchino] --summary
```

`NAME` is a part of a jar's file name, its `MIDlet-Name` or its
`MIDlet-Vendor`, in any case (`kisa`, `mymidlet`, `doom_story`); manifest
attribute names are matched in any case too. `PATH` is a
jar file, a bare `foo.jar` of the current folder too; one outside the index
is analysed all the same. The exit code is 0
when every query found a jar, 1 when one did not, 2 on a usage error.

For every jar found it prints:

* the path, sha256, size, and the other paths holding the same bytes;
* the manifest: `MIDlet-Name`, `MIDlet-Vendor`, `MIDlet-Version`,
  `MIDlet-1`, `MicroEdition-Profile`, `MicroEdition-Configuration`;
* the number of classes and their uncompressed size;
* **made with** — with the evidence seen:
  * **MIDletPascal**: `FW` extends `javax.microedition.midlet.MIDlet` and `M`
    extends a `Canvas`, both in the default package. The rest of its runtime
    (`S`, `RS`, `P`, `F`, `H`, `FS`) and its libraries (`Lib_*`) are listed
    when present, `Created-By: … (MIDletPascal)` too. The manifest alone
    never makes a jar MIDletPascal, and a jar with the runtime is
    MIDletPascal whatever its `Created-By` says;
  * **MobileBASIC**: an entry starting with the magic of a tokenized program
    (`MB\0\x01`, or `MB\x01\x91` of the 1.9.1 mod);
  * **Java** otherwise; *obfuscated* when most of its classes have one- or
    two-letter names — then the maker and the frameworks are
    "undetermined", not guessed;
* **answered by** — who said whether it is MIDletPascal (below: *Arlecchino
  answers*); with Arlecchino's verdict also **pascal** (the compiler's
  version, obfuscated or not, and why), **roles** (the classes Arlecchino
  identified and what each plays: `FW midlet, g program`), and **disagree**
  when Brighella's own check said otherwise; when Arlecchino's verdict
  changes the maker, `made with` is its verdict and the own check's line
  follows as **own check**;
* **framework** — by package names only: Mobile Processing
  (`processing.core`, `PMIDlet`), Hecl (`org.hecl`), Kahlua
  (`se.krka.kahlua`), J2ME Polish (`de.enough.polish`), LWUIT
  (`com.sun.lwuit`), and "ExEn (probably)" for a class name with `infusio`
  or an `exen` package (no public description of ExEn's packages was found);
* **3D** — M3G (`javax.microedition.m3g`), MascotCapsule
  (`com.mascotcapsule.micro3d`);
* **catalog** — the row of the catalog for this file name, if any;
* **corpus** — the `j2me-check` corpus entries naming the jar
  (`game:Allods`, `suite:stale-midp-rt`) and the recordings of those games;
* **work** — the entries of the work folders named like the jar (the whole
  stem, or its first word when it has four letters or more, marked
  "by first word"), with the scouting verdict when the entry holds a
  `scout.json`.

`--summary` counts the jars of the whole index, copies once, by maker,
framework and 3D API, and lists the names under each (but the plain and the
undetermined Java ones): which engine is worth taking on next.

`--json` prints the same as JSON.

## Arlecchino answers: MIDletPascal or not

Whether a jar is a MIDletPascal program is Arlecchino's question:
`arlecchino pascal-check` reads the compiler's frame and templates in the
bytecode, and so also knows a program whose runtime an obfuscator renamed
(`kaleostra.jar`: `M` is `g`, found through the type of a field of `FW`).
`jar-info` runs `ARLECCHINO pascal-check JAR… --json FILE` (one run for all
the jars of a report or of `--summary`, 200 paths at a time; the JSON and
the log go to `~/.cache/brighella/jar-info-arl/` and are removed) and lets
its verdict decide: MIDletPascal when Arlecchino says so, not MIDletPascal
when it says not (a MobileBASIC jar stays MobileBASIC).

Which `arlecchino`: `--arlecchino BIN`, then `[tools] arlecchino` of the
jar-index config, then `[tools] arlecchino` of the corpus it names (the
binary `j2me-check` and the other J2ME subcommands run), then `arlecchino`
in `PATH`.

Brighella's own check (the runtime's class names, above) is the fallback:
with `--no-arlecchino`, when no `arlecchino` is found, when it fails (its
error is shown), and for a jar its answer leaves out. A report always says
who answered (`answered  by …`; `--summary` ends with `MIDletPascal answered
by …`), and every jar where the two differ is listed as `disagree`
(`disagreement` and `disagreements` in `--json`; `answered_by` and the
whole `arlecchino` verdict per jar too).

## `--risk` — what it could do to the phone bill or privacy

```
brighella jar-info --risk [--json] NAME_OR_PATH…
```

adds a `risk` part to the report: where the program sends SMS, opens the
network, calls a number or opens a link, or reads contacts, files or the
location — read from its class files, never run. Every call of such an API
is a line: the category, the calling `Class.method`, the API, and the string
constants pushed just before the call (its arguments when they are
constants: the SMS number and text, the URL). Numbers are shown in full.

```
  risk      sends SMS to 1 number (+79161234567), opens 2 URLs
    SMS           Game.buy → Connector.open  sms://+79161234567
    SMS           Game.buy → TextMessage.setPayloadText  text "UNLOCK 42"
    SMS           Game.buy → MessageConnection.send
    network       chat.send → H.L (openHttp)  http://…/chat.php3?action=say&info=… (completed at run time)
    calls/links   M.R → Lib_m2.platform_request (library: MIDlet.platformRequest)  http://…/DooM_story2.jar
    calls/links   Lib_m2.platform_request → MIDlet.platformRequest [MIDletPascal library]
    in strings    http://hottabych.net/ (M.myexit)
    manifest      Short-Number: 0
    permissions   needs, does not ask for javax.microedition.io.Connector.sms, javax.wireless.messaging.sms.send
```

The APIs:

* **SMS** — `javax.wireless.messaging`: `MessageConnection.send` and
  `newMessage`, `TextMessage.setPayloadText`, `BinaryMessage.setPayloadData`,
  `setAddress`, `MultipartMessage` (MMS); `Connector.open("sms://…")`; the
  Siemens (`com.siemens.mp.gsm.SMS`) and Samsung (`com.samsung.util.SMS`)
  SMS classes; MIDletPascal's `SM.send` (its `smsStartSend`);
* **network** — `Connector.open` (and `openInputStream`,
  `openDataInputStream`, `openOutputStream`, `openDataOutputStream`) with
  `http://`, `https://`, `socket://`, `datagram://`, `ssl://`, `btspp://`,
  `btl2cap://` or an address built at run time; MIDletPascal's `H.L` (its
  `openHttp`);
* **calls/links** — `MIDlet.platformRequest` (`tel:` calls the number, a URL
  opens the browser and is counted with the URLs), Siemens `Call.start`;
* **personal data** — `javax.microedition.pim` (contacts, calendar),
  `javax.microedition.io.file` and `Connector.open("file://…")`,
  `javax.microedition.location`, Siemens `PhoneBook`.

How the lines are found:

* a call on one of the jar's classes goes up its supers to the platform
  class declaring the method (`MyMidlet.platformRequest` is
  `MIDlet.platformRequest`); a method the jar declares itself is its own;
* the constants of a call are the strings pushed since the last call that
  returns nothing or is risky itself, at most 12 strings and calls back;
  next to an SMS or call API a bare 4–6-digit string is a short number;
  elsewhere a phone number is `+` and 10–15 digits or 11 digits from 7 or 8;
* when a call pushes no constant address, the URLs and numbers written in
  the same method are shown as the start of the address it completes at run
  time (`…?name=` + the player's name), and counted;
* `Connector.open` of a run-time address in a method that also composes or
  sends a message counts as SMS;
* in a MIDletPascal jar (see "made with") the runtime's classes (`SM`, `H`,
  `FW`, `S`, ...) and its libraries (`Lib_*`) are marked: their own calls
  are shown, not counted. A library function holding a risky call is a
  risky API for its callers, so the program's call and its constants are the
  line that counts (`M.R → Lib_m2.platform_request (library: …)`);
* **in strings** — addresses (`sms://`, `http://`, `tel:`, `file://`, `+7…`)
  written in any string constant that no line pushes: shown with the method
  (or class) holding them, not counted (except the `sms://` ones of a
  program that sends SMS);
* **manifest** — attributes whose name has `sms`, `phone` or `number`, or
  whose value is an `sms://` or `tel:` address: paid-SMS "unlocks" often read
  their number with `getAppProperty`.
* **in a loop** — a call between a backward jump of its method and the
  jump's target (a `for`, a `while`, a conditional jump back, a `switch`
  case or default jumping back) is marked `[in a loop]`: it may run many
  times in a row. When the send itself
  (`MessageConnection.send`, `SM.send`, a vendor's `SMS.send`) is in a loop
  — not only the composing of the message — the summary adds "in a loop"
  (`sends SMS to 1 number (1234) in a loop`) — the pattern of the old paid-SMS trojans that send the same message again
  and again. Whether the loop runs twice or a thousand times is not read;
* **permissions** — what the manifest asks for (`MIDlet-Permissions` and
  `MIDlet-Permissions-Opt`), and the MIDP 2.0 permissions the program's
  calls need that it does not ask for (the WMA and GCF tables):
  `javax.microedition.io.Connector.sms` (`.mms`, `.cbs`) for a message
  connection of a constant address, `javax.wireless.messaging.cbs.receive`
  for a `cbs://` one; `javax.wireless.messaging.sms.send` (or `mms.send`)
  only for a real send, not for composing a message, by the connection of
  that send (the scheme written in its method; an unknown one needs
  `sms.send`), and a send also needs its connection's permission
  (`Connector.sms` with `sms.send`, `Connector.mms` with `mms.send`) even
  when its address is built at run time: WMA sends only through a
  connection `Connector.open` gave for `sms://` or `mms://`;
  `javax.microedition.io.Connector.http` (`https`, `socket`, `ssl`,
  `datagram`) for a connection opened with a constant address of that
  scheme (a URL given to `platformRequest` opens the browser and needs none),
  `javax.microedition.location.Location` for the location. A program that
  sends SMS and says nothing of it in its manifest is a warning sign. Not
  judged for a MIDP 1.0 suite (it has no permissions to ask for) or a jar
  without a manifest; the vendors' own SMS classes (Siemens, Samsung) need
  no MIDP permission.

The summary line counts the program's lines: "sends SMS to N numbers (…)",
"opens K URLs", "calls N numbers (…)", "reads contacts/calendar", "reads or
writes files", "asks for the location"; "(address not a constant)" when the
address is built at run time; "no risky API" when there is none, or "no risky
API called; carries MIDletPascal runtime or library code for …" when only the
runtime or an unused library has them.

Only what the bytecode names is seen: an address read from a resource file
or a JAD attribute shows up as "number not a constant" (and as a `manifest`
line when it is in the jar's manifest), a call through reflection
(`Class.forName`) is not seen.

With `--json` every jar has a `risk` object: `sites` (`category` — `sms`,
`network`, `call`, `personal` — `at`, `api`, `runtime`, `addresses`,
`prefixes`, `texts`, and `in_loop: true` for a call in a loop), `loose`
(`address`, `at`), `manifest`, `permissions` and `undeclared` (when not
empty), `sms_numbers`, `urls`, `calls`, `summary`.

## The index

`~/.config/brighella/jar-index.toml` (another with `--config`):

```toml
corpus = "~/.config/brighella/j2me-corpus.toml"   # its jars are indexed too
catalog = "~/build/arlecchino-queue/catalog.tsv"  # file, name, vendor, version, classes, KB, API
# cache = "~/.cache/brighella/jar-index.json"

[tools]                # optional: the arlecchino asked (default: the corpus's, then PATH)
arlecchino = "~/Projects/arlecchino/target/release/arlecchino"

[[root]]               # where jars lie
path = "~/Загрузки"
depth = 2              # folder levels read: 1 = the folder itself only

[[work]]               # where our work on jars lies
path = "~/build/arlecchino-*"   # a trailing * = every folder of the parent so named
depth = 2
```

Folders are read only down to their `depth`; symlinked folders, hidden
folders, `target`, `cargo-target`, `node_modules` and `.git` are never
entered. The corpus's tool jars (`[tools]`, `midp_rt`) are not indexed.

The index is `~/.cache/brighella/jar-index.json`. A run reads again only the
folders whose mtime changed and analyses again only the jars whose size or
mtime changed; `--reindex` rebuilds everything.
