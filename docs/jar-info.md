# `brighella jar-info` — where a J2ME jar lies and what it is

```
brighella jar-info [--reindex] [--json] [--config FILE] NAME_OR_PATH…
brighella jar-info [--reindex] [--json] --summary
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

## The index

`~/.config/brighella/jar-index.toml` (another with `--config`):

```toml
corpus = "~/.config/brighella/j2me-corpus.toml"   # its jars are indexed too
catalog = "~/build/arlecchino-queue/catalog.tsv"  # file, name, vendor, version, classes, KB, API
# cache = "~/.cache/brighella/jar-index.json"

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
