//! Microphone PCM for QEMU's peer-to-peer D-Bus AudioInListener.
use horcrux_media::audio::Resampler;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: u32 = 16_000;
const PACKET_SIZE: usize = 4 + RATE as usize / 100 * 2;
const FRESH: Duration = Duration::from_millis(120);

struct Voice {
    enabled: bool,
    channels: usize,
    big_endian: bool,
    gain: [u8; 8],
    pcm: VecDeque<i16>,
    capacity: usize,
    resampler: Resampler<1>,
}

impl Voice {
    fn clear(&mut self) {
        self.pcm.clear();
        self.resampler.reset();
    }

    fn push(&mut self, data: &[u8]) {
        for b in data.as_chunks::<2>().0 {
            let sample = f32::from(i16::from_le_bytes([b[0], b[1]]));
            self.resampler.push([sample], |[v]| {
                if self.pcm.len() == self.capacity {
                    self.pcm.pop_front();
                }
                self.pcm.push_back(v as i16);
            });
        }
    }

    fn read(&mut self, bytes: usize) -> Vec<u8> {
        let frame_size = self.channels * 2;
        let mut data = Vec::with_capacity(bytes);
        for _ in 0..bytes / frame_size {
            let s = self.pcm.pop_front().unwrap_or(0);
            for gain in &self.gain[..self.channels] {
                let scaled = (i32::from(s) * i32::from(*gain) / 255) as i16;
                let sample = if self.big_endian {
                    scaled.to_be_bytes()
                } else {
                    scaled.to_le_bytes()
                };
                data.extend_from_slice(&sample);
            }
        }
        data
    }
}

struct Owner {
    session: String,
    seq: u32,
    at: Instant,
}

#[derive(Default)]
pub(super) struct State {
    voices: HashMap<u64, Voice>,
    owner: Option<Owner>,
}

impl State {
    fn clear(&mut self) {
        self.owner = None;
        self.voices.values_mut().for_each(Voice::clear);
    }

    fn expire(&mut self, now: Instant) {
        if self.owner.as_ref().is_some_and(|o| now - o.at >= FRESH) {
            self.clear();
        }
    }

    fn push(&mut self, session: &str, data: &[u8], now: Instant) -> bool {
        if data.len() != PACKET_SIZE {
            return false;
        }
        self.expire(now);
        let seq = u32::from_le_bytes(data[..4].try_into().unwrap());
        if let Some(o) = &self.owner {
            let advance = seq.wrapping_sub(o.seq) as i32;
            if o.session != session || advance <= 0 {
                return false;
            }
            if advance > 1 {
                for v in self.voices.values_mut() {
                    v.resampler.reset();
                }
            }
        }
        let o = self.owner.get_or_insert_with(|| Owner {
            session: session.into(),
            seq,
            at: now,
        });
        o.seq = seq;
        o.at = now;
        for voice in self.voices.values_mut().filter(|v| v.enabled) {
            voice.push(&data[4..]);
        }
        true
    }
}

pub(super) struct Mic {
    pub(super) state: Arc<Mutex<State>>,
    pub(super) _listener: zbus::Connection,
}

/// One session's source. QEMU supports one input listener per VM. While
/// two clients share, the first active source owns it until it goes quiet.
pub(super) struct Source {
    pub(super) mic: Arc<Mic>,
    pub(super) session: String,
}

impl Source {
    pub(super) fn push(&self, data: &[u8]) -> bool {
        super::qemu_dbus::lock(&self.mic.state).push(&self.session, data, Instant::now())
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let mut s = super::qemu_dbus::lock(&self.mic.state);
        if s.owner.as_ref().is_some_and(|o| o.session == self.session) {
            s.clear();
        }
    }
}

pub(super) struct Listener(pub(super) Arc<Mutex<State>>);

#[zbus::interface(name = "org.qemu.Display1.AudioInListener", spawn = false)]
impl Listener {
    #[allow(clippy::too_many_arguments)]
    fn init(
        &self,
        id: u64,
        bits: u8,
        is_signed: bool,
        is_float: bool,
        freq: u32,
        channels: u8,
        _bytes_per_frame: u32,
        _bytes_per_second: u32,
        be: bool,
    ) {
        // QEMU's default D-Bus backend uses fixed signed 16-bit PCM.
        if bits != 16
            || !is_signed
            || is_float
            || !(1..=8).contains(&channels)
            || !(8_000..=192_000).contains(&freq)
        {
            tracing::debug!(
                "unsupported QEMU microphone format: {freq} Hz, {channels} channels, {bits} bits"
            );
            return;
        }
        tracing::debug!("QEMU microphone voice {id} init: {freq} Hz, {channels} channels");
        let capacity = freq as usize * 60 / 1000;
        super::qemu_dbus::lock(&self.0).voices.insert(
            id,
            Voice {
                enabled: false,
                channels: channels.into(),
                big_endian: be,
                gain: [255; 8],
                pcm: VecDeque::with_capacity(capacity),
                capacity,
                resampler: Resampler::new(RATE, freq),
            },
        );
    }

    fn fini(&self, id: u64) {
        tracing::debug!("QEMU microphone voice {id} fini");
        super::qemu_dbus::lock(&self.0).voices.remove(&id);
    }

    fn set_enabled(&self, id: u64, enabled: bool) {
        tracing::debug!("QEMU microphone voice {id} enabled={enabled}");
        if let Some(v) = super::qemu_dbus::lock(&self.0).voices.get_mut(&id) {
            v.enabled = enabled;
            v.clear();
        }
    }

    fn set_volume(&self, id: u64, mute: bool, volume: Vec<u8>) {
        if let Some(v) = super::qemu_dbus::lock(&self.0).voices.get_mut(&id) {
            let default = volume.first().copied().unwrap_or(255);
            for (i, gain) in v.gain.iter_mut().enumerate() {
                *gain = if mute {
                    0
                } else {
                    volume.get(i).copied().unwrap_or(default)
                };
            }
        }
    }

    fn read(&self, id: u64, size: u64) -> Vec<u8> {
        let mut s = super::qemu_dbus::lock(&self.0);
        s.expire(Instant::now());
        static MISSED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if !s.voices.get(&id).is_some_and(|v| v.enabled)
            && MISSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8
        {
            tracing::debug!(
                "QEMU microphone read of voice {id} ({size} bytes): no such enabled voice"
            );
        }
        s.voices
            .get_mut(&id)
            .filter(|v| v.enabled)
            .map_or_else(Vec::new, |v| v.read(size.min(1 << 16) as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_reads_resampled_stereo_and_stale_or_competing_audio_is_dropped() {
        let state = Arc::new(Mutex::new(State::default()));
        let listener = Listener(state.clone());
        listener.init(1, 16, true, false, 48_000, 2, 4, 192_000, false);
        listener.set_enabled(1, true);
        let mut data = [0; PACKET_SIZE];
        for i in 0..PACKET_SIZE / 2 - 2 {
            data[4 + i * 2..6 + i * 2].copy_from_slice(&1200i16.to_le_bytes());
        }
        let now = Instant::now();
        {
            let mut s = state.lock().unwrap();
            assert!(s.push("one", &data, now));
            assert!(!s.push("one", &data, now));
            assert!(!s.push("two", &data, now));
            assert!(!s.push("one", &data[..10], now));
        }
        let read = listener.read(1, 1920);
        assert_eq!(read.len(), 1920);
        assert_eq!(&read[..12], &[176, 4].repeat(6));
        let mut s = state.lock().unwrap();
        s.expire(now + FRESH);
        assert!(s.voices[&1].pcm.is_empty());
        assert!(s.push("two", &data, now + FRESH));
    }
}
