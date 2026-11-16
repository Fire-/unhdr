# jxr-fix

Repairs HDR `.jxr` screenshots (NVIDIA overlay / Windows Game Bar) whose normal SDR frame was
mislabeled as HDR10 (BT.2020 PQ) and expanded to scRGB, which makes them look blown out and
oversaturated. The fix is the exact inverse of that expansion, not a tone-map, so the PNG holds
the original frame.

Genuine HDR captures are detected and skipped: in a mislabeled frame every full-white pixel
(HUD text, UI) lands at 10,000 nits, which real HDR output practically never does.

## Use (Windows x64)

Drag files or folders onto `jxr-fix.exe`, or:

```
jxr-fix [--dry-run] [--force] [--overwrite] [-d 8|full|both] [-o <dir>] <file.jxr | folder>...
```

For each mislabeled JXR it writes, next to the JXR (or into `-o`):

- `<name>.png`: 8-bit, small enough to share (Discord's 20 MB cap)
- `<name>.10bit.png`: the full source depth, stored as 16-bit PNG with an `sBIT` chunk of 10

Both copy the JXR's created/modified/accessed times so they sort next to it. The JXR is never
modified and existing PNGs are not overwritten without `--overwrite`.

## Build (from macOS)

Cross-compiles to `x86_64-pc-windows-msvc` with the pinned Rust (mise.toml), `rust-lld`, and the
MSVC CRT / Windows SDK libraries splatted by xwin into `~/code/vendor/xwin-msvc`:

```sh
mise run build                   # cargo fetch (network), then an offline --locked release build + sha256
mise x -- cargo test --release   # color math tests, run on the host
```

The build is reproducible (same sources give a byte-identical exe) and statically links the C
runtime, so the exe needs nothing else installed.

## License

PolyForm Noncommercial 1.0.0, see [LICENSE](LICENSE).

The exe includes code from third-party crates under permissive licenses (MIT, Apache-2.0,
Zlib, 0BSD): `png`, `flate2`, `miniz_oxide`, `zlib-rs`, `fdeflate`, `crc32fast`,
`simd-adler32`, `adler2`, `bitflags`, `cfg-if`, and the `windows` crate family. Their license
texts ship with each crate's source; run `cargo metadata` for the exact versions. It also
statically links the Microsoft C runtime under the Visual Studio redistribution terms.
