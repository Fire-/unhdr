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

/// Times of the video frames a player shows, in seconds, sorted, relative to
/// the first. Packets flagged discard are hidden by the file's edit list.
fn frame_times(path: &Path) -> Vec<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    let mut t: Vec<f64> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().split_once(','))
        .filter(|(_, flags)| !flags.contains('D'))
        .filter_map(|(t, _)| t.parse().ok())
        .collect();
    t.sort_by(f64::total_cmp);
    let first = t[0];
    t.iter().map(|x| x - first).collect()
}

fn assert_same_timing(src: &Path, out: &Path) {
    let (a, b) = (frame_times(src), frame_times(out));
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert!((x - y).abs() < 1e-3, "frame {i}: {x:.6}s in, {y:.6}s out");
    }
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
        assert_same_timing(&sample("broken-marvel-rivals.mp4"), &dir.join("broken-marvel-rivals.sdr.mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A made-up HDR10 clip with mastering metadata and ShadowPlay-like uneven
/// frame times (1/120s plus 0, 2, or 4 ms), which an encoder that rounds to
/// the frame rate would put back on an even grid.
#[test]
#[ignore = "needs ffmpeg with libx265, and ffprobe"]
fn hdr_metadata_is_stripped_and_frame_times_kept() {
    let dir = scratch("side-data");
    let src = dir.join("hdr.mp4");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=256x256:d=0.5:r=120"])
        .args(["-vf", "settb=1/90000,setpts='(N/120+mod(N,3)*0.002)/TB'", "-fps_mode", "passthrough", "-enc_time_base:v", "1/90000"])
        .args(["-video_track_timescale", "90000", "-pix_fmt", "yuv420p10le", "-c:v", "libx265", "-x265-params"])
        .arg("log-level=error:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400")
        .args(["-tag:v", "hvc1"])
        .arg(&src)
        .status()
        .unwrap();
    assert!(made.success());
    assert!(video_tags(&src).contains("Mastering display"), "the source needs HDR side data to strip");
    assert!((frame_times(&src)[1] - (1.0 / 120.0 + 0.002)).abs() < 1e-4, "the source needs uneven frame times");
    for encoder in ["auto", "cpu"] {
        let o = dir.join(encoder);
        let (ok, out) = run(&["--force".as_ref(), "--encoder".as_ref(), encoder.as_ref(), "-o".as_ref(), o.as_os_str(), src.as_os_str()]);
        assert!(ok, "{out}");
        assert_sdr(&o.join("hdr.sdr.mp4"));
        assert_same_timing(&src, &o.join("hdr.sdr.mp4"));
    }
    // A stream-copied trim that starts between keyframes keeps the frames
    // before the cut, hidden by an edit list. Only the shown frames come out.
    let trimmed = dir.join("trimmed.mp4");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-ss", "0.1", "-i"])
        .arg(&src)
        .args(["-c", "copy"])
        .arg(&trimmed)
        .status()
        .unwrap();
    assert!(made.success());
    let shown = frame_times(&trimmed).len();
    assert!((1..60).contains(&shown), "the trim needs hidden frames: {shown} of 60 shown");
    let o = dir.join("trimmed");
    let (ok, out) = run(&["--force".as_ref(), "-o".as_ref(), o.as_os_str(), trimmed.as_os_str()]);
    assert!(ok, "{out}");
    assert!(out.contains(&format!(", {shown} frames)")), "{out}");
    assert_same_timing(&trimmed, &o.join("trimmed.sdr.mp4"));
    let _ = std::fs::remove_dir_all(&dir);
}
