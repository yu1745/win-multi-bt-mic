// Speech loss concealment. One bounded history, no future samples or allocations.
pub struct Plc {
    ring: [f32; 512],
    cursor: usize,
    good: usize,
    gap: usize,
    period: usize,
    voiced: bool,
    rate: usize,
}
impl Plc {
    pub fn new(rate: usize) -> Self {
        Self {
            ring: [0.; 512],
            cursor: 0,
            good: 0,
            gap: 0,
            period: 1,
            voiced: false,
            rate,
        }
    }
    fn past(&self, lag: usize) -> f32 {
        self.ring[(self.cursor + 512 - lag) & 511]
    }
    // Normalized correlation prevents selecting loud samples just before a pause.
    fn estimate(&mut self) {
        let window = self.rate / 100;
        let mut best = 0.;
        let mut period = self.rate / 200;
        for lag in self.rate / 400..=(self.rate / 60).min(self.good.saturating_sub(window)) {
            let (mut dot, mut energy) = (0f32, 0f32);
            for k in 1..=window {
                let (a, b) = (self.past(k), self.past(k + lag));
                dot += a * b;
                energy += a * a + b * b;
            }
            let score = 2. * dot / (energy + 1.);
            if score > best + 0.001 {
                period = lag;
                best = score;
            }
        }
        self.period = period;
        self.voiced = best > 0.6;
    }
    fn predicted(&self) -> f32 {
        // Replay a consistent pitch cycle and attenuate to silence. Unvoiced
        // sounds fade much sooner to avoid turning transients into a buzz.
        let span = if self.voiced {
            self.rate / 25
        } else {
            self.rate / 100
        };
        let decay = (1. - self.gap as f32 / span as f32).clamp(0., 1.);
        let y = self.past(self.period);
        if self.gap == 0 {
            self.past(1)
        } else {
            y * decay
        }
    }
    pub fn render(&mut self, pcm: &mut [i16], valid: bool) {
        if !valid && self.gap == 0 {
            self.estimate();
        }
        let overlap = self.rate / 500;
        let recovery = valid && self.gap != 0;
        for (i, sample) in pcm.iter_mut().enumerate() {
            let out = if !valid {
                let next = self.predicted();
                self.gap = self.gap.saturating_add(1);
                next
            } else if recovery && i < overlap {
                let blend = (i + 1) as f32 / overlap as f32;
                self.predicted() * (1. - blend) + *sample as f32 * blend
            } else {
                *sample as f32
            };
            self.ring[self.cursor] = out;
            self.cursor = (self.cursor + 1) & 511;
            *sample = out.round() as i16;
        }
        if valid {
            self.good = if recovery {
                pcm.len()
            } else {
                (self.good + pcm.len()).min(512)
            };
            self.gap = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_and_long_outages() {
        for rate in [8000, 16000] {
            let mut plc = Plc::new(rate);
            let mut frame = [17; 120];
            plc.render(&mut frame, false);
            assert_eq!(frame, [0; 120]);
            let mut clean = [16000; 120];
            for _ in 0..5 {
                clean.fill(16000);
                plc.render(&mut clean, true);
            }
            let mut lost = [0; 120];
            plc.render(&mut lost, false);
            assert!(lost[0] > 14000);
            for _ in 0..6 {
                plc.render(&mut lost, false);
            }
            assert_eq!(lost, [0; 120]);
            clean.fill(16000);
            plc.render(&mut clean, true);
            assert!(clean[0] < 1500);
            assert_eq!(clean[119], 16000);
        }
    }
    #[test]
    fn pitch_continuity() {
        let mut p = Plc::new(16000);
        let tone = |i: usize| ((i as f32 * std::f32::consts::TAU / 80.).sin() * 10000.) as i16;
        let mut input: [i16; 480] = std::array::from_fn(tone);
        let expected = input;
        p.render(&mut input, true);
        assert_eq!(input, expected);
        let mut gap = [0; 120];
        p.render(&mut gap, false);
        let mse = gap
            .iter()
            .enumerate()
            .map(|(i, x)| (*x as f32 - tone(i + 480) as f32).powi(2))
            .sum::<f32>()
            / 120.;
        assert!(mse.sqrt() < 1500.);
    }
}
