//! jxr-fix: repair HDR JXR screenshots (NVIDIA overlay / Game Bar) whose SDR
//! frame was mislabeled as BT.2020 PQ and then expanded to scRGB.

mod core;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
jxr-fix: repair JXR screenshots whose SDR frame was mislabeled as HDR10

Usage: jxr-fix [options] <file.jxr | folder>...

Writes <name>.png (8-bit) and <name>.10bit.png (full source depth) next to
each JXR, or into --out, with the JXR's created/modified times. Folders are
searched recursively. JXRs that look like genuine HDR are skipped unless --force.

Options:
  -o, --out <dir>   Write PNGs into <dir> instead of next to each JXR
  -d, --depth <d>   8, full, or both (default both)
  -n, --dry-run     Analyze and report only; write nothing
  -f, --force       Convert even files that look like genuine HDR
      --overwrite   Replace existing PNGs
  -h, --help        Show this help
";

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
    inputs: Vec<PathBuf>,
}

fn parse_args() -> Result<Opts, String> {
    let mut o = Opts { out: None, depth: Depth::Both, dry_run: false, force: false, overwrite: false, inputs: vec![] };
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("-h" | "--help") => return Err(String::new()),
            Some("-n" | "--dry-run") => o.dry_run = true,
            Some("-f" | "--force") => o.force = true,
            Some("--overwrite") => o.overwrite = true,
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
    if o.inputs.is_empty() {
        return Err(String::new());
    }
    Ok(o)
}

fn is_jxr(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jxr"))
}

fn collect(p: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if p.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(p)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for e in entries {
            if e.is_dir() {
                collect(&e, out)?;
            } else if is_jxr(&e) {
                out.push(e);
            }
        }
    } else {
        out.push(p.to_path_buf());
    }
    Ok(())
}

enum Outcome {
    Fixed,
    WouldFix,
    SkippedHdr,
    SkippedExists,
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

fn write_one(img: &Decoded, code: &[f32], out: &Output, times: std::fs::FileTimes) -> Result<(), String> {
    let (depth, samples) = core::to_png_samples(code, out.bits);
    let sbit = out.bits.filter(|&b| b != 8);
    let tmp = out.dest.with_extension("png.partial");
    let file = std::fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let res = core::write_png(std::io::BufWriter::new(&file), img.width, img.height, depth, sbit, &samples)
        .map_err(|e| format!("write png: {e}"))
        .and_then(|_| file.set_times(times).map_err(|e| format!("set file times: {e}")));
    drop(file);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &out.dest).map_err(|e| format!("rename to {}: {e}", out.dest.display()))
}

/// The JXR's created/modified/accessed times, so the PNGs sort next to it.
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
    let img = dec.decode(path)?;
    let (code, neg) = core::convert(&img.rgba, 4);
    let stats = core::analyze(&code, neg);
    let kind = core::classify(&stats);
    let bits = core::source_bits(&stats);
    println!(
        "  {:?}, source {}  [peak {:.3}% | >1000nit {:.2}% | out-of-gamut {:.4}% | grid8 {:.2} grid10 {:.2}]",
        kind,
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
        write_one(&img, &code, out, times)?;
        let size = std::fs::metadata(&out.dest).map(|m| m.len()).unwrap_or(0);
        println!("  wrote {} ({:.1} MB)", out.dest.display(), size as f64 / 1e6);
    }
    Ok(Outcome::Fixed)
}
fn run() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}\n");
            }
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut files = vec![];
    for p in &o.inputs {
        if let Err(e) = collect(p, &mut files) {
            eprintln!("error: {}: {e}", p.display());
            return ExitCode::from(1);
        }
    }
    if files.is_empty() {
        eprintln!("no .jxr files found");
        return ExitCode::from(1);
    }
    let dec = match platform::Decoder::new() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(1);
        }
    };
    let (mut fixed, mut hdr, mut exists, mut failed) = (0, 0, 0, 0);
    for f in &files {
        println!("{}", f.display());
        match process(&dec, f, &o) {
            Ok(Outcome::Fixed | Outcome::WouldFix) => fixed += 1,
            Ok(Outcome::SkippedHdr) => {
                println!("  skipped: looks like genuine HDR (use --force to convert anyway)");
                hdr += 1;
            }
            Ok(Outcome::SkippedExists) => exists += 1,
            Err(e) => {
                println!("  FAILED: {e}");
                failed += 1;
            }
        }
    }
    let verb = if o.dry_run { "would fix" } else { "fixed" };
    println!("\n{verb} {fixed}, skipped {hdr} genuine HDR, {exists} already converted, {failed} failed");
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
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| format!("COM init: {e}"))?;
                let factory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("WIC factory: {e}"))?;
                Ok(Self { factory })
            }
        }

        pub fn decode(&self, path: &Path) -> Result<Decoded, String> {
            fn wic(what: &'static str) -> impl Fn(windows::core::Error) -> String {
                move |e| format!("{what}: {e}")
            }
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
                conv.Initialize(&frame, &GUID_WICPixelFormat128bppRGBAFloat, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                    .map_err(wic("convert"))?;
                let mut rgba = vec![0f32; width as usize * height as usize * 4];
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
