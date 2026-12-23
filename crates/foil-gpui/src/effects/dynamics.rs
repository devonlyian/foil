//! The compressor editor: its static curve with the current input on it, the gain-reduction meter
//! and the parameters.

use super::EffectWindow;
use crate::{
    adjustment::Site,
    arrange::{column, row},
    messages::{Locale, effects as m},
    theme::{Palette, palette, unit},
};
use foil_audio::EffectMonitor;
use foil_dsp::dynamics::CompressorSettings;
use foil_project::session::{DeviceId, Param, effects::BuiltInEffect};
use gpui_kit::{prelude::*, *};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

/// The curve's two axes start here and end at 0 dBFS.
const FLOOR_DB: f32 = -60.;
/// The meter reads from 0 down to this much reduction.
const METER_DB: f32 = 24.;
/// How long the meter's largest reduction stays on screen.
const HOLD: Duration = Duration::from_secs(1);
/// How fast the meter and the input point return once the signal drops.
const FALL_DB_PER_SECOND: f32 = 60.;

#[derive(Default)]
pub(crate) struct DynamicsView {
    /// Level going into the compressor; `None` below the curve.
    input_db: Option<f32>,
    /// Reductions are positive decibels.
    reduction_db: f32,
    held_db: f32,
    held_at: Option<Instant>,
    /// Set while there is something to let fall, which keeps the app's clock running.
    falling: Rc<Cell<bool>>,
    last: Option<Instant>,
}

impl DynamicsView {
    pub(super) fn falling(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.falling)
    }

    /// Takes one reading. Returns whether anything on screen changed.
    fn update(&mut self, input_peak: f32, reduction_db: f32, now: Instant) -> bool {
        let fall = self.last.replace(now).map_or(0., |last| {
            FALL_DB_PER_SECOND * now.saturating_duration_since(last).as_secs_f32()
        });
        let before = (self.input_db, self.reduction_db, self.held_db);

        let heard = 20. * input_peak.log10();
        let fallen = self.input_db.map_or(f32::NEG_INFINITY, |db| db - fall);
        self.input_db = Some(heard.max(fallen)).filter(|&db| db > FLOOR_DB);

        self.reduction_db = reduction_db.max(self.reduction_db - fall);
        // Less than the readout can show.
        if self.reduction_db < 0.05 {
            self.reduction_db = 0.;
        }
        if self.reduction_db >= self.held_db
            || self
                .held_at
                .is_none_or(|at| now.saturating_duration_since(at) >= HOLD)
        {
            self.held_db = self.reduction_db;
            self.held_at = (self.held_db > 0.).then_some(now);
        }

        let falling = self.input_db.is_some() || self.held_db > 0.;
        self.falling.set(falling);
        if !falling {
            self.last = None;
        }
        before != (self.input_db, self.reduction_db, self.held_db)
    }
}

/// The level the compressor puts out for a steady input, with makeup gain and the dry mix.
fn output_db(settings: CompressorSettings, input_db: f32) -> f32 {
    let wet = settings.mix_percent / 100.;
    let gain = 10_f32.powf((settings.makeup_db - settings.reduction_db(input_db)) / 20.);
    input_db + 20. * (1. - wet + wet * gain).log10()
}

/// Where a level sits along either axis, from 0 at the floor to 1 at full scale.
fn position(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0., 1.)
}

fn paint_curve(
    bounds: Bounds<Pixels>,
    settings: CompressorSettings,
    p: Palette,
    window: &mut Window,
) {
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
            at(x, position(output_db(settings, input)))
        }),
    );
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
        let parameters = BuiltInEffect::Compressor.parameters();
        // In address order.
        let settings = {
            let app = app.read(cx);
            let mut values = parameters.clone().map(|parameter| {
                app.value(Param::Effect { device, parameter })
                    .unwrap_or(parameter.spec().default)
            });
            let mut next = || values.next().unwrap_or_default();
            CompressorSettings {
                threshold_db: next(),
                ratio: next(),
                attack_ms: next(),
                release_ms: next(),
                knee_db: next(),
                makeup_db: next(),
                mix_percent: next(),
                low_cut_hz: next(),
            }
        };
        let p = palette(cx);
        let locale = Locale::get(cx);
        let bypass = self.bypass_button("dynamics-bypass", cx);
        let curve = self.dynamics_curve(settings, p, locale);
        let meter = self.dynamics_meter(p, locale);
        let rows: Vec<Div> = self
            .app
            .update(cx, |app, cx| {
                parameters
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
                row()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(p.hairline)
                    .children(bypass),
            )
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .child(curve)
                    .child(meter),
            )
            .child(
                div()
                    .flex_none()
                    .grid()
                    .grid_cols(2)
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

    fn dynamics_curve(
        &self,
        settings: CompressorSettings,
        p: Palette,
        locale: Locale,
    ) -> impl IntoElement + use<> {
        let input = self.dynamics.input_db.map(|db| {
            div()
                .id("dynamics-input")
                .test_support()
                .absolute()
                .left(relative(position(db)))
                .top(relative(1. - position(output_db(settings, db))))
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
            .aria_label(m::COMPRESSION_CURVE.in_locale(locale))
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
                                paint_curve(bounds, settings, p, window);
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(input),
            )
    }

    fn dynamics_meter(&self, p: Palette, locale: Locale) -> impl IntoElement + use<> {
        let DynamicsView {
            reduction_db,
            held_db,
            ..
        } = self.dynamics;
        let depth = |db: f32| relative((db / METER_DB).clamp(0., 1.));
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
                            .children(["0", "−6", "−12", "−18", "−24"]),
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
        let (input_peak, reduction_db) = monitor.map_or((0., 0.), |monitor| {
            (monitor.take_input_peak(), monitor.take_reduction_db())
        });
        let (input_peak, reduction_db) = if playing {
            (input_peak, reduction_db)
        } else {
            (0., 0.)
        };
        if self.dynamics.update(input_peak, reduction_db, now) {
            cx.notify();
        }
    }
}
