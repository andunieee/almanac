//! Recording what's said on desktops: the default microphone, mono and at most 16 kHz (as much as
//! speech needs), kept until stopped and written out as a WAV file.

use cpal::{
    FromSample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use futures_channel::oneshot;
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

/// The rate recordings are kept at, unless the microphone's is lower.
const RATE: u32 = 16_000;
/// The longest recording: providers take files of up to 25 MB, some 13 minutes of it.
const LONGEST: Duration = Duration::from_secs(600);

/// Stops the recording going on, if one is.
static STOP: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

/// Records until [`stop`] is called (or for [`LONGEST`]): a WAV file.
pub async fn record() -> Result<Vec<u8>, String> {
    let (stop_tx, stop_rx) = mpsc::channel();
    if let Some(earlier) = STOP.lock().unwrap().replace(stop_tx) {
        earlier.send(()).ok();
    }
    let (done_tx, done) = oneshot::channel();
    // the stream can't leave the thread it's made on
    std::thread::Builder::new()
        .name("record".into())
        .spawn(move || done_tx.send(capture(stop_rx)).ok())
        .map_err(|e| format!("Couldn't record: {e}"))?;
    done.await
        .map_err(|_| "The recording stopped.".to_string())?
}

pub fn stop() {
    if let Some(stop) = STOP.lock().unwrap().take() {
        stop.send(()).ok();
    }
}

fn capture(stop: mpsc::Receiver<()>) -> Result<Vec<u8>, String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("There's no microphone.")?;
    let config = device
        .default_input_config()
        .map_err(|e| format!("The microphone can't be used: {e}"))?;
    let kept = Arc::new(Mutex::new(Kept::new(config.sample_rate())));
    let channels = config.channels() as usize;
    let format = config.sample_format();
    let stream = match format {
        SampleFormat::F32 => open::<f32>(&device, config, channels, kept.clone()),
        SampleFormat::I16 => open::<i16>(&device, config, channels, kept.clone()),
        SampleFormat::I32 => open::<i32>(&device, config, channels, kept.clone()),
        SampleFormat::U16 => open::<u16>(&device, config, channels, kept.clone()),
        _ => Err(format!(
            "The microphone gives samples as {format}, which can't be read."
        )),
    }?;
    stream
        .play()
        .map_err(|e| format!("The microphone can't be used: {e}"))?;
    stop.recv_timeout(LONGEST).ok();
    drop(stream);
    let kept = std::mem::replace(&mut *kept.lock().unwrap(), Kept::new(RATE));
    if kept.samples.is_empty() {
        return Err("Nothing was heard.".into());
    }
    Ok(wav(&kept.samples, kept.rate))
}

fn open<T>(
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    channels: usize,
    kept: Arc<Mutex<Kept>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream(
            config.into(),
            move |data: &[T], _: &_| {
                let mut kept = kept.lock().unwrap();
                for frame in data.chunks(channels) {
                    let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                    kept.push(sum / channels as f32);
                }
            },
            |err| log::warn!("recording: {err}"),
            None,
        )
        .map_err(|e| format!("The microphone can't be used: {e}"))
}

/// The samples heard, averaged down to [`RATE`].
struct Kept {
    /// the microphone's rate
    from: u32,
    rate: u32,
    samples: Vec<i16>,
    /// what's being averaged into the next sample, and how many
    sum: f32,
    count: u32,
    phase: u32,
}

impl Kept {
    fn new(from: u32) -> Self {
        Kept {
            from,
            rate: from.min(RATE),
            samples: Vec::new(),
            sum: 0.,
            count: 0,
            phase: 0,
        }
    }

    fn push(&mut self, sample: f32) {
        self.sum += sample;
        self.count += 1;
        self.phase += self.rate;
        if self.phase >= self.from {
            self.phase -= self.from;
            let mean = self.sum / self.count as f32;
            self.samples
                .push((mean.clamp(-1., 1.) * i16::MAX as f32) as i16);
            (self.sum, self.count) = (0., 0);
        }
    }
}

/// 16-bit mono PCM, in a WAV file.
fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    // bytes per frame, bits per sample
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_down_to_16_khz() {
        let mut kept = Kept::new(48_000);
        for _ in 0..48_000 {
            kept.push(0.5);
        }
        assert_eq!((kept.rate, kept.samples.len()), (RATE, 16_000));
        assert!(kept.samples.iter().all(|&s| s == i16::MAX / 2));
        let mut low = Kept::new(8_000);
        (0..8_000).for_each(|_| low.push(0.));
        assert_eq!((low.rate, low.samples.len()), (8_000, 8_000));
        let wav = wav(&low.samples, low.rate);
        assert_eq!((wav.len(), &wav[..4]), (44 + 16_000, &b"RIFF"[..]));
    }
}
