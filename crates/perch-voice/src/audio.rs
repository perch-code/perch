//! Client microphone. The device callback only downmixes into a preallocated
//! single-producer ring. Neither recognition nor UI backpressure blocks it.
use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    Arc,
};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, FromSample, Sample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
};

const RATE: u32 = 16_000;
pub(crate) const CHUNK: usize = RATE as usize / 10; // 100 ms
const LEVEL: usize = CHUNK / 2;
const MAX_SAMPLES: usize = RATE as usize * 300;

fn name(device: &Device) -> Option<String> {
    Some(device.description().ok()?.name().to_owned())
}

pub fn microphones() -> Vec<String> {
    let mut names: Vec<_> = cpal::default_host()
        .input_devices()
        .into_iter()
        .flatten()
        .filter_map(|d| name(&d))
        .collect();
    names.sort();
    names.dedup();
    names
}

fn select<T>(
    preferred: Option<&str>,
    devices: impl Iterator<Item = T>,
    name: impl Fn(&T) -> Option<String>,
    default: impl FnOnce() -> Option<T>,
) -> Option<T> {
    preferred
        .and_then(|p| devices.into_iter().find(|d| name(d).as_deref() == Some(p)))
        .or_else(default)
}

#[cfg(target_os = "macos")]
fn permission(stop: &AtomicBool, cancel: &AtomicBool) -> Result<()> {
    use objc2_av_foundation::{AVCaptureDevice, AVMediaTypeAudio};
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    let callback = block2::RcBlock::new(move |granted: objc2::runtime::Bool| {
        let _ = tx.send(granted.as_bool());
    });
    // SAFETY: AVMediaTypeAudio is a valid capture type. AVFoundation copies
    // the block until completion. Its only capture is a thread-safe sender.
    unsafe {
        AVCaptureDevice::requestAccessForMediaType_completionHandler(
            AVMediaTypeAudio.context("Microphone access unavailable")?,
            &callback,
        );
    }
    while !cancel.load(Relaxed) && !stop.load(Relaxed) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(true) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => bail!("Enable Perch in System Settings → Privacy & Security → Microphone."),
        }
    }
    Ok(())
}

struct Input {
    stream: Stream,
    rx: rtrb::Consumer<f32>,
    rate: u32,
    failed: Arc<AtomicBool>,
}

fn input(device: &Device) -> Result<Input> {
    // On CoreAudio, choosing a different rate changes the device for every
    // app, and reported ranges may contain unsupported discrete rates.
    // Leave the hardware alone and resample from its current rate.
    #[cfg(not(target_os = "macos"))]
    if let Some(direct) = device
        .supported_input_configs()
        .ok()
        .into_iter()
        .flatten()
        .find(|c| {
            c.channels() == 1
                && c.sample_format() == SampleFormat::F32
                && c.min_sample_rate() <= RATE
                && c.max_sample_rate() >= RATE
        })
    {
        match build(device, direct.with_sample_rate(RATE)) {
            Ok(input) => return Ok(input),
            Err(error) => {
                tracing::debug!(error = %format_args!("{error:#}"), "Trying default microphone format")
            }
        }
    }
    let default = device
        .default_input_config()
        .context("No usable microphone. Connect one or choose another in Settings → Voice.")?;
    build(device, default)
}

fn build(device: &Device, cfg: SupportedStreamConfig) -> Result<Input> {
    let rate = cfg.sample_rate();
    ensure!(
        (8000..=768000).contains(&rate) && cfg.channels() != 0,
        "Unsupported microphone format"
    );
    let (tx, rx) = rtrb::RingBuffer::new(rate as usize * 2);
    let failed = Arc::new(AtomicBool::new(false));
    let stream = match cfg.sample_format() {
        SampleFormat::F32 => open::<f32>,
        SampleFormat::F64 => open::<f64>,
        SampleFormat::I8 => open::<i8>,
        SampleFormat::I16 => open::<i16>,
        SampleFormat::I24 => open::<cpal::I24>,
        SampleFormat::I32 => open::<i32>,
        SampleFormat::I64 => open::<i64>,
        SampleFormat::U8 => open::<u8>,
        SampleFormat::U16 => open::<u16>,
        SampleFormat::U24 => open::<cpal::U24>,
        SampleFormat::U32 => open::<u32>,
        SampleFormat::U64 => open::<u64>,
        _ => bail!("Unsupported microphone format"),
    }(device, &cfg, tx, failed.clone())
    .context("Could not open the microphone")?;
    Ok(Input {
        stream,
        rx,
        rate,
        failed,
    })
}

fn downmix<T: Sample>(frame: &[T]) -> f32
where
    f32: FromSample<T>,
{
    let value = frame.iter().map(|v| v.to_sample::<f32>()).sum::<f32>() / frame.len() as f32;
    if value.is_finite() {
        value.clamp(-1., 1.)
    } else {
        0.
    }
}

fn open<T: SizedSample>(
    device: &Device,
    config: &SupportedStreamConfig,
    mut tx: rtrb::Producer<f32>,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels());
    let overrun = failed.clone();
    Ok(device.build_input_stream(
        &config.config(),
        move |data: &[T], _| {
            for frame in data.chunks_exact(channels) {
                if tx.push(downmix(frame)).is_err() {
                    overrun.store(true, Relaxed);
                    break;
                }
            }
        },
        move |_| failed.store(true, Relaxed),
        None,
    )?)
}

// Windowed-sinc FIR resampler to 16 kHz. Uses exact rational output
// positions to avoid drift over long recordings, and a Blackman window
// with cutoff below Nyquist to suppress aliasing from 44.1/48/96 kHz mics.
struct Resampler {
    rate: u32,
    half: usize,
    cutoff: f64,
    pos_num: u64,
    base: usize,
    buf: Vec<f32>,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        let scale = (f64::from(RATE) / f64::from(rate)).min(1.0);
        let half = ((8.0 / scale).ceil() as usize).clamp(8, 64);
        Self {
            rate,
            half,
            cutoff: 0.45 * scale,
            pos_num: 0,
            base: 0,
            buf: Vec::with_capacity(if rate == RATE { 0 } else { 256 + 2 * half + 2 }),
        }
    }

    fn push(&mut self, sample: f32, out: &mut Vec<f32>) {
        if self.rate == RATE {
            out.push(sample);
            return;
        }
        self.buf.push(sample);
        self.emit(false, out);
    }

    fn flush(&mut self, out: &mut Vec<f32>) {
        if self.rate != RATE {
            self.emit(true, out);
        }
    }

    fn emit(&mut self, flush: bool, out: &mut Vec<f32>) {
        use std::f64::consts::PI;

        let total = self.base + self.buf.len();
        let rate_u64 = u64::from(self.rate);
        let target_u64 = u64::from(RATE);
        let half_f64 = self.half as f64;
        let span = 2.0 * half_f64;

        loop {
            let center = (self.pos_num / target_u64) as usize;
            if flush {
                if self.pos_num >= total as u64 * target_u64 {
                    break;
                }
            } else if center + self.half + 1 >= total {
                break;
            }
            let frac = (self.pos_num % target_u64) as f64 / target_u64 as f64;
            let t = center as f64 + frac;
            let start = center.saturating_sub(self.half).max(self.base);
            let end = (center + self.half + 1).min(total.saturating_sub(1));

            let mut sum = 0.0_f64;
            let mut weights = 0.0_f64;
            for i in start..=end {
                let x = i as f64 - t;
                if x.abs() > half_f64 {
                    continue;
                }
                let u = (x + half_f64) / span;
                let window = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    let a = 2.0 * PI * self.cutoff * x;
                    a.sin() / a
                };
                let w = sinc * window;
                sum += f64::from(self.buf[i - self.base]) * w;
                weights += w;
            }
            let value = if weights.abs() > 1e-9 {
                (sum / weights).clamp(-1.0, 1.0) as f32
            } else {
                0.0
            };
            out.push(value);
            self.pos_num += rate_u64;
        }

        let keep_from = ((self.pos_num / target_u64) as usize).saturating_sub(self.half);
        if keep_from > self.base + 256 {
            let drop = (keep_from - self.base).min(self.buf.len());
            self.buf.drain(..drop);
            self.base += drop;
        }
    }
}

/// Run on a capture thread. Stop drains the ring. Cancellation discards
/// everything, including samples queued while the model was loading.
pub fn record(
    preferred: Option<&str>,
    stop: &AtomicBool,
    cancel: &AtomicBool,
    started: impl FnOnce(),
    level: impl Fn(f32),
    feed: impl Fn(Vec<f32>) -> Result<()>,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    if !cancel.load(Relaxed) && !stop.load(Relaxed) {
        permission(stop, cancel)?;
    }
    if cancel.load(Relaxed) || stop.load(Relaxed) {
        return Ok(());
    }
    let host = cpal::default_host();
    let device = select(
        preferred,
        preferred
            .and_then(|_| host.input_devices().ok())
            .into_iter()
            .flatten(),
        name,
        || host.default_input_device(),
    )
    .context("No microphone found. Connect one and try again.")?;
    let Input {
        stream,
        mut rx,
        rate,
        failed,
    } = input(&device)?;
    if cancel.load(Relaxed) || stop.load(Relaxed) {
        return Ok(());
    }
    stream.play().context("Could not start the microphone")?;
    started();
    let mut stream = Some(stream);
    let mut last = Instant::now();
    let mut resampler = Resampler::new(rate);
    let mut chunk = Vec::with_capacity(CHUNK);
    let mut count = 0;
    let mut volume = 0.0;
    let mut meter_at = LEVEL;
    while !cancel.load(Relaxed) {
        ensure!(
            !failed.load(Relaxed),
            "Microphone interrupted or disconnected"
        );
        if stop.load(Relaxed) {
            drop(stream.take());
        }
        if !rx.is_empty() {
            last = Instant::now();
        }
        while let Ok(sample) = rx.pop() {
            resampler.push(sample, &mut chunk);
            if chunk.len() >= meter_at {
                let rms = (chunk[meter_at - LEVEL..meter_at]
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
                    / LEVEL as f32)
                    .sqrt();
                volume = volume * 0.45 + 0.55 * (rms * 6.).min(1.).sqrt();
                level(volume);
                meter_at += LEVEL;
            }
            if chunk.len() >= CHUNK {
                let tail = chunk.split_off(CHUNK);
                feed(chunk)?;
                chunk = tail;
                meter_at = LEVEL;
                count += CHUNK;
                if count >= MAX_SAMPLES {
                    return Ok(());
                }
            }
        }
        if stream.is_none() {
            resampler.flush(&mut chunk);
            while chunk.len() >= CHUNK {
                let tail = chunk.split_off(CHUNK);
                feed(chunk)?;
                chunk = tail;
                count += CHUNK;
                if count >= MAX_SAMPLES {
                    return Ok(());
                }
            }
            if !chunk.is_empty() {
                feed(chunk)?;
            }
            break;
        }
        ensure!(
            last.elapsed() < Duration::from_secs(4),
            "The microphone stopped providing audio"
        );
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_saved_mic_uses_default() {
        let pick = |preferred| {
            select(
                preferred,
                ["USB", "Built-in"].into_iter(),
                |n| Some(n.to_string()),
                || Some("Built-in"),
            )
        };
        assert_eq!(pick(Some("USB")), Some("USB"));
        assert_eq!(pick(Some("Unplugged")), Some("Built-in"));
        assert_eq!(pick(None), Some("Built-in"));
    }

    #[test]
    fn mono_conversion_and_fractional_resampling() {
        assert_eq!(downmix(&[-0.5_f32, 1.]), 0.25);
        assert_eq!(downmix(&[i16::MIN, 0]), -0.5);
        for rate in [8_000, 16_000, 44_100, 48_000, 96_000] {
            let mut resampler = Resampler::new(rate);
            let mut out = Vec::new();
            for _ in 0..rate {
                resampler.push(0.5, &mut out);
            }
            resampler.flush(&mut out);
            assert_eq!(out.len(), RATE as usize, "rate {rate}");
            assert!(
                out.iter().all(|&x| (x - 0.5).abs() < 1e-5),
                "DC drift at rate {rate}"
            );
        }
    }

    #[test]
    fn resampler_preserves_speech_band_and_suppresses_aliasing() {
        use std::f64::consts::TAU;
        let sample_peak = |freq_hz: f64| -> f32 {
            let rate = 48_000_u32;
            let mut resampler = Resampler::new(rate);
            let mut out = Vec::new();
            for i in 0..rate {
                let s = (TAU * freq_hz * i as f64 / f64::from(rate)).sin() as f32;
                resampler.push(s, &mut out);
            }
            resampler.flush(&mut out);
            // Measure steady-state interior away from filter edge transients.
            out[200..out.len() - 200]
                .iter()
                .map(|v| v.abs())
                .fold(0.0_f32, f32::max)
        };
        assert!(sample_peak(1_000.0) > 0.99);
        assert!(sample_peak(12_000.0) < 0.005);
    }
}
