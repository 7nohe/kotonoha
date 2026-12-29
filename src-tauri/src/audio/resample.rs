use rubato::{FftFixedIn, Resampler};

use super::TARGET_SAMPLE_RATE;

const CHUNK_SIZE: usize = 1024;

/// Converts mono f32 samples of any input rate to 16kHz.
///
/// Uses rubato's FFT resampler because it filters: everything above 8kHz has to
/// be removed before downsampling, or it folds back into the speech band at full
/// level (a 10kHz tone in 48kHz audio would come out as a 6kHz one).
/// FftFixedIn requires fixed-size input chunks, so samples are staged internally.
pub struct MonoResampler {
    inner: Option<FftFixedIn<f32>>,
    staging: Vec<f32>,
}

impl MonoResampler {
    pub fn new(input_rate: u32) -> Result<Self, String> {
        let inner = if input_rate == TARGET_SAMPLE_RATE {
            None
        } else {
            Some(
                FftFixedIn::new(
                    input_rate as usize,
                    TARGET_SAMPLE_RATE as usize,
                    CHUNK_SIZE,
                    1,
                    1,
                )
                .map_err(|e| format!("リサンプラーの作成に失敗: {e}"))?,
            )
        };
        Ok(Self {
            inner,
            staging: Vec::with_capacity(CHUNK_SIZE * 2),
        })
    }

    pub fn process(&mut self, samples: &[f32]) -> Result<Vec<f32>, String> {
        let Some(resampler) = self.inner.as_mut() else {
            return Ok(samples.to_vec());
        };

        self.staging.extend_from_slice(samples);
        let mut out = Vec::new();
        while self.staging.len() >= CHUNK_SIZE {
            let chunk: Vec<f32> = self.staging.drain(..CHUNK_SIZE).collect();
            let mut result = resampler
                .process(&[chunk], None)
                .map_err(|e| format!("リサンプルに失敗: {e}"))?;
            out.append(&mut result[0]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Level of a full-scale sine after resampling to 16kHz (1.0 = unchanged)
    fn level_after(input_rate: u32, hz: f32) -> f32 {
        let tone: Vec<f32> = (0..input_rate)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / input_rate as f32).sin())
            .collect();
        let out = MonoResampler::new(input_rate).unwrap().process(&tone).unwrap();
        // One second in, one second out (short of the last partial chunk)
        assert!(out.len() > TARGET_SAMPLE_RATE as usize * 9 / 10);
        let steady = &out[2000..out.len() - 2000];
        (steady.iter().map(|s| s * s).sum::<f32>() / steady.len() as f32 * 2.0).sqrt()
    }

    #[test]
    fn speech_band_passes_and_higher_tones_do_not_fold_back() {
        for rate in [48_000, 44_100] {
            assert!((level_after(rate, 1_000.0) - 1.0).abs() < 0.05);
            assert!(level_after(rate, 10_000.0) < 0.01);
        }
    }
}
