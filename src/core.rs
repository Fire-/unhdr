//! Platform-independent math: undo the scRGB expansion of a PQ signal, measure
//! what the recovered signal looks like, and decide whether it was an SDR frame.

/// Windows scRGB: linear BT.709 primaries, 1.0 = 80 nits.
pub const SCRGB_WHITE_NITS: f64 = 80.0;
pub const PQ_PEAK_NITS: f64 = 10_000.0;

/// BT.709 -> BT.2020 linear RGB (ITU-R BT.2087).
pub const M709_TO_2020: [[f64; 3]; 3] = [
    [0.627_403_895_934_699, 0.329_283_038_377_884, 0.043_313_065_687_417],
    [0.069_097_289_358_232, 0.919_540_395_075_459, 0.011_362_315_566_309],
    [0.016_391_438_875_150, 0.088_013_307_877_226, 0.895_595_253_247_624],
];

// f64 throughout: PQ is so steep near black that f32 rounding in linear light
// (~1e-8) shifts near-black channels by whole 10-bit levels.
const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = 2523.0 / 4096.0 * 128.0;
const C1: f64 = 3424.0 / 4096.0;
const C2: f64 = 2413.0 / 4096.0 * 32.0;
const C3: f64 = 2392.0 / 4096.0 * 32.0;

/// SMPTE ST 2084 inverse EOTF. `y` is linear light normalised to 10,000 nits.
pub fn pq_encode(y: f64) -> f64 {
    let ym = y.clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * ym) / (1.0 + C3 * ym)).powf(M2)
}

/// Linear BT.2020 light (normalised to 10,000 nits) for one scRGB pixel. Not clamped.
pub fn scrgb_to_lin2020(p: [f32; 3]) -> [f64; 3] {
    let p = p.map(f64::from);
    let k = SCRGB_WHITE_NITS / PQ_PEAK_NITS;
    let m = &M709_TO_2020;
    [
        (m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2]) * k,
        (m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2]) * k,
        (m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2]) * k,
    ]
}

/// PQ code values (0..1) that Windows expanded into this scRGB pixel.
#[cfg(test)]
pub fn scrgb_to_pq(p: [f32; 3]) -> [f32; 3] {
    scrgb_to_lin2020(p).map(|l| pq_encode(l) as f32)
}

/// Converts interleaved scRGB (RGBA or RGB, `stride` floats per pixel) into
/// interleaved RGB PQ code values, plus the count of channels that fell
/// meaningfully outside the BT.2020 gamut.
pub fn convert(src: &[f32], stride: usize) -> (Vec<f32>, u64) {
    let pixels = src.len() / stride;
    let mut out = vec![0f32; pixels * 3];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = pixels.div_ceil(threads).max(1);
    let mut neg_total = 0u64;
    std::thread::scope(|s| {
        let handles: Vec<_> = out
            .chunks_mut(chunk * 3)
            .zip(src.chunks(chunk * stride))
            .map(|(dst, src)| {
                s.spawn(move || {
                    let mut neg = 0u64;
                    for (d, p) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.chunks_exact(stride)) {
                        let l = scrgb_to_lin2020([p[0], p[1], p[2]]);
                        // JXR stores half floats, so allow rounding noise around zero.
                        neg += l.iter().filter(|&&v| v < -1e-5).count() as u64;
                        *d = l.map(|v| pq_encode(v) as f32);
                    }
                    neg
                })
            })
            .collect();
        for h in handles {
            neg_total += h.join().expect("worker thread panicked");
        }
    });
    (out, neg_total)
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    /// Share of pixels whose brightest channel is at ~10,000 nits (PQ code >= 0.98).
    pub peak: f64,
    /// Share of pixels whose brightest channel is above ~1,000 nits (PQ code >= 0.75).
    pub bright: f64,
    /// Share of channels outside the BT.2020 gamut.
    pub out_of_gamut: f64,
    /// Share of sampled code values within 0.1 step of an 8-bit / 10-bit level.
    pub grid8: f64,
    pub grid10: f64,
}

pub fn analyze(code: &[f32], out_of_gamut_channels: u64) -> Stats {
    let pixels = code.len() / 3;
    let (mut peak, mut bright) = (0u64, 0u64);
    for p in code.as_chunks::<3>().0 {
        let m = p[0].max(p[1]).max(p[2]);
        peak += (m >= 0.98) as u64;
        bright += (m >= 0.75) as u64;
    }
    let grid = |levels: f32| {
        let (mut hit, mut n) = (0u64, 0u64);
        for &c in code.iter().step_by(7) {
            if c > 0.02 && c < 0.98 {
                let x = c * levels;
                hit += ((x - x.round()).abs() < 0.1) as u64;
                n += 1;
            }
        }
        if n == 0 { 0.0 } else { hit as f64 / n as f64 }
    };
    Stats {
        peak: peak as f64 / pixels.max(1) as f64,
        bright: bright as f64 / pixels.max(1) as f64,
        out_of_gamut: out_of_gamut_channels as f64 / code.len().max(1) as f64,
        grid8: grid(255.0),
        grid10: grid(1023.0),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An SDR frame whose code values were read as BT.2020 PQ. Fixable exactly.
    SdrInPq,
    /// Looks like real HDR content; this tool would wreck it.
    RealHdr,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::SdrInPq => "mislabeled SDR",
            Kind::RealHdr => "real HDR",
        }
    }
}

/// Decision thresholds. An SDR frame read as PQ puts every full-white pixel
/// (HUD text, UI) at 10,000 nits, which real HDR output practically never does.
pub const MIN_PEAK_SHARE: f64 = 0.0005;
pub const MAX_OUT_OF_GAMUT: f64 = 0.001;
/// Random values land within 0.1 step of a grid ~20% of the time. Real 10-bit
/// captures measure 0.65-1.0: saturated colours lose exactness in half floats.
pub const MIN_GRID_SHARE: f64 = 0.5;

pub fn classify(s: &Stats) -> Kind {
    if s.peak >= MIN_PEAK_SHARE && s.out_of_gamut <= MAX_OUT_OF_GAMUT { Kind::SdrInPq } else { Kind::RealHdr }
}

/// Bit depth of the original signal, if the code values sit on a clean grid.
pub fn source_bits(s: &Stats) -> Option<u8> {
    if s.grid8 >= MIN_GRID_SHARE {
        Some(8)
    } else if s.grid10 >= MIN_GRID_SHARE {
        Some(10)
    } else {
        None
    }
}

/// PNG sample bytes for the code values. 8-bit sources become 8-bit PNG; 10-bit
/// sources are snapped to their 10-bit levels and stored in 16 bits by bit
/// replication; anything else is stored at full 16-bit precision.
pub fn to_png_samples(code: &[f32], bits: Option<u8>) -> (png::BitDepth, Vec<u8>) {
    match bits {
        Some(8) => (png::BitDepth::Eight, code.iter().map(|&c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).collect()),
        Some(b) => {
            let max = ((1u32 << b) - 1) as f32;
            let (up, down) = (16 - b as u32, 2 * b as u32 - 16);
            let mut out = Vec::with_capacity(code.len() * 2);
            for &c in code {
                let q = (c.clamp(0.0, 1.0) * max).round() as u16;
                let v = (q << up) | (q >> down);
                out.extend_from_slice(&v.to_be_bytes());
            }
            (png::BitDepth::Sixteen, out)
        }
        None => {
            let mut out = Vec::with_capacity(code.len() * 2);
            for &c in code {
                let v = (c.clamp(0.0, 1.0) * 65535.0).round() as u16;
                out.extend_from_slice(&v.to_be_bytes());
            }
            (png::BitDepth::Sixteen, out)
        }
    }
}

pub fn write_png<W: std::io::Write>(
    w: W,
    width: u32,
    height: u32,
    depth: png::BitDepth,
    sbit: Option<u8>,
    samples: &[u8],
) -> Result<(), png::EncodingError> {
    let mut enc = png::Encoder::new(w, width, height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(depth);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    enc.set_compression(png::Compression::Balanced);
    let mut writer = enc.write_header()?;
    if let (Some(b), png::BitDepth::Sixteen) = (sbit, depth) {
        writer.write_chunk(png::chunk::sBIT, &[b, b, b])?;
    }
    writer.write_image_data(samples)?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pq_decode(e: f64) -> f64 {
        let (m1, m2, c1, c2, c3) = (M1, M2, C1, C2, C3);
        let ep = e.powf(1.0 / m2);
        ((ep - c1).max(0.0) / (c2 - c3 * ep)).powf(1.0 / m1)
    }

    // The cofactor formula is written in terms of row and column indices.
    #[allow(clippy::needless_range_loop)]
    fn invert(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
        let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        let mut r = [[0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                let (a, b) = ((j + 1) % 3, (j + 2) % 3);
                let (c, d) = ((i + 1) % 3, (i + 2) % 3);
                r[i][j] = (m[a][c] * m[b][d] - m[a][d] * m[b][c]) / det;
            }
        }
        r
    }

    /// Re-creates the capture bug in f64: SDR code values read as BT.2020 PQ, then
    /// converted to scRGB the way Windows does.
    fn bug(code: [f64; 3]) -> [f32; 3] {
        let inv = invert(M709_TO_2020);
        let l = code.map(|c| pq_decode(c) * 10_000.0 / 80.0);
        let mut out = [0f32; 3];
        for i in 0..3 {
            out[i] = (inv[i][0] * l[0] + inv[i][1] * l[1] + inv[i][2] * l[2]) as f32;
        }
        out
    }

    /// Rounds to the nearest IEEE half float, subnormals included, like the JXR encoder.
    fn to_half(x: f32) -> f32 {
        if x == 0.0 {
            return 0.0;
        }
        let e = x.abs().log2().floor().max(-14.0);
        let step = 2f32.powi(e as i32 - 10);
        (x / step).round() * step
    }

    #[test]
    fn exact_inverse_of_the_bug() {
        // Even f32 scRGB input leaves ~1e-8 of noise in a zero channel next to a
        // bright one, which PQ turns into up to one level; everything else is exact.
        for v in 0..1024u32 {
            for mix in [[1.0, 1.0, 1.0], [1.0, 0.3, 0.0], [0.0, 0.6, 1.0], [0.1, 1.0, 0.05]] {
                let level = mix.map(|m: f64| (v as f64 * m).round());
                let got = scrgb_to_pq(bug(level.map(|l| l / 1023.0)));
                for i in 0..3 {
                    let q = (got[i] * 1023.0).round() as f64;
                    let tol = if level[i] < 32.0 { 1.0 } else { 0.0 };
                    assert!((q - level[i]).abs() <= tol, "level {v} mix {mix:?} ch {i} ({})", got[i] * 1023.0);
                }
            }
        }
    }

    #[test]
    fn greys_survive_half_float_storage() {
        // Saturated colours lose up to a couple of 10-bit levels to half-float
        // rounding in the file itself; neutral tones have no cross-channel leak.
        for v in 64..1024u32 {
            let l = v as f64 / 1023.0;
            let got = scrgb_to_pq(bug([l, l, l]).map(to_half));
            for c in got {
                assert_eq!((c * 1023.0).round() as u32, v);
            }
        }
    }
    #[test]
    fn matches_fortnite_hud_samples() {
        // Measured in the real capture: grey HUD text, and white HUD text.
        let grey = scrgb_to_pq([51.684, 51.699, 51.695]);
        assert!(grey.iter().all(|&c| (c - 231.0 / 255.0).abs() < 0.002), "{grey:?}");
        let white = scrgb_to_pq([125.0, 125.0, 125.0]);
        assert!(white.iter().all(|&c| c > 0.999), "{white:?}");
    }

    #[test]
    fn bit_replication_hits_both_ends() {
        let (_, s) = to_png_samples(&[0.0, 1.0, 512.0 / 1023.0], Some(10));
        assert_eq!(&s[0..2], &[0, 0]);
        assert_eq!(&s[2..4], &[0xff, 0xff]);
        assert_eq!(u16::from_be_bytes([s[4], s[5]]) >> 6, 512);
    }

    #[test]
    fn classifies_hud_white_as_sdr_and_dim_hdr_as_real() {
        let mut code = vec![0.5f32; 3 * 10_000];
        code[..30].fill(1.0);
        assert_eq!(classify(&analyze(&code, 0)), Kind::SdrInPq);
        let mut hdr = vec![0.5f32; 3 * 10_000];
        hdr[..30].fill(0.75);
        assert_eq!(classify(&analyze(&hdr, 0)), Kind::RealHdr);
        assert_eq!(classify(&analyze(&code, 1_000)), Kind::RealHdr);
    }
}
