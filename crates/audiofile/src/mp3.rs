//! MP3 encoding (MPEG-1 Audio Layer III), written from the standard's public description
//! (ISO/IEC 11172-3): the 32-band polyphase analysis filterbank, an MDCT of every band to 576
//! spectral lines per granule with alias reduction, a power-law quantiser whose step is searched
//! to fill the frame's bits, and Huffman coding with the standard's tables ([`tables`]).
//!
//! What it leaves out, all of it optional in the format: constant bitrate only, long blocks only
//! (no window switching, so a sharp attack can pre-echo), plain left/right stereo, no scalefactors
//! and no bit reservoir (every frame stands alone). There is no psychoacoustic model: the bits go
//! to the smallest error the quantiser can reach, not to the least audible one, so at low rates it
//! sounds rougher than an encoder that shapes its noise. Nor is there a gapless tag: a decoder
//! plays the stream [`MP3_DELAY`] samples late and up to a frame of silence long.

use std::f64::consts::PI;

use loopcraft_dsp::AudioBuffer;

/// MSB-first bit writer, reused by both FLAC and MP3 encoders.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    pending: u32,
}

impl Bits {
    fn put(&mut self, value: u64, bits: u32) {
        self.acc = (self.acc << bits) | (value & ((1 << bits) - 1));
        self.pending += bits;
        while self.pending >= 8 {
            self.pending -= 8;
            self.out.push((self.acc >> self.pending) as u8);
        }
    }

    fn align(&mut self) {
        self.put(0, (8 - self.pending) % 8);
    }

    fn len(&self) -> usize {
        self.out.len() * 8 + self.pending as usize
    }
}

mod tables;
use tables::*;

/// The bitrates of MPEG-1 Layer III in kbit/s, in the order of the frame header's code (from 1).
pub const MP3_BITRATES: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
/// The sample rates [`encode_mp3`] takes, in the order of the frame header's code.
pub const MP3_RATES: [u32; 3] = [44100, 48000, 32000];
/// How many samples a decoder's output lags what was encoded: 481 through the two filterbanks
/// and the 576 of a granule that the MDCT overlaps by.
pub const MP3_DELAY: usize = 1057;

/// Spectral lines in a granule: 18 in each of the 32 bands. A frame is two granules.
const LINES: usize = 576;
/// The largest quantised value there is a code for: 15, and an escape of 13 bits.
const LARGEST: u32 = 15 + 8191;

/// The coefficients of the transforms, computed once per stream.
struct Transforms {
    /// The analysis window C[i].
    window: [f32; 512],
    /// The matrixing: `cos((2 band + 1)(k - 16) π/64)` at `band * 64 + k`.
    matrix: Vec<f32>,
    /// The windowed MDCT: what the 36 samples `n` of a band weigh in its line `k`, at `k * 36 + n`.
    mdct: Vec<f32>,
    /// The alias reduction butterflies (cs, ca) at the edges of the bands.
    alias: [(f32, f32); 8],
}

impl Transforms {
    fn new() -> Self {
        let half = |i: usize| WINDOW.get(i).map_or(0.0, |c| *c as f32 / (1 << 21) as f32);
        Transforms {
            // The prototype filter is symmetric, and the window is that filter with every other
            // run of 64 taps negated: the second half mirrors the first with the sign turned,
            // but for the taps at multiples of 64.
            window: std::array::from_fn(|i| match i {
                ..=256 => half(i),
                _ if i % 64 == 0 => half(512 - i),
                _ => -half(512 - i),
            }),
            matrix: (0..32 * 64).map(|i| ((2 * (i / 64) + 1) as f64 * ((i % 64) as f64 - 16.0) * PI / 64.0).cos() as f32).collect(),
            // A sine window, and 1/9 so that the decoder's unscaled inverse gives the samples back.
            mdct: (0..18 * 36)
                .map(|i| (i / 36, i % 36))
                .map(|(k, n)| ((PI / 36.0 * (n as f64 + 0.5)).sin() * (PI / 72.0 * ((2 * n + 19) * (2 * k + 1)) as f64).cos() / 9.0) as f32)
                .collect(),
            alias: [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037].map(|c: f64| ((1.0 / c.hypot(1.0)) as f32, (c / c.hypot(1.0)) as f32)),
        }
    }

    /// The spectral lines of the granule that starts `at` samples into the signal. `pcm` is the
    /// signal behind 480 zeros, the history the first window reaches back over; `prev` holds the
    /// band samples of the granule before and is left holding this one's.
    fn spectrum(&self, pcm: &[f32], at: usize, prev: &mut [f32; LINES]) -> [f32; LINES] {
        let mut bands = [0.0f32; LINES];
        for step in 0..18 {
            // Every 32 new samples give one sample of each band: the last 512, newest first,
            // under the window, folded to 64 and matrixed.
            let Some(recent) = pcm.get(at + 32 * step..at + 32 * step + 512) else { continue };
            let mut folded = [0.0f32; 64];
            for (i, (c, x)) in self.window.iter().zip(recent.iter().rev()).enumerate() {
                folded[i % 64] += c * x;
            }
            for (band, row) in self.matrix.chunks_exact(64).enumerate() {
                let sample: f32 = row.iter().zip(&folded).map(|(m, y)| m * y).sum();
                // Odd bands come out of the filterbank with their spectrum reversed: negating
                // every other sample turns it back.
                bands[band * 18 + step] = if band & step & 1 == 1 { -sample } else { sample };
            }
        }
        let mut xr = [0.0f32; LINES];
        for ((lines, before), now) in xr.chunks_exact_mut(18).zip(prev.chunks_exact(18)).zip(bands.chunks_exact(18)) {
            for (line, weights) in lines.iter_mut().zip(self.mdct.chunks_exact(36)) {
                *line = before.iter().chain(now).zip(weights).map(|(sample, weight)| sample * weight).sum();
            }
        }
        *prev = bands;
        // Neighbouring bands overlap: the decoder rotates the eight lines on either side of an
        // edge against each other to cancel the alias, so they are rotated the other way here.
        for edge in (18..LINES).step_by(18) {
            for (i, (cs, ca)) in self.alias.iter().enumerate() {
                let (low, high) = (xr[edge - 1 - i], xr[edge + i]);
                (xr[edge - 1 - i], xr[edge + i]) = (low * cs + high * ca, high * cs - low * ca);
            }
        }
        xr
    }
}

/// Big-value table `n`: its code words, their lengths, the side of the square of pairs they
/// cover, and its linbits (the width of the escape that follows a 15).
fn table(n: usize) -> (&'static [u16], &'static [u8], usize, u32) {
    match n {
        1 => (&CODES_1, &LENS_1, 2, 0),
        2 => (&CODES_2, &LENS_2, 3, 0),
        3 => (&CODES_3, &LENS_3, 3, 0),
        5 => (&CODES_5, &LENS_5, 4, 0),
        6 => (&CODES_6, &LENS_6, 4, 0),
        7 => (&CODES_7, &LENS_7, 6, 0),
        8 => (&CODES_8, &LENS_8, 6, 0),
        9 => (&CODES_9, &LENS_9, 6, 0),
        10 => (&CODES_10, &LENS_10, 8, 0),
        11 => (&CODES_11, &LENS_11, 8, 0),
        12 => (&CODES_12, &LENS_12, 8, 0),
        13 => (&CODES_13, &LENS_13, 16, 0),
        15 => (&CODES_15, &LENS_15, 16, 0),
        16..=23 => (&CODES_16, &LENS_16, 16, [1, 2, 3, 4, 6, 8, 10, 13][n - 16]),
        24..=31 => (&CODES_24, &LENS_24, 16, [4, 5, 6, 7, 8, 9, 11, 13][n - 24]),
        // Table 0 codes a region of zeros in no bits at all.
        _ => (&[], &[], 1, 0),
    }
}

/// Where the pair (x, y) is in a big-value table of that side; what is past 15 is escaped.
fn pair(x: u32, y: u32, side: usize) -> usize {
    x.min(15) as usize * side + y.min(15) as usize
}

/// Where a quadruple of zeros and ones is in the count1 tables.
fn quad(values: &[u32]) -> usize {
    values.iter().fold(0, |cell, v| (cell << 1 | (*v as usize & 1)) & 15)
}

/// The big-value table that codes `lines` in the fewest bits, and how many those are.
fn best_table(lines: &[u32]) -> (usize, usize) {
    let largest = lines.iter().copied().max().unwrap_or(0);
    // Past 15, each of the two families of escaping tables has one with just enough linbits.
    let escaping = [16..24, 24..32].map(|mut family| family.find(|n| largest.saturating_sub(15) >> table(*n).3 == 0).unwrap_or(31));
    let candidates: &[usize] = match largest {
        0 => &[],
        1 => &[1],
        2 => &[2, 3],
        3 => &[5, 6],
        4..=5 => &[7, 8, 9],
        6..=7 => &[10, 11, 12],
        8..=15 => &[13, 15],
        _ => &escaping,
    };
    let bits = |n: usize| {
        let (_, lens, side, linbits) = table(n);
        let escapes = lines.iter().filter(|v| **v >= 15).count() * linbits as usize;
        let words: usize =
            lines.chunks_exact(2).map(|p| p.first().zip(p.last()).and_then(|(x, y)| lens.get(pair(*x, *y, side))).map_or(0, |l| usize::from(*l))).sum();
        words + escapes
    };
    // Every table spends a sign bit on each value that is not zero.
    let signs = lines.iter().filter(|v| **v != 0).count();
    candidates.iter().map(|n| (bits(*n) + signs, *n)).min().map_or((0, 0), |(bits, n)| (n, bits))
}

/// How a granule's quantised lines are coded: what its side information says of them.
#[derive(Default)]
struct Coding {
    /// The lines coded in pairs (the big values) are three regions, each with its own table:
    /// where each ends.
    ends: [usize; 3],
    tables: [usize; 3],
    /// The scalefactor bands in the first region, and as many in the second.
    third: usize,
    /// Where the quadruples of zeros and ones after the big values end; only zeros follow.
    end: usize,
    quad_table: usize,
    bits: usize,
}

/// Lays quantised lines out in regions and picks their tables; `None` when a value is larger
/// than any code. `bands` are the scalefactor band edges, where regions may meet.
fn layout(q: &[u32; LINES], bands: &[usize; 23]) -> Option<Coding> {
    if q.iter().any(|v| *v > LARGEST) {
        return None;
    }
    let end = q.iter().rposition(|v| *v != 0).map_or(0, |last| (last + 2) & !1);
    let mut big = end;
    while big >= 4 && q.get(big - 4..big).is_some_and(|four| four.iter().all(|v| *v <= 1)) {
        big -= 4;
    }
    // shortcut: the regions are thirds of the bands in use rather than the split that codes
    // smallest; search the splits if the bits this wastes come to matter.
    let third = (bands.iter().position(|edge| *edge >= big).unwrap_or(22) / 3).max(1);
    let edge = |band: usize| bands.get(band).map_or(big, |edge| (*edge).min(big));
    let mut coding = Coding { ends: [edge(third), edge(2 * third), big], third, end, ..Coding::default() };
    let mut start = 0;
    for (stop, table) in coding.ends.into_iter().zip(&mut coding.tables) {
        let (n, bits) = best_table(q.get(start..stop).unwrap_or_default());
        (*table, coding.bits, start) = (n, coding.bits + bits, stop);
    }
    let quads = q.get(big..end).unwrap_or_default();
    let words = |t: usize| quads.chunks_exact(4).filter_map(|four| QUAD_LENS.get(t)?.get(quad(four))).map(|l| usize::from(*l)).sum::<usize>();
    coding.quad_table = usize::from(words(1) < words(0));
    coding.bits += words(coding.quad_table) + quads.iter().filter(|v| **v != 0).count();
    Some(coding)
}

/// Quantises a granule with the finest step whose coding fits in `budget` bits: the global gain
/// that says the step, the quantised magnitudes and their layout.
fn quantise(xr: &[f32; LINES], budget: usize, bands: &[usize; 23]) -> (u32, [u32; LINES], Coding) {
    // The decoder restores a line as q^(4/3) · 2^((gain - 210) / 4).
    let compressed = xr.map(|x| x.abs().powf(0.75));
    let mut found = (0, [0; LINES], Coding::default());
    // The bits fall as the gain rises: the lowest gain that fits is found by bisection.
    let (mut low, mut high) = (0u32, 256);
    while low < high {
        let gain = (low + high) / 2;
        let scale = 2f32.powf((210.0 - gain as f32) * 0.1875);
        // The standard's rounding: a little below half, as the power law favours the lower value.
        let q = compressed.map(|c| (c * scale + 0.4054) as u32);
        match layout(&q, bands).filter(|coding| coding.bits <= budget) {
            Some(coding) => (found, high) = ((gain, q, coding), gain),
            None => low = gain + 1,
        }
    }
    found
}

/// Writes quantised lines as `coding` lays them out; the signs are those of `xr`.
fn write_lines(w: &mut Bits, q: &[u32; LINES], xr: &[f32; LINES], coding: &Coding) {
    let sign = |w: &mut Bits, i: usize| {
        if q.get(i).is_some_and(|v| *v != 0) {
            w.put(u64::from(xr.get(i).is_some_and(|x| *x < 0.0)), 1);
        }
    };
    let mut start = 0;
    for (stop, n) in coding.ends.into_iter().zip(coding.tables) {
        let (codes, lens, side, linbits) = table(n);
        for i in (start..stop).step_by(2) {
            let (Some(&x), Some(&y)) = (q.get(i), q.get(i + 1)) else { continue };
            let cell = pair(x, y, side);
            if let (Some(code), Some(len)) = (codes.get(cell), lens.get(cell)) {
                w.put(u64::from(*code), u32::from(*len));
            }
            for (i, v) in [(i, x), (i + 1, y)] {
                if v >= 15 {
                    w.put(u64::from(v - 15), linbits);
                }
                sign(w, i);
            }
        }
        start = stop;
    }
    for i in (start..coding.end).step_by(4) {
        let cell = quad(q.get(i..i + 4).unwrap_or_default());
        if let (Some(code), Some(len)) =
            (QUAD_CODES.get(coding.quad_table).and_then(|t| t.get(cell)), QUAD_LENS.get(coding.quad_table).and_then(|t| t.get(cell)))
        {
            w.put(u64::from(*code), u32::from(*len));
        }
        (i..i + 4).for_each(|i| sign(w, i));
    }
}

/// Encodes a constant-bitrate MP3 stream of `kbps` kbit/s (one of [`MP3_BITRATES`]; any other
/// number means the next one up), mono or stereo: the first two channels are kept, and samples
/// are clipped to full scale. The sample rate must be one of [`MP3_RATES`]; the format holds no
/// other, and for any other the result is empty, so resample or refuse before calling.
pub fn encode_mp3(audio: &AudioBuffer, kbps: u32) -> Result<Vec<u8>, String> {
    let rate = audio.sample_rate;
    let Some((rate_code, bands)) = MP3_RATES.iter().position(|r| *r == rate).and_then(|code| Some((code, BANDS.get(code)?))) else {
        return Err(format!("unsupported sample rate {} (must be one of {:?})", rate, MP3_RATES));
    };
    let requested_kbps = kbps;
    let (bitrate_code, kbps) = if requested_kbps == 0 {
        return Err("kbps must be > 0".into());
    } else {
        MP3_BITRATES.iter().copied().enumerate().find(|(_, rate)| *rate >= requested_kbps).unwrap_or((13, 320))
    };
    let channels = audio.channels.len().clamp(1, 2);
    let side_bytes = if channels == 1 { 17 } else { 32 };
    // Enough frames for the decoder, which runs late, to give every sample back.
    let frames = (audio.frames() + MP3_DELAY).div_ceil(2 * LINES);
    let pcm: Vec<Vec<f32>> = (0..channels)
        .map(|c| {
            let source = audio.channels.get(c).map_or(&[][..], |channel| channel.get(..audio.frames()).unwrap_or(channel));
            let sample = |i: usize| source.get(i).filter(|s| s.is_finite()).map_or(0.0, |s| s.clamp(-1.0, 1.0));
            std::iter::repeat_n(0.0, 480).chain((0..frames * 2 * LINES).map(sample)).collect()
        })
        .collect();

    let transforms = Transforms::new();
    let mut prev = vec![[0.0f32; LINES]; channels];
    let mut out = Vec::new();
    // What the frames so far fall short of the bitrate by, in bytes times the sample rate.
    let mut short = 0;
    for frame in 0..frames {
        // A frame is the bitrate's worth of 1152 samples: where that is no whole number of bytes,
        // a padding byte now and then keeps the average.
        short += 144_000 * kbps % rate;
        let padding = u32::from(short >= rate);
        short -= padding * rate;
        let size = (144_000 * kbps / rate + padding) as usize;

        let mut side = Bits::default();
        side.put(0xFFFB, 16); // sync word, MPEG-1, Layer III, no CRC
        side.put(bitrate_code as u64 + 1, 4);
        side.put(rate_code as u64, 2);
        side.put(u64::from(padding), 1);
        side.put(0, 1); // private bit
        // The mode (mono or stereo) and no mode extension; not copyrighted, an original, no emphasis.
        side.put(if channels == 1 { 0b1100_0100 } else { 0b0000_0100 }, 8);
        side.put(0, 9); // main_data_begin: no bit reservoir
        side.put(0, if channels == 1 { 5 } else { 3 }); // private bits
        side.put(0, 4 * channels as u32); // scfsi: there are no scalefactors to share

        let mut main = Bits::default();
        let mut left = size.saturating_sub(4 + side_bytes) * 8;
        // Granule by granule, and in each channel by channel. A part may take its share of the
        // bits that are left (12 bits state its length), so what one leaves the next can use.
        for part in 0..2 * channels {
            let (granule, channel) = (part / channels, part % channels);
            let (Some(pcm), Some(prev)) = (pcm.get(channel), prev.get_mut(channel)) else { continue };
            let xr = transforms.spectrum(pcm, (frame * 2 + granule) * LINES, prev);
            let (gain, q, coding) = quantise(&xr, (left / (2 * channels - part)).min(4095), bands);
            let start = main.len();
            write_lines(&mut main, &q, &xr, &coding);
            let length = main.len() - start;
            left = left.saturating_sub(length);
            side.put(length as u64, 12); // part2_3_length
            side.put(coding.ends[2] as u64 / 2, 9); // big_values
            side.put(u64::from(gain), 8);
            side.put(0, 4); // scalefac_compress: scalefactors of no bits
            side.put(0, 1); // no window switching: a long block
            coding.tables.iter().for_each(|n| side.put(*n as u64, 5));
            side.put(coding.third.saturating_sub(1) as u64, 4); // region0_count
            side.put(coding.third.saturating_sub(1) as u64, 3); // region1_count
            side.put(coding.quad_table as u64, 3); // no preflag, scalefac_scale 0, count1table_select
        }
        main.align();
        let end = out.len() + size;
        out.append(&mut side.out);
        out.append(&mut main.out);
        out.resize(end, 0);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;

    const RATE: u32 = 44100;

    /// A stereo signal of `frames` samples whose sides are `left` and `right` of the sample index.
    fn stereo(rate: u32, frames: usize, left: impl Fn(f32) -> f32, right: impl Fn(f32) -> f32) -> AudioBuffer {
        AudioBuffer { sample_rate: rate, channels: vec![(0..frames).map(|i| left(i as f32)).collect(), (0..frames).map(|i| right(i as f32)).collect()] }
    }

    fn sine(rate: u32) -> AudioBuffer {
        let turn = std::f32::consts::TAU / rate as f32;
        stereo(rate, 30_000, |i| (i * 1000.0 * turn).sin() * 0.5, |i| (i * 3000.0 * turn).sin() * 0.25)
    }

    /// 100 Hz to 12 kHz on the left, and back down on the right.
    fn sweep(rate: u32) -> AudioBuffer {
        let chirp = move |i: f32| (std::f32::consts::TAU * (100.0 * i + 11_900.0 * i * i / 60_000.0) / rate as f32).sin() * 0.5;
        stereo(rate, 30_000, chirp, move |i| chirp(29_999.0 - i))
    }

    fn noise(rate: u32) -> AudioBuffer {
        let hash =
            |i: f32, seed: u32| ((i as u32 ^ seed).wrapping_mul(0x9E37_79B1).rotate_left(13).wrapping_mul(0x85EB_CA6B) >> 8) as f32 / (1 << 23) as f32 - 1.0;
        stereo(rate, 30_000, move |i| hash(i, 0x1234_5678) * 0.5, move |i| hash(i, 0x0BAD_CAFE) * 0.5)
    }

    /// The signal-to-noise ratio in dB of `back`, read `delay` samples late, against `source`.
    fn snr(source: &[f32], back: &[f32], delay: usize) -> f32 {
        let (signal, error) =
            source.iter().zip(&back[delay..]).fold((0.0f64, 0.0f64), |(s, e), (a, b)| (s + f64::from(a * a), e + f64::from((a - b) * (a - b))));
        (10.0 * (signal / error.max(1e-30)).log10()) as f32
    }

    /// Encodes and decodes: the stream is whole frames of the size the bitrate asks for, and
    /// the decoder gives back the rate, the channels and every sample, late by the delay.
    fn round_trip(source: &AudioBuffer, kbps: u32) -> AudioBuffer {
        let mp3 = encode_mp3(source, kbps).unwrap();
        let frames = (source.frames() + MP3_DELAY).div_ceil(1152);
        let (mut at, mut count) = (0, 0);
        while at < mp3.len() {
            let header = &mp3[at..at + 4];
            assert_eq!((header[0], header[1], header[3] & 0x3F), (0xFF, 0xFB, 4), "frame {count} at byte {at}");
            let (bitrate, rate) = (MP3_BITRATES[usize::from(header[2] >> 4) - 1], MP3_RATES[usize::from(header[2] >> 2 & 3)]);
            assert_eq!((bitrate, rate, header[3] >> 6 == 3), (kbps, source.sample_rate, source.channels.len() == 1));
            (at, count) = (at + (144_000 * bitrate / rate + u32::from(header[2] >> 1 & 1)) as usize, count + 1);
        }
        let exact = frames as f64 * 144_000.0 * f64::from(kbps) / f64::from(source.sample_rate);
        assert!((at, count) == (mp3.len(), frames) && (at as f64 - exact).abs() < 1.0, "{kbps} kbit/s: {at} bytes in {count} frames for {exact}");
        let back = decode(mp3, Some("mp3")).unwrap();
        assert_eq!((back.sample_rate, back.channels.len(), back.frames()), (source.sample_rate, source.channels.len(), frames * 1152));
        back
    }

    /// The lower of the two sides' signal-to-noise ratios, each against its own side.
    fn worst(source: &AudioBuffer, back: &AudioBuffer) -> f32 {
        source.channels.iter().zip(&back.channels).map(|(a, b)| snr(a, b, MP3_DELAY)).fold(f32::MAX, f32::min)
    }

    #[test]
    fn decodes_to_the_input_at_every_bitrate_and_closer_as_the_rate_rises() {
        // The least signal-to-noise ratio in dB at 128, 160, 192, 256 and 320 kbit/s. Noise is the
        // worst case: nothing in it is redundant, so the ratio is what the bits per line allow.
        let cases = [
            ("sine", sine(RATE), [44.0, 46.0, 48.0, 51.0, 54.0]),
            ("sweep", sweep(RATE), [44.0, 46.0, 48.0, 52.0, 56.0]),
            ("noise", noise(RATE), [5.0, 7.0, 9.0, 13.0, 16.0]),
        ];
        for (name, source, floors) in cases {
            let mut last = 0.0;
            for (kbps, floor) in [128, 160, 192, 256, 320].into_iter().zip(floors) {
                let back = round_trip(&source, kbps);
                let ratio = worst(&source, &back);
                println!("{name} {kbps}: {ratio:.1}");
                assert!(ratio > floor && ratio > last, "{name} at {kbps} kbit/s: {ratio} dB");
                let swapped = AudioBuffer { sample_rate: RATE, channels: back.channels.into_iter().rev().collect() };
                assert!(worst(&source, &swapped) < 3.0, "{name}: left and right are not swapped");
                last = ratio;
            }
        }
    }

    #[test]
    fn the_decoder_runs_late_by_the_delay() {
        let source = noise(RATE);
        let back = round_trip(&source, 320);
        let best = (0..2400).map(|d| (snr(&source.channels[0], &back.channels[0], d), d)).fold((f32::MIN, 0), |a, b| if b.0 > a.0 { b } else { a });
        assert_eq!(best.1, MP3_DELAY, "{best:?}");
    }

    #[test]
    fn mono_the_other_sample_rates_and_every_bitrate_of_the_format() {
        for rate in [48000, 32000] {
            let source = sine(rate);
            let ratio = worst(&source, &round_trip(&source, 192));
            println!("{rate}: {ratio:.1}");
            assert!(ratio > 45.0, "{rate} Hz: {ratio} dB");
        }
        // One channel has the bits of two.
        let mut mono = sweep(RATE);
        mono.channels.truncate(1);
        let mut last = 0.0;
        for kbps in MP3_BITRATES {
            let ratio = worst(&mono, &round_trip(&mono, kbps));
            println!("mono {kbps}: {ratio:.1}");
            assert!(ratio > last && ratio > 20.0, "mono at {kbps} kbit/s: {ratio} dB after {last}");
            last = ratio;
        }
        assert!(last > 60.0, "{last} dB with 320 kbit/s for one channel");
    }

    #[test]
    fn silence_stays_silent_and_odd_input_is_a_valid_stream() {
        let silence = AudioBuffer { sample_rate: 48000, channels: vec![vec![0.0; 5000]; 2] };
        assert_eq!(round_trip(&silence, 128).peak(), 0.0);
        // No audio at all, one sample, and more channels than the format has (the first two are
        // kept): whole frames all the same, one unless the delay runs into a second.
        let cases = [
            (Vec::new(), vec![Vec::new()]),
            (vec![vec![0.5]], vec![vec![0.5]]),
            (vec![vec![0.25; 96]; 5], vec![vec![0.25; 96]; 2]),
            (vec![Vec::new(); 2], vec![Vec::new(); 2]),
        ];
        for (channels, kept) in cases {
            let (odd, plain) = (AudioBuffer { sample_rate: RATE, channels }, AudioBuffer { sample_rate: RATE, channels: kept });
            let back = round_trip(&plain, 192);
            assert!(encode_mp3(&odd, 192).unwrap() == encode_mp3(&plain, 192).unwrap() && back.frames() == if plain.frames() == 96 { 2304 } else { 1152 });
            assert!(back.peak() <= plain.peak() * 1.2, "{} of {}", back.peak(), plain.peak());
        }
        // Ragged channels, samples beyond full scale and ones that are no numbers: clipped and zeroed.
        let loud = (0..4000).map(|i| if i % 50 < 25 { 7.0 } else { -7.0 }).collect();
        let broken = (0..900).map(|i| if i % 7 == 0 { f32::NAN } else { f32::INFINITY }).collect();
        let back = round_trip(&AudioBuffer { sample_rate: RATE, channels: vec![loud, broken] }, 320);
        assert!(back.channels.iter().flatten().all(|s| s.is_finite() && s.abs() < 1.5) && back.channels[0].iter().any(|s| s.abs() > 0.9));
        assert!(back.channels[1][MP3_DELAY + 1000..].iter().all(|s| s.abs() < 1e-3), "the short channel runs on as silence");
    }

    #[test]
    fn other_bitrates_round_up_and_other_sample_rates_give_nothing() {
        let source = sine(RATE);
        // kbps=0 returns an error (no valid bitrate >= 1 exists).
        assert!(encode_mp3(&source, 0).is_err());
        let size = |kbps: u32| encode_mp3(&source, kbps).unwrap().len();
        assert_eq!((size(1), size(129), size(191), size(321), size(u32::MAX)), (size(32), size(160), size(192), size(320), size(320)));
        assert!(size(128) < size(192) && size(192) < size(320));
        for rate in [0, 8000, 22050, 44099, 88200, 96000, u32::MAX] {
            assert!(encode_mp3(&AudioBuffer { sample_rate: rate, ..source.clone() }, 192).is_err(), "{rate} Hz");
        }
    }

    #[test]
    fn the_layout_counts_exactly_the_bits_that_are_written() {
        let transforms = Transforms::new();
        let source = noise(RATE);
        let pcm: Vec<f32> = std::iter::repeat_n(0.0, 480).chain(source.channels[0].iter().copied()).collect();
        let mut prev = [0.0; LINES];
        for (granule, budget) in [0, 40, 300, 1000, 2500, 4095, 4095].into_iter().enumerate() {
            let mut xr = transforms.spectrum(&pcm, granule * LINES, &mut prev);
            // One line far above the rest takes the escapes, and holds the step up.
            if granule == 6 {
                xr[9] = -900.0;
            }
            let (gain, q, coding) = quantise(&xr, budget, &BANDS[0]);
            let mut w = Bits::default();
            write_lines(&mut w, &q, &xr, &coding);
            assert!(w.len() == coding.bits && coding.bits <= budget && gain < 256, "granule {granule}: {} bits written, {} counted", w.len(), coding.bits);
            assert!(coding.ends.is_sorted() && coding.ends[2] <= coding.end && coding.end <= LINES && coding.tables.iter().all(|n| ![4, 14].contains(n)));
            assert_eq!(budget < 300, q.iter().all(|v| *v == 0), "granule {granule}: noise takes more than a few bits");
            assert!(granule < 6 || (q[9] > 15 && q[9] <= LARGEST && coding.tables[0] >= 16), "{} in table {}", q[9], coding.tables[0]);
        }
        // Every table is complete and free of prefixes: its words fill the code space exactly.
        for n in (1..32).filter(|n| ![4, 14].contains(n)) {
            let (codes, lens, side, _) = table(n);
            assert_eq!((codes.len(), lens.len()), (side * side, side * side), "table {n}");
            assert_eq!(lens.iter().map(|l| 1u64 << (32 - l)).sum::<u64>(), 1 << 32, "table {n}");
            assert!(codes.iter().zip(lens).all(|(code, len)| u32::from(*code) < 1 << len), "table {n}");
        }
    }
}
