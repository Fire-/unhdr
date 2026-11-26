//! unhdr: fix NVIDIA captures whose SDR frames were mislabeled as BT.2020
//! PQ: HDR JXR screenshots (then expanded to scRGB by Windows) and ShadowPlay
//! HEVC recordings.

mod core;
mod video;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
unhdr: fix captures whose SDR frames were mislabeled as HDR10

Usage: unhdr [options] <file.jxr | file.mp4 | folder>...

Screenshots (.jxr): writes <name>.png (8-bit) and <name>.10bit.png (full
source depth; .16bit.png when the depth is unclear, none for an 8-bit
source) next to each JXR, or into --out.

Videos (.mp4, ShadowPlay HDR recordings): writes <name>.sdr.mp4, re-encoded
to 8-bit BT.709 with the source's keyframe spacing, audio copied. Needs
ffmpeg and ffprobe (next to this exe, on PATH, or --ffmpeg). Encodes with
NVENC at the source's bitrate when an NVIDIA GPU is there, else with x264 on
the CPU (slower). Only HDR-tagged videos are looked at.

Outputs keep the source's created, modified, and accessed times. Folders
are searched recursively. Files that look like real HDR, and videos with an
uncertain verdict, are skipped unless --force.

Options:
  -o, --out <dir>     Write outputs into <dir> instead of next to each source
  -d, --depth <d>     Screenshots: 8, full, or both (default both)
  -n, --dry-run       Analyze and report only; write nothing
  -f, --force         Also convert files skipped as real HDR or uncertain
      --overwrite     Replace existing outputs
      --ffmpeg <path> ffmpeg.exe, or the folder holding ffmpeg and ffprobe
      --encoder <e>   Videos: auto, nvenc, or cpu (default auto)
  -V, --version       Show the version and the commit it was built from
  -h, --help          Show this help
";

/// `UNHDR_COMMIT` is set by the mise build tasks (`git describe --always --dirty`).
fn version() -> String {
    format!("unhdr {} ({})", env!("CARGO_PKG_VERSION"), option_env!("UNHDR_COMMIT").unwrap_or("commit unknown"))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Depth {
    Eight,
    Full,
    Both,
}

struct Opts {
    out: Option<PathBuf>,
    depth: Depth,
    dry_run: bool,
    force: bool,
    overwrite: bool,
    ffmpeg: Option<PathBuf>,
    /// `None` is auto.
    encoder: Option<video::Encoder>,
    version: bool,
    inputs: Vec<PathBuf>,
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts {
        out: None,
        depth: Depth::Both,
        dry_run: false,
        force: false,
        overwrite: false,
        ffmpeg: None,
        encoder: None,
        version: false,
        inputs: vec![],
    };
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("-h" | "--help") => return Err(String::new()),
            Some("-V" | "--version") => o.version = true,
            Some("-n" | "--dry-run") => o.dry_run = true,
            Some("-f" | "--force") => o.force = true,
            Some("--overwrite") => o.overwrite = true,
            Some("--ffmpeg") => {
                o.ffmpeg = Some(args.next().ok_or("--ffmpeg needs a path")?.into());
            }
            Some("--encoder") => {
                o.encoder = match args.next().as_ref().and_then(|a| a.to_str()) {
                    Some("auto") => None,
                    Some("nvenc") => Some(video::Encoder::Nvenc),
                    Some("cpu") => Some(video::Encoder::Cpu),
                    _ => return Err("--encoder takes auto, nvenc, or cpu".into()),
                };
            }
            Some("-o" | "--out") => {
                o.out = Some(args.next().ok_or("--out needs a folder")?.into());
            }
            Some("-d" | "--depth") => {
                o.depth = match args.next().as_ref().and_then(|a| a.to_str()) {
                    Some("8") => Depth::Eight,
                    Some("full" | "10" | "16") => Depth::Full,
                    Some("both") => Depth::Both,
                    _ => return Err("--depth takes 8, full, or both".into()),
                };
            }
            Some(s) if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option {s}")),
            _ => o.inputs.push(a.into()),
        }
    }
    if o.inputs.is_empty() && !o.version {
        return Err(String::new());
    }
    Ok(o)
}

fn is_jxr(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jxr"))
}

/// Files to process, each flagged with whether it was named directly.
fn collect(p: &Path, out: &mut Vec<(PathBuf, bool)>) -> std::io::Result<()> {
    if p.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(p)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for e in entries {
            if e.is_dir() {
                collect(&e, out)?;
            } else if is_jxr(&e) || video::is_video(&e) {
                out.push((e, false));
            }
        }
    } else {
        out.push((p.to_path_buf(), true));
    }
    Ok(())
}

enum Outcome {
    Fixed,
    WouldFix,
    SkippedHdr,
    SkippedUnsure,
    SkippedExists,
    NotTagged,
    Unreadable,
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

struct Output {
    dest: PathBuf,
    bits: Option<u8>,
}

/// 8-bit `<stem>.png` for sharing, plus `<stem>.<N>bit.png` at the source's
/// full depth. An 8-bit source only gets the first.
fn outputs(dir: &Path, stem: &str, src_bits: Option<u8>, depth: Depth) -> Vec<Output> {
    let mut v = vec![];
    if depth != Depth::Full {
        v.push(Output { dest: dir.join(format!("{stem}.png")), bits: Some(8) });
    }
    if depth != Depth::Eight && src_bits != Some(8) {
        let n = src_bits.unwrap_or(16);
        v.push(Output { dest: dir.join(format!("{stem}.{n}bit.png")), bits: src_bits });
    }
    if v.is_empty() {
        v.push(Output { dest: dir.join(format!("{stem}.png")), bits: Some(8) });
    }
    v
}

fn write_one(size: (u32, u32), code: &[f32], out: &Output, times: std::fs::FileTimes) -> Result<(), String> {
    let (depth, samples) = core::to_png_samples(code, out.bits);
    let sbit = out.bits.filter(|&b| b != 8);
    let tmp = out.dest.with_extension("png.partial");
    let file = std::fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let res = core::write_png(std::io::BufWriter::new(&file), size.0, size.1, depth, sbit, &samples)
        .map_err(|e| format!("write png: {e}"))
        .and_then(|_| file.set_times(times).map_err(|e| format!("set file times: {e}")));
    drop(file);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &out.dest).map_err(|e| format!("rename to {}: {e}", out.dest.display()))
}

/// The source's created/modified/accessed times, so outputs sort next to it.
fn source_times(path: &Path) -> Result<std::fs::FileTimes, String> {
    let md = std::fs::metadata(path).map_err(|e| format!("stat: {e}"))?;
    let times = std::fs::FileTimes::new()
        .set_modified(md.modified().map_err(|e| format!("mtime: {e}"))?)
        .set_accessed(md.accessed().map_err(|e| format!("atime: {e}"))?);
    #[cfg(windows)]
    let times = {
        use std::os::windows::fs::FileTimesExt;
        times.set_created(md.created().map_err(|e| format!("ctime: {e}"))?)
    };
    Ok(times)
}

fn process(dec: &platform::Decoder, path: &Path, o: &Opts) -> Result<Outcome, String> {
    let times = source_times(path)?;
    let Decoded { width, height, rgba } = dec.decode(path)?;
    let (code, neg) = core::convert(&rgba, 4);
    // The float source is the largest buffer; free it before the PNG samples are built.
    drop(rgba);
    let stats = core::analyze(&code, neg);
    let kind = core::classify(&stats);
    let bits = core::source_bits(&stats);
    println!(
        "  {}, source {}  [peak {:.3}% | >1000nit {:.2}% | out-of-gamut {:.4}% | grid8 {:.2} grid10 {:.2}]",
        kind.label(),
        bits.map_or("unknown depth (16-bit out)".to_string(), |b| format!("{b}-bit")),
        stats.peak * 100.0,
        stats.bright * 100.0,
        stats.out_of_gamut * 100.0,
        stats.grid8,
        stats.grid10,
    );
    if kind == core::Kind::RealHdr && !o.force {
        return Ok(Outcome::SkippedHdr);
    }
    let dir = o.out.clone().unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_path_buf());
    let stem = path.file_stem().and_then(|s| s.to_str()).ok_or("bad file name")?;
    let mut todo = vec![];
    for out in outputs(&dir, stem, bits, o.depth) {
        if out.dest.exists() && !o.overwrite {
            println!("  exists, not overwriting: {}", out.dest.display());
        } else {
            todo.push(out);
        }
    }
    if todo.is_empty() {
        return Ok(Outcome::SkippedExists);
    }
    if o.dry_run {
        for out in &todo {
            println!("  would write {}", out.dest.display());
        }
        return Ok(Outcome::WouldFix);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    for out in &todo {
        write_one((width, height), &code, out, times)?;
        let size = std::fs::metadata(&out.dest).map(|m| m.len()).unwrap_or(0);
        println!("  wrote {} ({:.1} MB)", out.dest.display(), size as f64 / 1e6);
    }
    Ok(Outcome::Fixed)
}

fn process_video(t: &video::Tools, enc: &video::Encoders, path: &Path, explicit: bool, o: &Opts) -> Result<Outcome, String> {
    let p = match video::probe(t, path) {
        Ok(p) => p,
        Err(e) if !explicit => {
            println!("{}\n  skipped, unreadable: {e}", path.display());
            return Ok(Outcome::Unreadable);
        }
        Err(e) => {
            println!("{}", path.display());
            return Err(e);
        }
    };
    if !p.pq_tagged() {
        if explicit {
            let tags: Vec<&str> = [p.codec.as_str(), p.transfer.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
            let tags = if tags.is_empty() { String::new() } else { format!(" ({})", tags.join(" ")) };
            println!("{}\n  not tagged as HDR{tags}: nothing to fix", path.display());
        }
        return Ok(Outcome::NotTagged);
    }
    println!("{}", path.display());
    let dir = o.out.clone().unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_path_buf());
    let stem = path.file_stem().and_then(|s| s.to_str()).ok_or("bad file name")?;
    let dest = dir.join(format!("{stem}.sdr.mp4"));
    if dest.exists() && !o.overwrite {
        println!("  exists, not overwriting: {}", dest.display());
        return Ok(Outcome::SkippedExists);
    }
    let Some(duration) = p.duration else {
        return Err("ffprobe reports no duration, so frames can't be sampled".into());
    };
    let times = source_times(path)?;
    let frames = video::sample(t, path, &p, duration)?;
    let verdict = video::verdict(&frames);
    let hot = frames.iter().filter(|f| f.hot >= video::HOT_SHARE).count();
    let max_hot = frames.iter().map(|f| f.hot).fold(0.0, f64::max);
    let max_low = frames.iter().map(|f| f.below_black).fold(0.0, f64::max);
    println!(
        "  {}  [hot frames {hot}/{} | max >4000nit {:.3}% | max below black {:.3}%]",
        verdict.label(),
        frames.len(),
        max_hot * 100.0,
        max_low * 100.0
    );
    println!(
        "  source: {} {}x{} {}, {} Mbps, {} frames, {duration:.1}s, {}",
        p.codec,
        p.width,
        p.height,
        p.pix_fmt,
        p.video_bitrate.map_or("?".into(), |b| format!("{:.1}", b as f64 / 1e6)),
        p.frames.map_or("?".into(), |f| f.to_string()),
        count(p.audio_streams, "audio track")
    );
    match verdict {
        video::Verdict::SdrInPq => {}
        video::Verdict::RealHdr | video::Verdict::Unsure if o.force => {}
        video::Verdict::RealHdr => return Ok(Outcome::SkippedHdr),
        video::Verdict::Unsure => return Ok(Outcome::SkippedUnsure),
    }
    let (gop, full_range) = (video::gop(t, path), video::full_range(&frames));
    let (plan, note) = enc.pick(t, (p.width, p.height), |e| video::Plan::new(&p, gop, full_range, e))?;
    if let Some(note) = note {
        println!("  note: {note}");
    }
    println!("  plan: {}", plan.describe());
    if o.dry_run {
        println!("  would write {}", dest.display());
        return Ok(Outcome::WouldFix);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let mut tmp = dest.clone().into_os_string();
    tmp.push(".partial");
    let tmp = PathBuf::from(tmp);
    let finish = || -> Result<u64, String> {
        video::encode(t, path, &tmp, &plan, duration)?;
        let q = video::probe(t, &tmp)?;
        let src_times = video::packet_times(t, path)?;
        // The source's frame count includes frames a trim hides.
        let shown = video::Probe { frames: Some(src_times.len() as u64), ..p.clone() };
        let mut problems = video::check_output(&shown, &q, &video::frame_side_data(t, &tmp)?, &plan);
        problems.extend(video::timing_changed(&src_times, &video::packet_times(t, &tmp)?));
        if !problems.is_empty() {
            return Err(format!("output check failed, not kept: {}", problems.join("; ")));
        }
        let f = std::fs::File::options().write(true).open(&tmp).map_err(|e| format!("open output: {e}"))?;
        f.set_times(times).map_err(|e| format!("set file times: {e}"))?;
        Ok(q.frames.unwrap_or(0))
    };
    let n = match finish() {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    std::fs::rename(&tmp, &dest).map_err(|e| format!("rename to {}: {e}", dest.display()))?;
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    println!("  wrote {} ({:.1} MB, {n} frames)", dest.display(), size as f64 / 1e6);
    Ok(Outcome::Fixed)
}

fn run() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}\n");
            }
            eprint!("{}\n\n{USAGE}", version());
            return ExitCode::from(2);
        }
    };
    if o.version {
        println!("{}", version());
        return ExitCode::SUCCESS;
    }
    let mut files = vec![];
    for p in &o.inputs {
        if let Err(e) = collect(p, &mut files) {
            eprintln!("error: {}: {e}", p.display());
            return ExitCode::from(1);
        }
    }
    if files.is_empty() {
        eprintln!("no .jxr or .mp4 files found");
        return ExitCode::from(1);
    }
    let dec = if files.iter().any(|(f, _)| !video::is_video(f)) {
        match platform::Decoder::new() {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };
    let tools = video::Tools::find(o.ffmpeg.as_deref());
    let encoders = video::Encoders::new(o.encoder);
    let (mut fixed, mut hdr, mut unsure, mut exists, mut untagged, mut unreadable, mut failed) = (0, 0, 0, 0, 0, 0, 0usize);
    let videos = files.iter().filter(|(f, _)| video::is_video(f)).count();
    // Checked once up front: otherwise every video in a folder scan looks unreadable and is ignored.
    if videos > 0
        && let Err(e) = tools.check()
    {
        println!("error: videos need ffmpeg and ffprobe (next to unhdr.exe, on PATH, or set with --ffmpeg): {e}");
        println!("  skipping {}", count(videos, "video"));
        files.retain(|(f, _)| !video::is_video(f));
        failed = videos;
    }
    for (f, explicit) in &files {
        let res = match &dec {
            _ if video::is_video(f) => process_video(&tools, &encoders, f, *explicit, &o),
            Some(dec) => {
                println!("{}", f.display());
                process(dec, f, &o)
            }
            None => unreachable!("decoder is created whenever a screenshot is queued"),
        };
        match res {
            Ok(Outcome::Fixed | Outcome::WouldFix) => fixed += 1,
            Ok(Outcome::SkippedHdr) => {
                println!("  skipped: looks like real HDR (use --force to convert anyway)");
                hdr += 1;
            }
            Ok(Outcome::SkippedUnsure) => {
                println!("  skipped: uncertain, only a few sampled frames look mislabeled (use --force to convert anyway)");
                unsure += 1;
            }
            Ok(Outcome::SkippedExists) => exists += 1,
            Ok(Outcome::NotTagged) => untagged += 1,
            Ok(Outcome::Unreadable) => unreadable += 1,
            Err(e) => {
                println!("  FAILED: {e}");
                failed += 1;
            }
        }
    }
    let verb = if o.dry_run { "would fix" } else { "fixed" };
    let mut summary = format!("\n{verb} {fixed}, skipped {hdr} real HDR");
    if unsure > 0 {
        summary += &format!(", {unsure} uncertain");
    }
    summary += &format!(", {exists} already exist, {failed} failed");
    let mut ignored = vec![];
    if untagged > 0 {
        ignored.push(format!("{} not tagged HDR", count(untagged, "video")));
    }
    if unreadable > 0 {
        ignored.push(format!("{unreadable} unreadable"));
    }
    if !ignored.is_empty() {
        summary += &format!(" (ignored: {})", ignored.join(", "));
    }
    println!("{summary}");
    if failed > 0 { ExitCode::from(1) } else { ExitCode::SUCCESS }
}

fn main() -> ExitCode {
    let code = run();
    platform::pause_if_own_console();
    code
}

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// Interleaved scRGB RGBA, f32.
    pub rgba: Vec<f32>,
}

#[cfg(windows)]
mod platform {
    use super::Decoded;
    use std::path::Path;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    use windows::core::{GUID, HSTRING};

    pub struct Decoder {
        factory: IWICImagingFactory,
    }

    // Formats Windows uses for HDR JXR captures; all are linear scRGB.
    const FLOAT_FORMATS: [(GUID, &str); 6] = [
        (GUID_WICPixelFormat64bppRGBAHalf, "64bppRGBAHalf"),
        (GUID_WICPixelFormat64bppRGBHalf, "64bppRGBHalf"),
        (GUID_WICPixelFormat48bppRGBHalf, "48bppRGBHalf"),
        (GUID_WICPixelFormat128bppRGBAFloat, "128bppRGBAFloat"),
        (GUID_WICPixelFormat128bppRGBFloat, "128bppRGBFloat"),
        (GUID_WICPixelFormat96bppRGBFloat, "96bppRGBFloat"),
    ];

    impl Decoder {
        pub fn new() -> Result<Self, String> {
            // SAFETY: COM calls with no caller-owned pointers. COM stays initialized for the
            // life of the process, which outlives the factory.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| format!("COM init: {e}"))?;
                let factory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("WIC factory: {e}"))?;
                Ok(Self { factory })
            }
        }

        pub fn decode(&self, path: &Path) -> Result<Decoded, String> {
            fn wic(what: &'static str) -> impl Fn(windows::core::Error) -> String {
                move |e| format!("{what}: {e}")
            }
            // SAFETY: the WIC calls take only owned interfaces, plain values, and locals that
            // outlive them; the buffer cast is justified where it happens.
            unsafe {
                let decoder = self
                    .factory
                    .CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                    .map_err(wic("open"))?;
                let frame = decoder.GetFrame(0).map_err(wic("frame"))?;
                let native = frame.GetPixelFormat().map_err(wic("pixel format"))?;
                if !FLOAT_FORMATS.iter().any(|(g, _)| *g == native) {
                    return Err(format!("not a floating-point HDR JXR (pixel format {native:?})"));
                }
                let (mut width, mut height) = (0u32, 0u32);
                frame.GetSize(&mut width, &mut height).map_err(wic("size"))?;
                let conv = self.factory.CreateFormatConverter().map_err(wic("converter"))?;
                conv.Initialize(
                    &frame,
                    &GUID_WICPixelFormat128bppRGBAFloat,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(wic("convert"))?;
                let mut rgba = vec![0f32; width as usize * height as usize * 4];
                // The byte view covers exactly rgba's allocation and borrows it exclusively until
                // CopyPixels returns; u8 has alignment 1 and every bit pattern is a valid f32. The
                // stride is width * 16: four f32 channels per pixel.
                let bytes = std::slice::from_raw_parts_mut(rgba.as_mut_ptr().cast::<u8>(), rgba.len() * 4);
                conv.CopyPixels(std::ptr::null(), width * 16, bytes).map_err(wic("decode"))?;
                Ok(Decoded { width, height, rgba })
            }
        }
    }

    /// Keeps the window open when the exe was started by drag-and-drop or
    /// double-click (it then owns its console alone).
    pub fn pause_if_own_console() {
        let mut ids = [0u32; 2];
        // SAFETY: the API writes at most ids.len() entries into the slice it is given.
        let n = unsafe { windows::Win32::System::Console::GetConsoleProcessList(&mut ids) };
        if n == 1 {
            println!("\nPress Enter to close.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::Decoded;
    use std::path::Path;

    pub struct Decoder;

    impl Decoder {
        pub fn new() -> Result<Self, String> {
            Err("JXR decoding uses Windows Imaging Component; run this on Windows".into())
        }
        pub fn decode(&self, _: &Path) -> Result<Decoded, String> {
            unreachable!()
        }
    }

    pub fn pause_if_own_console() {}
}
