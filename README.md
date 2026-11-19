# jxr-fix

Repairs NVIDIA captures (overlay screenshots, ShadowPlay / Instant Replay recordings) whose
normal SDR frames were mislabeled as HDR10 (BT.2020 PQ). Screenshots come out blown out and
oversaturated; recordings look washed out or wrong in most players. The fix undoes the mislabel
rather than tone-mapping, so the output holds the original frame.

Genuine HDR captures are detected and skipped: in a mislabeled frame every full-white pixel
(HUD text, UI) lands at 10,000 nits, which real HDR output practically never does.

## Am I affected?

It happens when a game renders SDR while Windows HDR is on and the NVIDIA overlay captures it as
HDR. Symptoms:

- **Screenshots** (`.jxr`): blown-out highlights and neon colors in the Photos app or any HDR
  viewer.
- **Recordings** (`.mp4`): washed out, too red or too bright in players and on upload. Games
  that really output HDR (Control, for example) record correctly and play fine.

| | Broken capture | After jxr-fix |
|---|---|---|
| Screenshot (Fortnite) | ![broken screenshot](docs/img/screenshot-broken.jpg) | ![fixed screenshot](docs/img/screenshot-fixed.jpg) |
| Recording (Marvel Rivals) | ![broken recording](docs/img/video-broken.jpg) | ![fixed recording](docs/img/video-fixed.jpg) |

For recordings, check the video stream's tags:

```
ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,profile,pix_fmt,color_range,color_space,color_transfer,color_primaries -of default=nw=1 clip.mp4
```

A normal SDR recording is 8-bit H.264 tagged BT.709:

```
codec_name=h264
profile=High
pix_fmt=yuv420p
color_range=tv
color_space=bt709
color_transfer=bt709
color_primaries=bt709
```

Both a mislabeled recording and a genuine HDR one look like this:

```
codec_name=hevc
profile=Main 10
pix_fmt=yuv420p10le
color_range=pc
color_space=bt2020nc
color_transfer=smpte2084
color_primaries=bt2020
```

The tags are identical, so they only tell you a file *might* be affected. The difference is in
the pictures: `jxr-fix --dry-run <folder>` samples each HDR-tagged file and reports
`SdrInPq` (mislabeled, will be fixed) or `RealHdr` (left alone) without writing anything.
`samples/` holds a small cropped example of each: `broken-fortnite.jxr`,
`broken-marvel-rivals.mp4`, and `real-hdr-control.mp4` (frame below).

![genuine HDR recording, Control](docs/img/video-real-hdr.jpg)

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
`ffmpeg-n8.1-latest-win64-gpl-8.1.zip` (or the `lgpl` one) and copy `bin\ffmpeg.exe` and
`bin\ffprobe.exe` next to `jxr-fix.exe`. Encoding uses NVENC, so it needs an
NVIDIA GPU, which ShadowPlay users have. The `master` and 9.x builds use NVENC API 13.1, which
needs NVIDIA driver 610 or newer; with an older driver they fail with "Driver does not support
the required nvenc API version", and the 8.1 build works. A 6-minute 4K120 clip takes about 7.5 minutes on an
RTX 3090.

Why not keep 10-bit: the source's extra precision is SDR precision, not extra range, and VLC 3
shows 10-bit SDR HEVC too dark. 8-bit with dithering is visually the same and plays everywhere.

## Build (from macOS)

Cross-compiles to `x86_64-pc-windows-msvc` with the pinned Rust (mise.toml), `rust-lld`, and the
MSVC CRT / Windows SDK libraries splatted by xwin into `~/code/vendor/xwin-msvc`:

```sh
mise run build                   # cargo fetch (network), then an offline --locked release build + sha256
mise x -- cargo test --release   # color math and video planning tests, run on the host
mise run build-tests             # Windows build of tests/samples.rs into target/tests
```

`tests/samples.rs` runs the exe on `samples/`. Its JXR test needs Windows and its video tests
need ffmpeg (and NVENC for the encode one), so on the Mac they are ignored. To run them all,
copy `target/tests/x86_64-pc-windows-msvc/release/jxr-fix.exe`, the `deps/samples-*.exe` next
to it, and `samples/` into one folder on a Windows PC with ffmpeg on `PATH`, then run
`samples-<hash>.exe --include-ignored`.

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
