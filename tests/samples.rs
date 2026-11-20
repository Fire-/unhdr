//! End-to-end checks on the cropped captures in `samples/`, run through the
//! real exe. JXR decoding needs Windows; the video checks need ffmpeg and
//! ffprobe, and the encode check an NVIDIA GPU, so those are ignored by default:
//! run them with `--include-ignored` on a machine that has them.
//!
//! The cross-compiled test exe can run on another machine: put it in a folder
//! with `unhdr.exe` and `samples/` and the paths baked in at build time are
//! replaced by ones next to it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn beside_test_exe(name: &str) -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().join(name)
}

fn exe() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_unhdr"));
    if built.is_file() { built } else { beside_test_exe(&format!("unhdr{}", std::env::consts::EXE_SUFFIX)) }
}

fn sample(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples");
    let dir = if dir.is_dir() { dir } else { beside_test_exe("samples") };
    dir.join(name)
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("unhdr-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs unhdr and returns (success, stdout).
fn run(args: &[&std::ffi::OsStr]) -> (bool, String) {
    let out = Command::new(exe()).args(args).stdin(Stdio::null()).output().expect("run unhdr");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.success(), stdout)
}

fn dry_run(name: &str) -> String {
    let (ok, out) = run(&["--dry-run".as_ref(), sample(name).as_os_str()]);
    assert!(ok, "{out}");
    out
}

#[test]
fn version_names_the_package() {
    let (ok, out) = run(&["--version".as_ref()]);
    assert!(ok, "{out}");
    assert!(out.starts_with(concat!("unhdr ", env!("CARGO_PKG_VERSION"), " (")), "{out}");
}

#[test]
fn missing_ffmpeg_fails_the_videos() {
    let dir = scratch("no-ffmpeg");
    std::fs::copy(sample("broken-marvel-rivals.mp4"), dir.join("clip.mp4")).unwrap();
    let (ok, out) = run(&["--dry-run".as_ref(), "--ffmpeg".as_ref(), dir.join("missing").as_os_str(), dir.as_os_str()]);
    assert!(!ok, "{out}");
    assert!(out.contains("ffprobe") && out.contains("1 failed"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(not(windows), ignore = "JXR decoding needs Windows")]
fn screenshot_is_detected_and_fixed() {
    let out = dry_run("broken-fortnite.jxr");
    assert!(out.contains("mislabeled SDR, source 10-bit"), "{out}");
    let dir = scratch("jxr");
    let (ok, out) = run(&["-o".as_ref(), dir.as_os_str(), sample("broken-fortnite.jxr").as_os_str()]);
    assert!(ok, "{out}");
    for (name, depth) in [("broken-fortnite.png", png::BitDepth::Eight), ("broken-fortnite.10bit.png", png::BitDepth::Sixteen)] {
        let r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(dir.join(name)).unwrap())).read_info().unwrap();
        let info = r.info();
        assert_eq!((info.width, info.height, info.bit_depth, info.color_type), (640, 360, depth, png::ColorType::Rgb), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs ffmpeg and ffprobe"]
fn mislabeled_video_is_detected() {
    let out = dry_run("broken-marvel-rivals.mp4");
    assert!(out.contains("mislabeled SDR"), "{out}");
    assert!(out.contains("would fix 1,"), "{out}");
}

#[test]
#[ignore = "needs ffmpeg and ffprobe"]
fn real_hdr_video_is_left_alone() {
    let out = dry_run("real-hdr-control.mp4");
    assert!(out.contains("real HDR  [") && out.contains("skipped: looks like real HDR"), "{out}");
    assert!(out.contains("would fix 0, skipped 1 real HDR"), "{out}");
}

#[test]
#[ignore = "needs ffmpeg, ffprobe, and an NVIDIA GPU"]
fn mislabeled_video_is_reencoded() {
    let dir = scratch("mp4");
    let (ok, out) = run(&["-o".as_ref(), dir.as_os_str(), sample("broken-marvel-rivals.mp4").as_os_str()]);
    assert!(ok, "{out}");
    assert!(out.contains(", 30 frames)"), "{out}");
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,pix_fmt,color_transfer", "-of", "csv=p=0"])
        .arg(dir.join("broken-marvel-rivals.sdr.mp4"))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "h264,yuv420p,bt709");
    let _ = std::fs::remove_dir_all(&dir);
}
