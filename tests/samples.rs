//! End-to-end checks on the cropped captures in `samples/`, run through the
//! real exe. JXR decoding needs Windows and the video checks need ffmpeg and
//! ffprobe (with libx265 for the side data check), so those are ignored by
//! default: run them with `--include-ignored` on a machine that has them.
//! Encodes use NVENC where there is one, else the CPU.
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

/// ffprobe's view of the video stream: colour tags, plus side data on the
/// stream and its first frame.
fn video_tags(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_entries"])
        .arg("stream=codec_name,pix_fmt,color_primaries,color_transfer,color_space,color_range:stream_side_data=side_data_type:frame_side_data=side_data_type")
        .args(["-of", "flat"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_sdr(path: &Path) {
    let tags = video_tags(path);
    for want in [
        "codec_name=\"h264\"",
        "pix_fmt=\"yuv420p\"",
        "color_primaries=\"bt709\"",
        "color_transfer=\"bt709\"",
        "color_space=\"bt709\"",
        "color_range=\"tv\"",
    ] {
        assert!(tags.contains(want), "{want}: {tags}");
    }
    assert!(!tags.contains("Mastering display") && !tags.contains("Content light level"), "{tags}");
}

#[test]
#[ignore = "needs ffmpeg and ffprobe"]
fn mislabeled_video_is_reencoded() {
    for encoder in ["auto", "cpu"] {
        let dir = scratch(&format!("mp4-{encoder}"));
        let (ok, out) =
            run(&["--encoder".as_ref(), encoder.as_ref(), "-o".as_ref(), dir.as_os_str(), sample("broken-marvel-rivals.mp4").as_os_str()]);
        assert!(ok, "{out}");
        assert!(out.contains(", 30 frames)"), "{out}");
        assert_sdr(&dir.join("broken-marvel-rivals.sdr.mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
#[ignore = "needs ffmpeg with libx265, and ffprobe"]
fn hdr_side_data_is_stripped() {
    let dir = scratch("side-data");
    let src = dir.join("hdr.mp4");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=256x256:d=0.5:r=30", "-pix_fmt", "yuv420p10le", "-c:v", "libx265", "-x265-params"])
        .arg("log-level=error:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400")
        .args(["-tag:v", "hvc1"])
        .arg(&src)
        .status()
        .unwrap();
    assert!(made.success());
    assert!(video_tags(&src).contains("Mastering display"), "the source needs HDR side data to strip");
    let (ok, out) = run(&["--force".as_ref(), "--encoder".as_ref(), "cpu".as_ref(), src.as_os_str()]);
    assert!(ok, "{out}");
    assert_sdr(&dir.join("hdr.sdr.mp4"));
    let _ = std::fs::remove_dir_all(&dir);
}
