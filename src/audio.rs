use crate::config::Result;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::io::Read;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};
#[derive(Default)]
pub struct Meter {
    pub rate: AtomicU32,
    pub peak: AtomicU32,
    pub gain: AtomicU32,
    pub mute: AtomicBool,
    pub lost: AtomicU32,
    pub dropped: AtomicU32,
    pub frames: AtomicU32,
    pub failed: AtomicBool,
}
pub fn stream(m: Arc<Meter>) -> Result<(cpal::Stream, rtrb::Producer<f32>)> {
    let mut ds = cpal::default_host().output_devices()?.filter(|d| {
        d.name()
            .is_ok_and(|s| s == "CABLE Input (VB-Audio Virtual Cable)")
    });
    let dev = ds.next().ok_or("找不到 VB-CABLE 播放端")?;
    if ds.next().is_some() {
        return Err("多个同名播放端".into());
    }
    let config = dev.default_output_config()?;
    if config.channels() != 2
        || config.sample_rate().0 != 48000
        || config.sample_format() != cpal::SampleFormat::F32
    {
        return Err("请将 VB-CABLE 播放格式设为 48 kHz 双声道".into());
    }
    let (tx, mut rx) = rtrb::RingBuffer::<f32>::new(12000);
    let mut ready = false;
    let err = m.clone();
    let audio = dev.build_output_stream(
        &config.into(),
        move |out: &mut [f32], _| {
            let gain = if m.mute.load(Relaxed) {
                0.
            } else {
                f32::from_bits(m.gain.load(Relaxed))
            };
            let mut peak = 0f32;
            if !ready && rx.slots() >= 2880 {
                ready = true;
            }
            for frame in out.chunks_exact_mut(2) {
                let mut sample = 0.;
                if ready {
                    if let Ok(x) = rx.pop() {
                        sample = (x * gain).clamp(-1., 1.)
                    } else {
                        ready = false;
                        m.lost.fetch_add(1, Relaxed);
                    }
                }
                peak = peak.max(sample.abs());
                frame.fill(sample);
            }
            m.peak.fetch_max(peak.to_bits(), Relaxed);
        },
        move |_| err.failed.store(true, Relaxed),
        None,
    )?;
    audio.play()?;
    Ok((audio, tx))
}

pub fn decode(
    mut input: impl Read,
    mut tx: rtrb::Producer<f32>,
    meter: &Meter,
) -> std::io::Result<()> {
    let mut header = [0; 4];
    let mut bytes = [0; 8192];
    let mut prev = 0.;
    loop {
        input.read_exact(&mut header)?;
        let rate = u16::from_le_bytes([header[0], header[1]]) as u32;
        let n = u16::from_le_bytes([header[2], header[3]]) as usize;
        // Native 48 kHz LC3 frames use 240 float samples. HFP sends i16.
        if rate == 48000 && n == 960 {
            input.read_exact(&mut bytes[..n])?;
            meter.rate.store(rate, Relaxed);
            for b in bytes[..n].as_chunks::<4>().0 {
                let sample = f32::from_le_bytes(*b);
                if !sample.is_finite() {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                if tx.push(sample.clamp(-1., 1.)).is_err() {
                    meter.dropped.fetch_add(1, Relaxed);
                }
            }
            meter.frames.fetch_add(1, Relaxed);
            continue;
        }
        if !matches!(rate, 8000 | 16000) || n == 0 || n > bytes.len() || n % 2 != 0 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        input.read_exact(&mut bytes[..n])?;
        meter.rate.store(rate, Relaxed);
        let factor = 48000 / rate;
        for word in bytes[..n].chunks_exact(2) {
            let s = i16::from_le_bytes([word[0], word[1]]) as f32 / 32768.;
            for i in 1..=factor {
                if tx
                    .push(prev + (s - prev) * i as f32 / factor as f32)
                    .is_err()
                {
                    meter.dropped.fetch_add(1, Relaxed);
                }
            }
            prev = s;
        }
        meter.frames.fetch_add(1, Relaxed);
    }
}
#[test]
fn native_lc3_preserves_float_samples() {
    let (tx, mut rx) = rtrb::RingBuffer::new(240);
    let meter = Meter::default();
    let mut input = [48000u16.to_le_bytes(), 960u16.to_le_bytes()].concat();
    for i in 0..240 {
        input.extend((i as f32 / 512.).to_le_bytes());
    }
    assert_eq!(
        decode(&input[..], tx, &meter).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(meter.frames.load(Relaxed), 1);
    assert_eq!(meter.rate.load(Relaxed), 48000);
    for i in 0..240 {
        assert_eq!(rx.pop(), Ok(i as f32 / 512.));
    }
}
#[test]
fn resample() {
    for rate in [8000u16, 16000] {
        let (tx, mut rx) = rtrb::RingBuffer::new(32);
        let data = [
            rate.to_le_bytes(),
            2u16.to_le_bytes(),
            16384i16.to_le_bytes(),
        ]
        .concat();
        assert_eq!(
            decode(&data[..], tx, &Meter::default()).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        let count = 48000 / rate;
        assert_eq!(rx.slots(), count as usize);
        for i in 1..=count {
            assert!((rx.pop().unwrap() - 0.5 * i as f32 / count as f32).abs() < 0.00001)
        }
    }
}
