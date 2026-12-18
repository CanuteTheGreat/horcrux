//! Streaming linear PCM resampling. Keep the phase and boundary sample
//! across packets and device callbacks.

pub struct Resampler<const N: usize> {
    input_rate: u64,
    output_rate: u64,
    phase: u64,
    previous: Option<[f32; N]>,
}

impl<const N: usize> Resampler<N> {
    pub fn new(input_rate: u32, output_rate: u32) -> Self {
        assert!(input_rate > 0 && output_rate > 0);
        Self {
            input_rate: input_rate.into(),
            output_rate: output_rate.into(),
            phase: 0,
            previous: None,
        }
    }

    pub fn push(&mut self, frame: [f32; N], mut output: impl FnMut([f32; N])) {
        if let Some(previous) = self.previous {
            while self.phase <= self.output_rate {
                let t = self.phase as f32 / self.output_rate as f32;
                output(std::array::from_fn(|c| {
                    previous[c] + (frame[c] - previous[c]) * t
                }));
                self.phase += self.input_rate;
            }
            self.phase -= self.output_rate;
        } else {
            output(frame);
            self.phase = self.input_rate;
        }
        self.previous = Some(frame);
    }

    pub fn reset(&mut self) {
        self.previous = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_across_blocks_without_rounding_drift() {
        for (input, output) in [(48_000, 44_100), (44_100, 48_000), (48_000, 16_000)] {
            let mut resampler = Resampler::new(input, output);
            let mut frames = Vec::new();
            for i in 0..=input {
                resampler.push([i as f32 / input as f32], |[sample]| frames.push(sample));
            }
            assert_eq!(frames.len(), output as usize + 1);
            for (i, sample) in frames.into_iter().enumerate() {
                assert!((sample - i as f32 / output as f32).abs() < 1e-6);
            }
        }
    }
}
