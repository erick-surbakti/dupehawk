# DupeHawk

A fast disk usage explorer and duplicate finder written in Rust. It scans a folder in
parallel, shows where your space went as a clickable treemap, and finds files that are
exact copies of each other so you can clean them up safely.

Everything runs on your machine. The web UI is served on `127.0.0.1` only and no data
leaves your computer.

## Features

- Parallel scanner with per-folder totals and a list of the largest files
- Treemap you can click through
- Duplicate finder: group by size, hash the first 64 KiB, then hash the whole file with
  BLAKE3. Only files that survive every pass are reported.
- Bulk cleanup with rules: keep the oldest, the newest, the shortest path, or one copy
  inside a folder you prefer. Or pick the copy to keep by hand, group by group.
- Dry run that shows exactly what would happen

## How deletion stays safe

- Files go to the **Recycle Bin**, never straight to permanent deletion.
- One copy in every group always stays. The server refuses a request that tries to remove
  the file marked as the keeper.
- Right before a file is moved, it is compared **byte for byte** with the copy you keep. If
  it changed since the scan, it is skipped.
- The server only accepts paths that belong to a group it reported itself.
- State-changing requests need a random per-run token and a loopback `Host` header, which
  blocks other web pages from driving the local server.

## Usage

```
dupehawk [PATH] [--port N] [--min-size BYTES] [--no-open]
```

`PATH` defaults to the current directory. Your browser opens on `http://127.0.0.1:7878`
unless you pass `--no-open`. Files smaller than `--min-size` (default 1048576 bytes, 1 MiB)
are ignored by the duplicate finder. Pass `--min-size 1` to include everything, at the cost
of a much slower search on big folders.

## Cloud files (OneDrive and similar)

Files that exist only in the cloud are detected and **never opened**, so DupeHawk cannot make
your cloud client download them. They also take no space on your disk, so they are left out
of the totals. The header tells you how many were skipped.

## Known limitations

- The duplicate search starts when you open the Duplicates tab. It shows live progress, but
  on very large folders with many files it can still take minutes. Speed on huge trees is
  still being tuned.
- Hard links to the same data show up as duplicates. Removing one is harmless but frees no
  space.
- Windows is the primary target. The Recycle Bin handling comes from the `trash` crate, which
  also supports other platforms, but only Windows has been tested.

## Build

You need a recent stable Rust toolchain.

```
cargo build --release
./target/release/dupehawk <path>
```

## Releases and website

- Push a tag such as `v0.1.0` and `.github/workflows/release.yml` builds the Windows binary,
  zips it with the README and license, adds a SHA-256 checksum, and publishes it on GitHub
  Releases.
- `site/` is the static landing page (plain HTML and CSS, no build step). To host it on Vercel,
  import this repository and set the Root Directory to `site`.

## License

MIT, see [LICENSE](LICENSE).
