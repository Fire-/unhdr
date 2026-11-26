//! Video mode: ShadowPlay HDR recordings whose SDR frames were stored as HEVC
//! Main10 tagged BT.2020 PQ. Detection samples frames; the fix re-encodes to
//! the 8-bit BT.709 H.264 that ShadowPlay writes for SDR, with the source's own
//! bitrate and keyframe spacing (NVENC) or at x264's near-transparent quality
//! (CPU). Decoding and encoding go through ffmpeg.

use std::cell::RefCell;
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
    pub primaries: String,
    pub transfer: String,
    /// The YCbCr matrix.
    pub colorspace: String,
    pub range: String,
    /// Stream-level side data types, e.g. "Mastering display metadata".
    pub side_data: Vec<String>,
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
    let side_data =
        (0..).map_while(|j| m.get(&format!("streams.stream.{i}.side_data_list.side_data.{j}.side_data_type")).cloned()).collect();
    let format_bitrate = m.get("format.bit_rate").and_then(|v| v.parse::<u64>().ok());
    Some(Probe {
        codec: get("codec_name"),
        pix_fmt: get("pix_fmt"),
        primaries: get("color_primaries"),
        transfer: get("color_transfer"),
        colorspace: get("color_space"),
        range: get("color_range"),
        side_data,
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
            .arg("stream=codec_type,codec_name,pix_fmt,width,height,color_primaries,color_transfer,color_space,color_range,bit_rate,nb_frames:stream_side_data=side_data_type:format=duration,bit_rate")
            .args(["-of", "flat"])
            .arg(path),
    )?;
    probe_from_flat(&parse_flat(&String::from_utf8_lossy(&out))).ok_or_else(|| "no video stream".into())
}

/// Side data types on the first video frame.
pub fn frame_side_data(t: &Tools, path: &Path) -> Result<Vec<String>, String> {
    let out = run_capture(
        Command::new(&t.ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-read_intervals",
                "%+#1",
                "-show_entries",
                "frame_side_data=side_data_type",
                "-of",
                "flat",
            ])
            .arg(path),
    )?;
    let mut types: Vec<String> =
        parse_flat(&String::from_utf8_lossy(&out)).into_iter().filter(|(k, _)| k.ends_with(".side_data_type")).map(|(_, v)| v).collect();
    types.sort();
    Ok(types)
}

/// Times of the video frames a player shows, in seconds, sorted.
pub fn packet_times(t: &Tools, path: &Path) -> Result<Vec<f64>, String> {
    let out = run_capture(
        Command::new(&t.ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
            .arg(path),
    )?;
    Ok(shown_times(&String::from_utf8_lossy(&out)))
}

/// Parses ffprobe's `pts_time,flags` packet lines. A stream-copied trim keeps
/// the frames before the cut that later frames depend on, flagged discard:
/// they decode, but no player shows them, and the fixed file drops them.
pub fn shown_times(csv: &str) -> Vec<f64> {
    let mut times: Vec<f64> = csv
        .lines()
        .filter_map(|l| l.trim().split_once(','))
        .filter(|(_, flags)| !flags.contains('D'))
        .filter_map(|(t, _)| t.parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    times
}

/// How far a frame may move, relative to the first frame. Rounding to the mp4
/// time scale moves frames by well under this; snapping uneven ShadowPlay
/// frame times to an even 1/120s grid moves them by milliseconds.
const TIMING_TOLERANCE: f64 = 0.001;

/// Whether the fixed file shows its frames at the source's times. A constant
/// shift of the whole video is fine.
pub fn timing_changed(src: &[f64], out: &[f64]) -> Option<String> {
    if src.len() != out.len() {
        return Some(format!("video packets changed: {} in, {} out", src.len(), out.len()));
    }
    let (Some(&s0), Some(&o0)) = (src.first(), out.first()) else { return None };
    let (frame, worst) = src
        .iter()
        .zip(out)
        .map(|(a, b)| ((a - s0) - (b - o0)).abs())
        .enumerate()
        .fold((0, 0.0), |m, (i, d)| if d > m.1 { (i, d) } else { m });
    (worst > TIMING_TOLERANCE).then(|| format!("frame timing changed: frame {frame} is {:.1} ms off", worst * 1000.0))
}

/// Side data that would make players treat the fixed file as HDR again.
const HDR_SIDE_DATA: [&str; 5] = ["Mastering display", "Content light level", "HDR", "DOVI", "Dolby Vision"];

/// How far the fixed file's duration may drift: a tenth of the clip, between
/// 0.1s and 0.5s, so a short clip that gained or lost frames still fails.
pub fn duration_tolerance(duration: f64) -> f64 {
    (duration * 0.1).clamp(0.1, 0.5)
}

/// Everything wrong with an encoded file, compared with its source and plan.
/// Empty means the file is safe to keep.
pub fn check_output(src: &Probe, out: &Probe, frame_side_data: &[String], plan: &Plan) -> Vec<String> {
    let mut problems = Vec::new();
    let shown = |s: &str| if s.is_empty() { "unset".to_string() } else { s.to_string() };
    let codec = if plan.hevc { "hevc" } else { "h264" };
    for (what, got, want) in [
        ("codec is", &out.codec, codec),
        ("pixel format is", &out.pix_fmt, "yuv420p"),
        ("primaries are", &out.primaries, "bt709"),
        ("transfer is", &out.transfer, "bt709"),
        ("matrix is", &out.colorspace, "bt709"),
        ("range is", &out.range, "tv"),
    ] {
        if got != want {
            problems.push(format!("{what} {}, want {want}", shown(got)));
        }
    }
    if let (Some(a), Some(b)) = (src.frames, out.frames)
        && a != b
    {
        problems.push(format!("frame count changed: {a} in, {b} out"));
    }
    if src.audio_streams != out.audio_streams {
        problems.push(format!("audio tracks changed: {} in, {} out", src.audio_streams, out.audio_streams));
    }
    match (src.duration, out.duration) {
        (_, None) => problems.push("output has no duration".into()),
        (Some(a), Some(b)) if (a - b).abs() > duration_tolerance(a) => problems.push(format!("duration changed: {a:.2}s in, {b:.2}s out")),
        _ => {}
    }
    let mut hdr: Vec<&str> =
        out.side_data.iter().chain(frame_side_data).map(String::as_str).filter(|s| HDR_SIDE_DATA.iter().any(|h| s.contains(h))).collect();
    hdr.sort_unstable();
    hdr.dedup();
    if !hdr.is_empty() {
        problems.push(format!("HDR side data left in: {}", hdr.join(", ")));
    }
    problems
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoder {
    Nvenc,
    /// x264, which has no 4096-pixel limit, so it always writes H.264.
    Cpu,
}

/// x264 quality. On a 4K120 capture CRF 18 beat NVENC at the source bitrate
/// on both average and worst-frame PSNR, at about 1.4x the source's size;
/// CRF 15 needed 1.9x.
pub const CPU_CRF: u32 = 18;

impl Encoder {
    pub fn codec(self, hevc: bool) -> &'static str {
        match (self, hevc) {
            (Encoder::Nvenc, false) => "h264_nvenc",
            (Encoder::Nvenc, true) => "hevc_nvenc",
            (Encoder::Cpu, _) => "libx264",
        }
    }
}

/// Picks the encoder for each video. A test encode of one small frame shows
/// whether an encoder runs here; listing ffmpeg's encoders only shows what it
/// was built with, not whether the GPU and driver are there.
pub struct Encoders {
    /// `None` is auto: NVENC, else the CPU.
    choice: Option<Encoder>,
    tested: RefCell<HashMap<TestKey, Result<(), String>>>,
}

/// Encoder, HEVC or not, frame width and height.
type TestKey = (Encoder, bool, u32, u32);

impl Encoders {
    pub fn new(choice: Option<Encoder>) -> Encoders {
        Encoders { choice, tested: RefCell::new(HashMap::new()) }
    }

    /// Whether the plan's encoder settings work here at the video's frame
    /// size, tested once per encoder and size: NVENC limits depend on both.
    /// The flag is true when this call ran the test.
    fn works(&self, t: &Tools, plan: &Plan, (w, h): (u32, u32)) -> (Result<(), String>, bool) {
        let key = (plan.encoder, plan.hevc, w, h);
        if let Some(r) = self.tested.borrow().get(&key) {
            return (r.clone(), false);
        }
        let r = run_capture(
            Command::new(&t.ffmpeg)
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("color=s={w}x{h}:d=0.1"),
                    "-frames:v",
                    "1",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .args(plan.encoder_args())
                .args(["-f", "null", "-"]),
        )
        .map(|_| ());
        self.tested.borrow_mut().insert(key, r.clone());
        (r, true)
    }

    /// The plan for a video, and a note to show when auto had to fall back
    /// to the CPU.
    pub fn pick(&self, t: &Tools, size: (u32, u32), plan_for: impl Fn(Encoder) -> Plan) -> Result<(Plan, Option<String>), String> {
        match self.choice {
            Some(e) => {
                let plan = plan_for(e);
                let (r, _) = self.works(t, &plan, size);
                r.map_err(|err| format!("{} can't encode here: {err}", e.codec(plan.hevc))).map(|()| (plan, None))
            }
            None => {
                let nv = plan_for(Encoder::Nvenc);
                match self.works(t, &nv, size) {
                    (Ok(()), _) => Ok((nv, None)),
                    (Err(nv_err), fresh) => {
                        let cpu = plan_for(Encoder::Cpu);
                        match self.works(t, &cpu, size) {
                            (Ok(()), _) => {
                                let first = nv_err.lines().next().unwrap_or("").to_string();
                                let codec = Encoder::Nvenc.codec(nv.hevc);
                                Ok((cpu, fresh.then(|| format!("{codec} can't run here ({first}), so encoding on the CPU (slower)"))))
                            }
                            (Err(cpu_err), _) => Err(format!("no encoder works: {nv_err}; libx264: {cpu_err}")),
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub encoder: Encoder,
    pub hevc: bool,
    pub bitrate: u64,
    pub gop: Option<u32>,
    pub full_range: bool,
}

impl Plan {
    pub fn new(p: &Probe, gop: Option<u32>, full_range: bool, encoder: Encoder) -> Plan {
        Plan {
            encoder,
            hevc: encoder == Encoder::Nvenc && (p.width > H264_MAX_DIM || p.height > H264_MAX_DIM),
            // ShadowPlay's own SDR default when the file has no bitrate at all.
            bitrate: p.video_bitrate.filter(|&b| b > 0).unwrap_or(50_000_000),
            gop,
            full_range,
        }
    }

    pub fn describe(&self) -> String {
        let rate = match self.encoder {
            Encoder::Nvenc => format!("NVENC {:.1} Mbps", self.bitrate as f64 / 1e6),
            Encoder::Cpu => format!("x264 on the CPU, CRF {CPU_CRF}"),
        };
        format!(
            "{} 8-bit BT.709, {rate}, {}, {}-range input",
            if self.hevc { "HEVC" } else { "H.264" },
            self.gop.map_or("encoder-default keyframes".into(), |g| format!("keyframe every {g} frames")),
            if self.full_range { "full" } else { "limited" },
        )
    }

    /// ffmpeg arguments between the input and the output path.
    pub fn args(&self) -> Vec<String> {
        let irange = if self.full_range { "pc" } else { "tv" };
        let mut a: Vec<String> = ["-map", "0:v:0", "-map", "0:a?", "-map_metadata", "0", "-vf"].map(String::from).to_vec();
        // Only the YCbCr matrix is wrong: the pixels are BT.709 SDR already.
        // ffmpeg carries the source's HDR mastering and light-level data
        // through to the encoder unless the frames lose it first.
        a.push(format!(
            "sidedata=delete:MASTERING_DISPLAY_METADATA,sidedata=delete:CONTENT_LIGHT_LEVEL,sidedata=delete:DYNAMIC_HDR_PLUS,colorspace=all=bt709:ispace=bt2020ncl:iprimaries=bt709:itrc=bt709:irange={irange}:range=tv:format=yuv420p:dither=fsb"
        ));
        // Without demux the encoder rounds frame times to the frame rate, which
        // puts ShadowPlay's uneven 120 fps timing on an even grid: pairs of
        // frames end up microseconds apart, and x264 starves the short ones.
        a.extend(["-fps_mode", "passthrough", "-enc_time_base:v", "demux"].map(String::from));
        a.extend(self.encoder_args());
        // Writes the BT.709 tags into the bitstream itself, not only the mp4 box.
        let bsf = if self.hevc { "hevc_metadata" } else { "h264_metadata" };
        a.extend([
            "-bsf:v".into(),
            format!("{bsf}=colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0"),
        ]);
        a.extend(
            ["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv", "-c:a", "copy", "-f", "mp4"]
                .map(String::from),
        );
        a
    }

    /// The encoder and its settings, also used for the test encode.
    pub fn encoder_args(&self) -> Vec<String> {
        let b = self.bitrate;
        let mut a: Vec<String> = ["-c:v", self.encoder.codec(self.hevc)].map(String::from).to_vec();
        if self.hevc {
            a.extend(["-profile:v", "main", "-tag:v", "hvc1"].map(String::from));
        } else {
            a.extend(["-profile:v", "high"].map(String::from));
        }
        match self.encoder {
            Encoder::Nvenc => {
                a.extend(["-preset", "p4", "-tune", "hq", "-rc", "vbr"].map(String::from));
                a.extend(["-b:v".into(), b.to_string(), "-maxrate".into(), (b + b / 10).to_string(), "-bufsize".into(), b.to_string()]);
                // ShadowPlay's own SDR structure.
                a.extend(["-bf", "0", "-refs", "1"].map(String::from));
            }
            Encoder::Cpu => {
                // No B-frames, like ShadowPlay: easier scrubbing in editors.
                a.extend(["-preset".into(), "fast".into(), "-crf".into(), CPU_CRF.to_string(), "-bf".into(), "0".into()]);
                // Caps busy scenes so the file can't balloon far past the source.
                a.extend(["-maxrate".into(), (2 * b).to_string(), "-bufsize".into(), (2 * b).to_string()]);
            }
        }
        if let Some(g) = self.gop {
            a.extend(["-g".into(), g.to_string()]);
        }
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
streams.stream.0.color_range="pc"
streams.stream.0.color_space="bt2020nc"
streams.stream.0.color_transfer="smpte2084"
streams.stream.0.color_primaries="bt2020"
streams.stream.0.bit_rate="71690054"
streams.stream.0.nb_frames="43199"
streams.stream.1.codec_type="audio"
streams.stream.1.bit_rate="195949"
streams.stream.2.codec_type="audio"
streams.stream.2.bit_rate="117375"
format.duration="360.063208"
format.bit_rate="72016950"
"#;

    /// What a correct fix of `FLAT` looks like.
    const OUT: &str = r#"streams.stream.0.codec_name="h264"
streams.stream.0.codec_type="video"
streams.stream.0.width=3840
streams.stream.0.height=2160
streams.stream.0.pix_fmt="yuv420p"
streams.stream.0.color_range="tv"
streams.stream.0.color_space="bt709"
streams.stream.0.color_transfer="bt709"
streams.stream.0.color_primaries="bt709"
streams.stream.0.bit_rate="71000000"
streams.stream.0.nb_frames="43199"
streams.stream.1.codec_type="audio"
streams.stream.2.codec_type="audio"
format.duration="360.070000"
"#;

    #[test]
    fn parses_shadowplay_probe() {
        let p = probe_from_flat(&parse_flat(FLAT)).unwrap();
        assert!(p.pq_tagged());
        assert_eq!((p.width, p.height, p.frames, p.audio_streams), (3840, 2160, Some(43199), 2));
        assert_eq!(p.video_bitrate, Some(71_690_054));
        assert!((p.duration.unwrap() - 360.063208).abs() < 1e-9);
        assert_eq!((p.primaries.as_str(), p.colorspace.as_str(), p.range.as_str()), ("bt2020", "bt2020nc", "pc"));
        assert!(p.side_data.is_empty());
        let flat = FLAT.replace(
            "streams.stream.1.",
            "streams.stream.0.side_data_list.side_data.0.side_data_type=\"Mastering display metadata\"\nstreams.stream.0.side_data_list.side_data.1.side_data_type=\"Content light level metadata\"\nstreams.stream.1.",
        );
        let p = probe_from_flat(&parse_flat(&flat)).unwrap();
        assert_eq!(p.side_data, ["Mastering display metadata", "Content light level metadata"]);
    }

    #[test]
    fn output_check_accepts_a_clean_sdr_file() {
        let src = probe_from_flat(&parse_flat(FLAT)).unwrap();
        let out = probe_from_flat(&parse_flat(OUT)).unwrap();
        let plan = Plan::new(&src, Some(30), false, Encoder::Nvenc);
        assert_eq!(check_output(&src, &out, &["H.26[45] User Data Unregistered SEI message".into()], &plan), Vec::<String>::new());
    }

    #[test]
    fn output_check_names_each_problem() {
        let src = probe_from_flat(&parse_flat(FLAT)).unwrap();
        let plan = Plan::new(&src, Some(30), false, Encoder::Nvenc);
        let hdr_box = "streams.stream.0.side_data_list.side_data.0.side_data_type=\"Mastering display metadata\"\nstreams.stream.1.";
        let cases = [
            ("codec_name=\"h264\"", "codec_name=\"hevc\"", "codec is hevc, want h264"),
            ("pix_fmt=\"yuv420p\"", "pix_fmt=\"yuv420p10le\"", "pixel format is yuv420p10le"),
            ("color_primaries=\"bt709\"", "color_primaries=\"bt2020\"", "primaries are bt2020"),
            ("color_transfer=\"bt709\"", "color_transfer=\"smpte2084\"", "transfer is smpte2084"),
            ("color_space=\"bt709\"", "color_space=\"bt2020nc\"", "matrix is bt2020nc"),
            ("streams.stream.0.color_range=\"tv\"\n", "", "range is unset"),
            ("nb_frames=\"43199\"", "nb_frames=\"43000\"", "frame count changed: 43199 in, 43000 out"),
            ("streams.stream.2.codec_type=\"audio\"\n", "", "audio tracks changed: 2 in, 1 out"),
            ("360.070000", "359.000000", "duration changed"),
            ("format.duration=\"360.070000\"\n", "", "output has no duration"),
            ("streams.stream.1.", hdr_box, "HDR side data left in: Mastering display metadata"),
        ];
        for (from, to, want) in cases {
            let out = probe_from_flat(&parse_flat(&OUT.replacen(from, to, 1))).unwrap();
            let problems = check_output(&src, &out, &[], &plan);
            assert!(problems.len() == 1 && problems[0].contains(want), "{want}: {problems:?}");
        }
        let out = probe_from_flat(&parse_flat(OUT)).unwrap();
        let problems = check_output(&src, &out, &["Content light level metadata".into()], &plan);
        assert_eq!(problems, ["HDR side data left in: Content light level metadata"]);
    }

    #[test]
    fn timing_check_ignores_a_constant_shift_but_not_regridding() {
        // ShadowPlay timestamps wander around 1/120s.
        let src: Vec<f64> = (0..12).map(|n| 0.012 + n as f64 / 120.0 + (n % 3) as f64 * 0.002).collect();
        let shifted: Vec<f64> = src.iter().map(|t| t - 0.012).collect();
        assert_eq!(timing_changed(&src, &shifted), None);
        let snapped: Vec<f64> = (0..12).map(|n| n as f64 / 120.0).collect();
        let problem = timing_changed(&src, &snapped).unwrap();
        assert!(problem.starts_with("frame timing changed: frame ") && problem.ends_with(" is 4.0 ms off"), "{problem}");
        assert_eq!(timing_changed(&src, &src[1..]).as_deref(), Some("video packets changed: 12 in, 11 out"));
    }

    #[test]
    fn shown_times_skip_the_lead_in_a_trim_hides() {
        // ffprobe on a stream-copied trim: the keyframe and frames before the
        // cut stay in the file, flagged discard, and no player shows them.
        let csv = "-0.016667,KD_\r\n-0.008333,_D_\r\n0.008333,___\r\n0.000000,___\r\nN/A,___\r\n";
        assert_eq!(shown_times(csv), [0.0, 0.008333]);
    }

    #[test]
    fn duration_tolerance_scales_with_clip_length() {
        assert_eq!(duration_tolerance(0.25), 0.1);
        assert!((duration_tolerance(2.0) - 0.2).abs() < 1e-12);
        assert_eq!(duration_tolerance(360.0), 0.5);
        // A quarter-second clip that gained 0.15s is wrong,
        // though the old flat half-second allowance passed it.
        let src = probe_from_flat(&parse_flat(&FLAT.replace("360.063208", "0.250000"))).unwrap();
        let out = probe_from_flat(&parse_flat(&OUT.replace("360.070000", "0.400000"))).unwrap();
        let problems = check_output(&src, &out, &[], &Plan::new(&src, Some(30), false, Encoder::Nvenc));
        assert_eq!(problems, ["duration changed: 0.25s in, 0.40s out"]);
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
        assert!(Plan::new(&p, Some(30), false, Encoder::Nvenc).hevc);
        let p = probe_from_flat(&parse_flat(FLAT)).unwrap();
        let plan = Plan::new(&p, Some(30), false, Encoder::Nvenc);
        assert!(!plan.hevc);
        let args = plan.args().join(" ");
        assert!(args.contains("-b:v 71690054 -maxrate 78859059 -bufsize 71690054 -bf 0 -refs 1 -g 30"), "{args}");
        assert!(args.contains("-g 30") && args.contains("irange=tv"), "{args}");
        assert!(args.contains("-fps_mode passthrough -enc_time_base:v demux -c:v"), "{args}");
        assert!(args.contains("-vf sidedata=delete:MASTERING_DISPLAY_METADATA,sidedata=delete:CONTENT_LIGHT_LEVEL,sidedata=delete:DYNAMIC_HDR_PLUS,colorspace="), "{args}");
        assert!(
            args.contains(
                "-bsf:v h264_metadata=colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0"
            ),
            "{args}"
        );
        let p = probe_from_flat(&parse_flat(&FLAT.replace("width=3840", "width=5120"))).unwrap();
        assert!(Plan::new(&p, Some(30), false, Encoder::Nvenc).args().join(" ").contains("-bsf:v hevc_metadata=colour_primaries=1:"));
    }

    #[test]
    fn cpu_plan_is_x264_crf_at_any_size() {
        let p = probe_from_flat(&parse_flat(&FLAT.replace("width=3840", "width=5120"))).unwrap();
        let plan = Plan::new(&p, Some(30), true, Encoder::Cpu);
        assert!(!plan.hevc);
        let args = plan.args().join(" ");
        assert!(
            args.contains(
                "-c:v libx264 -profile:v high -preset fast -crf 18 -bf 0 -maxrate 143380108 -bufsize 143380108 -g 30 -bsf:v h264_metadata="
            ),
            "{args}"
        );
        assert!(!args.contains("-b:v") && !args.contains("-refs") && args.contains("irange=pc"), "{args}");
        assert!(
            plan.describe().starts_with("H.264 8-bit BT.709, x264 on the CPU, CRF 18, keyframe every 30 frames"),
            "{}",
            plan.describe()
        );
        // A big CPU encode is H.264, so the output check must expect H.264.
        let out = probe_from_flat(&parse_flat(&OUT.replace("width=3840", "width=5120"))).unwrap();
        assert_eq!(check_output(&p, &out, &[], &plan), Vec::<String>::new());
    }
}
