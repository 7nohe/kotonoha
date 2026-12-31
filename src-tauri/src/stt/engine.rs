use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use tauri::{AppHandle, Emitter, Manager};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

use crate::audio::TARGET_SAMPLE_RATE;
use crate::events::{emit_pipeline_error, SourceKind, TranscriptEvent, EV_TRANSCRIPT};
use crate::translate::queue::{TranslationQueue, TranslationRequest};

use super::stitch::{repair_start, split_at_cut};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Partial,
    Final,
}

pub struct TranscribeJob {
    pub source: SourceKind,
    pub utterance_id: String,
    pub kind: JobKind,
    pub audio: Vec<f32>,
    /// Where a final ends if it had to be cut mid-speech: `audio` goes on past it
    pub cut: Option<usize>,
    /// Language passed to whisper ("ja" / "en")
    pub language: &'static str,
    /// Whether the finalized utterance should be sent to the translation queue
    pub translate: bool,
}

/// Partials are re-transcriptions of an utterance from its beginning, so they
/// make up most of the inference work. Leave this many times the duration of the
/// last one between two of them, so a slow (or busy) Mac gets fewer partials
/// instead of a GPU that never rests.
const PARTIAL_REST: usize = 4;
/// Bounds of the time between two partials of an utterance
const PARTIAL_MIN: usize = TARGET_SAMPLE_RATE as usize * 3 / 2; // 1.5s
const PARTIAL_MAX: usize = TARGET_SAMPLE_RATE as usize * 6; // 6s

#[derive(Clone)]
pub struct SttEngine {
    job_tx: Sender<TranscribeJob>,
    /// Jobs submitted but not finished yet
    pending: Arc<AtomicUsize>,
    /// Smoothed duration of a partial's inference
    partial_ms: Arc<AtomicU32>,
}

impl SttEngine {
    pub fn submit(&self, job: TranscribeJob) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.job_tx.send(job).is_err() {
            // The whisper thread is gone (model failed to load)
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub fn has_backlog(&self) -> bool {
        !self.job_tx.is_empty()
    }

    /// How much new audio (in samples) the next partial should wait for
    pub fn partial_interval(&self) -> usize {
        partial_interval(self.partial_ms.load(Ordering::Relaxed))
    }

    /// Blocks until every submitted job is done, or the timeout passes
    pub fn wait_idle(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.pending.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Spawns the single inference thread that owns the whisper context (Metal).
/// Serializes jobs from both mic and system sources to avoid GPU contention.
/// The returned JoinHandle must be joined before process exit: tearing the
/// process down while ggml Metal resources are alive aborts in static destructors.
pub fn spawn(
    app: AppHandle,
    model_path: String,
    translation: TranslationQueue,
) -> (SttEngine, std::thread::JoinHandle<()>) {
    let (job_tx, job_rx) = crossbeam_channel::unbounded::<TranscribeJob>();
    let pending = Arc::new(AtomicUsize::new(0));
    let done = pending.clone();
    let partial_ms = Arc::new(AtomicU32::new(0));
    let measured = partial_ms.clone();

    let handle = std::thread::Builder::new()
        .name("whisper".into())
        .spawn(move || run(app, model_path, job_rx, translation, done, measured))
        .expect("failed to spawn whisper thread");

    (
        SttEngine {
            job_tx,
            pending,
            partial_ms,
        },
        handle,
    )
}

fn partial_interval(partial_ms: u32) -> usize {
    let rest = partial_ms as usize * PARTIAL_REST * TARGET_SAMPLE_RATE as usize / 1000;
    rest.clamp(PARTIAL_MIN, PARTIAL_MAX)
}

fn run(
    app: AppHandle,
    model_path: String,
    job_rx: Receiver<TranscribeJob>,
    translation: TranslationQueue,
    done: Arc<AtomicUsize>,
    partial_ms: Arc<AtomicU32>,
) {
    let mut ctx_params = WhisperContextParameters::default();
    ctx_params.flash_attn(true);
    let ctx = match WhisperContext::new_with_params(&model_path, ctx_params) {
        Ok(ctx) => ctx,
        Err(e) => {
            emit_pipeline_error(&app, format!("Whisper モデルの読み込みに失敗: {e}"));
            return;
        }
    };
    let mut state = match ctx.create_state() {
        Ok(s) => s,
        Err(e) => {
            emit_pipeline_error(&app, format!("Whisper state の作成に失敗: {e}"));
            return;
        }
    };

    let n_threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        / 2)
    .clamp(2, 8) as i32;

    // Per source, how a sentence cut mid-speech went on
    let mut unfinished: HashMap<SourceKind, String> = HashMap::new();

    while let Ok(job) = job_rx.recv() {
        // Drain queued jobs in one batch and drop stale partials
        let mut pending = vec![job];
        while let Ok(next) = job_rx.try_recv() {
            pending.push(next);
        }
        let batch = pending.len();
        let jobs = coalesce(pending);

        for job in jobs {
            let mut audio = job.audio;
            // whisper.cpp gets unstable with inputs under ~1s, so zero-pad
            let min_len = TARGET_SAMPLE_RATE as usize * 11 / 10;
            if audio.len() < min_len {
                audio.resize(min_len, 0.0);
            }

            let is_final = job.kind == JobKind::Final;
            let started = Instant::now();
            let mut decode = |audio: &[f32], window: usize| {
                transcribe(&mut state, audio, job.language, n_threads, window)
            };
            let whole = job.cut.map(|at| {
                let text = decode(&audio, encoder_window(audio.len(), true));
                audio.truncate(at);
                text
            });
            let mut result = decode(&audio, encoder_window(audio.len(), is_final));
            // How the previous utterance of this source went on, if it was cut
            let expected = if is_final {
                unfinished.remove(&job.source)
            } else {
                unfinished.get(&job.source).cloned()
            };
            if let (Ok(text), Some(Ok(whole))) = (&mut result, whole) {
                // A loop says nothing about what was said
                let split = Some(whole.as_str())
                    .filter(|whole| !is_repetitive(whole))
                    .and_then(|whole| split_at_cut(text, whole));
                if let Some((heard, rest)) = split {
                    if heard.len() < text.len() {
                        eprintln!(
                            "[stt] dropped an ending nobody said: {}",
                            &text[heard.len()..]
                        );
                    }
                    unfinished.insert(job.source, rest.to_string());
                    *text = heard.to_string();
                }
            }
            if let (Ok(text), Some(expected)) = (&mut result, expected) {
                *text = repair_start(text, &expected);
            }
            // A loop would drop the whole utterance. Partials get another chance
            // with more audio anyway, a final has only this one
            if is_final
                && audio.len() >= WIDE_MIN
                && result
                    .as_ref()
                    .is_ok_and(|t| is_repetitive(drop_repeats(t)))
            {
                eprintln!("[stt] final looped, decoding it again with a wider window");
                result = decode(&audio, RETRY_WINDOW);
            }
            let text = match result {
                Ok(text) => drop_repeats(&text).to_string(),
                Err(e) => {
                    eprintln!("whisper inference failed: {e}");
                    retract_if_final(&app, &job.utterance_id, job.source, is_final);
                    continue;
                }
            };
            let elapsed_ms = started.elapsed().as_millis() as u32;
            if !is_final {
                let smoothed = (partial_ms.load(Ordering::Relaxed) + elapsed_ms) / 2;
                partial_ms.store(smoothed, Ordering::Relaxed);
            }

            if text.is_empty() {
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }
            if is_final && is_too_much(&text, audio.len()) {
                eprintln!("[stt] dropped noise transcribed as speech: {text}");
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }
            if is_repetitive(&text) {
                eprintln!("[stt] dropped repetitive hallucination: {text}");
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }

            eprintln!(
                "[stt] {:?} {} ({:.1}s audio, {elapsed_ms}ms): {}",
                job.source,
                if is_final { "final" } else { "partial" },
                audio.len() as f32 / TARGET_SAMPLE_RATE as f32,
                text
            );

            let _ = app.emit(
                EV_TRANSCRIPT,
                TranscriptEvent {
                    utterance_id: job.utterance_id.clone(),
                    source: job.source,
                    text: text.clone(),
                    is_final,
                },
            );

            if is_final {
                let state = app.state::<crate::state::AppState>();
                state
                    .history
                    .push_final(job.utterance_id.clone(), job.source, text.clone());

                if job.translate {
                    translation.submit(
                        &app,
                        TranslationRequest {
                            utterance_id: job.utterance_id,
                            text,
                        },
                    );
                }
            }
        }
        done.fetch_sub(batch, Ordering::SeqCst);
    }
}

/// whisper's encoder produces 50 frames per second of audio
const SAMPLES_PER_FRAME: usize = TARGET_SAMPLE_RATE as usize / 50;
/// Encoder window of an uncut 30s input
const FULL_WINDOW: usize = 1500;
/// Room left after the audio when the encoder window is cut down to it
const WINDOW_SLACK: usize = 64;
/// With flash attention whisper.cpp reads the encoder output in steps of 256
/// frames but writes only the frames of the window. In any other size the decoder
/// also sees what an earlier job left behind, and loops or loses words over it
const WINDOW_STEP: usize = 256;
/// Smallest window for a final of WIDE_MIN or longer
const FINAL_MIN_WINDOW: usize = 512;
/// Window for a final that looped: wider than the first try even for the longest
/// utterance (12s), cheaper than the full one, and a whole number of steps, which the
/// full one is not
const RETRY_WINDOW: usize = 1024;
/// Shorter finals ("はい", a cough) keep the small window: they are most of the
/// finals, and waiting for a bigger one would be felt
const WIDE_MIN: usize = TARGET_SAMPLE_RATE as usize * 5 / 2; // 2.5s

/// Encoder window in frames. whisper always encodes a full 30s window no matter how
/// short the input is; shrinking it to the audio is the dominant speedup for short
/// realtime segments.
fn encoder_window(samples: usize, is_final: bool) -> usize {
    let fitted = samples / SAMPLES_PER_FRAME + WINDOW_SLACK;
    let floor = if is_final && samples >= WIDE_MIN {
        FINAL_MIN_WINDOW
    } else {
        0
    };
    fitted
        .max(floor)
        .next_multiple_of(WINDOW_STEP)
        .min(FULL_WINDOW)
}

fn transcribe(
    state: &mut WhisperState,
    audio: &[f32],
    language: &str,
    n_threads: i32,
    window: usize,
) -> Result<String, String> {
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some(language));
    params.set_n_threads(n_threads);
    // No temperature fallback: on noisy input it retries the decode up to
    // 6 times at rising temperatures, blowing realtime latency
    params.set_temperature_inc(0.0);
    params.set_no_context(true);
    params.set_suppress_blank(true);
    params.set_suppress_nst(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    // Utterances are far shorter than whisper's 30s window. Without this it can
    // seek past the last timestamp and decode the trailing silence as a second
    // segment, which takes longer and is what it hallucinates on
    params.set_single_segment(true);
    params.set_audio_ctx(window as i32);
    state.full(params, audio).map_err(|e| e.to_string())?;

    let mut text = String::new();
    for segment in state.as_iter() {
        // Filter out hallucinations caused by silence or noise
        if segment.no_speech_probability() > 0.6 {
            continue;
        }
        if let Ok(s) = segment.to_str() {
            text.push_str(s);
        }
    }
    // A lone comma is what is left of a sound that was not speech
    if !text.contains(char::is_alphanumeric) {
        return Ok(String::new());
    }
    Ok(text.trim().to_string())
}

/// A final that yields no text still has to end its utterance: partials may
/// already be on screen, and would otherwise stay there as if still being
/// spoken. An empty final tells the overlay to remove the row.
fn retract_if_final(app: &AppHandle, utterance_id: &str, source: SourceKind, is_final: bool) {
    if !is_final {
        return;
    }
    let _ = app.emit(
        EV_TRANSCRIPT,
        TranscriptEvent {
            utterance_id: utterance_id.to_string(),
            source,
            text: String::new(),
            is_final: true,
        },
    );
}

/// Detects the degenerate repetition loops whisper produces on noise/silence:
/// when a short phrase repeats, the ratio of distinct character trigrams
/// collapses, while natural speech (Japanese or English) stays well above 0.5.
fn is_repetitive(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 24 {
        return false;
    }
    let distinct: std::collections::HashSet<&[char]> = chars.windows(3).collect();
    (distinct.len() as f32) < (chars.len() - 2) as f32 * 0.45
}

/// On a click or a hum that got past VAD, whisper likes to answer with a stock phrase
/// ("ご視聴ありがとうございました"). Such a sound is far too short to have said it: only
/// WIDE_MIN or less, of which the end is the silence that closed the utterance.
fn is_too_much(text: &str, samples: usize) -> bool {
    /// Faster than anyone talks, in Japanese characters or pairs of Latin letters
    const MAX_PER_SECOND: f32 = 9.9;
    const SILENCE: f32 = 0.6;
    if samples >= WIDE_MIN {
        return false;
    }
    let spoken: f32 = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| if c.is_ascii() { 0.5 } else { 1.0 })
        .sum();
    let seconds = samples as f32 / TARGET_SAMPLE_RATE as f32 - SILENCE;
    spoken > MAX_PER_SECOND * seconds
}

/// In a cut window whisper sometimes says the end of an utterance, or all of it,
/// twice in a row, or starts over from the beginning. Returns the text without the
/// copies. A phrase has to be long to count: people do say "ありがとうございます" twice.
fn drop_repeats(text: &str) -> &str {
    const MIN_PHRASE: usize = 15;
    // Copies differ in punctuation, so compare without it
    let letters: Vec<(usize, char)> = text
        .char_indices()
        .filter(|(_, c)| c.is_alphanumeric())
        .collect();
    // A loop of a few syllables is not a phrase: is_repetitive() handles those
    let is_phrase = |part: &[(usize, char)]| {
        let distinct: std::collections::HashSet<_> =
            part.windows(3).map(|w| [w[0].1, w[1].1, w[2].1]).collect();
        distinct.len() * 5 >= (part.len() - 2) * 4
    };
    let same = |a: &[(usize, char)], b: &[(usize, char)]| a.iter().zip(b).all(|(a, b)| a.1 == b.1);

    let mut end = letters.len();
    while let Some(phrase) = (MIN_PHRASE..=end / 2).rev().find(|&n| {
        let copy = &letters[end - n..end];
        same(&letters[end - 2 * n..end - n], copy) && is_phrase(copy)
    }) {
        end -= phrase;
    }
    // Started over but stopped early: the end is a copy of the beginning
    if let Some(n) = (MIN_PHRASE..=end / 2)
        .rev()
        .find(|&n| same(&letters[..n], &letters[end - n..end]) && is_phrase(&letters[..n]))
    {
        end -= n;
    }
    match letters.get(end) {
        Some(&(copy_start, _)) => text[..copy_start].trim_end(),
        None => text,
    }
}

/// Keeps only the latest partial per utterance; finals are always kept and
/// processed first to minimize the latency of finalized captions.
/// (Utterance ids are globally unique and each source sends its jobs in order,
/// so a partial can never arrive after its own final within a batch.)
fn coalesce(jobs: Vec<TranscribeJob>) -> Vec<TranscribeJob> {
    let mut finals = Vec::new();
    let mut latest_partial: HashMap<String, TranscribeJob> = HashMap::new();

    for job in jobs {
        match job.kind {
            JobKind::Final => {
                latest_partial.remove(&job.utterance_id);
                finals.push(job);
            }
            JobKind::Partial => {
                latest_partial.insert(job.utterance_id.clone(), job);
            }
        }
    }

    finals.extend(latest_partial.into_values());
    finals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::segmenter::{Segmenter, SegmenterOutput};

    #[test]
    fn repetition_loops_are_dropped() {
        // Real hallucinations observed on ambient-noise input
        assert!(is_repetitive(
            "I'm just a lot. I'm just I'm just a lot. I'm just a lot. I'm just a lot."
        ));
        assert!(is_repetitive(
            "I just, I just I just I just... I just... I just... I just..."
        ));
        assert!(is_repetitive("そうですねそうですねそうですねそうですねそうですね"));
    }

    #[test]
    fn slow_inference_spaces_partials_out() {
        assert_eq!(partial_interval(0), PARTIAL_MIN);
        assert_eq!(partial_interval(150), PARTIAL_MIN);
        assert_eq!(partial_interval(800), 16_000 * 32 / 10); // 0.8s → every 3.2s
        assert_eq!(partial_interval(5_000), PARTIAL_MAX);
    }

    #[test]
    fn natural_speech_is_kept() {
        assert!(!is_repetitive("Let's review the quarterly roadmap. The activation rate improved."));
        assert!(!is_repetitive("来週の定例までにオンボーディングの改善案をまとめておきます。"));
        assert!(!is_repetitive("はい、はい。そうですね。")); // short → skipped
    }

    #[test]
    fn windows_are_whole_steps_that_hold_the_audio() {
        let window = |seconds: f32, is_final| {
            encoder_window((seconds * TARGET_SAMPLE_RATE as f32) as usize, is_final)
        };
        assert_eq!(window(1.7, true), 256);
        assert_eq!(window(3.0, false), 256);
        assert_eq!(window(3.0, true), FINAL_MIN_WINDOW);
        assert_eq!(window(7.0, true), 512);
        assert_eq!(window(10.7, true), 768);
        assert_eq!(window(60.0, true), FULL_WINDOW);
    }

    #[test]
    fn phrases_said_twice_in_a_row_are_kept_once() {
        // All observed with a synthetic voice that said them once
        assert_eq!(
            drop_repeats("最後に途中で切れた言葉がないかを、記録と見比べて判断したいと思います。最後に途中で切れた言葉がないかを、記録と見比べて判断したいと思います。"),
            "最後に途中で切れた言葉がないかを、記録と見比べて判断したいと思います。"
        );
        assert_eq!(
            drop_repeats("まず話している間も、バーの幅が変わらないことを確かめて、バーの幅が変わらないことを確かめて、バーの幅が変わらないことを確かめて"),
            "まず話している間も、バーの幅が変わらないことを確かめて、"
        );
        assert_eq!(
            drop_repeats("Hello. We talked about performance and memory usage while also discussing the feedback about performance and memory usage while also discussing the feedback about performance and memory usage"),
            "Hello. We talked about performance and memory usage while also discussing the feedback about performance and memory usage"
        );
    }

    #[test]
    fn a_second_start_is_dropped() {
        assert_eq!(
            drop_repeats("こんにちは、これはコトノハの字幕のテストです。来週の会議の予定を確認します。こんにちは、これはコトノハの字幕のテストです。"),
            "こんにちは、これはコトノハの字幕のテストです。来週の会議の予定を確認します。"
        );
    }

    #[test]
    fn stock_phrases_on_noise_are_dropped() {
        let samples = |seconds: f32| (seconds * TARGET_SAMPLE_RATE as f32) as usize;
        // Observed with nobody speaking
        for seconds in [1.1, 1.3, 1.6, 1.7, 2.0] {
            assert!(is_too_much("ご視聴ありがとうございました。", samples(seconds)));
        }
        assert!(is_too_much("I'm going to go to the next one.", samples(1.7)));
        // Short things people do say. The audio has at least 0.3s before the speech
        // and 0.6s of silence after it
        assert!(!is_too_much("はい", samples(1.2)));
        assert!(!is_too_much("そうですね。", samples(1.6)));
        assert!(!is_too_much("ありがとうございます。", samples(1.65)));
        assert!(!is_too_much("Thank you.", samples(1.6)));
        assert!(!is_too_much("ご視聴ありがとうございました。", samples(2.6)));
    }

    #[test]
    fn other_text_is_left_alone() {
        for text in [
            "",
            "ありがとうございます。ありがとうございます。",
            "Let's review the quarterly roadmap. The activation rate improved.",
            // Loops stay whole, so is_repetitive() still sees them
            "the the the the the the the the the the the the the the the the",
            "I'm not sure I'm not sure I'm not sure I'm not sure I'm not sure",
        ] {
            assert_eq!(drop_repeats(text), text);
        }
    }

    /// Cuts a recording into utterances the way the app does and prints what each
    /// encoder window makes of every final, with the time it took:
    ///
    /// ```sh
    /// afconvert -f WAVE -d LEI16@16000 -c 1 in.aiff out.wav
    /// KOTONOHA_WAV=out.wav KOTONOHA_LANG=ja cargo test --release \
    ///   --manifest-path src-tauri/Cargo.toml compare_windows -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "requires the downloaded models and a recording in KOTONOHA_WAV"]
    fn compare_windows_on_a_recording() {
        let wav = std::fs::read(std::env::var("KOTONOHA_WAV").expect("KOTONOHA_WAV")).unwrap();
        let language = std::env::var("KOTONOHA_LANG").unwrap_or_else(|_| "ja".into());
        let models = std::path::PathBuf::from(std::env::var("HOME").unwrap())
            .join("Library/Application Support/com.7nohe.kotonoha/models");
        let model = |file: &str| models.join(file).to_str().unwrap().to_string();

        let data = wav
            .windows(4)
            .position(|w| w == b"data")
            .expect("a WAV file")
            + 8;
        let mut audio: Vec<f32> = wav[data..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        audio.resize(audio.len() + TARGET_SAMPLE_RATE as usize * 2, 0.0);

        let mut segmenter = Segmenter::new(&model("ggml-silero-v5.1.2.bin")).unwrap();
        // Each final with where it was cut, if it was
        let mut finals: Vec<(Vec<f32>, Option<usize>)> = Vec::new();
        let mut add = |output| match output {
            Some(SegmenterOutput::Final(utterance)) => finals.push((utterance, None)),
            Some(SegmenterOutput::Cut { audio, at }) => finals.push((audio, Some(at))),
            _ => {}
        };
        for chunk in audio.chunks(TARGET_SAMPLE_RATE as usize / 10) {
            add(segmenter.push(chunk, None));
        }
        add(segmenter.flush());

        let mut ctx_params = WhisperContextParameters::default();
        ctx_params.flash_attn(true);
        let ctx =
            WhisperContext::new_with_params(&model("ggml-large-v3-turbo-q5_0.bin"), ctx_params)
                .unwrap();
        let mut state = ctx.create_state().unwrap();
        for (mut utterance, cut) in finals {
            let whole = cut.map(|at| {
                let window = encoder_window(utterance.len(), true);
                let text = transcribe(&mut state, &utterance, &language, 4, window).unwrap();
                utterance.truncate(at);
                text
            });
            let seconds = utterance.len() as f32 / TARGET_SAMPLE_RATE as f32;
            println!("\n{seconds:.1}s");
            if let Some(whole) = &whole {
                println!("  cut mid-speech, with what follows: {whole}");
            }
            let smallest = (utterance.len() / SAMPLES_PER_FRAME).next_multiple_of(WINDOW_STEP);
            for window in [smallest, 512, 768, 1024, 1280, FULL_WINDOW] {
                if window < smallest {
                    continue;
                }
                let started = Instant::now();
                let text = transcribe(&mut state, &utterance, &language, 4, window).unwrap();
                let ms = started.elapsed().as_millis();
                println!("  window {window} {ms}ms: {text}");
                let heard = whole.as_deref().and_then(|w| split_at_cut(&text, w));
                let shown = heard.map_or(text.as_str(), |(heard, _)| heard);
                println!("    shown: {}", drop_repeats(shown));
            }
        }
    }
}
