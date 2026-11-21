# unhdr: agent rules

unhdr fixes NVIDIA captures whose SDR frames were mislabeled as HDR10: JXR screenshots
(decoded with Windows Imaging Component) and ShadowPlay mp4 recordings (re-encoded with
ffmpeg: NVENC, else x264 on the CPU). The fix undoes the mislabel exactly; it never tone-maps. Real HDR is
detected and left alone. The Windows x64 exe is cross-compiled from macOS and the build is
reproducible: the same commit gives a byte-identical exe.

## Glossary

- **PQ**: SMPTE ST 2084, the HDR10 transfer curve (code value to nits, up to 10,000).
- **HDR10**: BT.2020 primaries + PQ. "Mislabeled" means SDR BT.709 pictures tagged or
  converted as HDR10, so SDR white lands at 10,000 nits.
- **scRGB**: Windows' linear BT.709 float format, 1.0 = 80 nits. HDR JXR screenshots store it.
- **SdrInPq / RealHdr / Unsure**: the detection verdicts (core.rs for JXR, video.rs for mp4),
  shown to users as "mislabeled SDR", "real HDR", and "uncertain". Unsure exists only for mp4.

## Ways to hurt yourself

1. Never modify input captures, and never write into fire's real capture folders
   (their `Videos\Captures` folders) except as the explicit output of a fix fire asked for.
2. Compiling never touches the network. `fetch` is the only networked step; `build` and
   `build-tests` run it first, and every compile is `--locked --offline` with `deny_net`.
3. Don't bump the pinned Rust (mise.toml), the xwin CRT/SDK, or crate versions without saying
   so: each changes the exe's bytes. Run `mise run repro` after any such change.
4. On the Windows test PC: work only in a scratch folder you create, delete it when done,
   and never kill processes by name.
5. Never commit real captures. Samples are small crops checked for player names, chat, and UIDs.

## Where code lives

- `src/main.rs`: CLI, folder walk, JXR path, video orchestration, WIC decoder (`platform`).
- `src/core.rs`: PQ / colour math, JXR analysis and classification.
- `src/video.rs`: ffprobe probe, frame sampling, verdict, encode plan, progress output.
- `tests/samples.rs` + `samples/`: end-to-end runs of the exe on cropped captures.

A change to colour handling or detection must cover both the JXR path and the mp4 path.

## Tasks

| Task | What |
|---|---|
| `mise run fetch` | Download crate sources (the only networked task) |
| `mise run build` | Fetch, then offline release build; prints the exe's sha256 |
| `mise run check` | rustfmt, clippy `-D warnings` (host + Windows target), host tests |
| `mise run build-tests` | Fetch, then Windows build of `tests/samples.rs` into `target/tests` |
| `mise run samples` | The sample tests macOS can run (all video tests, CPU encode; needs ffmpeg on `PATH`) |
| `mise run repro` | Two fresh builds must be byte-identical; run before a release |

The pre-commit hook runs `mise run check`. Enable it once per clone with
`git config core.hooksPath .githooks`. Never commit with `--no-verify`.

## Verifying

- `mise run check` before every commit. It is proof for the host-testable logic only.
- `tests/samples.rs` needs Windows (JXR) and ffmpeg with libx264 and libx265, plus ffprobe
  (video). Encodes use NVENC where it works, else the CPU, so only the Windows PC covers NVENC.
  `mise run samples` runs all the video tests on the Mac. For the full set, copy `target/tests/x86_64-pc-windows-msvc/release/unhdr.exe`,
  `deps/samples-*.exe` from that same folder, and `samples/` side by side into one scratch
  folder on a Windows PC with ffmpeg on `PATH`, run `samples-<hash>.exe --include-ignored
  --test-threads 1`, then delete the folder.
- Run the sample tests for any change to decoding, detection, encoding, or CLI output.
- Report what ran, what failed, and what was skipped, with the tested exe's `--version` line
  (it names the commit; `-dirty` means uncommitted changes). If the Windows tests could not run
  (test PC asleep or unreachable), say "not run", never "passed".
- Write a failing test first for logic bugs, at the lowest layer that shows the bug. Extend an
  existing test before adding a new one. No sleeps or retries in tests.

## Commits

- `type(scope): subject` (types: fix, feature, test, style, refactor, document, comfort, build,
  task); body lines indented two spaces, not hard-wrapped; say the problem, then the fix.
- Stage files by name; no `git add -A`. Never stash, reset, or clean work that isn't yours.
- A new crate in the exe must be added to the license list in README.md.

## Docs and taste

- README.md is for users: what it fixes, how to tell, usage, build. Contributor process lives here.
- Write docs only for what the code can't show; rewrite outdated text instead of appending.
- No plans or scratch notes in the repo.
- Comments only for a reason the code can't show, a few lines at most.
- No new dependencies for things the standard library does: every crate ships in the exe.
