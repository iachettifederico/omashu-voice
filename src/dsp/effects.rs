//! Tone shaping blocks: biquad filters, saturation, helmet resonance, compressor.

use std::f32::consts::TAU;

/// Second-order IIR filter (RBJ audio EQ cookbook), transposed direct form II.
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0 }
    }
}

impl Biquad {
    fn omega(rate: f32, hz: f32) -> (f32, f32) {
        let w = TAU * hz.clamp(10.0, rate * 0.45) / rate;
        (w.cos(), w.sin())
    }

    fn assign(&mut self, b: [f32; 3], a: [f32; 3]) {
        self.b0 = b[0] / a[0];
        self.b1 = b[1] / a[0];
        self.b2 = b[2] / a[0];
        self.a1 = a[1] / a[0];
        self.a2 = a[2] / a[0];
    }

    pub fn set_highpass(&mut self, rate: f32, hz: f32, q: f32) {
        let (c, s) = Self::omega(rate, hz);
        let alpha = s / (2.0 * q);
        self.assign([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha]);
    }

    pub fn set_lowpass(&mut self, rate: f32, hz: f32, q: f32) {
        let (c, s) = Self::omega(rate, hz);
        let alpha = s / (2.0 * q);
        self.assign([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + alpha, -2.0 * c, 1.0 - alpha]);
    }

    /// Peaking EQ: boosts (or cuts) `gain_db` around `hz`.
    pub fn set_peak(&mut self, rate: f32, hz: f32, q: f32, gain_db: f32) {
        let (c, s) = Self::omega(rate, hz);
        let alpha = s / (2.0 * q);
        let a = 10f32.powf(gain_db / 40.0);
        self.assign([1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a], [1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a]);
    }

    pub fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Soft clipping: `drive` 0 is clean, 1 is heavy. Louder input compresses into the curve.
pub fn saturate(x: f32, drive: f32) -> f32 {
    if drive <= 1e-4 {
        return x;
    }
    let g = 1.0 + 15.0 * drive;
    // Keeps quiet signals at roughly the same loudness while peaks flatten.
    (g * x).tanh() / g.sqrt()
}

/// The "helmet": a short feedback comb (a small metal room) plus a resonant mask peak.
pub struct Helmet {
    delay: Vec<f32>,
    pos: usize,
    length: usize,
    mask: Biquad,
}

impl Helmet {
    pub fn new(rate: f32) -> Self {
        let mut mask = Biquad::default();
        mask.set_peak(rate, 1100.0, 1.5, 9.0);
        // 7 ms of delay: about 143 Hz comb teeth, a boxy metallic ring.
        let length = (rate * 0.007).round() as usize;
        Self { delay: vec![0.0; length], pos: 0, length, mask }
    }

    pub fn run(&mut self, x: f32, mix: f32) -> f32 {
        let echoed = self.delay[self.pos];
        let wet = x + 0.55 * echoed;
        self.delay[self.pos] = wet;
        self.pos = (self.pos + 1) % self.length;
        let wet = self.mask.run(wet) * 0.5;
        x * (1.0 - 0.5 * mix) + wet * mix
    }

    pub fn reset(&mut self) {
        self.delay.iter_mut().for_each(|s| *s = 0.0);
        self.mask.reset();
    }
}

/// Feed-forward peak compressor; `amount` 0 is off, 1 squashes hard.
pub struct Compressor {
    envelope: f32,
    attack: f32,
    release: f32,
}

impl Compressor {
    pub fn new(rate: f32) -> Self {
        let coeff = |seconds: f32| (-1.0 / (seconds * rate)).exp();
        Self { envelope: 0.0, attack: coeff(0.005), release: coeff(0.120) }
    }

    pub fn run(&mut self, x: f32, amount: f32) -> f32 {
        let level = x.abs();
        let coeff = if level > self.envelope { self.attack } else { self.release };
        self.envelope = level + coeff * (self.envelope - level);
        if amount <= 1e-4 {
            return x;
        }
        let threshold_db = -10.0 - 20.0 * amount;
        let ratio = 1.0 + 7.0 * amount;
        let level_db = 20.0 * self.envelope.max(1e-6).log10();
        let over = (level_db - threshold_db).max(0.0);
        let reduction_db = over * (1.0 - 1.0 / ratio);
        // Half of the static reduction at 0 dBFS comes back as makeup gain.
        let makeup_db = 0.5 * -threshold_db * (1.0 - 1.0 / ratio);
        x * 10f32.powf((makeup_db - reduction_db) / 20.0)
    }

    pub fn reset(&mut self) {
        self.envelope = 0.0;
    }
}

/// One-pole smoother for control values, so knob moves never click.
#[derive(Debug, Clone, Copy)]
pub struct Smoothed {
    value: f32,
    coeff: f32,
}

impl Smoothed {
    /// `seconds` is the time constant at `rate` updates per second.
    pub fn new(value: f32, rate: f32, seconds: f32) -> Self {
        Self { value, coeff: (-1.0 / (seconds * rate)).exp() }
    }

    pub fn next(&mut self, target: f32) -> f32 {
        self.value = target + self.coeff * (self.value - target);
        self.value
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
    }

    pub fn value(&self) -> f32 {
        self.value
    }
}

/// Decibels to a linear factor.
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
