# `brighella fetch-ia` — files of an Internet Archive record, proved to be the record's

```
brighella fetch-ia IDENTIFIER [--file NAME]… [--glob PAT]… --out DIR [--note TEXT] [--timeout SECS]
```

Taking a file from archive.org by hand means: read the record's metadata,
download, compare the SHA-1 with the metadata, write down where the file
came from and on what terms. `fetch-ia` does all of it in one go.

* The record's metadata is read from `https://archive.org/metadata/IDENTIFIER`
  (and kept in `DIR/.IDENTIFIER.metadata.json`: what the sums were checked
  against). An empty answer is "no such record", a dark record is said so.
* No `--file` and no `--glob`: the record's files are listed (name, size,
  SHA-1) and nothing is downloaded.
* `--file NAME` (the exact name in the record, repeatable) and `--glob PAT`
  (`*` and `?`, matched against the whole name, repeatable) choose files; a
  name the record lacks or a pattern matching nothing is a usage error.
* Each file is downloaded with curl from
  `https://archive.org/download/IDENTIFIER/NAME` into `NAME.part`: a part
  left by an earlier run is resumed, a download slower than 1 KiB/s for a
  minute or longer than `--timeout` (default 3600 s) stops. A file already
  in `DIR` with the record's SHA-1 is not downloaded again. The client name
  is a plain `brighella-fetch-ia/VERSION`, nothing personal.
* The file is checked against the metadata: **SHA-1**, and the **size** and
  **MD5** when the record gives them. A mismatch renames the download to
  `NAME.bad`. `.zip` and `.jar` files are read through to their end, every
  entry's CRC checked; a zip that matches the record but is broken is kept
  and reported `BROKEN` (the upload itself is damaged). A record without a
  SHA-1 for the file leaves it `UNVERIFIED`.
* `DIR/SHA1SUMS` (the `sha1sum -c` format) gets a line for each proved file;
  lines of other files from earlier runs stay.
* `DIR/SOURCE.txt` gets a section per run: the identifier, the record and
  metadata URLs, the record's title, the date (UTC), the `--note` (the terms
  for these files, for example "local only, static analysis, only names go
  out"), and for every file its URL, size, SHA-1, MD5 and verdict.

Nothing downloaded is run or unpacked.

Exit codes: 0 when every chosen file is proved (or the list was asked for);
1 when a file is `BAD`, `BROKEN`, `UNVERIFIED` or failed to download; 2 on a
usage error, an unknown record, or no network (curl cannot resolve the name
or connect: said as "no network", not as a bad file).

```
brighella fetch-ia test_j2me --glob 'test_dawnstar_*.jar' --out ~/build/twin-dawnstar \
    --note "local only, static analysis, only names go out"
```

`--base-url URL` (default `https://archive.org`) and `--curl PATH` exist for
the tests, which serve a recorded record from a local HTTP server.
