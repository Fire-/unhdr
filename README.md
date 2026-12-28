# unhdr

Fixes NVIDIA captures (overlay screenshots, ShadowPlay / Instant Replay recordings) where a
game's normal SDR picture was saved as HDR10 (BT.2020 PQ) by mistake. Screenshots come out blown
out with neon colors; recordings look washed out or wrong in most players. unhdr undoes the
mislabel exactly instead of tone-mapping, so you get back the frame the game drew.

## Am I affected?

It happens when a game renders SDR while Windows HDR is on and the NVIDIA overlay captures it as
HDR.

- **Screenshots** (`.jxr`): blown-out highlights and neon colors in the Photos app or any HDR
  viewer.
- **Recordings** (`.mp4`): washed out, too red, or too bright in players and after uploading.

| | Broken capture | After unhdr |
|---|---|---|
| Screenshot (Fortnite) | ![broken screenshot](docs/img/screenshot-broken.jpg) | ![fixed screenshot](docs/img/screenshot-fixed.jpg) |
| Recording (Marvel Rivals) | ![broken recording](docs/img/video-broken.jpg) | ![fixed recording](docs/img/video-fixed.jpg) |

Games that really output HDR (Control, for example) capture correctly. unhdr detects those and
leaves them alone: in a mislabeled frame every full-white pixel (HUD text, UI) lands at 10,000
nits, which real HDR practically never does.

![real HDR recording, Control](docs/img/video-real-hdr.jpg)

`samples/` holds a small cropped example of each case: `broken-fortnite.jxr`,
`broken-marvel-rivals.mp4`, and `real-hdr-control.mp4` (the frame above).

## Quick start (Windows x64)

1. Download `unhdr.exe` from [Releases](https://github.com/Fire-/unhdr/releases) and check
   it against the SHA-256 listed there (`certutil -hashfile unhdr.exe SHA256`). Or build it
   yourself (see [Build](#build-from-macos)); the same commit gives the same bytes.
2. For videos, set up ffmpeg (see [Videos](#videos-mp4)). Screenshots need nothing else.
3. Drag files or folders onto `unhdr.exe`, or run it from a terminal. To see what it would do
   without writing anything:

   ```
   unhdr --dry-run <folder>
   ```

Each file gets a verdict:

- **mislabeled SDR**: fixed.
- **real HDR**: skipped.
- **uncertain** (videos only): only a few sampled frames look mislabeled, so it's skipped. Check
  it yourself and use `--force` if it is broken.

Sources are never modified. Outputs go next to each source (or into `--out`), keep the source's
created, modified, and accessed times so they sort next to it, and are never overwritten without
`--overwrite`. Folders are searched recursively.

## Options

```
unhdr [options] <file.jxr | file.mp4 | folder>...
```

| Option | What it does |
|---|---|
| `-o, --out <dir>` | Write outputs into `<dir>` instead of next to each source |
| `-d, --depth <d>` | Screenshots: `8`, `full`, or `both` (default `both`) |
| `-n, --dry-run` | Analyze and report only; write nothing |
| `-f, --force` | Also convert files skipped as real HDR or uncertain |
| `--overwrite` | Replace existing outputs |
| `--ffmpeg <path>` | `ffmpeg.exe`, or the folder holding ffmpeg and ffprobe |
| `--encoder <e>` | Videos: `auto`, `nvenc`, or `cpu` (default `auto`: NVENC if it works, else the CPU) |
| `-V, --version` | Show the version and the commit it was built from; include it in bug reports |

## Screenshots (`.jxr`)

The fix is the exact inverse of the scRGB expansion Windows applied. For each mislabeled JXR it
writes:

- `<name>.png`: 8-bit, small enough to share.
- `<name>.10bit.png`: the full source depth, stored as 16-bit PNG with an `sBIT` chunk of 10.
  When the source depth can't be determined it is `<name>.16bit.png` instead. An 8-bit source
  only gets `<name>.png`.

## Videos (`.mp4`)

Affected recordings are HEVC Main10 tagged BT.2020 PQ, but hold limited-range BT.709 SDR
pictures. Only HDR-tagged videos are examined; 16 frames of each are sampled to tell mislabeled
SDR from real HDR. Each mislabeled video becomes `<name>.sdr.mp4`, matching what ShadowPlay
records for SDR: 8-bit BT.709 H.264 at the source's keyframe spacing, no B-frames, original frame
timing, all audio tracks copied. With NVENC it matches the source's video bitrate and switches to HEVC above 4096 pixels wide or tall (H.264 NVENC's limit). On the CPU
it uses x264 at CRF 18, which looks the same as the source, capped at twice the source's bitrate,
and stays H.264 at any size. Before the output is kept, its frame count, frame timing, duration,
audio tracks, and colour tags are checked, and it must carry no HDR metadata (mastering display, light level,
HDR10+, Dolby Vision), which players would otherwise act on.

Setup:

1. Download `ffmpeg-n8.1-latest-win64-gpl-8.1.zip` from
   [FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/latest).
2. Copy `bin\ffmpeg.exe` and `bin\ffprobe.exe` from it next to `unhdr.exe`. Copies on `PATH`
   or given with `--ffmpeg` work too.
3. Encoding uses NVENC on an NVIDIA GPU, which ShadowPlay users have. Without one (or with
   `--encoder cpu`) it uses x264 on the CPU, which is several times slower. The `lgpl` builds
   leave out x264, so they can only use NVENC.

Use the 8.1 build unless your NVIDIA driver is 610 or newer: the `master` and 9.x builds use
NVENC API 13.1 and fail on older drivers with "Driver does not support the required nvenc API
version". Any ffmpeg 7.0 or newer with NVENC or libx264 works. Older versions copy the source's
HDR metadata into the output, so unhdr rejects their encodes.

A 6-minute 4K120 clip takes about 7.5 minutes on an RTX 3090.

Why not keep 10-bit: the source's extra precision is SDR precision, not extra range, and VLC 3
shows 10-bit SDR HEVC too dark. 8-bit with dithering looks the same and plays everywhere.

<details>
<summary>Checking a recording's tags with ffprobe</summary>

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

A mislabeled recording and a real HDR one both look like this:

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
the pictures, which is what `unhdr --dry-run` checks.

</details>

## Build (from macOS)

Cross-compiles to `x86_64-pc-windows-msvc` with the pinned Rust (mise.toml), `rust-lld`, and the
MSVC CRT / Windows SDK libraries splatted by xwin into `~/code/vendor/xwin-msvc`:

```sh
mise run build   # cargo fetch (network), then an offline --locked release build + sha256
mise run check   # rustfmt, clippy, and the tests that run on the host
```

The end-to-end tests on `samples/` need ffmpeg, and Windows for screenshots; see [AGENTS.md](AGENTS.md)
for how to run them and for the rest of the development process.

The build is reproducible: the same commit gives a byte-identical exe. It statically links the C
runtime, so the exe needs nothing else installed for screenshots.

## License

PolyForm Noncommercial 1.0.0, see [LICENSE](LICENSE).

The exe includes code from third-party crates under permissive licenses (MIT, Apache-2.0,
Zlib, 0BSD): `png`, `flate2`, `miniz_oxide`, `zlib-rs`, `fdeflate`, `crc32fast`,
`simd-adler32`, `adler2`, `bitflags`, `cfg-if`, and the `windows` crate family. Their license
texts ship with each crate's source; run `cargo metadata` for the exact versions. It also
statically links the Microsoft C runtime under the Visual Studio redistribution terms. ffmpeg is
run as a separate program and is not included.
