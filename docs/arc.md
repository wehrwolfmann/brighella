# Texts and names out of a game archive: `brighella arc`

A J2ME game and its version for another platform often share their world:
the same characters, places, items and spells. When the names in the J2ME
code are guessed (a twin's name map), the other version's data is a
dictionary — if its archive can be opened. `brighella arc` opens archives of
a RenderWare-era layout (`A2.0` and its older variant without the magic),
walks the RenderWare Studio streams inside, reads the string database, and
writes one table: every text with the id it was hashed from, and the names
of things by kind.

```text
brighella arc ls FILE [--chunks] [--json]
brighella arc extract FILE --out DIR [--entry NAME]… [--assets]
brighella arc strings FILE [--entry NAME]… [--min N] [--enc ascii|utf16|all] [--zlib] [--json]
brighella arc names FILE [--lang PART] [--ids FILE]… [--zlib] [--kind KIND]… [--json] [-o OUT]
brighella arc diff OLD.tsv NEW.tsv [--json]
brighella arc match NAMES.tsv REF… [--texts] [--json]
```

A file that is not an archive is read as one entry named after the file:
`strings` (ASCII, UTF-16LE, `--zlib`) works on any file — an executable, a
data file of another game.

Exit codes: **0** done; **1** a file could not be read or is broken (the
message says at which byte and why); **2** bad arguments.

## Subcommands

* **`ls`** — one line per entry: index, offset (hex), size, what the bytes
  are (`string-db`, `rw-stream`, `rw-binary`, `xml`, `jpeg`, `png`,
  `utf16-text`, `text`, `unknown`) and the name. `--chunks` adds every
  top-level chunk of a stream: an embedded asset with its type and source
  path, an entity with its class and behaviour, a stream header with its
  class names.
* **`extract`** — writes every entry (or only those named by `--entry`) to
  `DIR/NAME`; `/`, `\` and `:` in names become `_`, so nothing is written
  outside `DIR`. `--assets` also writes the data of every embedded asset of
  a stream to `DIR/NAME.assets/NNNN-TYPE-FILE` (`NNNN` the chunk's place).
* **`strings`** — TSV `entry, in, offset, encoding, text`: printable ASCII
  runs and UTF-16LE runs (at both byte alignments, with at least one ASCII
  letter) of at least `--min` characters (default 4). A string database is
  listed text by text (`in` = `#HASH`). `--zlib` also inflates every zlib
  stream found by its header (`78 01`, `78 9c`, `78 da`, … with a right
  check value and a valid Adler-32) and lists its strings (`in` =
  `z@OFFSET`).
* **`names`** — the name table (below). `--lang` picks the string database
  by a part of its entry name (default: US English, else English, else the
  first). `--ids FILE` adds the strings of other files as candidate text
  ids (the game's executable holds ids the archive does not; the tables of
  other builds of the same game hold ids a build lost); they only name
  texts, they never become rows of their own. `--kind`
  keeps only rows of those kinds. `-o` writes to a file and prints the
  counts on stderr.
* **`diff`** — two tables (TSV or JSON) compared on (kind, id), or (kind,
  `#hash`) for a text whose id is unknown: counts per kind, then `+` added,
  `-` removed, `~` changed rows.
* **`match`** — the words of a table (ids and names split at `_`, spaces,
  digits and camelCase; texts only with `--texts`) against the identifiers of
  reference files (a rename map, sources): the shared words with how often
  the references use them and an example from the table, and identifiers of
  the references equal to a name of the table.

## The name table (stable format `brighella-arc-names/1`)

Other tools read this table (Arlecchino's name guesser, the parity checks);
its columns and kinds only grow, a change of meaning gets a new format name.

TSV: a comment line `# brighella-arc-names/1`, the column row, then one row
per line:

```text
# brighella-arc-names/1
kind	id	hash	name	source
item	wpn_silverblade	4f1c2a9e	Silver Blade	text:English__United_States_.sdb
text		2c0d77b1	A line whose id is unknown	text:English__United_States_.sdb
character	Mira		Mira	speaker
```

* `kind` — `character`, `place`, `item`, `spell`, `race`, `birthsign`,
  `class`, `skill`, `quest`, or `text` (a text that names nothing: dialogue,
  descriptions, menus).
* `id` — the text id, entity or entry name; empty when a text's hash
  matched no known string.
* `hash` — the text id's hash, 8 lower-case hex digits; empty for a row
  that is no text.
* `name` — the text; for a row that is no text, the name taken from the id
  (the part after the prefix, or after the last `.`).
* `source` — `text:ENTRY` (the string database), `speaker` and `area`
  (parts of a dialogue id), `entry` (an archive entry's name),
  `entity:CLASS` (a string attribute of an entity), `id` (a string of the
  archive whose prefix tells its kind).

Fields escape `\` as `\\`, tab as `\t`, line breaks as `\n` and `\r`, so
every row is one line. Rows are sorted by kind (in the order above), then
id, hash, name. A text row is kept for every text of the database (empty
texts too); other rows once per (kind, id).

JSON (`--json`): `{"format": "brighella-arc-names/1", "summary": {…},
"rows": [{"kind", "id", "hash", "name", "source"}, …]}`; the summary has
`entries`, `entry_kinds`, `string_db`, `string_dbs`, `texts`,
`texts_with_id`, `empty_texts`, `kinds` (rows per kind), `assets`,
`entities`, `zlib_streams`, `hash` (`x33-add-31` or `x33-xor-32`).

### How kinds are told

From the id, never from the text:

* prefixes (any case): `CC_Race_`, `race_` → race (one word only:
  `Race_DarkElf`, not `race_start_trigger`); `birthsign_` →
  birthsign; `class_` → class; `psp_skill_`, `psp_att_`, `skill_` → skill;
  `spell_`, `spl_`, `MGK_`, `power_` → spell; `char_name_`, `npc_name_` →
  character; `wpn_`, `arm_`, `shield_`, `cuirass_`, `helmet_`, `boots_`,
  `gauntlets_`, `greaves_`, `ring_`, `amulet_`, `pot_`, `scr_`, `inc_`,
  `inv_item_`, `itm_`, `item_`, `psp_item_`, `key_` → item; `loc_`, `place_`,
  `map_` → place; an id ending in `_TITLE` with a part `Q1`, `PQ5`, `SQ2`
  or `QUEST1` → quest (`options_title` is a menu, not a quest);
* ids ending in `_descr`, `_desc`, `_description`, `_info`, `_help`,
  `_tip`, `_msg` name nothing;
* a text is a name only when it is one line of at most 48 characters;
  otherwise its row is `text`;
* dialogue ids `AREA_Name_…` and `Choice_AREA_Name_…` (AREA letters with
  digits, or ending in `City`/`Ob`, not `Demo`; Name capitalised letters, not a
  dialogue word such as `Guard` or `Conversation`) give the speaker
  (`character`, source `speaker`) and the area without digits (`place`,
  source `area`);
* entry names `…Enemy….Name` give a `character`; level entries `Name_1`,
  `Demo3_Name_1a`, `1_2_Name` give a `place` (source `entry`).

## The formats

All numbers are little-endian. The archives seen come from a PSP game of
2006–2007; nothing in the code depends on the game.

### Archive, `A2.0` layout

| offset | size | field |
| --- | --- | --- |
| 0 | 4 | magic `A2.0` |
| 4 | 4 | entry count `n` |
| 8 | 4 | data start (first byte after the table, aligned to 32) |
| 12 | 4 | name table offset (from the start of the file) |
| 16 | 4 | name table length |
| 20 | 16 × n | entries |

An entry: `u32 name offset` (into the name table), `u32 offset` (from the
start of the file), `u32 size`, `u32 flags` (0 in all archives seen). Entry
data is aligned to 32 bytes; the name table (NUL-terminated names, in entry
order) is the end of the file. Entries are sorted by name (case-blind).

### Archive, older layout (no magic)

The same without the magic: a 16-byte header (`count`, `data start`, `name
table offset`, `name table length`), entries from byte 16; an entry's offset
counts **from the data start**, which is right after the table. Accepted only
when every field agrees (table before the data, every entry and the name
table inside the file, every name offset inside the name table, no empty
name).

### RenderWare Studio stream

An entry of chunks back to back, each a 12-byte header `u32 type`, `u32
payload size`, `u32 library id` (`0x1802ffff` for stream chunks) and the
payload. Chunks of type `0x1300` in some archives count their size from
after the type word (8 bytes more than the payload): a size is taken that
way when the usual end is no chunk boundary and the shorter one is. Strings inside chunks are `u32 n` + `n` bytes: the text, a NUL,
padding to 4 with `0xbf`.

* `0x71c` stream header: the classes the stream needs, pairs of `u32` (a
  count or an id) and a NUL-terminated string padded to 4 with `0xbf`.
* `0x716` embedded asset: `u32 header length L`, then `L` bytes: name
  (string, mostly empty), GUID (16 bytes, first three fields
  little-endian), type (string: `rwID_TEXDICTIONARY`, `rwID_CONVERSATION`,
  `rwID_QUESTS`, `rwID_CLUMP`, `rwID_HANIMANIMATION`, `rwID_WORLD`,
  `rwaID_WAVEDICT`, …), source path (string), dependencies (string, empty)
  and `u32 flags`; then `u32 data size` and the data (a RenderWare binary
  stream for textures and models, a raw memory image with pointers and
  `0xcd` fill for game types such as conversations).
* `0x704` entity: `u32 0`, then packets `u32 size` (with these 8 bytes),
  `u32 tag`, `size − 8` bytes. Tag `0x20000000` the class name,
  `0x40000000` the instance GUID, `0x80000000` the behaviour name, a small
  number an attribute's index (its data often a C string: a message name,
  an id, a model name). Zero bytes after the last packet are padding.

Game data refers to texts by the hash of their id: a conversation holds
`u32 hash` followed by the id itself in a fixed-size field.

### String database (`.sdb`)

| offset | size | field |
| --- | --- | --- |
| 0 | 4 | version (2) |
| 4 | 4 | text count `n` |
| 8 | 8 × n | rows: `u32 hash`, `u32 index` |
| 8 + 8n | rest | UTF-16LE text |

A row's text starts `index` UTF-16 units into the
text and ends at a NUL unit; every index is 0 or right after a NUL unit
(that is how a database is told from other bytes). Several rows may share a
text. Two hashes of a text id are known, both from 0 over the id's bytes:

```text
x33-add-31:  h = h * 33 + b   (wrapping at 32 bits), hash = h & 0x7fffffff
x33-xor-32:  h = (h * 33) ^ b (wrapping at 32 bits), hash = h
```

The later databases use `x33-add-31` and keep their rows sorted by hash,
all below 2^31; the earliest one seen uses `x33-xor-32` with unsorted rows.
`names` takes the hash that finds more ids (a tie goes to the one the
sorting suggests).

The id is not stored; `names` finds it by hashing every printable string of
the archive (and of `--ids` files), with up to three leading characters cut
off (a hash or length that happened to be printable).

### What `ls` and `names` count as what

`detect_kind` looks at the bytes, not the name: JPEG and PNG by their magic,
a string database when it parses (hashes ascending below 2^31, every index
inside the text), a stream when the whole entry is chunks with RenderWare
library ids, `rw-binary` when one RenderWare chunk covers the entry, XML and
text by printable bytes, `utf16-text` when every second byte is zero.

## For a second implementation

The code is in `src/arc/` without anything from the rest of Brighella:
`format.rs` (archive, chunks, assets, entities, string database, hash, and
builders that write each format — the tests build every fixture with them),
`scan.rs` (ASCII, UTF-16LE, zlib, id tokens), `names.rs` (kinds, the
table, TSV and JSON, diff, word splitting). A port compares its table with
`brighella arc names` on the same file row by row (`brighella arc diff`
prints nothing but the counts row when they agree).
