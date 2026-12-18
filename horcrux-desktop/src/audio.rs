//! Opus playback and default-device microphone capture via the platform's
//! CPAL backend (ALSA, WASAPI or Core Audio).
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use horcrux_console_client::session::{MicPacket, MIC_RATE, MIC_SAMPLES};
use horcrux_media::audio::Resampler;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;

const OPUS_RATE: u32 = 48_000;

pub struct Decode {
    opus: opus::Decoder,
    pcm: Vec<i16>,
}

impl Decode {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            opus: opus::Decoder::new(OPUS_RATE, opus::Channels::Stereo)
                .map_err(|e| e.to_string())?,
            // Opus packets contain at most 120 ms of audio.
            pcm: vec![0; OPUS_RATE as usize * 120 * 2 / 1000],
        })
    }

    pub fn packet(&mut self, packet: &[u8]) -> Result<&[i16], opus::Error> {
        let frames = self.opus.decode(packet, &mut self.pcm, false)?;
        Ok(&self.pcm[..frames * 2])
    }

    fn reset(&mut self) {
        let _ = self.opus.reset_state();
    }
}

type Queue = Arc<Mutex<VecDeque<[f32; 2]>>>;

pub struct Playback {
    decoder: Decode,
    queue: Queue,
    resampler: Resampler<2>,
    capacity: usize,
    volume: Arc<AtomicU8>,
    _stream: Stream,
}

macro_rules! stream_for_format {
    ($format:expr, $build:ident($device:expr, $supported:expr, $($arg:expr),+)) => {{
        macro_rules! build {
            ($sample:ty) => {
                $build::<$sample>($device, &low_latency($supported), $($arg.clone()),+)
                    .or_else(|_| $build::<$sample>($device, &$supported.config(), $($arg),+))
            };
        }
        match $format {
            SampleFormat::F32 => build!(f32),
            SampleFormat::F64 => build!(f64),
            SampleFormat::I8 => build!(i8),
            SampleFormat::I16 => build!(i16),
            SampleFormat::I32 => build!(i32),
            SampleFormat::I64 => build!(i64),
            SampleFormat::U8 => build!(u8),
            SampleFormat::U16 => build!(u16),
            SampleFormat::U32 => build!(u32),
            SampleFormat::U64 => build!(u64),
            format => return Err(format!("unsupported audio sample format {format}")),
        }
    }};
}

fn low_latency(supported: &cpal::SupportedStreamConfig) -> StreamConfig {
    let mut config = supported.config();
    if let cpal::SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
        config.buffer_size = cpal::BufferSize::Fixed((config.sample_rate.0 / 100).clamp(min, max));
    }
    config
}

impl Playback {
    pub fn open(volume: u8) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no default audio output")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let capacity = supported.sample_rate().0 as usize * 60 / 1000;
        let queue = Arc::new(Mutex::new(VecDeque::with_capacity(capacity)));
        let volume = Arc::new(AtomicU8::new(volume));
        let format = supported.sample_format();
        let stream = stream_for_format!(
            format,
            output(&device, &supported, queue.clone(), volume.clone())
        )
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self {
            decoder: Decode::new()?,
            queue,
            resampler: Resampler::new(OPUS_RATE, supported.sample_rate().0),
            capacity,
            volume,
            _stream: stream,
        })
    }

    pub fn volume(&self, volume: u8) {
        self.volume.store(volume, Ordering::Relaxed);
    }

    pub fn reset(&mut self) {
        self.decoder.reset();
        self.resampler.reset();
        if let Ok(mut q) = self.queue.lock() {
            q.clear();
        }
    }

    pub fn packet(&mut self, packet: &[u8]) {
        let Ok(pcm) = self.decoder.packet(packet) else {
            return;
        };
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        for frame in pcm.as_chunks::<2>().0 {
            let stereo = [f32::from_sample(frame[0]), f32::from_sample(frame[1])];
            self.resampler.push(stereo, |s| {
                if queue.len() == self.capacity {
                    queue.pop_front();
                }
                queue.push_back(s);
            });
        }
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: &StreamConfig,
    queue: Queue,
    gain: Arc<AtomicU8>,
) -> Result<Stream, cpal::BuildStreamError> {
    let channels = usize::from(config.channels);
    // Wait for ~20 ms of audio before (re)starting after an underrun.
    let prime = config.sample_rate.0 as usize / 50;
    let mut playing = false;
    device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let gain = f32::from(gain.load(Ordering::Relaxed)) / 100.0;
            // Never wait on the network/decoder thread from the device callback.
            let mut queue = queue.try_lock().ok();
            if let Some(q) = &queue {
                if !playing && q.len() >= prime {
                    playing = true;
                } else if playing && q.len() < data.len() / channels {
                    playing = false;
                }
            }
            if !playing {
                queue = None;
            }
            for frame in data.chunks_exact_mut(channels) {
                let sample = queue
                    .as_mut()
                    .and_then(|q| q.pop_front())
                    .unwrap_or_default();
                match frame {
                    [mono] => *mono = T::from_sample((sample[0] + sample[1]) * 0.5 * gain),
                    [l, r, rest @ ..] => {
                        *l = T::from_sample(sample[0] * gain);
                        *r = T::from_sample(sample[1] * gain);
                        rest.fill(T::EQUILIBRIUM);
                    }
                    [] => (),
                }
            }
        },
        |e| tracing::warn!("audio output: {e}"),
        None,
    )
}

pub fn microphone(tx: mpsc::Sender<MicPacket>) -> Result<Stream, String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("no default microphone")?;
    let supported = device.default_input_config().map_err(|e| e.to_string())?;
    let format = supported.sample_format();
    let stream =
        stream_for_format!(format, input(&device, &supported, tx)).map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn input<T: SizedSample>(
    device: &Device,
    config: &StreamConfig,
    tx: mpsc::Sender<MicPacket>,
) -> Result<Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let mut resample = Resampler::new(config.sample_rate.0, MIC_RATE);
    let mut packet = [0; MIC_SAMPLES];
    let mut count = 0;
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let at = Instant::now();
            for frame in data.chunks_exact(channels) {
                let mono =
                    frame.iter().copied().map(f32::from_sample).sum::<f32>() / channels as f32;
                resample.push([mono], |[sample]| {
                    packet[count] = (sample * 32768.0) as i16;
                    count += 1;
                    if count == MIC_SAMPLES {
                        let _ = tx.try_send((at, packet));
                        count = 0;
                    }
                });
            }
        },
        |e| tracing::warn!("microphone input: {e}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_packet_decodes_to_stereo_pcm() {
        let mut encoder =
            opus::Encoder::new(OPUS_RATE, opus::Channels::Mono, opus::Application::LowDelay)
                .unwrap();
        let input: Vec<i16> = (0..480)
            .map(|i| ((i as f32 * 0.1).sin() * 20_000.0) as i16)
            .collect();
        let mut packet = [0; 1500];
        let n = encoder.encode(&input, &mut packet).unwrap();
        let mut decoder = Decode::new().unwrap();
        let pcm = decoder.packet(&packet[..n]).unwrap();
        assert_eq!(pcm.len(), input.len() * 2);
        assert!(pcm.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]));
        assert!(pcm.iter().any(|v| *v > 1000));
    }
}
