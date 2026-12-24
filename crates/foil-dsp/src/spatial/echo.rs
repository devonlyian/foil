//! A delay whose repeats pass a low and a high cut each time round.

use super::{FADE_SECONDS, Line, Tap, audible, mix, one_pole};

/// The longest time between repeats.
pub const ECHO_LIMIT_SECONDS: f32 = 4.0;
const SHORTEST_SECONDS: f32 = 0.001;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EchoSettings {
    /// Time between repeats, from 1 ms to [`ECHO_LIMIT_SECONDS`].
    pub seconds: f32,
    pub feedback_percent: f32,
    /// Repeats alternate between the sides, starting on the left, instead of keeping their own.
    pub ping_pong: bool,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub mix_percent: f32,
}

impl Default for EchoSettings {
    fn default() -> Self {
        Self {
            seconds: 0.5,
            feedback_percent: 35.0,
            ping_pong: false,
            low_cut_hz: 100.0,
            high_cut_hz: 8_000.0,
            mix_percent: 100.0,
        }
    }
}

pub struct Echo {
    rate_hz: f32,
    settings: EchoSettings,
    line: Line<2>,
    tap: Tap<1>,
    /// The share of ping-pong in what is stored, which crossfades a change of mode.
    pong: f32,
    pong_step: f32,
    /// Coefficients and states of the cuts.
    low_cut: f32,
    high_cut: f32,
    low: [f32; 2],
    high: [f32; 2],
}

impl Echo {
    pub fn new(rate_hz: u32) -> Self {
        let rate = rate_hz as f32;
        let mut echo = Self {
            rate_hz: rate,
            settings: EchoSettings::default(),
            line: Line::new((ECHO_LIMIT_SECONDS * rate).ceil() as usize),
            tap: Tap::new(rate),
            pong: 0.0,
            pong_step: (FADE_SECONDS * rate).recip(),
            low_cut: 0.0,
            high_cut: 0.0,
            low: [0.0; 2],
            high: [0.0; 2],
        };
        echo.configure();
        echo
    }

    pub fn set(&mut self, settings: EchoSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let settings = self.settings;
        let silent = self.line.valid == 0;
        let seconds = settings.seconds.clamp(SHORTEST_SECONDS, ECHO_LIMIT_SECONDS);
        self.tap
            .set([(seconds * self.rate_hz).round().max(1.0)], silent);
        if silent {
            self.pong = f32::from(u8::from(settings.ping_pong));
        }
        self.low_cut = one_pole(settings.low_cut_hz, self.rate_hz);
        self.high_cut = one_pole(settings.high_cut_hz, self.rate_hz);
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        let feedback = self.settings.feedback_percent / 100.0;
        let mix_percent = self.settings.mix_percent;
        let step = if self.settings.ping_pong {
            self.pong_step
        } else {
            -self.pong_step
        };
        for frame in block {
            self.tap.advance();
            self.pong = (self.pong + step).clamp(0.0, 1.0);
            let line = &self.line;
            let heard: [f32; 2] = std::array::from_fn(|side| {
                let delayed = self
                    .tap
                    .read(0, |distance| line.read(distance as usize - 1, side));
                self.low[side] += self.low_cut * (delayed - self.low[side]);
                let thinned = delayed - self.low[side];
                self.high[side] += self.high_cut * (thinned - self.high[side]);
                self.high[side]
            });
            let [left, right] = *frame;
            let [back_left, back_right] = heard.map(|sample| feedback * sample);
            let stereo = [left + back_left, right + back_right];
            let ping_pong = [0.5 * (left + right) + back_right, back_left];
            self.line.push(
                [0, 1].map(|side| stereo[side] + (ping_pong[side] - stereo[side]) * self.pong),
            );
            *frame = [0, 1].map(|side| mix(frame[side], heard[side], mix_percent));
        }
        self.low = self.low.map(audible);
        self.high = self.high.map(audible);
    }

    pub fn reset(&mut self) {
        self.line.reset();
        self.tap.set(self.tap.wanted, true);
        self.pong = f32::from(u8::from(self.settings.ping_pong));
        self.low = [0.0; 2];
        self.high = [0.0; 2];
    }
}
