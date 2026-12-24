//! Puts captured sound where it belongs in time, and keeps voice chat out of the "other" track.

use std::collections::VecDeque;
use std::time::Instant;

use replayo_core::wav::SAMPLE_RATE;

/// Captured 48 kHz interleaved stereo sound of one stem.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub stem_idx: usize,
    /// Position of the first frame on the capture clock, in 48 kHz frames.
    pub start: i64,
    pub samples: Vec<f32>,
}

impl AudioChunk {
    pub fn end(&self) -> i64 {
        self.start + (self.samples.len() / 2) as i64
    }
}

/// The 48 kHz frame position of now, counted from `clock_start`.
pub fn clock_frames(clock_start: Instant) -> i64 {
    (clock_start.elapsed().as_secs_f64() * f64::from(SAMPLE_RATE)) as i64
}

pub fn ms_to_frames(ms: u64) -> i64 {
    (ms * u64::from(SAMPLE_RATE) / 1000) as i64
}

/// Gives each batch of sound from one device its place on the capture clock.
///
/// Batches normally follow each other without a gap, whatever the moment they are picked up. But a
/// device delivers nothing while nothing plays, and the clocks of two devices drift apart, so a
/// batch that is clearly late or early moves to where the clock says it belongs.
#[derive(Debug, Default)]
pub struct StemClock {
    /// Where the next batch starts if nothing is missing.
    next: Option<i64>,
}

impl StemClock {
    /// Difference between batches and the clock that is only pick-up jitter: 60 ms.
    const JITTER: i64 = 2_880;
    /// Correcting a silent batch cannot be heard, so drift is corrected there first: 40 ms.
    const JITTER_IN_SILENCE: i64 = 1_920;

    /// Places `samples`, the newest of which was captured at `now`.
    pub fn place(&mut self, stem_idx: usize, now: i64, mut samples: Vec<f32>) -> AudioChunk {
        let frames = (samples.len() / 2) as i64;
        let by_clock = now - frames;
        let next = self.next.unwrap_or(by_clock);
        let silent = samples.iter().all(|s| s.abs() < 0.0005);
        let jitter = if silent { Self::JITTER_IN_SILENCE } else { Self::JITTER };
        let late = by_clock - next;
        let start = if late > jitter { by_clock } else { next };
        if late < -jitter {
            samples.drain(..(-late).min(frames) as usize * 2);
        }
        let chunk = AudioChunk { stem_idx, start, samples };
        self.next = Some(chunk.end());
        chunk
    }
}

/// Changes the sample rate of a stream that arrives in pieces, without a seam between them.
#[derive(Debug)]
pub struct StreamResampler {
    /// Input frames per output frame.
    step: f64,
    /// Position of the next output frame, counted from `last`.
    pos: f64,
    last: Option<[f32; 2]>,
}

impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: f64::from(from.max(1)) / f64::from(to.max(1)),
            pos: 0.0,
            last: None,
        }
    }

    pub fn process(&mut self, input: Vec<f32>) -> Vec<f32> {
        if (self.step - 1.0).abs() < 1e-9 {
            return input;
        }
        let (frames, _) = input.as_chunks::<2>();
        let Some(&newest) = frames.last() else {
            return Vec::new();
        };
        // Input frame 0 is the last one of the previous piece.
        let before = self.last;
        let at = |i: usize| match before {
            Some(l) if i == 0 => l,
            Some(_) => frames[i - 1],
            None => frames[i],
        };
        let count = frames.len() + usize::from(before.is_some());
        let mut out = Vec::with_capacity((frames.len() as f64 / self.step) as usize * 2 + 4);
        while self.pos + 1.0 < count as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (at(i), at(i + 1));
            out.extend([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            self.pos += self.step;
        }
        self.pos -= (count - 1) as f64;
        self.last = Some(newest);
        out
    }
}

/// Stretch of sound addressed by capture clock position. What was never captured reads as silence.
#[derive(Debug, Default)]
struct History {
    start: i64,
    frames: VecDeque<[f32; 2]>,
}

impl History {
    fn end(&self) -> i64 {
        self.start + self.frames.len() as i64
    }

    fn push(&mut self, chunk: &AudioChunk, keep: usize) {
        if self.frames.is_empty() || chunk.start - self.end() > keep as i64 {
            self.frames.clear();
            self.start = chunk.start;
        }
        while self.end() < chunk.start {
            self.frames.push_back([0.0; 2]);
        }
        let known = (self.end() - chunk.start).max(0) as usize;
        self.frames
            .extend(chunk.samples.as_chunks::<2>().0.iter().skip(known));
        let excess = self.frames.len().saturating_sub(keep);
        self.frames.drain(..excess);
        self.start += excess as i64;
    }

    fn at(&self, pos: i64) -> [f32; 2] {
        usize::try_from(pos - self.start)
            .ok()
            .and_then(|i| self.frames.get(i).copied())
            .unwrap_or_default()
    }

    fn mono(&self, from: i64, len: usize) -> Vec<f32> {
        (from..from + len as i64)
            .map(|p| self.at(p).iter().sum())
            .collect()
    }
}

/// Takes voice chat back out of the "other" stem, which Windows can only record as everything
/// except the game.
///
/// Both stems hold the same voice samples at a constant distance. That distance is measured once
/// and then kept, and the voice fades in and out of the subtraction. Deciding anew for every
/// 10 ms packet leaves a click at each packet edge.
#[derive(Debug, Default)]
pub struct VoiceCanceller {
    voice: History,
    other: History,
    waiting: VecDeque<AudioChunk>,
    /// Position of a voice sample minus the position of the same sample in the other stem.
    distance: Option<i64>,
    /// Voice level the next block should end with, and the one the last block ended with.
    target_gain: f32,
    gain: f32,
    mismatches: u32,
    blocks_since_search: u32,
}

impl VoiceCanceller {
    const BLOCK: usize = 480;
    /// Sound compared to measure the distance: 100 ms.
    const WINDOW: usize = 4_800;
    /// Largest distance looked for: 120 ms, twice what [`StemClock`] tolerates.
    const REACH: i64 = 5_760;
    /// How long other sound waits so that the voice belonging to it is there: 150 ms.
    pub const DELAY: i64 = 7_200;
    const KEEP: usize = 48_000;

    pub fn push_voice(&mut self, chunk: &AudioChunk) {
        self.voice.push(chunk, Self::KEEP);
    }

    pub fn push_other(&mut self, chunk: AudioChunk) {
        self.waiting.push_back(chunk);
    }

    /// The other sound that has waited long enough by `now`, without the voice.
    pub fn take_ready(&mut self, now: i64) -> Vec<AudioChunk> {
        let mut ready = Vec::new();
        while self.waiting.front().is_some_and(|c| c.end() + Self::DELAY <= now) {
            if let Some(mut chunk) = self.waiting.pop_front() {
                self.clean(&mut chunk);
                ready.push(chunk);
            }
        }
        ready
    }

    fn clean(&mut self, chunk: &mut AudioChunk) {
        self.other.push(chunk, Self::KEEP);
        let mut pos = chunk.start;
        for block in chunk.samples.chunks_mut(Self::BLOCK * 2) {
            let frames = block.len() / 2;
            self.measure(pos + frames as i64);
            let distance = self.distance.unwrap_or_default();
            let step = (self.target_gain - self.gain) / frames.max(1) as f32;
            if self.target_gain != 0.0 || self.gain != 0.0 {
                for (i, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let gain = self.gain + step * (i + 1) as f32;
                    let voice = self.voice.at(pos + i as i64 + distance);
                    frame[0] -= voice[0] * gain;
                    frame[1] -= voice[1] * gain;
                }
            }
            self.gain = self.target_gain;
            pos += frames as i64;
        }
    }

    /// Checks the distance against the sound before `end`, or looks for it.
    fn measure(&mut self, end: i64) {
        let from = end - Self::WINDOW as i64;
        let other = self.other.mono(from, Self::WINDOW);
        if let Some(distance) = self.distance {
            let voice = self.voice.mono(from + distance, Self::WINDOW);
            match Match::of(&other, &voice) {
                // Too little voice to tell, so nothing to hear either.
                None => {}
                Some(m) if m.is_same_sound() => {
                    self.mismatches = 0;
                    self.target_gain = m.level();
                }
                Some(_) => {
                    self.mismatches += 1;
                    if self.mismatches >= 3 && self.gain == 0.0 {
                        self.distance = None;
                    } else if self.mismatches >= 3 {
                        self.target_gain = 0.0;
                    }
                }
            }
            return;
        }
        self.blocks_since_search += 1;
        if self.blocks_since_search >= 5 {
            self.blocks_since_search = 0;
            if let Some((distance, level)) = self.search(from, &other) {
                log::info!("Voice chat is {distance} frames from its copy in the other sounds");
                self.distance = Some(distance);
                self.target_gain = level;
                self.mismatches = 0;
            }
        }
    }

    fn search(&self, from: i64, other: &[f32]) -> Option<(i64, f32)> {
        const COARSE: usize = 4;
        let average = |x: &[f32]| -> Vec<f32> {
            x.as_chunks::<COARSE>().0.iter().map(|c| c.iter().sum()).collect()
        };
        let reach = Self::REACH;
        let voice = self.voice.mono(from - reach, Self::WINDOW + 2 * reach as usize);
        let (rough_other, rough_voice) = (average(other), average(&voice));
        let score = |o: &[f32], v: &[f32]| Match::of(o, v).map_or(0.0, |m| m.likeness);
        let best = |scores: &mut dyn Iterator<Item = (i64, f32)>| {
            scores.max_by(|a, b| a.1.total_cmp(&b.1)).map(|(at, _)| at)
        };
        let rough = best(
            &mut rough_voice
                .windows(rough_other.len())
                .enumerate()
                .map(|(i, v)| ((i * COARSE) as i64, score(&rough_other, v))),
        )?;
        let near = (rough - COARSE as i64).max(0)..=(rough + COARSE as i64).min(2 * reach);
        let at = |i: i64| &voice[i as usize..i as usize + Self::WINDOW];
        let exact = best(&mut near.map(|i| (i, score(other, at(i)))))?;
        let found = Match::of(other, at(exact)).filter(Match::is_same_sound)?;
        Some((exact - reach, found.level()))
    }
}

/// How well a stretch of voice explains a stretch of other sound.
struct Match {
    /// Level of the voice inside the other sound that fits best.
    gain: f32,
    /// Correlation, 1 for identical sounds.
    likeness: f32,
}

impl Match {
    /// `None` when the voice is silent, or far too quiet next to the other sound to be compared.
    fn of(other: &[f32], voice: &[f32]) -> Option<Self> {
        let (mut both, mut o2, mut v2) = (0.0f32, 0.0f32, 0.0f32);
        for (o, v) in other.as_chunks::<8>().0.iter().zip(voice.as_chunks::<8>().0) {
            for i in 0..8 {
                both += o[i] * v[i];
                o2 += o[i] * o[i];
                v2 += v[i] * v[i];
            }
        }
        (v2 > 1e-3 && v2 > o2 * 0.02).then(|| Self {
            gain: both / v2,
            likeness: both / (o2 * v2).sqrt().max(1e-9),
        })
    }

    fn is_same_sound(&self) -> bool {
        self.likeness > 0.3 && (0.5..1.5).contains(&self.gain)
    }

    /// The two copies are normally identical; what the estimate differs from 1 comes from the
    /// other sounds.
    fn level(&self) -> f32 {
        if (self.gain - 1.0).abs() < 0.25 { 1.0 } else { self.gain }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u32, len: usize) -> Vec<f32> {
        // Low-passed noise: broadband enough to align on, smooth enough to resemble speech.
        let (mut x, mut y) = (seed, 0.0f32);
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                y += ((x >> 8) as f32 / 8_388_608.0 - 1.0 - y) * 0.2;
                y * 0.5
            })
            .collect()
    }

    fn stereo(mono: &[f32]) -> Vec<f32> {
        mono.iter().flat_map(|&s| [s, s * 0.9]).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn batches_follow_each_other_whatever_the_pickup_jitter() {
        let mut clock = StemClock::default();
        let mut next = None;
        for i in 1..200i64 {
            let jitter = [0, 700, 1_400, 90][i as usize % 4];
            let chunk = clock.place(0, 10_000 + i * 480 + jitter, vec![0.1; 960]);
            assert!(next.is_none_or(|n| n == chunk.start));
            assert_eq!(chunk.samples.len(), 960);
            next = Some(chunk.end());
        }
    }

    #[test]
    fn sound_after_a_pause_lands_after_the_pause() {
        let mut clock = StemClock::default();
        let first = clock.place(2, 480, vec![0.1; 960]);
        let later = clock.place(2, 48_480, vec![0.1; 960]);
        assert_eq!((first.start, later.start), (0, 48_000));
    }

    #[test]
    fn a_device_running_fast_never_gets_ahead_of_the_clock() {
        let mut clock = StemClock::default();
        let mut end = 0;
        for i in 1..5_000i64 {
            end = clock.place(3, i * 480, vec![0.1; 970]).end();
        }
        assert!((end - 4_999 * 480).abs() <= StemClock::JITTER + 485);
    }

    #[test]
    fn resampling_in_pieces_equals_resampling_at_once() {
        let input = stereo(&noise(7, 44_100));
        let whole = StreamResampler::new(44_100, 48_000).process(input.clone());
        let mut pieces = StreamResampler::new(44_100, 48_000);
        let joined: Vec<f32> = input.chunks(882).flat_map(|c| pieces.process(c.to_vec())).collect();
        assert_eq!(whole.len(), joined.len());
        assert!((whole.len() as i64 / 2 - 48_000).abs() <= 2);
        assert!(whole.iter().zip(&joined).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    /// Voice and other sound in 10 ms packets, the other copy of the voice `distance` frames early.
    /// Returns the other stem with and without the voice cancelled, and as it should be.
    fn cancel(voice: &[f32], music: &[f32], distance: usize) -> (Vec<f32>, Vec<f32>) {
        let mut canceller = VoiceCanceller::default();
        let mut out = Vec::new();
        let packets = music.len() / 480;
        for p in 0..packets + 20 {
            let (a, b) = (p * 480, (p + 1) * 480);
            if p < packets {
                let mixed: Vec<f32> = (a..b)
                    .map(|i| music[i] + voice.get(i + distance).copied().unwrap_or(0.0))
                    .collect();
                let start = a as i64;
                canceller.push_voice(&AudioChunk { stem_idx: 1, start, samples: stereo(&voice[a..b]) });
                canceller.push_other(AudioChunk { stem_idx: 2, start, samples: stereo(&mixed) });
            }
            for chunk in canceller.take_ready(b as i64) {
                assert_eq!(chunk.start as usize, out.len() / 2);
                out.extend(chunk.samples);
            }
        }
        (out, stereo(music))
    }

    #[test]
    fn voice_leaves_the_other_track_without_clicks() {
        let len = 48_000 * 4;
        let voice = noise(3, len);
        let music: Vec<f32> = noise(11, len).iter().map(|s| s * 0.8).collect();
        let (out, want) = cancel(&voice, &music, 1_440);
        assert_eq!(out.len(), want.len());
        // After the first 300 ms, in which the distance is found.
        let from = 48_000 * 6 / 10;
        let err: Vec<f32> = out[from..].iter().zip(&want[from..]).map(|(a, b)| a - b).collect();
        let heard = 48_000 * 2 - 2_880;
        assert!(rms(&err[..err.len() - heard]) < 0.002, "residue {}", rms(&err));
    }

    #[test]
    fn sound_without_voice_in_it_is_left_alone() {
        let len = 48_000 * 3;
        let music = noise(11, len);
        let (out, want) = cancel(&vec![0.0; len], &music, 0);
        assert_eq!(out, want);

        // Voice chat that plays on another device is not in the other stem at all.
        let mut canceller = VoiceCanceller::default();
        let voice = noise(5, len);
        let mut touched = 0;
        for p in 0..len / 480 {
            let (a, b) = (p * 480, (p + 1) * 480);
            canceller.push_voice(&AudioChunk { stem_idx: 1, start: a as i64, samples: stereo(&voice[a..b]) });
            canceller.push_other(AudioChunk { stem_idx: 2, start: a as i64, samples: stereo(&music[a..b]) });
            for chunk in canceller.take_ready(b as i64) {
                let at = chunk.start as usize;
                touched += usize::from(chunk.samples != stereo(&music[at..at + 480]));
            }
        }
        assert_eq!(touched, 0);
    }
}
