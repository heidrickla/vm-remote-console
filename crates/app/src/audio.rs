//! PCM playback with bounded latency and rate/channel conversion.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct AudioSink {
    queue: Arc<Mutex<VecDeque<f32>>>,
    stream: Option<cpal::Stream>,
    output: Option<(u32, u16)>,
    retry_after: Instant,
    converter: Converter,
    enabled: bool,
    pub chunks_seen: u64,
    pub last_rate: u32,
    pub last_channels: u32,
    pub last_format_bits: u32,
}
impl Default for AudioSink {
    fn default() -> Self {
        Self::new()
    }
}
impl AudioSink {
    pub fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
            stream: None,
            output: None,
            retry_after: Instant::now(),
            converter: Converter::default(),
            enabled: true,
            chunks_seen: 0,
            last_rate: 0,
            last_channels: 0,
            last_format_bits: 0,
        }
    }
    pub fn clear(&mut self) {
        self.queue.lock().expect("audio queue").clear();
        self.converter = Converter::default();
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.stream = None;
            self.output = None;
            self.clear();
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn play(&mut self, chunk: &mks::AudioChunk) {
        self.chunks_seen += 1;
        self.last_rate = chunk.sample_rate;
        self.last_channels = chunk.num_channels;
        self.last_format_bits = chunk.sample_size;
        if !self.enabled {
            return;
        }
        if self.stream.is_none() {
            if Instant::now() < self.retry_after {
                return;
            }
            self.retry_after = Instant::now() + Duration::from_secs(2);
            self.ensure_stream();
        }
        let Some((rate, channels)) = self.output else {
            return;
        };
        let converted = self.converter.convert(chunk, rate, channels);
        let mut queue = self.queue.lock().expect("audio queue");
        queue.extend(converted);
        let limit = (rate as usize / 4) * channels as usize;
        if queue.len() > limit {
            let remove = queue.len() - limit;
            queue.drain(..remove);
        }
    }
    fn ensure_stream(&mut self) {
        let Some(device) = cpal::default_host().default_output_device() else {
            return;
        };
        let supported = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                log::warn!("audio config failed: {e}");
                return;
            }
        };
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let output = (config.sample_rate, config.channels);
        let result = match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, Arc::clone(&self.queue)),
            SampleFormat::I16 => build_stream::<i16>(&device, config, Arc::clone(&self.queue)),
            SampleFormat::U16 => build_stream::<u16>(&device, config, Arc::clone(&self.queue)),
            _ => return,
        };
        match result {
            Ok(stream) => {
                if stream.play().is_ok() {
                    self.output = Some(output);
                    self.stream = Some(stream);
                }
            }
            Err(e) => log::warn!("audio stream failed: {e}"),
        }
    }
}
fn build_stream<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: Arc<Mutex<VecDeque<f32>>>,
) -> Result<cpal::Stream, cpal::Error> {
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            // One nonblocking lock for a complete callback, never one per sample.
            if let Ok(mut q) = queue.try_lock() {
                for sample in out {
                    *sample = T::from_sample(q.pop_front().unwrap_or(0.0));
                }
            } else {
                out.fill(T::from_sample(0.0));
            }
        },
        |error| log::warn!("audio stream error: {error}"),
        None,
    )
}
#[derive(Default)]
struct Converter {
    source: Option<(u32, u32)>,
    pending: Vec<f32>,
    position: f64,
}
impl Converter {
    fn convert(&mut self, chunk: &mks::AudioChunk, rate: u32, channels: u16) -> Vec<f32> {
        if !(8000..=384000).contains(&chunk.sample_rate)
            || chunk.num_channels == 0
            || chunk.num_channels > 32
            || chunk.container_size != chunk.sample_size
            || !matches!(chunk.sample_size, 8 | 16)
            || rate == 0
            || channels == 0
        {
            return Vec::new();
        }
        let source_channels = chunk.num_channels as usize;
        let sample_bytes = (chunk.sample_size / 8) as usize;
        if !chunk
            .data
            .len()
            .is_multiple_of(source_channels * sample_bytes)
        {
            return Vec::new();
        }
        let source = Some((chunk.sample_rate, chunk.num_channels));
        if self.source != source {
            self.pending.clear();
            self.position = 0.0;
            self.source = source;
        }
        // Keep no more than one second from a single chunk.
        let skip = chunk
            .data
            .len()
            .saturating_sub(chunk.sample_rate as usize * source_channels * sample_bytes);
        for bytes in chunk.data[skip..].chunks_exact(sample_bytes) {
            self.pending.push(if sample_bytes == 2 {
                i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0
            } else {
                (bytes[0] as f32 - 128.0) / 128.0
            });
        }
        let frames = self.pending.len() / source_channels;
        let mut output = Vec::new();
        let step = chunk.sample_rate as f64 / rate as f64;
        while self.position + 1.0 < frames as f64 {
            let index = self.position as usize;
            let frac = (self.position - index as f64) as f32;
            for channel in 0..channels as usize {
                let interpolate = |ch: usize| {
                    let a = self.pending[index * source_channels + ch];
                    let b = self.pending[(index + 1) * source_channels + ch];
                    a + (b - a) * frac
                };
                let value = if channels == 1 {
                    (0..source_channels).map(interpolate).sum::<f32>() / source_channels as f32
                } else {
                    interpolate(channel.min(source_channels - 1))
                };
                output.push(value);
            }
            self.position += step;
        }
        let consumed = (self.position as usize).min(frames.saturating_sub(1));
        self.pending.drain(..consumed * source_channels);
        self.position -= consumed as f64;
        output
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn chunk(samples: &[i16], rate: u32, channels: u32) -> mks::AudioChunk {
        let data = samples
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect::<Vec<_>>();
        mks::AudioChunk {
            length: data.len() as u32,
            sample_rate: rate,
            num_channels: channels,
            sample_size: 16,
            container_size: 16,
            audio_timestamp_lo: 0,
            audio_timestamp_hi: 0,
            flags: 0,
            device_id: None,
            data,
        }
    }
    #[test]
    fn mono_is_resampled_to_stereo_across_chunk_boundaries() {
        let mut converter = Converter::default();
        let mut output = converter.convert(&chunk(&[0, 16384], 24000, 1), 48000, 2);
        output.extend(converter.convert(&chunk(&[32767, 0], 24000, 1), 48000, 2));
        assert_eq!(output.len(), 12);
        assert_eq!(
            &output[..8],
            &[0.0, 0.0, 0.25, 0.25, 0.5, 0.5, 0.74998474, 0.74998474]
        );
    }
    #[test]
    fn stereo_downmix_and_invalid_containers() {
        let mut converter = Converter::default();
        assert_eq!(
            converter.convert(&chunk(&[16384, -16384, 0, 0], 48000, 2), 48000, 1),
            vec![0.0]
        );
        let mut bad = chunk(&[0, 0], 48000, 1);
        bad.container_size = 32;
        assert!(converter.convert(&bad, 48000, 2).is_empty());
    }
}
