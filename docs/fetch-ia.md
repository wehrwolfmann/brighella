# Files of an Internet Archive item: `brighella fetch-ia`

```sh
# whole files: resumed after any break, checked, then accepted
brighella fetch-ia ITEM 'name(1).7z' --dest DIR
brighella fetch-ia ITEM '*.7z' --dest DIR --limit-rate 2M

# members of an archive: the table of contents, some members taken out
brighella fetch-ia ITEM a.7z --dest DIR --list --extract '*{cpu}*.jar'

# a huge solid 7z read remotely: its headers and only the blocks that hold
# the members wanted, never the whole archive
brighella fetch-ia ITEM big.7z --dest DIR --remote --list \
    --match-jad @jads.txt --midlet-class cpu
```

The file list and the hashes come from `https://archive.org/metadata/ITEM`.
A FILE may be a glob (`*`, `?`) over the item's file names. The bytes come
through `curl`, in ranged requests (`Range: bytes=…`, which the archive
answers with `206`), each written in place into `DIR/NAME.part`.

## Breaks, resuming, patience

- What is safely on disk is written down in `DIR/NAME.fetch-state`: the
  data is synced first (every 16 MiB or 10 seconds), then the state file is
  replaced atomically. Ctrl-C, a killed process or a reboot loses at most
  the last unsynced stretch; the next run with the same arguments asks only
  for what is missing.
- The file is fetched in pieces (`--chunk`, 64 MiB) over several requests at
  once (`--connections N`, default 4, at most 16): the archive gives one
  connection little speed (26.12.2026: 70–150 KiB/s each from
  `ia600805.us.archive.org`, 2.4 MiB/s with six).
- A connection that breaks or stalls (under one byte a second for two
  minutes) and answers 5xx, 408 or 429 are tried again after a pause
  (`--retry-wait`, 30 s, doubled up to 10 minutes); `--retries` (30)
  attempts in a row without progress end the run. Other 4xx end it at once.
- A lost network — no name service, no route, refused connections (curl
  exit 5, 6, 7) — is the machine, not the archive: it is waited out, not
  counted, up to `--offline-wait` hours (48).
- A server that ignores the range and answers `200` writes nothing: the
  status is read before the first byte is written.
- If the item's file changed since the state was written (other size or
  hashes), the run starts that file over.
- `DIR/.fetch-ia.lock` keeps a second run out of the same directory.

## Checks

A whole file is accepted only when its size and every hash the metadata
lists (SHA-1, MD5) agree; then `NAME.part` becomes `NAME` and its SHA-1 goes
into `DIR/SHA1SUMS`. A mismatch is not resumed: the bytes go to `NAME.bad`
and the exit code is 3. A file already there (no `.part`) is checked again,
not fetched again. Every run adds a section to `DIR/SOURCE.txt`: the item,
its record and metadata addresses, the date, and per file its address,
size, SHA-1, MD5, mode and verdict, then the JADs and the members taken out.

## Archives (`--list`, `--extract`, `--match-jad`)

`7z` (7-Zip or p7zip) reads 7z and zip; without it these options end with
exit 1 and say so.

- `--list` writes `DIR/NAME.listing.tsv`: block, size, CRC-32, path.
- `--extract GLOB` (repeatable, or `@FILE` with one per line) takes out the
  members whose path matches; a GLOB without `/` is held to the file name.
- `--match-jad PATH` (a JAD, a directory of them, or `@FILE` listing them)
  takes out the jar each JAD describes: the size `MIDlet-Jar-Size` gives,
  and among several of that size the one whose file name holds
  `MIDlet-Name` or the `MIDlet-1` class in braces (`{cpu}`, the way
  collections name jars). The jar taken out must then have the JAD's
  `MIDlet-Version` and class; a name that differs (another encoding) is
  only noted.

Members go to `DIR/extracted/` with their paths. Each is checked: its size
and the CRC-32 of the listing (our own count, the exit code of 7z is not
trusted), and a jar must be a zip that opens with `META-INF/MANIFEST.MF`.
Filters — `--midlet-class C` (a `MIDlet-n` of class C whose `C.class` is in
the jar) and `--manifest KEY=REGEX` — reject jars that do not fit: they are
removed and reported as REJECTED, which does not fail the run. A member
that is missing, damaged, not a jar or differs from its JAD does. The
members that passed go into `SHA1SUMS` as `extracted/PATH`.

## A remote 7z (`--remote`)

A solid 7z is a row of blocks (solid folders) packed one after another
after the 32-byte start header, and the headers at its end say which member
lies in which block. `--remote` fetches the start header, the end header and
the packed header it points at into a sparse `DIR/NAME.sparse` of the full
size, lets `7z l` list it, and then fetches for every block with a wanted
member only the packed bytes up to that member's end: in proportion to the
unpacked sizes, a twentieth and 8 MiB more (`--whole-blocks` takes whole
blocks). 7z stops decoding once the members asked for are out, so the zeros
of the sparse file after them are never read. A member that still comes
out short or with a wrong CRC has its block fetched whole and is taken out
again. The archive itself is never checked whole (it is not all there); its
headers are checked by 7z (their CRC) and every member by its CRC-32.

The blocks must end where the packed header starts, as 7-Zip writes them;
an archive laid out otherwise is refused (exit 3), not guessed at.

On `largest-j2me-and-symbian-collection`, `j2me-good(552639).7z` (69.1 GiB,
552 639 members, 50 blocks of 1.1–2.0 GiB): the archive's own "file inside
the archive" links answer `200` with an empty body for it (26.12.2026, three
tries), while its headers are 10.9 MiB; the 53 MobileBASIC jars that the
JADs of `jad(411021).7z` describe lie in 16 blocks, and the prefixes up to
them are 12.8 GiB instead of 69.1.

## Report and exit codes

The report names each file with its mode (`full`, `remote-7z`) and verdict,
the blocks fetched, every JAD with its member and verdict, and every member
with its verdict, size and SHA-1; `--json` gives the same as JSON.

Exit codes: 0 — everything fetched and accepted, every member asked for
taken out and sound (filters may have rejected some); 1 — the run could not
finish (network after all attempts, an HTTP error, no `7z`, a disk error,
another run in the directory): run it again later, nothing is lost; 2 — bad
arguments; 3 — a check failed: a hash or size differs, a file not in the
item, a member missing or damaged, a JAD not found or contradicted, an
archive `--remote` cannot read.

Progress lines (`… of …, speed, ETA`) go to standard error every
`--progress-every` seconds (60); run it under `systemd-run --user` or
`nohup` with a log to let it outlive the terminal.

## Rules for archives

Only static reading of names, manifests and checksums; only versions that
are no longer sold.
