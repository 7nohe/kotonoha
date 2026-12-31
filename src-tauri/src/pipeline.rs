use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use tauri::{AppHandle, Manager};

use crate::audio::{downmix_to_mono, mic, resample::MonoResampler, system, system_catap};
use crate::events::{emit_pipeline_error, SourceKind};
use crate::state::AppState;
use crate::stt::engine::{JobKind, SttEngine, TranscribeJob};
use crate::stt::segmenter::{Segmenter, SegmenterOutput};

/// Ring buffer capacity (about 5 seconds of 48kHz stereo)
const RING_CAPACITY: usize = 48_000 * 2 * 5;

/// How long the worker sleeps when the ring buffer is empty. Every wake-up costs
/// energy, and VAD only looks at the audio every 300ms anyway.
const IDLE_POLL: Duration = Duration::from_millis(30);

static UTTERANCE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_utterance_id(source: SourceKind) -> String {
    let n = UTTERANCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{n}", source.id_prefix())
}

pub struct PipelineHandle {
    stop_flag: Arc<AtomicBool>,
    capture_stop_tx: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for PipelineHandle {
    /// Stops the capture and waits for the worker, which hands the utterance in
    /// progress to whisper on its way out (it never blocks for longer than a VAD run)
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.capture_stop_tx.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
pub struct PipelineParams {
    pub vad_model_path: String,
    /// Language passed to whisper ("ja" / "en")
    pub language: &'static str,
    /// Whether finalized utterances should be sent to the translation queue
    pub translate: bool,
}

/// Microphone pipeline:
/// cpal RT callback → rtrb → worker (downmix → 16kHz resample → VAD segmenter) → whisper job
pub fn start_mic(
    app: AppHandle,
    engine: SttEngine,
    params: PipelineParams,
) -> Result<PipelineHandle, String> {
    start_with(app, engine, params, SourceKind::Mic, |producer, stop_rx| {
        mic::start(producer, stop_rx).map(|info| (info.sample_rate, info.channels))
    })
}

/// System audio pipeline.
/// Tries a Core Audio process tap first (macOS 14.4+, no screen recording permission needed),
/// then falls back to ScreenCaptureKit if unavailable.
pub fn start_system(
    app: AppHandle,
    engine: SttEngine,
    params: PipelineParams,
) -> Result<PipelineHandle, String> {
    let catap = start_with(
        app.clone(),
        engine.clone(),
        params.clone(),
        SourceKind::System,
        |producer, stop_rx| {
            let info = system_catap::start(producer, stop_rx)?;
            eprintln!("[audio] system backend: Core Audio tap ({}Hz)", info.sample_rate);
            Ok((info.sample_rate, info.channels))
        },
    );
    match catap {
        Ok(handle) => Ok(handle),
        Err(catap_err) => {
            eprintln!("[audio] CATap unavailable ({catap_err}), falling back to ScreenCaptureKit");
            start_with(app, engine, params, SourceKind::System, |producer, stop_rx| {
                system::start(producer, stop_rx).map(|info| (info.sample_rate, info.channels))
            })
        }
    }
}

/// Wires one capture backend into a worker thread:
/// backend writes f32 samples into the ring buffer; the worker downmixes,
/// resamples to 16kHz, segments by VAD, and enqueues whisper jobs.
fn start_with(
    app: AppHandle,
    engine: SttEngine,
    params: PipelineParams,
    source: SourceKind,
    backend: impl FnOnce(rtrb::Producer<f32>, mpsc::Receiver<()>) -> Result<(u32, usize), String>,
) -> Result<PipelineHandle, String> {
    let (producer, mut consumer) = rtrb::RingBuffer::<f32>::new(RING_CAPACITY);
    let (capture_stop_tx, capture_stop_rx) = mpsc::channel::<()>();

    let (sample_rate, channels) = backend(producer, capture_stop_rx)?;

    let mut resampler = MonoResampler::new(sample_rate)?;
    let mut segmenter = Segmenter::new(&params.vad_model_path)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop = stop_flag.clone();
    let thread_name = format!("{}-pipeline", source.id_prefix());
    let language = params.language;
    let translate = params.translate;

    let worker = std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            // Whole frames only: a read ending mid-frame would shift every
            // following sample to the wrong channel
            let max_read = 8192 / channels.max(1) * channels.max(1);
            let mut raw = Vec::with_capacity(max_read);
            let mut current_id: Option<String> = None;
            let mut submit = |output: SegmenterOutput| {
                let (kind, audio, cut) = match output {
                    SegmenterOutput::Partial(a) => (JobKind::Partial, a, None),
                    SegmenterOutput::Final(a) => (JobKind::Final, a, None),
                    SegmenterOutput::Cut { audio, at } => (JobKind::Final, audio, Some(at)),
                };
                // A backlogged engine drops stale partials anyway — don't even queue them
                if kind == JobKind::Partial && engine.has_backlog() {
                    return;
                }
                let id = current_id
                    .get_or_insert_with(|| next_utterance_id(source))
                    .clone();
                if kind == JobKind::Final {
                    current_id = None;
                }
                engine.submit(TranscribeJob {
                    source,
                    utterance_id: id,
                    kind,
                    audio,
                    cut,
                    language,
                    translate,
                });
            };

            while !stop.load(Ordering::Relaxed) {
                raw.clear();
                let available = consumer.slots().min(max_read);
                for _ in 0..available - available % channels.max(1) {
                    if let Ok(sample) = consumer.pop() {
                        raw.push(sample);
                    }
                }
                if raw.is_empty() {
                    std::thread::sleep(IDLE_POLL);
                    continue;
                }

                let downmixed;
                let mono: &[f32] = if channels > 1 {
                    downmixed = downmix_to_mono(&raw, channels);
                    &downmixed
                } else {
                    &raw
                };
                let resampled = match resampler.process(mono) {
                    Ok(r) => r,
                    Err(e) => {
                        emit_pipeline_error(&app, e);
                        break;
                    }
                };
                if resampled.is_empty() {
                    continue;
                }

                let live = app.state::<AppState>().config.lock().unwrap().live_partials;
                let partial_every = live.then(|| engine.partial_interval());
                if let Some(output) = segmenter.push(&resampled, partial_every) {
                    submit(output);
                }
            }

            // Keep the words spoken right before capture stopped
            if let Some(output) = segmenter.flush() {
                submit(output);
            }
        })
        .map_err(|e| e.to_string())?;

    Ok(PipelineHandle {
        stop_flag,
        capture_stop_tx,
        worker: Some(worker),
    })
}
