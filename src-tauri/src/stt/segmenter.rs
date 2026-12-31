use whisper_rs::{WhisperVadContext, WhisperVadContextParams, WhisperVadParams};

use crate::audio::TARGET_SAMPLE_RATE;

const SR: usize = TARGET_SAMPLE_RATE as usize;

/// How often to run VAD
const VAD_INTERVAL: usize = SR * 3 / 10; // 300ms
/// Tail window fed to VAD
const TAIL_WINDOW: usize = SR * 12 / 10; // 1.2s
/// Treat the utterance as ended if the tail is silent for this long
const SILENCE_END: usize = SR * 6 / 10; // 600ms
/// Force-split length for an utterance
const MAX_UTTERANCE: usize = SR * 12; // 12s
/// Pre-roll kept while not in speech
const PRE_ROLL: usize = SR; // 1s

/// Where a force-split may land: anywhere in the last 4s of the buffer
const SPLIT_SEARCH: usize = SR * 4;
/// Length of the quiet window a force-split looks for
const SPLIT_WINDOW: usize = SR * 2 / 10; // 200ms
/// Tail carried over after an utterance ends, so an onset too short for VAD to
/// flag yet is not cut off the next utterance
const TAIL_CARRY: usize = SR * 3 / 10; // 300ms
/// Peak level below which a chunk is treated as digital silence (-80 dBFS)
const DIGITAL_SILENCE: f32 = 1e-4;

#[derive(Debug, PartialEq)]
pub enum SegmenterOutput {
    Partial(Vec<f32>),
    Final(Vec<f32>),
    /// A final that ends at `at` without a pause: the speaker was still talking. The
    /// audio goes on past it, and the next utterance starts from there.
    Cut { audio: Vec<f32>, at: usize },
}

/// whisper.cpp's VAD context accumulates internal state across calls, making
/// processing time grow linearly (2ms → several seconds), so recreate it periodically.
const VAD_RECREATE_EVERY: usize = 50;

/// Takes 16kHz mono f32 audio and extracts speech segments with Silero VAD.
pub struct Segmenter {
    vad: WhisperVadContext,
    vad_model_path: String,
    vad_calls: usize,
    samples_since_vad: usize,
    /// Whether everything pushed since the last tick was digital silence
    silent_since_vad: bool,
    state: UtteranceState,
}

impl Segmenter {
    pub fn new(vad_model_path: &str) -> Result<Self, String> {
        Ok(Self {
            vad: create_vad(vad_model_path)?,
            vad_model_path: vad_model_path.to_string(),
            vad_calls: 0,
            samples_since_vad: 0,
            silent_since_vad: true,
            state: UtteranceState::new(),
        })
    }

    /// `partial_every`: how much new audio a partial takes (None: no partials)
    pub fn push(
        &mut self,
        samples: &[f32],
        partial_every: Option<usize>,
    ) -> Option<SegmenterOutput> {
        self.state.partial_every = partial_every;
        self.state.buffer.extend_from_slice(samples);
        self.samples_since_vad += samples.len();
        self.silent_since_vad &= is_digital_silence(samples);

        if self.samples_since_vad < VAD_INTERVAL {
            return None;
        }
        self.samples_since_vad = 0;

        // The system tap delivers exact zeros while nothing is playing. Nothing
        // can start in that, so save the VAD run (it would repeat 3x a second,
        // for the whole time the app is open).
        let silent = std::mem::replace(&mut self.silent_since_vad, true);
        if silent && !self.state.in_speech {
            return self.state.advance(false, false);
        }

        self.vad_calls += 1;
        if self.vad_calls >= VAD_RECREATE_EVERY {
            if let Ok(fresh) = create_vad(&self.vad_model_path) {
                self.vad = fresh;
                self.vad_calls = 0;
            }
        }

        let buffer = &self.state.buffer;
        let window = &buffer[buffer.len() - buffer.len().min(TAIL_WINDOW)..];
        let (speech_any, speech_recent) = detect(&mut self.vad, window);
        self.state.advance(speech_any, speech_recent)
    }

    /// Ends the utterance in progress, if any (called when capture stops)
    pub fn flush(&mut self) -> Option<SegmenterOutput> {
        self.state.flush()
    }
}

/// Decides when to emit partials and finals from the VAD verdicts.
/// Separate from the VAD itself so it can be tested without a model.
struct UtteranceState {
    buffer: Vec<f32>,
    in_speech: bool,
    last_partial_at: usize,
    partial_every: Option<usize>,
}

impl UtteranceState {
    fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(MAX_UTTERANCE + SR),
            in_speech: false,
            last_partial_at: 0,
            partial_every: None,
        }
    }

    fn advance(&mut self, speech_any: bool, speech_recent: bool) -> Option<SegmenterOutput> {
        if !self.in_speech {
            if speech_any {
                self.in_speech = true;
                self.last_partial_at = 0;
            } else if self.buffer.len() > PRE_ROLL {
                // Do not accumulate silence; keep only the pre-roll
                let excess = self.buffer.len() - PRE_ROLL;
                self.buffer.drain(..excess);
            }
            return None;
        }

        if !speech_recent {
            let carry_from = self.buffer.len() - self.buffer.len().min(TAIL_CARRY);
            let carry = self.buffer[carry_from..].to_vec();
            self.in_speech = false;
            return Some(SegmenterOutput::Final(self.take_buffer(carry)));
        }

        if self.buffer.len() >= MAX_UTTERANCE {
            // Still talking: cut where it is quietest rather than mid-word, and
            // keep the rest as the beginning of the next utterance
            let at = quietest_split(&self.buffer);
            let paused = is_pause(&self.buffer, at);
            let mut audio = self.take_buffer(Vec::new());
            self.buffer.extend_from_slice(&audio[at..]);
            if paused {
                audio.truncate(at);
                return Some(SegmenterOutput::Final(audio));
            }
            return Some(SegmenterOutput::Cut { audio, at });
        }

        let due = self
            .partial_every
            .is_some_and(|every| self.buffer.len() - self.last_partial_at >= every);
        if due {
            self.last_partial_at = self.buffer.len();
            return Some(SegmenterOutput::Partial(self.buffer.clone()));
        }
        None
    }

    fn flush(&mut self) -> Option<SegmenterOutput> {
        if !std::mem::replace(&mut self.in_speech, false) {
            return None;
        }
        Some(SegmenterOutput::Final(self.take_buffer(Vec::new())))
    }

    /// Returns the buffered audio and starts the next buffer from `rest`
    fn take_buffer(&mut self, rest: Vec<f32>) -> Vec<f32> {
        self.last_partial_at = 0;
        std::mem::replace(&mut self.buffer, rest)
    }
}

fn is_digital_silence(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.abs() < DIGITAL_SILENCE)
}

/// Middle of the quietest SPLIT_WINDOW within the last SPLIT_SEARCH samples.
/// Ties go to the latest window, keeping the finalized part as long as possible.
fn quietest_split(buffer: &[f32]) -> usize {
    const STEP: usize = SR / 50; // 20ms
    let mut best = (f32::INFINITY, buffer.len());
    let mut start = buffer.len().saturating_sub(SPLIT_SEARCH);
    while start + SPLIT_WINDOW <= buffer.len() {
        let energy: f32 = buffer[start..start + SPLIT_WINDOW].iter().map(|s| s * s).sum();
        if energy <= best.0 {
            best = (energy, start + SPLIT_WINDOW / 2);
        }
        start += STEP;
    }
    best.1
}

/// Whether the speaker paused at `at`, as opposed to the moment of quiet that a "k" or a
/// "t" makes in the middle of a word: all of SPLIT_WINDOW has to be quiet.
fn is_pause(buffer: &[f32], at: usize) -> bool {
    const STEP: usize = SR / 50; // 20ms
    /// Relative to the utterance: -26dB
    const QUIET: f32 = 0.05;
    let level = |part: &[f32]| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt();
    let limit = level(buffer) * QUIET;
    buffer[at.saturating_sub(SPLIT_WINDOW / 2)..(at + SPLIT_WINDOW / 2).min(buffer.len())]
        .chunks(STEP)
        .all(|step| level(step) <= limit)
}

fn create_vad(model_path: &str) -> Result<WhisperVadContext, String> {
    let mut ctx_params = WhisperVadContextParams::new();
    // The model is too small to gain from a second thread: it takes as long and
    // twice the CPU time
    ctx_params.set_n_threads(1);
    WhisperVadContext::new(model_path, ctx_params)
        .map_err(|e| format!("VAD モデルの読み込みに失敗 ({model_path}): {e}"))
}

/// Returns (any speech in the window, speech within the trailing SILENCE_END)
fn detect(vad: &mut WhisperVadContext, window: &[f32]) -> (bool, bool) {
    let mut params = WhisperVadParams::new();
    // Above the 0.5 default: ambient noise that sneaks past VAD makes whisper
    // hallucinate repetition loops, which is worse than missing faint speech
    params.set_threshold(0.6);
    params.set_min_silence_duration(100);
    params.set_min_speech_duration(150);

    let Ok(segments) = vad.segments_from_samples(params, window) else {
        // On VAD failure, treat as speech and let whisper decide
        return (true, true);
    };

    let window_cs = (window.len() * 100 / SR) as f32;
    let silence_threshold_cs = window_cs - (SILENCE_END * 100 / SR) as f32;

    let mut any = false;
    let mut recent = false;
    for seg in segments {
        any = true;
        if seg.end >= silence_threshold_cs {
            recent = true;
        }
    }
    (any, recent)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: usize = VAD_INTERVAL;

    /// Feeds one VAD tick worth of `level` audio with the given verdict
    fn tick(s: &mut UtteranceState, level: f32, any: bool, recent: bool) -> Option<SegmenterOutput> {
        s.buffer.extend(std::iter::repeat(level).take(TICK));
        s.advance(any, recent)
    }

    #[test]
    fn silence_keeps_only_the_pre_roll() {
        let mut s = UtteranceState::new();
        for _ in 0..20 {
            assert_eq!(tick(&mut s, 0.0, false, false), None);
        }
        assert_eq!(s.buffer.len(), PRE_ROLL);
    }

    #[test]
    fn utterance_end_carries_the_tail_into_the_next_one() {
        let mut s = UtteranceState::new();
        tick(&mut s, 0.5, true, true);
        tick(&mut s, 0.5, true, true);
        // 0.1 stands for an onset VAD has not flagged yet
        let Some(SegmenterOutput::Final(audio)) = tick(&mut s, 0.1, true, false) else {
            panic!("expected a final");
        };
        assert_eq!(audio.len(), TICK * 3);
        assert_eq!(s.buffer, vec![0.1; TAIL_CARRY]);
        assert!(!s.in_speech);
    }

    #[test]
    fn long_speech_is_cut_at_the_pause_without_losing_audio() {
        let mut s = UtteranceState::new();
        let mut finals = Vec::new();
        let ticks = MAX_UTTERANCE / TICK;
        for i in 0..ticks {
            // A short breath 1.5s before the forced cut
            let level = if i == ticks - 5 { 0.001 } else { 0.5 };
            if let Some(SegmenterOutput::Final(a)) = tick(&mut s, level, true, true) {
                finals.push(a);
            }
        }
        assert_eq!(finals.len(), 1);
        let breath = (ticks - 5) * TICK..(ticks - 4) * TICK;
        assert!(breath.contains(&finals[0].len()));
        assert_eq!(finals[0].len() + s.buffer.len(), ticks * TICK);
        assert!(s.in_speech, "the rest continues as the next utterance");
    }

    #[test]
    fn a_cut_without_a_pause_keeps_what_follows_it() {
        let mut s = UtteranceState::new();
        let ticks = MAX_UTTERANCE / TICK;
        let mut last = None;
        for i in 0..ticks {
            // Quieter for a moment, as between two sounds of a word
            let level = if i == ticks - 5 { 0.1 } else { 0.5 };
            last = tick(&mut s, level, true, true);
        }
        let Some(SegmenterOutput::Cut { audio, at }) = last else {
            panic!("expected a cut");
        };
        assert_eq!(audio.len(), ticks * TICK);
        assert!(((ticks - 5) * TICK..(ticks - 4) * TICK).contains(&at));
        assert_eq!(s.buffer, audio[at..]);
        assert!(s.in_speech);
    }

    #[test]
    fn partials_follow_the_requested_interval() {
        let partials = |every: Option<usize>| {
            let mut s = UtteranceState::new();
            s.partial_every = every;
            (0..30) // 9s of speech
                .filter(|_| matches!(tick(&mut s, 0.5, true, true), Some(SegmenterOutput::Partial(_))))
                .count()
        };
        assert_eq!(partials(Some(SR * 3 / 2)), 6);
        assert_eq!(partials(Some(SR * 3)), 3);
        assert_eq!(partials(None), 0);
    }

    #[test]
    fn flush_finalizes_only_speech_in_progress() {
        let mut s = UtteranceState::new();
        tick(&mut s, 0.0, false, false);
        assert_eq!(s.flush(), None);
        tick(&mut s, 0.5, true, true);
        assert!(matches!(s.flush(), Some(SegmenterOutput::Final(_))));
        assert_eq!(s.flush(), None);
    }

    #[test]
    fn digital_silence_is_told_from_a_quiet_room() {
        assert!(is_digital_silence(&[0.0; 100]));
        assert!(!is_digital_silence(&[0.0, 0.0005, 0.0]));
    }
}
