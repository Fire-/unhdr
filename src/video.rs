//! Video mode: ShadowPlay HDR recordings whose SDR frames were stored as HEVC
//! Main10 tagged BT.2020 PQ. Detection samples frames; the fix re-encodes to
//! the 8-bit BT.709 H.264 that ShadowPlay writes for SDR, with the source's own
//! bitrate and keyframe spacing. Decoding and encoding go through ffmpeg.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Frames sampled for detection, spread evenly over the clip.
pub const SAMPLES: usize = 16;
/// A frame is "hot" when this share of its pixels sits above ~4,000 nits. An SDR
/// frame read as PQ puts HUD text and other full white there; the real HDR
/// recordings measured never put a single pixel there.
pub const HOT_SHARE: f64 = 0.0005;
/// Luma at or above this limited-range code value is above ~4,000 nits.
pub fn hot_code() -> u16 {
    (64.0 + 876.0 * crate::core::pq_encode(0.4)).round() as u16
}
/// ShadowPlay stores limited-range luma even when the file says full range. A
/// sampled frame with this share of pixels below code 40 means the data
/// really is full range.
pub const FULL_RANGE_SHARE: f64 = 0.002;
/// H.264 NVENC's maximum frame width and height.
pub const H264_MAX_DIM: u32 = 4096;

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Tools {
    /// `--ffmpeg` (the exe or its folder), else next to this exe, else PATH.
    pub fn find(over: Option<&Path>) -> Tools {
        let exe = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let dir = match over {
            Some(p) if p.is_dir() => Some(p.to_path_buf()),
            Some(p) => p.parent().map(Path::to_path_buf),
            None => {
                std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).filter(|d| d.join(exe("ffmpeg")).is_file())
            }
        };
        match dir {
            Some(d) => Tools { ffmpeg: d.join(exe("ffmpeg")), ffprobe: d.join(exe("ffprobe")) },
            None => Tools { ffmpeg: "ffmpeg".into(), ffprobe: "ffprobe".into() },
        }
    }

    /// Fails when either tool can't be started or doesn't run.
    pub fn check(&self) -> Result<(), String> {
        for p in [&self.ffprobe, &self.ffmpeg] {
            run_capture(Command::new(p).arg("-version"))?;
        }
        Ok(())
    }
}

/// Parses ffprobe's `-of flat` output (`a.b.c="value"` lines).
pub fn parse_flat(s: &str) -> HashMap<String, String> {
    s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string())).collect()
}

#[derive(Debug, Clone)]
pub struct Probe {
    pub codec: String,
    pub pix_fmt: String,
    pub transfer: String,
    pub width: u32,
    pub height: u32,
    /// Container duration in seconds; `None` when ffprobe reports none.
    pub duration: Option<f64>,
    pub video_bitrate: Option<u64>,
    pub frames: Option<u64>,
    pub audio_streams: usize,
}

impl Probe {
    pub fn pq_tagged(&self) -> bool {
        self.transfer == "smpte2084"
    }
}

pub fn probe_from_flat(m: &HashMap<String, String>) -> Option<Probe> {
    let mut video = None;
    let (mut audio_streams, mut audio_bitrate) = (0, 0u64);
    for i in 0.. {
        let k = |f: &str| format!("streams.stream.{i}.{f}");
        let Some(kind) = m.get(&k("codec_type")) else { break };
        match kind.as_str() {
            "video" if video.is_none() => video = Some(i),
            "audio" => {
                audio_streams += 1;
                audio_bitrate += m.get(&k("bit_rate")).and_then(|v| v.parse().ok()).unwrap_or(0);
            }
            _ => {}
        }
    }
    let i = video?;
    let get = |f: &str| m.get(&format!("streams.stream.{i}.{f}")).cloned().unwrap_or_default();
    let num = |f: &str| get(f).parse::<u64>().ok();
    let format_bitrate = m.get("format.bit_rate").and_then(|v| v.parse::<u64>().ok());
    Some(Probe {
        codec: get("codec_name"),
        pix_fmt: get("pix_fmt"),
        transfer: get("color_transfer"),
        width: num("width")? as u32,
        height: num("height")? as u32,
        duration: m.get("format.duration").and_then(|v| v.parse::<f64>().ok()).filter(|&d| d > 0.0),
        video_bitrate: num("bit_rate").or(format_bitrate.map(|b| b.saturating_sub(audio_bitrate))),
        frames: num("nb_frames"),
        audio_streams,
    })
}

fn run_capture(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let prog = Path::new(cmd.get_program()).display().to_string();
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("run {prog}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{prog} failed ({}): {}", out.status, err.trim()));
    }
    Ok(out.stdout)
}

pub fn probe(t: &Tools, path: &Path) -> Result<Probe, String> {
    let out = run_capture(
        Command::new(&t.ffprobe)
            .args(["-v", "error", "-show_entries"])
            .arg("stream=codec_type,codec_name,pix_fmt,width,height,color_transfer,bit_rate,nb_frames:format=duration,bit_rate")
            .args(["-of", "flat"])
            .arg(path),
    )?;
    probe_from_flat(&parse_flat(&String::from_utf8_lossy(&out))).ok_or_else(|| "no video stream".into())
}

/// Most common distance between keyframes in the first few seconds.
pub fn gop_from_flags(flags: &str) -> Option<u32> {
    let keys: Vec<usize> = flags.lines().enumerate().filter(|(_, l)| l.starts_with('K')).map(|(i, _)| i).collect();
    let mut gaps: Vec<u32> = keys.windows(2).map(|w| (w[1] - w[0]) as u32).collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied()
}

pub fn gop(t: &Tools, path: &Path) -> Option<u32> {
    let out = run_capture(
        Command::new(&t.ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+4", "-show_entries", "packet=flags", "-of", "csv=p=0"])
            .arg(path),
    )
    .ok()?;
    gop_from_flags(&String::from_utf8_lossy(&out))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    /// Share of pixels above ~4,000 nits (see `hot_code`).
    pub hot: f64,
    /// Share of pixels below limited-range black (code 40).
    pub below_black: f64,
}

pub fn frame_stats(luma: &[u16], hot_code: u16) -> FrameStats {
    let n = luma.len().max(1) as f64;
    let hot = luma.iter().filter(|&&y| y >= hot_code).count() as f64;
    let low = luma.iter().filter(|&&y| y < 40).count() as f64;
    FrameStats { hot: hot / n, below_black: low / n }
}

/// `Ok(None)` when ffmpeg finds no frame at or after `at`.
fn sample_frame(t: &Tools, path: &Path, at: f64, w: u32, h: u32) -> Result<Option<FrameStats>, String> {
    let mut child = Command::new(&t.ffmpeg)
        .args(["-nostdin", "-v", "error", "-ss", &format!("{at:.3}"), "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf", "extractplanes=y", "-f", "rawvideo", "-pix_fmt", "gray10le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("run {}: {e}", t.ffmpeg.display()))?;
    let mut bytes = Vec::with_capacity(w as usize * h as usize * 2);
    child.stdout.take().expect("piped").read_to_end(&mut bytes).map_err(|e| format!("read frame: {e}"))?;
    let _ = child.wait();
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() != w as usize * h as usize * 2 {
        return Err(format!("frame at {at:.1}s: got {} bytes, expected {}", bytes.len(), w as usize * h as usize * 2));
    }
    let luma: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&b| u16::from_le_bytes(b)).collect();
    Ok(Some(frame_stats(&luma, hot_code())))
}

/// Seek targets spread evenly over the clip. The last frame starts one frame
/// before the end, and on very short clips a seek past it finds nothing.
pub fn sample_times(duration: f64, frames: Option<u64>) -> Vec<f64> {
    let frame = frames.filter(|&n| n > 0).map_or(0.0, |n| duration / n as f64);
    let last = (duration - 2.0 * frame).max(0.0);
    (0..SAMPLES).map(|i| (duration * (i as f64 + 0.5) / SAMPLES as f64).min(last)).collect()
}

pub fn sample(t: &Tools, path: &Path, p: &Probe, duration: f64) -> Result<Vec<FrameStats>, String> {
    let times = sample_times(duration, p.frames);
    let mut results: Vec<Result<Option<FrameStats>, String>> = Vec::new();
    // Four decoders at once: each 4K frame is 16 MB and seeking dominates.
    for chunk in times.chunks(4) {
        std::thread::scope(|s| {
            let hs: Vec<_> = chunk.iter().map(|&at| s.spawn(move || sample_frame(t, path, at, p.width, p.height))).collect();
            results.extend(hs.into_iter().map(|h| h.join().expect("sampler panicked")));
        });
    }
    let frames: Vec<FrameStats> = results.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect();
    if frames.len() < SAMPLES / 2 {
        return Err(format!("only {} of {SAMPLES} sampled frames decoded", frames.len()));
    }
    Ok(frames)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// SDR frames read as PQ throughout: fix it.
    SdrInPq,
    /// No sampled frame has SDR-style highlights: real HDR, leave it.
    RealHdr,
    /// Some hot frames, not enough to be sure.
    Unsure,
}

pub fn verdict(frames: &[FrameStats]) -> Verdict {
    let hot = frames.iter().filter(|f| f.hot >= HOT_SHARE).count();
    if hot == 0 {
        Verdict::RealHdr
    } else if hot * 4 >= frames.len() && hot >= 2 {
        Verdict::SdrInPq
    } else {
        Verdict::Unsure
    }
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::SdrInPq => "mislabeled SDR",
            Verdict::RealHdr => "real HDR",
            Verdict::Unsure => "uncertain",
        }
    }
}

pub fn full_range(frames: &[FrameStats]) -> bool {
    frames.iter().any(|f| f.below_black >= FULL_RANGE_SHARE)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub hevc: bool,
    pub bitrate: u64,
    pub gop: Option<u32>,
    pub full_range: bool,
}

impl Plan {
    pub fn new(p: &Probe, gop: Option<u32>, full_range: bool) -> Plan {
        Plan {
            hevc: p.width > H264_MAX_DIM || p.height > H264_MAX_DIM,
            // ShadowPlay's own SDR default when the file has no bitrate at all.
            bitrate: p.video_bitrate.filter(|&b| b > 0).unwrap_or(50_000_000),
            gop,
            full_range,
        }
    }

    pub fn describe(&self) -> String {
        format!(
            "{} 8-bit BT.709, {:.1} Mbps, {}, {}-range input",
            if self.hevc { "HEVC" } else { "H.264" },
            self.bitrate as f64 / 1e6,
            self.gop.map_or("encoder-default keyframes".into(), |g| format!("keyframe every {g} frames")),
            if self.full_range { "full" } else { "limited" },
        )
    }

    /// ffmpeg arguments between the input and the output path.
    pub fn args(&self) -> Vec<String> {
        let irange = if self.full_range { "pc" } else { "tv" };
        let b = self.bitrate;
        let mut a: Vec<String> = ["-map", "0:v:0", "-map", "0:a?", "-map_metadata", "0", "-vf"].map(String::from).to_vec();
        // Only the YCbCr matrix is wrong: the pixels are BT.709 SDR already.
        a.push(format!(
            "colorspace=all=bt709:ispace=bt2020ncl:iprimaries=bt709:itrc=bt709:irange={irange}:range=tv:format=yuv420p:dither=fsb"
        ));
        a.extend(["-fps_mode", "passthrough"].map(String::from));
        if self.hevc {
            a.extend(["-c:v", "hevc_nvenc", "-profile:v", "main", "-tag:v", "hvc1"].map(String::from));
        } else {
            a.extend(["-c:v", "h264_nvenc", "-profile:v", "high"].map(String::from));
        }
        a.extend(["-preset", "p4", "-tune", "hq", "-rc", "vbr", "-bf", "0", "-refs", "1"].map(String::from));
        a.extend(["-b:v".into(), b.to_string(), "-maxrate".into(), (b + b / 10).to_string(), "-bufsize".into(), b.to_string()]);
        if let Some(g) = self.gop {
            a.extend(["-g".into(), g.to_string()]);
        }
        a.extend(
            ["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv", "-c:a", "copy", "-f", "mp4"]
                .map(String::from),
        );
        a
    }
}

/// Encode progress text. A console gets one line redrawn in place; a pipe or
/// log file keeps every \r update, so it gets a plain line every 10% instead.
pub struct Progress {
    pub tty: bool,
    last: Option<f64>,
}

impl Progress {
    pub fn new(tty: bool) -> Progress {
        Progress { tty, last: None }
    }

    pub fn update(&mut self, pct: f64, speed: &str) -> Option<String> {
        let shown = if self.tty { (pct * 10.0).floor() / 10.0 } else { (pct / 10.0).floor() * 10.0 };
        if self.last == Some(shown) {
            return None;
        }
        self.last = Some(shown);
        Some(if self.tty { format!("\r  encoding {shown:5.1}%  {speed:>7}   ") } else { format!("  encoding {shown:3.0}%  {speed}\n") })
    }
}

/// Runs the encode, drawing a progress line from ffmpeg's `-progress` output.
pub fn encode(t: &Tools, src: &Path, dest: &Path, plan: &Plan, duration: f64) -> Result<(), String> {
    let mut child = Command::new(&t.ffmpeg)
        .args(["-nostdin", "-hide_banner", "-v", "error", "-nostats", "-progress", "pipe:1", "-y", "-i"])
        .arg(src)
        .args(plan.args())
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("run {}: {e}", t.ffmpeg.display()))?;
    let mut progress = Progress::new(std::io::stdout().is_terminal());
    let mut speed = String::new();
    for line in BufReader::new(child.stdout.take().expect("piped")).lines().map_while(Result::ok) {
        if let Some(v) = line.strip_prefix("speed=") {
            speed = v.trim().to_string();
        } else if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
            let pct = (us / 1e6 / duration * 100.0).clamp(0.0, 100.0);
            if let Some(s) = progress.update(pct, &speed) {
                print!("{s}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }
        }
    }
    if progress.tty {
        println!();
    }
    let status = child.wait().map_err(|e| format!("wait for ffmpeg: {e}"))?;
    if !status.success() {
        return Err(format!("ffmpeg failed ({status})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAT: &str = r#"streams.stream.0.index=0
streams.stream.0.codec_name="hevc"
streams.stream.0.codec_type="video"
streams.stream.0.width=3840
streams.stream.0.height=2160
streams.stream.0.pix_fmt="yuv420p10le"
streams.stream.0.color_transfer="smpte2084"
streams.stream.0.bit_rate="71690054"
streams.stream.0.nb_frames="43199"
streams.stream.1.codec_type="audio"
streams.stream.1.bit_rate="195949"
streams.stream.2.codec_type="audio"
streams.stream.2.bit_rate="117375"
format.duration="360.063208"
format.bit_rate="72016950"
"#;

    #[test]
    fn parses_shadowplay_probe() {
        let p = probe_from_flat(&parse_flat(FLAT)).unwrap();
        assert!(p.pq_tagged());
        assert_eq!((p.width, p.height, p.frames, p.audio_streams), (3840, 2160, Some(43199), 2));
        assert_eq!(p.video_bitrate, Some(71_690_054));
        assert!((p.duration.unwrap() - 360.063208).abs() < 1e-9);
    }

    #[test]
    fn missing_duration_is_none() {
        let p = probe_from_flat(&parse_flat(&FLAT.replace("format.duration=\"360.063208\"\n", ""))).unwrap();
        assert_eq!(p.duration, None);
        let p = probe_from_flat(&parse_flat(&FLAT.replace("360.063208", "N/A"))).unwrap();
        assert_eq!(p.duration, None);
    }

    #[test]
    fn falls_back_to_container_bitrate_minus_audio() {
        let flat = FLAT.replace("streams.stream.0.bit_rate=\"71690054\"\n", "");
        let p = probe_from_flat(&parse_flat(&flat)).unwrap();
        assert_eq!(p.video_bitrate, Some(72_016_950 - 195_949 - 117_375));
    }

    #[test]
    fn gop_is_the_usual_keyframe_gap() {
        let mut s = String::new();
        for i in 0..121 {
            s.push_str(if i % 30 == 0 { "K__\n" } else { "___\n" });
        }
        assert_eq!(gop_from_flags(&s), Some(30));
        assert_eq!(gop_from_flags("K__\n___\n"), None);
    }

    #[test]
    fn sample_times_stay_before_the_last_frame() {
        let t = sample_times(360.063208, Some(43199));
        assert_eq!(t.len(), SAMPLES);
        assert!((t[0] - 360.063208 / 32.0).abs() < 1e-9);
        // 30 frames at 120 fps: the even spread would put the last seek past
        // the last frame's start.
        let t = sample_times(0.25, Some(30));
        assert!(t.iter().all(|&x| x <= 0.25 - 2.0 / 120.0 + 1e-9), "{t:?}");
        assert!(t.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn hot_code_is_about_4000_nits() {
        assert_eq!(hot_code(), 855);
    }

    #[test]
    fn verdicts() {
        let hot = FrameStats { hot: 0.002, below_black: 0.0 };
        let cold = FrameStats::default();
        assert_eq!(verdict(&[cold; 16]), Verdict::RealHdr);
        assert_eq!(verdict(&[hot; 16]), Verdict::SdrInPq);
        let mut mixed = [cold; 16];
        mixed[..4].fill(hot);
        assert_eq!(verdict(&mixed), Verdict::SdrInPq);
        mixed[3] = cold;
        assert_eq!(verdict(&mixed), Verdict::Unsure);
    }

    #[test]
    fn progress_dedupes_and_steps_by_ten_off_console() {
        let mut p = Progress::new(false);
        let lines: Vec<String> = [0.0, 0.0, 4.9, 10.0, 10.2, 55.0, 100.0, 100.0].iter().filter_map(|&pct| p.update(pct, "0.9x")).collect();
        assert_eq!(lines, ["  encoding   0%  0.9x\n", "  encoding  10%  0.9x\n", "  encoding  50%  0.9x\n", "  encoding 100%  0.9x\n"]);
        let mut t = Progress::new(true);
        assert!(t.update(12.34, "1x").unwrap().starts_with("\r  encoding  12.3%"));
        assert_eq!(t.update(12.36, "1x"), None);
        assert!(t.update(12.4, "1x").is_some());
    }

    #[test]
    fn large_frames_fall_back_to_hevc() {
        let p = probe_from_flat(&parse_flat(&FLAT.replace("width=3840", "width=5120"))).unwrap();
        assert!(Plan::new(&p, Some(30), false).hevc);
        let p = probe_from_flat(&parse_flat(FLAT)).unwrap();
        let plan = Plan::new(&p, Some(30), false);
        assert!(!plan.hevc);
        let args = plan.args().join(" ");
        assert!(args.contains("-b:v 71690054 -maxrate 78859059 -bufsize 71690054"), "{args}");
        assert!(args.contains("-g 30") && args.contains("irange=tv"), "{args}");
    }
}
