# DupeHawk

A fast disk usage explorer written in Rust. It scans a folder in parallel and shows
where your space went as a clickable treemap in your browser.

Everything runs on your machine. The web UI is served on `127.0.0.1` only and no
data leaves your computer.

## Status

Early work in progress.

- [x] Parallel scanner with per-folder totals
- [x] Treemap you can click through, plus a list of the largest files
- [ ] Duplicate file finder (size, then BLAKE3 hash, then byte-for-byte check)
- [ ] Safe cleanup: Recycle Bin only, dry run, never removes the last copy
- [ ] Prebuilt Windows binaries on GitHub Releases

## Usage

```
dupehawk [PATH] [--port N] [--no-open]
```

`PATH` defaults to the current directory. Your browser opens on `http://127.0.0.1:7878`
unless you pass `--no-open`.

## Build

You need a recent stable Rust toolchain.

```
cargo build --release
./target/release/dupehawk <path>
```

## License

MIT, see [LICENSE](LICENSE).
