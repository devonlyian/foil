//! The compressor, gate and limiter editors: a static curve with the current input on it or the
//! limiter's true peaks and quality mode, the gain-reduction meter and the parameters.

use super::EffectWindow;
use crate::{
    adjustment::Site,
    arrange::{button, column, row},
    messages::{Locale, Message, effects as m},
    theme::{self, MONO, Palette, palette, unit},
};
use foil_audio::EffectMonitor;
use foil_dsp::dynamics::{CompressorSettings, GateSettings};
use foil_project::session::{Command, DeviceId, Param, effects::BuiltInEffect};
use gpui_kit::{
    component::{Disableable as _, Selectable as _, button::Button},
    prelude::*,
    *,
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The address of the limiter's Quality parameter: 0 Standard 8×, 1 High Quality 16×.
const QUALITY: u64 = 3;
/// The address of the gate's Look-ahead parameter: 0 off, 1 on.
const LOOK_AHEAD: u64 = 7;
/// The curve's two axes start here and end at 0 dBFS.
const FLOOR_DB: f32 = -60.;
/// The meter reads from 0 down to the last of these marks, and a gate's to the end of its range.
const METER_MARKS: [f32; 5] = [0., 6., 12., 18., 24.];
const GATE_METER_MARKS: [f32; 5] = [0., 18., 36., 54., 72.];
/// How long a largest reading stays on screen.
const HOLD: Duration = Duration::from_secs(1);
/// How fast the meter and the input point return once the signal drops.
const FALL_DB_PER_SECOND: f32 = 60.;
/// A true peak below this reads as silence.
const SILENCE_DB: f32 = -120.;

/// The largest reading of the last `HOLD`, in decibels, and when it was taken.
#[derive(Clone, Copy, Default)]
struct Hold(Option<(f32, Instant)>);

impl Hold {
    /// Takes a reading; `None` is silence.
    fn update(&mut self, reading: Option<f32>, now: Instant) {
        if self.0.is_none_or(|(held, at)| {
            reading.is_some_and(|db| db >= held) || now.saturating_duration_since(at) >= HOLD
        }) {
            self.0 = reading.map(|db| (db, now));
        }
    }

    fn value(self) -> Option<f32> {
        self.0.map(|(db, _)| db)
    }
}

#[derive(Default)]
pub(crate) struct DynamicsView {
    /// Level going into the compressor; `None` below the curve.
    input_db: Option<f32>,
    /// Reductions are positive decibels.
    reduction_db: f32,
    held_reduction: Hold,
    /// The limiter's input and output true peaks, in dBTP.
    true_peaks: [Hold; 2],
    /// Set while there is something to let fall, which keeps the app's clock running.
    falling: Rc<Cell<bool>>,
    last: Option<Instant>,
    /// Whether to play what the detector hears. The project does not store it.
    listening: bool,
}

impl DynamicsView {
    pub(super) fn falling(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.falling)
    }

    fn readings(&self) -> [Option<f32>; 5] {
        let [input, output] = self.true_peaks;
        [
            self.input_db,
            Some(self.reduction_db),
            self.held_reduction.value(),
            input.value(),
            output.value(),
        ]
    }

    /// Takes one reading of linear peaks and reduction. A display that `follows` shows the reading
    /// as it is; otherwise it holds and falls. Returns whether anything on screen changed.
    fn update(
        &mut self,
        input_peak: f32,
        true_peaks: [f32; 2],
        reduction_db: f32,
        follows: bool,
        now: Instant,
    ) -> bool {
        let fall = self.last.replace(now).map_or(0., |last| {
            FALL_DB_PER_SECOND * now.saturating_duration_since(last).as_secs_f32()
        });
        let before = self.readings();

        let heard = 20. * input_peak.log10();
        let fallen = self
            .input_db
            .filter(|_| !follows)
            .map_or(f32::NEG_INFINITY, |db| db - fall);
        self.input_db = Some(heard.max(fallen)).filter(|&db| db > FLOOR_DB);

        for (hold, peak) in self.true_peaks.iter_mut().zip(true_peaks) {
            hold.update(Some(20. * peak.log10()).filter(|&db| db > SILENCE_DB), now);
        }

        self.reduction_db = if follows {
            reduction_db
        } else {
            reduction_db.max(self.reduction_db - fall)
        };
        // Less than the readout can show.
        if self.reduction_db < 0.05 {
            self.reduction_db = 0.;
        }
        let reduction = Some(self.reduction_db).filter(|&db| db > 0.);
        if follows {
            self.held_reduction = Hold(reduction.map(|db| (db, now)));
        } else {
            self.held_reduction.update(reduction, now);
        }

        let falling = self.input_db.is_some()
            || self.held_reduction.value().is_some()
            || self.true_peaks.iter().any(|hold| hold.value().is_some());
        self.falling.set(falling);
        if !falling {
            self.last = None;
        }
        before != self.readings()
    }
}

/// What an effect does to a steady input.
#[derive(Clone, Copy)]
enum Curve {
    Compressor(CompressorSettings),
    Gate(GateSettings),
}

impl Curve {
    /// The level that comes out, with a compressor's makeup gain and dry mix.
    fn output_db(self, input_db: f32) -> f32 {
        match self {
            Self::Compressor(settings) => {
                let wet = settings.mix_percent / 100.;
                let gain =
                    10_f32.powf((settings.makeup_db - settings.reduction_db(input_db)) / 20.);
                input_db + 20. * (1. - wet + wet * gain).log10()
            }
            Self::Gate(settings) => input_db - settings.reduction_db(input_db),
        }
    }

    const fn name(self) -> Message {
        match self {
            Self::Compressor(_) => m::COMPRESSION_CURVE,
            Self::Gate(_) => m::GATE_CURVE,
        }
    }
}

/// Where a level sits along either axis, from 0 at the floor to 1 at full scale.
fn position(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0., 1.)
}

fn paint_curve(bounds: Bounds<Pixels>, curve: Curve, p: Palette, window: &mut Window) {
    let line = px(1.);
    let width = bounds.size.width;
    let height = bounds.size.height;
    let at = |x: f32, y: f32| {
        point(
            bounds.left() + (width - line) * x,
            bounds.top() + (height - line) * (1. - y),
        )
    };
    // A grid line every 12 dB.
    for mark in 0..=5_u8 {
        let fraction = f32::from(mark) / 5.;
        window.paint_quad(fill(
            Bounds::new(at(fraction, 1.), size(line, height)),
            p.hairline,
        ));
        window.paint_quad(fill(
            Bounds::new(at(0., fraction), size(width, line)),
            p.hairline,
        ));
    }
    let stroke = |width: Pixels,
                  color: Hsla,
                  window: &mut Window,
                  points: &mut dyn Iterator<Item = Point<Pixels>>| {
        let mut path = PathBuilder::stroke(width);
        if let Some(first) = points.next() {
            path.move_to(first);
        }
        for next in points {
            path.line_to(next);
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    };
    stroke(
        line,
        p.outline,
        window,
        &mut [at(0., 0.), at(1., 1.)].into_iter(),
    );
    let columns = (f32::from(width) / 2.).ceil().max(1.) as usize;
    stroke(
        px(2.),
        p.text,
        window,
        &mut (0..=columns).map(|column| {
            let x = column as f32 / columns as f32;
            let input = FLOOR_DB * (1. - x);
            at(x, position(curve.output_db(input)))
        }),
    );
}

/// A true peak as its readout writes it.
fn peak_text(db: Option<f32>) -> String {
    let Some(db) = db else {
        return "−∞ dBTP".into();
    };
    // Adding zero turns a rounded "-0.0" into "0.0".
    let db = (db * 10.).round() / 10. + 0.;
    format!("{db:.1} dBTP").replace('-', "−")
}

/// A positive reduction as the meter writes it.
fn reduction_text(db: f32) -> String {
    if db > 0. {
        format!("−{db:.1} dB")
    } else {
        "0.0 dB".into()
    }
}

impl EffectWindow {
    pub(super) fn dynamics(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(app), DeviceId::Plugin(device)) = (self.app.upgrade(), self.device) else {
            return Empty.into_any_element();
        };
        let parameters = self.effect.parameters();
        let p = palette(cx);
        let locale = Locale::get(cx);
        let bypass = self.bypass_button("dynamics-bypass", cx);
        let listen = (self.effect == BuiltInEffect::Gate)
            .then(|| self.listen_button(locale, cx))
            .flatten();
        let (display, columns) = if self.effect == BuiltInEffect::Limiter {
            (self.limiter_peaks(p, locale).into_any_element(), 1)
        } else {
            // In address order.
            let curve = {
                let app = app.read(cx);
                let mut values = parameters.clone().map(|parameter| {
                    app.value(Param::Effect { device, parameter })
                        .unwrap_or(parameter.spec().default)
                });
                let mut next = || values.next().unwrap_or_default();
                if self.effect == BuiltInEffect::Gate {
                    Curve::Gate(GateSettings {
                        threshold_db: next(),
                        range_db: next(),
                        ..GateSettings::default()
                    })
                } else {
                    Curve::Compressor(CompressorSettings {
                        threshold_db: next(),
                        ratio: next(),
                        attack_ms: next(),
                        release_ms: next(),
                        knee_db: next(),
                        makeup_db: next(),
                        mix_percent: next(),
                        low_cut_hz: next(),
                    })
                }
            };
            (self.dynamics_curve(curve, p, locale).into_any_element(), 2)
        };
        let meter = self.dynamics_meter(p, locale);
        let sidechain = match self.effect {
            BuiltInEffect::Compressor => Some(220.),
            // Two more buttons share the row.
            BuiltInEffect::Gate => Some(130.),
            _ => None,
        }
        .and_then(|width| self.sidechain_menu("dynamics-sidechain", width, cx));
        let look_ahead = (self.effect == BuiltInEffect::Gate)
            .then(|| self.look_ahead_button(device, locale, cx))
            .flatten();
        let quality = (self.effect == BuiltInEffect::Limiter)
            .then(|| self.limiter_quality(device, locale, cx));
        let (quality, warning) = match quality {
            Some((quality, standard)) => (Some(quality), standard),
            None => (None, false),
        };
        let rows: Vec<Div> = self
            .app
            .update(cx, |app, cx| {
                parameters
                    // A mode is a choice in the header, not a slider.
                    .filter(|parameter| parameter.spec().automatable)
                    .map(|parameter| {
                        app.parameter_row(
                            Site::Effect,
                            Param::Effect { device, parameter },
                            &m::parameter_name(locale, parameter),
                            cx,
                        )
                        .min_w_0()
                    })
                    .collect()
            })
            .unwrap_or_default();

        column()
            .size_full()
            .min_h_0()
            .child(
                column()
                    .flex_none()
                    .gap_1()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(
                        row()
                            .gap_4()
                            .children(bypass)
                            .children(sidechain)
                            .children(look_ahead)
                            .children(quality)
                            .children(listen),
                    )
                    .when(warning, |header| {
                        let text = m::STANDARD_QUALITY_WARNING.in_locale(locale);
                        header.child(
                            div()
                                .id("limiter-quality-warning")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(text)
                                .text_xs()
                                .text_color(p.secondary)
                                .child(text),
                        )
                    }),
            )
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .child(display)
                    .child(meter),
            )
            .child(
                div()
                    .flex_none()
                    .grid()
                    .grid_cols(columns)
                    .gap_x_4()
                    .gap_y_1()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(p.hairline)
                    .children(rows),
            )
            .into_any_element()
    }

    fn look_ahead_button(
        &self,
        device: Uuid,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let app = self.app.upgrade()?;
        let parameter = BuiltInEffect::Gate.parameter(LOOK_AHEAD)?;
        let current = app.read(cx).value(Param::Effect { device, parameter })?;
        let on = current == 1.;
        Some(
            button("gate-look-ahead", m::LOOK_AHEAD_BUTTON.in_locale(locale))
                .tab_stop(true)
                .toggled(on)
                .selected(on)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_parameter(parameter, 1. - current, window, cx);
                })),
        )
    }

    /// Plays what the detector hears while the window is open. A bypassed effect plays only its
    /// input, so there is nothing to listen to.
    fn listen_button(&self, locale: Locale, cx: &mut Context<Self>) -> Option<Button> {
        let (_, bypassed) = self.bypassed(cx)?;
        let listening = self.dynamics.listening;
        Some(
            button("dynamics-listen", m::LISTEN.in_locale(locale))
                .tab_stop(true)
                .toggled(listening)
                .selected(listening)
                .disabled(bypassed)
                .tooltip(m::LISTEN_HELP.in_locale(locale))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dynamics.listening = !this.dynamics.listening;
                    cx.notify();
                    let app = this.app.clone();
                    // A stopped transport has no clock that would tell the engine.
                    cx.defer(move |cx| {
                        app.update(cx, |app, cx| app.update_effect_displays(cx))
                            .ok();
                    });
                })),
        )
    }

    /// The quality switch, and whether the mode that warrants a warning is chosen.
    fn limiter_quality(&self, device: Uuid, locale: Locale, cx: &mut Context<Self>) -> (Div, bool) {
        let Some((parameter, current)) = self.app.upgrade().and_then(|app| {
            let parameter = BuiltInEffect::Limiter.parameter(QUALITY)?;
            let current = app.read(cx).value(Param::Effect { device, parameter })?;
            Some((parameter, current))
        }) else {
            return (div(), false);
        };
        let param = Param::Effect { device, parameter };
        let buttons = row().gap_1().children(
            [
                ("limiter-quality-standard", 0.),
                ("limiter-quality-high", 1.),
            ]
            .map(|(id, value)| {
                button(id, m::QUALITIES[usize::from(value != 0.)].in_locale(locale))
                    .tab_stop(true)
                    .toggled(current == value)
                    .selected(current == value)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.app
                            .update(cx, |app, cx| {
                                app.execute(Command::Set(param, value), window, cx)
                            })
                            .ok();
                    }))
            }),
        );
        (buttons, current == 0.)
    }

    fn limiter_peaks(&self, p: Palette, locale: Locale) -> impl IntoElement + use<> {
        let readout = |id: &'static str, label: Message, hold: Hold| {
            let label = label.in_locale(locale);
            let value = peak_text(hold.value());
            column()
                .id(id)
                .test_support()
                .role(Role::Meter)
                .aria_label(label)
                .aria_value(value.clone())
                .flex_1()
                .min_w_0()
                .justify_center()
                .items_center()
                .gap_2()
                .bg(p.well)
                .child(div().text_color(p.secondary).child(label))
                .child(
                    div()
                        .font_family(MONO)
                        .text_size(theme::DISPLAY_SIZE)
                        .child(value),
                )
        };
        let [input, output] = self.dynamics.true_peaks;
        row()
            .flex_1()
            .min_w_0()
            .items_stretch()
            .gap_2()
            .child(readout("limiter-input-peak", m::INPUT_TRUE_PEAK, input))
            .child(readout("limiter-output-peak", m::OUTPUT_TRUE_PEAK, output))
    }

    fn dynamics_curve(&self, curve: Curve, p: Palette, locale: Locale) -> impl IntoElement + use<> {
        let input = self.dynamics.input_db.map(|db| {
            let output_db = match curve {
                Curve::Compressor(_) => curve.output_db(db),
                // Off the curve while the gate stays open below its threshold.
                Curve::Gate(_) => db - self.dynamics.reduction_db,
            };
            div()
                .id("dynamics-input")
                .test_support()
                .absolute()
                .left(relative(position(db)))
                .top(relative(1. - position(output_db)))
                .ml(unit(-4.))
                .mt(unit(-4.))
                .size(unit(8.))
                .rounded_full()
                .bg(p.text)
        });
        div()
            .id("dynamics-curve")
            .test_support()
            .role(Role::Group)
            .aria_label(curve.name().in_locale(locale))
            .flex_1()
            .min_w_0()
            .p_2()
            .bg(p.well)
            .child(
                div()
                    .size_full()
                    .relative()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                paint_curve(bounds, curve, p, window);
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(input),
            )
    }

    fn dynamics_meter(&self, p: Palette, locale: Locale) -> impl IntoElement + use<> {
        let reduction_db = self.dynamics.reduction_db;
        let held_db = self.dynamics.held_reduction.value().unwrap_or(0.);
        let marks = if self.effect == BuiltInEffect::Gate {
            GATE_METER_MARKS
        } else {
            METER_MARKS
        };
        let depth = |db: f32| relative((db / marks[4]).clamp(0., 1.));
        column()
            .id("dynamics-meter")
            .test_support()
            .role(Role::Meter)
            .aria_label(m::GAIN_REDUCTION.in_locale(locale))
            .aria_value(reduction_text(held_db))
            .flex_none()
            .w(unit(72.))
            .items_center()
            .gap_1()
            .text_xs()
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_1()
                    .child(
                        column()
                            .justify_between()
                            .items_end()
                            .text_color(p.secondary)
                            .children(marks.map(|db| {
                                if db == 0. {
                                    "0".into()
                                } else {
                                    format!("−{db}")
                                }
                            })),
                    )
                    .child(
                        div()
                            .relative()
                            .w(unit(12.))
                            .bg(p.well)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .w_full()
                                    .h(depth(reduction_db))
                                    .bg(p.secondary),
                            )
                            .when(held_db > 0., |meter| {
                                meter.child(
                                    div()
                                        .absolute()
                                        .top(depth(held_db))
                                        .mt(unit(-2.))
                                        .w_full()
                                        .h(unit(2.))
                                        .bg(p.text),
                                )
                            }),
                    ),
            )
            .child(div().child(reduction_text(held_db)))
    }

    /// One clock tick. Readings are only meaningful while the transport plays.
    pub(super) fn update_dynamics(
        &mut self,
        monitor: Option<Arc<EffectMonitor>>,
        playing: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        // Taking always clears, so that nothing from before a stop shows at the next start.
        let limiter = self.effect == BuiltInEffect::Limiter;
        // A gate opens too briefly to be seen on a meter that falls slowly.
        let follows = self.effect == BuiltInEffect::Gate;
        let readings = if let Some(monitor) = monitor {
            // Asked again each time, since another audio device brings another monitor.
            monitor.set_listening(self.dynamics.listening);
            let input_peak = monitor.take_input_peak();
            // One audio block can last longer than a tick, and the gate has not moved in between.
            if follows && playing && input_peak == 0. {
                return;
            }
            // The limiter's two peaks are true peaks, for its readouts.
            let true_peaks = if limiter {
                [input_peak, monitor.take_output_peak()]
            } else {
                [0.; 2]
            };
            Some((input_peak, true_peaks, monitor.take_reduction_db()))
        } else {
            None
        };
        let (input_peak, true_peaks, reduction_db) =
            readings.filter(|_| playing).unwrap_or((0., [0.; 2], 0.));
        // The limiter has no curve to put an input point on.
        let input_peak = if limiter { 0. } else { input_peak };
        if self
            .dynamics
            .update(input_peak, true_peaks, reduction_db, follows, now)
        {
            cx.notify();
        }
    }
}
