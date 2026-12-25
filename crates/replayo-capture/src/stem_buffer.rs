//! The last moments of one sound track, in blocks that can be kept on the disk. Silence costs
//! nothing: a track usually is silent while its app is closed.

use std::collections::VecDeque;
use std::sync::Arc;

use replayo_core::wav::f32_to_i16;

use crate::audio_timeline::AudioChunk;
use crate::spool::{Piece, Spool};

/// Samples in a full block: half a second of 48 kHz stereo.
pub const BLOCK: usize = 48_000;

/// Interleaved 48 kHz stereo samples, held at the 16-bit precision of the WAV files.
#[derive(Clone, Debug)]
enum Sound {
    Silence(usize),
    Samples(Arc<Piece>),
}

impl Sound {
    fn len(&self) -> usize {
        match self {
            Self::Silence(samples) => *samples,
            Self::Samples(piece) => piece.len() / 2,
        }
    }

    fn of(samples: &[i16]) -> Self {
        if samples.iter().all(|&s| s == 0) {
            Self::Silence(samples.len())
        } else {
            Self::Samples(Piece::new(samples.iter().flat_map(|s| s.to_le_bytes()).collect()))
        }
    }
}

#[derive(Debug, Default)]
pub struct StemBuffer {
    /// Full blocks, oldest first.
    blocks: VecDeque<Sound>,
    /// The sound after them, less than a block.
    newest: Vec<i16>,
    /// Capture clock position just after the newest frame.
    end: i64,
}

impl StemBuffer {
    /// Samples held.
    fn len(&self) -> usize {
        self.blocks.len() * BLOCK + self.newest.len()
    }

    /// The pieces that hold the sound.
    pub fn pieces(&self) -> impl Iterator<Item = &Arc<Piece>> {
        self.blocks.iter().filter_map(|b| match b {
            Sound::Samples(piece) => Some(piece),
            Sound::Silence(_) => None,
        })
    }

    /// Bytes of the block being filled.
    pub fn unfinished_bytes(&self) -> usize {
        self.newest.capacity() * size_of::<i16>()
    }

    /// Adds captured sound at its place on the capture clock. Time in which nothing was captured
    /// becomes silence. Keeps the last `cap` samples, and up to a block more.
    pub fn push(&mut self, chunk: &AudioChunk, cap: usize, spool: Option<&Spool>) {
        if self.len() == 0 {
            self.end = chunk.start;
        }
        // Whole L/R pairs only, so stereo alignment is never inverted.
        let whole = &chunk.samples[..chunk.samples.len() & !1];
        let known = usize::try_from(self.end - chunk.start).unwrap_or(0) * 2;
        let whole = &whole[known.min(whole.len())..];
        let gap = usize::try_from(chunk.start - self.end).unwrap_or(0).saturating_mul(2).min(cap);
        let incoming = &whole[whole.len().saturating_sub(cap)..];
        self.end = chunk.end().max(self.end);

        let mut silence = gap.min(cap - incoming.len());
        while silence > 0 {
            let part = silence.min(BLOCK - self.newest.len());
            if part == BLOCK {
                self.blocks.push_back(Sound::Silence(BLOCK));
            } else {
                self.newest.resize(self.newest.len() + part, 0);
                self.close_full_block(spool);
            }
            silence -= part;
        }
        let mut rest = incoming;
        while !rest.is_empty() {
            let (part, later) = rest.split_at(rest.len().min(BLOCK - self.newest.len()));
            self.newest.extend(part.iter().map(|&s| f32_to_i16(s)));
            self.close_full_block(spool);
            rest = later;
        }
        self.trim(cap);
    }

    fn close_full_block(&mut self, spool: Option<&Spool>) {
        if self.newest.len() < BLOCK {
            return;
        }
        let block = Sound::of(&self.newest);
        self.newest.clear();
        if let (Sound::Samples(piece), Some(spool)) = (&block, spool) {
            spool.store(piece);
        }
        self.blocks.push_back(block);
    }

    /// Drops the oldest blocks that are not needed for the last `cap` samples.
    pub fn trim(&mut self, cap: usize) {
        while !self.blocks.is_empty() && self.len() - BLOCK >= cap {
            self.blocks.pop_front();
        }
    }

    /// `frames` of sound from capture clock position `start`, silent where nothing was captured.
    /// Shares the blocks instead of reading them.
    pub fn from(&self, start: i64, frames: usize) -> StemSound {
        let first = self.end - (self.len() / 2) as i64;
        let wanted = frames * 2;
        let before = usize::try_from(first - start).unwrap_or(0).saturating_mul(2).min(wanted);
        let mut parts = VecDeque::from([(Sound::Silence(before), 0)]);
        let mut skip = usize::try_from(start - first).unwrap_or(0).saturating_mul(2);
        let mut have = before;
        for sound in self.blocks.iter().cloned().chain([Sound::of(&self.newest)]) {
            let len = sound.len();
            if have >= wanted {
                break;
            }
            if skip < len {
                have += len - skip;
                parts.push_back((sound, skip));
            }
            skip = skip.saturating_sub(len);
        }
        parts.push_back((Sound::Silence(wanted.saturating_sub(have)), 0));
        StemSound { parts, left: wanted }
    }
}

/// A stretch of one sound track, read a piece at a time.
#[derive(Debug)]
pub struct StemSound {
    /// The sound, and how many samples of each part come before the stretch.
    parts: VecDeque<(Sound, usize)>,
    left: usize,
}

impl StemSound {
    /// Samples that have not been read yet.
    pub fn len(&self) -> usize {
        self.left
    }

    /// The next samples, at most a block of them; `None` at the end.
    pub fn next_part(&mut self) -> Result<Option<Vec<i16>>, String> {
        while let Some((sound, skip)) = self.parts.pop_front() {
            let samples = match sound {
                Sound::Silence(len) => {
                    let part = (len - skip).min(BLOCK);
                    if skip + part < len {
                        self.parts.push_front((Sound::Silence(len), skip + part));
                    }
                    vec![0; part.min(self.left)]
                }
                Sound::Samples(piece) => {
                    let mut bytes = Vec::new();
                    piece.read_into(&mut bytes)?;
                    let (samples, _) = bytes.as_chunks::<2>();
                    samples[skip..].iter().take(self.left).map(|&b| i16::from_le_bytes(b)).collect()
                }
            };
            if !samples.is_empty() {
                self.left -= samples.len();
                return Ok(Some(samples));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAP: usize = BLOCK * 4;

    fn chunk(start: i64, samples: Vec<f32>) -> AudioChunk {
        AudioChunk { stem_idx: 0, start, samples }
    }

    fn read(mut sound: StemSound) -> Vec<i16> {
        let mut out = Vec::new();
        while let Some(part) = sound.next_part().unwrap() {
            assert!(part.len() <= BLOCK);
            out.extend(part);
        }
        assert_eq!(sound.len(), 0);
        out
    }

    /// Left counts frames and right is its negative, so that any slip shows.
    fn counting(from: i64, frames: i64) -> AudioChunk {
        let sample = |f: i64| (f % 30_000) as f32 / 32_767.0;
        chunk(from, (from..from + frames).flat_map(|f| [sample(f), -sample(f)]).collect())
    }

    #[test]
    fn every_sample_comes_back_from_where_it_was_captured() {
        let mut stem = StemBuffer::default();
        let mut at = 1_000;
        for frames in [480, 7_000, 1, 30_000, 441, 24_000, 24_000, 13_000].repeat(3) {
            stem.push(&counting(at, frames), CAP, None);
            at += frames;
        }
        let kept = stem.len();
        assert!((CAP..CAP + BLOCK).contains(&kept), "{kept} samples kept");
        for (start, frames) in [(at - 90_000, 90_000), (at - 50_001, 33_333), (at - 10, 10)] {
            let expected: Vec<i16> =
                (start..start + frames).flat_map(|f| [(f % 30_000) as i16, -((f % 30_000) as i16)]).collect();
            assert_eq!(read(stem.from(start, frames as usize)), expected);
        }
        // Before the first and after the last sound there is silence.
        let around = read(stem.from(at - 200_000, 300_000));
        assert_eq!(around.len(), 600_000);
        assert!(around[..(200_000 - kept / 2) * 2].iter().all(|&s| s == 0));
        assert!(around[400_000..].iter().all(|&s| s == 0));
        assert_eq!(around[399_998], ((at - 1) % 30_000) as i16);
    }

    #[test]
    fn silence_takes_no_memory_and_keeps_its_length() {
        let mut stem = StemBuffer::default();
        stem.push(&counting(0, 100), CAP, None);
        stem.push(&counting(60_100, 100), CAP, None);
        assert_eq!(stem.pieces().count(), 1, "only the block with the first sound");
        stem.push(&chunk(60_200, vec![0.0; BLOCK]), CAP, None);
        assert_eq!(stem.end, 60_200 + BLOCK as i64 / 2);
        let all = read(stem.from(0, 60_200));
        assert_eq!((all[198], all[200], all[120_198], all[120_200]), (99, 0, 0, 100));
    }

    #[test]
    fn a_long_gap_and_a_repeat_leave_the_clock_right() {
        let mut stem = StemBuffer::default();
        stem.push(&counting(0, 5_000), CAP, None);
        stem.push(&counting(4_000, 2_000), CAP, None);
        assert_eq!(stem.len(), 12_000, "the sound known already is not added again");
        stem.push(&counting(9_000_000, 10), CAP, None);
        assert_eq!(stem.end, 9_000_010);
        assert!(stem.len() <= CAP + BLOCK);
        assert_eq!(read(stem.from(8_999_999, 3)), [0, 0, 0, 0, 1, -1]);
    }
}
