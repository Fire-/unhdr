# jxr-fix

Repairs NVIDIA captures (overlay screenshots, ShadowPlay / Instant Replay recordings) whose
normal SDR frames were mislabeled as HDR10 (BT.2020 PQ). Screenshots come out blown out and
oversaturated; recordings look washed out or wrong in most players. The fix undoes the mislabel
rather than tone-mapping, so the output holds the original frame.

Genuine HDR captures are detected and skipped: in a mislabeled frame every full-white pixel
(HUD text, UI) lands at 10,000 nits, which real HDR output practically never does.

## Use (Windows x64)

Drag files or folders onto `jxr-fix.exe`, or:

```
jxr-fix [--dry-run] [--force] [--overwrite] [-d 8|full|both] [-o <dir>] [--ffmpeg <path>] <file | folder>...
```

Outputs copy the source's created/modified/accessed times so they sort next to it. Sources are
never modified, and existing outputs are not overwritten without `--overwrite`.

### Screenshots (`.jxr`)

The fix is the exact inverse of the scRGB expansion Windows applied. For each mislabeled JXR it
writes, next to the JXR (or into `-o`):

- `<name>.png`: 8-bit, small enough to share (Discord's 20 MB cap)
- `<name>.10bit.png`: the full source depth, stored as 16-bit PNG with an `sBIT` chunk of 10

### Videos (`.mp4`)

Affected recordings are HEVC Main10 tagged BT.2020 PQ, but hold limited-range BT.709 SDR
pictures. Only HDR-tagged videos are examined; 16 frames are sampled to tell mislabeled SDR
from real HDR. Each mislabeled video becomes `<name>.sdr.mp4`, matching what ShadowPlay records
for SDR: 8-bit BT.709 H.264 (HEVC above 4096 pixels wide or tall) at the source's video
bitrate and keyframe spacing, no B-frames, original frame timing, all audio tracks copied. The
frame count and duration are checked before the output is kept.

Videos need `ffmpeg` and `ffprobe` (5.1 or newer, with the `colorspace` filter and NVENC):
next to `jxr-fix.exe`, on `PATH`, or given with `--ffmpeg`. The Windows builds from
[FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/latest) have both: unzip
`ffmpeg-master-latest-win64-gpl.zip` (or the `lgpl` one) and copy `bin\ffmpeg.exe` and
`bin\ffprobe.exe` next to `jxr-fix.exe`. Encoding uses NVENC, so it needs an
NVIDIA GPU, which ShadowPlay users have. A 6-minute 4K120 clip takes about 7.5 minutes on an
RTX 3090.

Why not keep 10-bit: the source's extra precision is SDR precision, not extra range, and VLC 3
shows 10-bit SDR HEVC too dark. 8-bit with dithering is visually the same and plays everywhere.

## Build (from macOS)

Cross-compiles to `x86_64-pc-windows-msvc` with the pinned Rust (mise.toml), `rust-lld`, and the
MSVC CRT / Windows SDK libraries splatted by xwin into `~/code/vendor/xwin-msvc`:

```sh
mise run build                   # cargo fetch (network), then an offline --locked release build + sha256
mise x -- cargo test --release   # color math and video planning tests, run on the host
```

The build is reproducible (same sources give a byte-identical exe) and statically links the C
runtime, so the exe needs nothing else installed for screenshots.

## License

PolyForm Noncommercial 1.0.0, see [LICENSE](LICENSE).

The exe includes code from third-party crates under permissive licenses (MIT, Apache-2.0,
Zlib, 0BSD): `png`, `flate2`, `miniz_oxide`, `zlib-rs`, `fdeflate`, `crc32fast`,
`simd-adler32`, `adler2`, `bitflags`, `cfg-if`, and the `windows` crate family. Their license
texts ship with each crate's source; run `cargo metadata` for the exact versions. It also
statically links the Microsoft C runtime under the Visual Studio redistribution terms. ffmpeg is
run as a separate program and is not included.
