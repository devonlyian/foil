//! The EQ response plot and the pointer, wheel and keyboard gestures on its band points.
//!
//! A gesture only previews in the audio engine; releasing it commits one `SetEffect`.

use super::{
    EffectWindow,
    equalizer::{audition_rate_hz, comparison_name, is_linear_phase},
};
use crate::{
    messages::{Locale, effects as m},
    theme::{BODY_SIZE, MONO, Palette, palette, unit},
};
use foil_dsp::equalizer::{BANDS, Band, Placement, Shape, Transfer, analog_db, response};
use foil_project::session::{
    Command, DeviceId, Param,
    effects::{
        BuiltInEffect, EffectParameter,
        eq::{FREQUENCY, GAIN, PLACEMENT, Q, RANGE, SHAPE, SLOPE, STATE, band_parameter},
    },
};
use gpui_kit::{component::tooltip::Tooltip, prelude::*, *};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Duration,
};

const LOWEST_HZ: f64 = 20.;
/// The plot spans three decades, 20 Hz to 20 kHz.
const SPAN: f64 = 1_000.;
const FREQUENCY_MARKS: [(f64, &str); 10] = [
    (20., "20"),
    (50., "50"),
    (100., "100"),
    (200., "200"),
    (500., "500"),
    (1_000., "1k"),
    (2_000., "2k"),
    (5_000., "5k"),
    (10_000., "10k"),
    (20_000., "20k"),
];
/// How long the wheel rests before its change becomes one edit.
const WHEEL_IDLE: Duration = Duration::from_millis(400);
/// Vertical pointer or wheel travel that doubles Q.
const Q_OCTAVE: f32 = 80.;
/// The spectrum spans the plot's height from 0 dB down to this level, apart from the EQ's scale.
const SPECTRUM_FLOOR_DB: f32 = -96.;
/// Third octaves from 20 Hz, one per bit of the masking mask, across the plot's width.
const MASKING_BANDS: u32 = 30;

/// Indices of the values a gesture can change.
const F: usize = 0;
const G: usize = 1;
const WIDTH: usize = 2;
const R: usize = 3;
/// The band items behind those indices.
const DRAGGED: [u32; 4] = [FREQUENCY, GAIN, Q, RANGE];

#[derive(Default)]
pub(super) struct GraphState {
    points: BTreeMap<usize, (FocusHandle, Subscription)>,
    /// Holds the focus when the focused point disappears.
    root: Option<FocusHandle>,
    /// The plot's last painted bounds, which pointer positions are read against.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    curves: Rc<RefCell<Curves>>,
    drag: Option<Drag>,
}

enum Gesture {
    Pointer {
        last: Point<Pixels>,
    },
    /// Commits when the wheel rests; dropping the task restarts the wait.
    Wheel {
        _commit: Task<()>,
    },
}

struct Drag {
    band: usize,
    device: DeviceId,
    gesture: Gesture,
    parameters: [EffectParameter; 4],
    /// Stored values when the gesture began. A change means another edit took over.
    base: [f32; 4],
    /// Shown values when the gesture began, and as moved so far, before rounding.
    start: [f64; 4],
    raw: [f64; 4],
    locked: [bool; 4],
    has_gain: bool,
    /// Whether the pointer holds the dynamic range handle instead of the point.
    handle: bool,
    previewed: bool,
}

impl Drag {
    fn value(&self, index: usize) -> Option<f32> {
        (!self.locked[index] && self.raw[index] != self.start[index])
            .then(|| self.parameters[index].quantize(self.raw[index] as f32))
    }

    fn changes(&self) -> Vec<(EffectParameter, f32)> {
        (0..DRAGGED.len())
            .filter_map(|index| {
                let value = self.value(index)?;
                (value != self.base[index]).then_some((self.parameters[index], value))
            })
            .collect()
    }

    /// Multiplies or adds to one value and keeps it in range.
    fn set(&mut self, index: usize, value: f64) {
        let spec = self.parameters[index].spec();
        self.raw[index] = value.clamp(f64::from(spec.minimum), f64::from(spec.maximum));
    }
}

/// One band as the graph shows it.
#[derive(Clone, Copy)]
struct BandPoint {
    band: usize,
    on: bool,
    shape: u8,
    frequency: f32,
    gain: f32,
    q: f32,
    slope: f32,
    placement: f32,
    range: f32,
    locked: [bool; 4],
}

impl BandPoint {
    fn has_gain(&self) -> bool {
        // Bell, the shelves and tilt.
        matches!(self.shape, 0..=2 | 7)
    }

    fn has_dynamics(&self) -> bool {
        // Bell and the shelves.
        self.shape <= 2
    }

    fn dsp(&self) -> Band {
        let shape = [
            Shape::Bell,
            Shape::LowShelf,
            Shape::HighShelf,
            Shape::LowCut,
            Shape::HighCut,
            Shape::Notch,
            Shape::BandPass,
            Shape::Tilt,
        ][usize::from(self.shape)];
        let sections = if matches!(shape, Shape::LowCut | Shape::HighCut) {
            [1, 2, 3, 4, 6, 8][self.slope as usize]
        } else {
            1
        };
        let placement = [
            Placement::Stereo,
            Placement::Left,
            Placement::Right,
            Placement::Mid,
            Placement::Side,
        ][self.placement as usize];
        Band {
            shape,
            frequency: self.frequency.into(),
            gain_db: self.gain.into(),
            q: self.q.into(),
            sections,
            placement,
        }
    }
}

/// One enabled band as the curves draw it.
#[derive(PartialEq)]
struct Response {
    band: usize,
    /// With the gain its dynamics have moved it to.
    actual: Band,
    /// With its gain at the end of the dynamic range, for a dynamic band.
    reach: Option<Band>,
    /// Part of the linear-phase filter, which follows the analog magnitude. Dynamic bands run
    /// after it without latency.
    linear: bool,
}

/// What the curves are computed from.
#[derive(Default, PartialEq)]
struct Inputs {
    bands: Vec<Response>,
    selected: Option<usize>,
    output_gain: f32,
    rate_hz: u32,
}

impl Inputs {
    /// The input channels whose responses are drawn. Bands on single channels make one curve
    /// untrue for the whole signal, and mixing Left/Right with Mid/Side leaves neither pair
    /// enough on its own.
    fn channels(&self) -> &'static [Placement] {
        use Placement::{Left, Mid, Right, Side, Stereo};
        let has = |pair: [Placement; 2]| {
            self.bands
                .iter()
                .any(|response| pair.contains(&response.actual.placement))
        };
        match (has([Left, Right]), has([Mid, Side])) {
            (false, false) => &[Stereo],
            (true, false) => &[Left, Right],
            (false, true) => &[Mid, Side],
            (true, true) => &[Left, Right, Mid, Side],
        }
    }

    fn has_reach(&self) -> bool {
        self.bands.iter().any(|response| response.reach.is_some())
    }
}

/// Decibels per pixel column, recomputed only when the inputs or the width change.
#[derive(Default)]
struct Curves {
    inputs: Inputs,
    /// One response for each of `Inputs::channels`, in that order.
    total: [Vec<f32>; 4],
    selected: Vec<f32>,
    /// The totals with every dynamic band at the end of its range; empty without one.
    reach: [Vec<f32>; 4],
    /// The spectrum before and after the effect; empty when there is nothing to draw.
    input: Vec<f32>,
    output: Vec<f32>,
    /// The compared channel's spectrum; empty without one.
    reference: Vec<f32>,
    /// Third octaves where the compared channel may mask this one, lowest bit first.
    masking: u32,
}

impl Curves {
    fn update(&mut self, inputs: Inputs, columns: usize) {
        if self.inputs == inputs && self.total[0].len() == columns + 1 {
            return;
        }
        let channels = inputs.channels();
        let has_reach = inputs.has_reach();
        for curve in self.total.iter_mut().chain(&mut self.reach) {
            curve.clear();
        }
        self.selected.clear();
        for column in 0..=columns {
            let hz = frequency_at(column as f64 / columns as f64);
            let mut total = Transfer::IDENTITY;
            let mut reached = Transfer::IDENTITY;
            // The linear-phase filter runs ahead of the dynamic bands.
            let linear = inputs.bands.iter().filter(|band| band.linear);
            for band in linear.chain(inputs.bands.iter().filter(|band| !band.linear)) {
                let actual = if band.linear {
                    10f64.powf(analog_db(&band.actual, hz) / 20.).into()
                } else {
                    response(&band.actual, inputs.rate_hz, hz)
                };
                if inputs.selected == Some(band.band) {
                    self.selected
                        .push((10. * actual.norm_sqr().max(1e-30).log10()) as f32);
                }
                total.then(band.actual.placement, actual);
                if has_reach {
                    let end = band
                        .reach
                        .map_or(actual, |reach| response(&reach, inputs.rate_hz, hz));
                    reached.then(band.actual.placement, end);
                }
            }
            for (index, &channel) in channels.iter().enumerate() {
                let db =
                    |transfer: &Transfer| transfer.gain_db(channel) as f32 + inputs.output_gain;
                self.total[index].push(db(&total));
                if has_reach {
                    self.reach[index].push(db(&reached));
                }
            }
        }
        self.inputs = inputs;
    }
}

fn frequency_at(fraction: f64) -> f64 {
    LOWEST_HZ * SPAN.powf(fraction)
}

fn x_of(hz: f64) -> f32 {
    ((hz / LOWEST_HZ).ln() / SPAN.ln()).clamp(0., 1.) as f32
}

/// Distance from the top of a plot that shows `±range` dB.
fn y_of(db: f32, range: f32) -> f32 {
    (0.5 - db / (2. * range)).clamp(0., 1.)
}

fn frequency_text(hz: f32) -> String {
    if hz >= 1_000. {
        let khz = f64::from(hz) / 1_000.;
        let decimals = if khz >= 10. { 1 } else { 2 };
        let text = format!("{khz:.decimals$}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        format!("{text} kHz")
    } else {
        let text = format!("{hz:.1}");
        format!("{} Hz", text.trim_end_matches(".0"))
    }
}

fn signed(db: f32) -> String {
    let sign = if db < 0. {
        "−"
    } else if db > 0. {
        "+"
    } else {
        ""
    };
    format!("{sign}{:.1}", db.abs())
}

fn point_value(point: &BandPoint) -> String {
    let q = format!("{:.2}", point.q);
    let q = q.strip_suffix('0').unwrap_or(&q);
    let frequency = frequency_text(point.frequency);
    if point.has_gain() {
        format!("{frequency}, {} dB, Q {q}", signed(point.gain))
    } else {
        format!("{frequency}, Q {q}")
    }
}

impl EffectWindow {
    /// The value a graph gesture is auditioning for one of this effect's parameters.
    pub(crate) fn preview_value(&self, parameter: EffectParameter) -> Option<f32> {
        let drag = self.eq.graph.drag.as_ref()?;
        let index = drag.parameters.iter().position(|&p| p == parameter)?;
        drag.value(index)
    }

    /// Ends a gesture without an edit. Returns whether there was one.
    pub(super) fn cancel_graph(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.eq.graph.drag.take() else {
            return false;
        };
        if drag.previewed {
            self.app
                .update(cx, |app, cx| app.audition_effect(drag.device, None, cx))
                .ok();
        }
        cx.notify();
        true
    }

    fn commit_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.eq.graph.drag.take() else {
            return;
        };
        cx.notify();
        let values = drag.changes();
        let device = drag.device;
        let app = self.app.clone();
        if !values.is_empty() {
            app.update(cx, |app, cx| {
                app.execute(Command::SetEffect { device, values }, window, cx);
            })
            .ok();
        }
        if drag.previewed {
            let view = cx.weak_entity();
            // After the edit, which runs deferred in the main window, or after its refusal.
            cx.defer(move |cx| {
                // A gesture that has previewed since owns the audition now.
                let replaced = view.upgrade().is_some_and(|view| {
                    let drag = view.read(cx).eq.graph.drag.as_ref();
                    drag.is_some_and(|drag| drag.previewed)
                });
                if !replaced {
                    app.update(cx, |app, cx| app.audition_effect(device, None, cx))
                        .ok();
                }
            });
        }
    }

    fn preview_graph(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.eq.graph.drag.as_mut() else {
            return;
        };
        let values = drag.changes();
        let device = drag.device;
        if values.is_empty() && !drag.previewed {
            return;
        }
        drag.previewed = true;
        self.app
            .update(cx, |app, cx| {
                app.audition_effect(device, Some(values), cx);
            })
            .ok();
        cx.notify();
    }

    /// A gesture on `band` starting from what the graph shows now.
    fn start_drag(&self, band: usize, gesture: Gesture, cx: &App) -> Option<Drag> {
        let DeviceId::Plugin(device) = self.device else {
            return None;
        };
        let app = self.app.upgrade()?;
        let app = app.read(cx);
        let parameters = [
            band_parameter(band, FREQUENCY)?,
            band_parameter(band, GAIN)?,
            band_parameter(band, Q)?,
            band_parameter(band, RANGE)?,
        ];
        let mut base = [0.; 4];
        let mut start = [0.; 4];
        let mut locked = [false; 4];
        for (index, parameter) in parameters.into_iter().enumerate() {
            let param = Param::Effect { device, parameter };
            base[index] = app.session.value(param)?;
            start[index] = f64::from(app.value(param)?);
            locked[index] = app
                .session
                .envelope(param)
                .is_some_and(|curve| curve.enabled());
        }
        let shape = app.value(Param::Effect {
            device,
            parameter: band_parameter(band, SHAPE)?,
        })?;
        Some(Drag {
            band,
            device: self.device,
            gesture,
            parameters,
            base,
            start,
            raw: start,
            locked,
            has_gain: matches!(shape as u8, 0..=2 | 7),
            handle: false,
            previewed: false,
        })
    }

    /// A press on a band's point, or on its dynamic range handle.
    fn press_point(
        &mut self,
        band: usize,
        handle: bool,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.commit_graph(window, cx);
        if let Some((focus, _)) = self.eq.graph.points.get(&band) {
            focus.focus(window, cx);
        }
        self.select_band(band, window, cx);
        let gesture = Gesture::Pointer {
            last: event.position,
        };
        let Some(mut drag) = self.start_drag(band, gesture, cx) else {
            return;
        };
        drag.handle = handle;
        if event.click_count == 2 {
            // A double click returns the gain or the range to 0 dB.
            if drag.has_gain {
                drag.raw[if handle { R } else { G }] = 0.;
                self.eq.graph.drag = Some(drag);
                self.commit_graph(window, cx);
            }
            return;
        }
        self.eq.graph.drag = Some(drag);
        cx.notify();
    }

    fn move_pointer(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.eq.graph.bounds.get();
        let range = f64::from(self.eq.range);
        let q_octave = unit(Q_OCTAVE).to_pixels(window.rem_size());
        let Some(drag) = self.eq.graph.drag.as_mut() else {
            return;
        };
        let Gesture::Pointer { last } = &mut drag.gesture else {
            return;
        };
        let delta = position - *last;
        *last = position;
        if delta == Point::default() || bounds.size.width <= px(0.) || bounds.size.height <= px(0.)
        {
            return;
        }
        let fine = if modifiers.shift { 0.1 } else { 1. };
        if drag.handle {
            let down = f64::from(delta.y / bounds.size.height) * fine;
            drag.set(R, drag.raw[R] - down * 2. * range);
        } else if modifiers.alt {
            let octaves = f64::from(-delta.y / q_octave) * fine;
            drag.set(WIDTH, drag.raw[WIDTH] * octaves.exp2());
        } else {
            let across = f64::from(delta.x / bounds.size.width) * fine;
            let down = f64::from(delta.y / bounds.size.height) * fine;
            if across != 0. {
                drag.set(F, drag.raw[F] * SPAN.powf(across));
            }
            if drag.has_gain && down != 0. {
                drag.set(G, drag.raw[G] - down * 2. * range);
            }
        }
        self.preview_graph(cx);
    }

    fn wheel_point(
        &mut self,
        band: usize,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let delta = event.delta.pixel_delta(window.line_height());
        // Shift turns a vertical wheel into a horizontal one on macOS.
        let travel = if delta.y == px(0.) { delta.x } else { delta.y };
        if travel == px(0.) {
            return;
        }
        let fine = if event.modifiers.shift { 0.1 } else { 1. };
        let octaves = f64::from(travel / unit(Q_OCTAVE).to_pixels(window.rem_size())) * fine;
        if self
            .eq
            .graph
            .drag
            .as_ref()
            .is_some_and(|drag| drag.band != band)
        {
            self.commit_graph(window, cx);
        }
        // Keys act on the focused point, so focus follows the wheel as it does a press.
        if let Some((focus, _)) = self.eq.graph.points.get(&band) {
            focus.focus(window, cx);
        }
        if self.eq.selected != Some(band) {
            self.select_band(band, window, cx);
        }
        if !matches!(
            self.eq.graph.drag,
            Some(Drag {
                gesture: Gesture::Pointer { .. },
                ..
            })
        ) {
            let wait = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(WHEEL_IDLE).await;
                // The window may have closed meanwhile.
                this.update_in(cx, |this, window, cx| this.commit_graph(window, cx))
                    .ok();
            });
            let gesture = Gesture::Wheel { _commit: wait };
            if let Some(drag) = &mut self.eq.graph.drag {
                drag.gesture = gesture;
            } else {
                self.eq.graph.drag = self.start_drag(band, gesture, cx);
            }
        }
        let Some(drag) = self.eq.graph.drag.as_mut() else {
            return;
        };
        drag.set(WIDTH, drag.raw[WIDTH] * octaves.exp2());
        self.preview_graph(cx);
    }

    fn point_key(
        &mut self,
        band: usize,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.function {
            return;
        }
        let fine = modifiers.shift;
        match keystroke.key.as_str() {
            key @ ("left" | "right" | "up" | "down") => {
                self.commit_graph(window, cx);
                let gesture = Gesture::Pointer {
                    last: Point::default(),
                };
                let Some(mut drag) = self.start_drag(band, gesture, cx) else {
                    return;
                };
                let direction = if matches!(key, "right" | "up") {
                    1.
                } else {
                    -1.
                };
                if matches!(key, "left" | "right") {
                    let octaves: f64 = direction / if fine { 48. } else { 12. };
                    drag.set(F, drag.raw[F] * octaves.exp2());
                } else if drag.has_gain {
                    let step = if fine { 0.1 } else { 1. };
                    drag.set(G, drag.raw[G] + direction * step);
                }
                self.eq.graph.drag = Some(drag);
                self.commit_graph(window, cx);
            }
            "enter" => {
                let DeviceId::Plugin(device) = self.device else {
                    return;
                };
                let Some(parameter) = band_parameter(band, FREQUENCY) else {
                    return;
                };
                self.select_band(band, window, cx);
                self.app
                    .update(cx, |app, cx| {
                        app.open_effect_value(Param::Effect { device, parameter }, window, cx);
                    })
                    .ok();
            }
            "delete" | "backspace" => {
                self.cancel_graph(cx);
                self.select_band(band, window, cx);
                self.delete_band(window, cx);
                // Move on before the point disappears; focusing the next one selects it.
                let points = &self.eq.graph.points;
                let next = points
                    .range(band + 1..)
                    .next()
                    .or_else(|| points.range(..band).next_back())
                    .map(|(_, (focus, _))| focus)
                    .or(self.eq.graph.root.as_ref());
                if let Some(focus) = next {
                    focus.focus(window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn press_plot(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_graph(window, cx);
        let bounds = self.eq.graph.bounds.get();
        if event.click_count != 2 || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }
        let across = (event.position.x - bounds.left()) / bounds.size.width;
        let down = (event.position.y - bounds.top()) / bounds.size.height;
        let hz = frequency_at(f64::from(across.clamp(0., 1.))) as f32;
        let gain = (0.5 - down.clamp(0., 1.)) * 2. * self.eq.range;
        self.add_band(hz, (gain.clamp(-30., 30.) * 10.).round() / 10., window, cx);
    }

    /// Every band that exists, with the values the graph shows for it.
    fn band_points(&self, cx: &App) -> Vec<BandPoint> {
        let (DeviceId::Plugin(device), Some(app)) = (self.device, self.app.upgrade()) else {
            return Vec::new();
        };
        let app = app.read(cx);
        let read = |band, item| {
            let parameter = band_parameter(band, item)?;
            let param = Param::Effect { device, parameter };
            let value = self.preview_value(parameter).or_else(|| app.value(param))?;
            let locked = app
                .session
                .envelope(param)
                .is_some_and(|curve| curve.enabled());
            Some((value, locked))
        };
        (0..BANDS)
            .filter_map(|band| {
                let (state, _) = read(band, STATE)?;
                if state == 0. {
                    return None;
                }
                let (frequency, frequency_locked) = read(band, FREQUENCY)?;
                let (gain, gain_locked) = read(band, GAIN)?;
                let (q, q_locked) = read(band, Q)?;
                let (dynamic_range, range_locked) = read(band, RANGE)?;
                Some(BandPoint {
                    band,
                    on: state == 1.,
                    shape: read(band, SHAPE)?.0 as u8,
                    frequency,
                    gain,
                    q,
                    slope: read(band, SLOPE)?.0,
                    placement: read(band, PLACEMENT)?.0,
                    range: dynamic_range,
                    locked: [frequency_locked, gain_locked, q_locked, range_locked],
                })
            })
            .collect()
    }

    /// Cancels a gesture whose band an Undo, a version switch or another control changed.
    fn drop_stale_drag(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = &self.eq.graph.drag else {
            return;
        };
        let (DeviceId::Plugin(device), Some(app)) = (drag.device, self.app.upgrade()) else {
            return;
        };
        let app = app.read(cx);
        let value = |parameter| app.session.value(Param::Effect { device, parameter });
        let current = band_parameter(drag.band, STATE)
            .and_then(value)
            .is_some_and(|state| state != 0.)
            && drag
                .parameters
                .iter()
                .zip(drag.base)
                .all(|(&parameter, base)| value(parameter) == Some(base));
        if !current {
            cx.defer_in(window, |this, _, cx| {
                this.cancel_graph(cx);
            });
        }
    }

    pub(super) fn graph(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (DeviceId::Plugin(device), Some(app)) = (self.device, self.app.upgrade()) else {
            return Empty.into_any_element();
        };
        self.drop_stale_drag(window, cx);
        let locale = Locale::get(cx);
        let p = palette(cx);
        let points = self.band_points(cx);
        let range = self.eq.range;
        let selected = self.eq.selected;

        let root = self
            .eq
            .graph
            .root
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let mut lost_focus = false;
        self.eq.graph.points.retain(|&band, (focus, _)| {
            let present = points.iter().any(|point| point.band == band);
            lost_focus |= !present && focus.is_focused(window);
            present
        });
        if lost_focus {
            root.focus(window, cx);
        }
        for point in &points {
            let band = point.band;
            self.eq.graph.points.entry(band).or_insert_with(|| {
                let focus = cx.focus_handle().tab_stop(true);
                let subscription = cx.on_focus(&focus, window, move |this, window, cx| {
                    if this.eq.selected != Some(band) {
                        this.select_band(band, window, cx);
                    }
                });
                (focus, subscription)
            });
        }

        let app = app.read(cx);
        let output_gain = BuiltInEffect::Equalizer
            .parameter(0)
            .and_then(|parameter| {
                self.preview_value(parameter)
                    .or_else(|| app.value(Param::Effect { device, parameter }))
            })
            .unwrap_or_default();
        let rate_hz = audition_rate_hz(app);
        let linear_phase = is_linear_phase(app, device);
        let inputs = Inputs {
            bands: points
                .iter()
                .filter(|point| point.on)
                .map(|point| {
                    let fixed = point.dsp();
                    let moved = |db: f32| Band {
                        gain_db: fixed.gain_db + f64::from(db),
                        ..fixed
                    };
                    let dynamic = point.has_dynamics();
                    // A bell or shelf without a range stays in the static filter.
                    let moves = dynamic && point.range != 0.;
                    Response {
                        band: point.band,
                        actual: if dynamic {
                            moved(self.eq.movements[point.band])
                        } else {
                            fixed
                        },
                        reach: moves.then(|| moved(point.range)),
                        linear: linear_phase && !moves,
                    }
                })
                .collect(),
            selected,
            output_gain,
            rate_hz,
        };

        let locked = points
            .iter()
            .find(|point| Some(point.band) == selected)
            .and_then(|point| {
                let names = DRAGGED
                    .into_iter()
                    .zip(point.locked)
                    .filter(|&(_, locked)| locked)
                    .filter_map(|(item, _)| {
                        band_parameter(point.band, item)
                            .map(|parameter| m::parameter_name(locale, parameter))
                    })
                    .collect::<Vec<_>>();
                (!names.is_empty()).then(|| m::automation_locked(locale, &names.join(", ")))
            });

        // A channel that has just left the project has no name and draws nothing.
        let compared = self
            .spectrum
            .comparison()
            .and_then(|id| comparison_name(&app.session, id, locale));

        let dots = points
            .iter()
            .filter_map(|point| self.point_element(point, range, locale, p, cx))
            .collect::<Vec<_>>();
        let handle = points
            .iter()
            .find(|point| Some(point.band) == selected && point.has_dynamics())
            .and_then(|point| self.range_handle(point, range, locale, p, cx));

        let pointer = matches!(
            self.eq.graph.drag,
            Some(Drag {
                gesture: Gesture::Pointer { .. },
                ..
            })
        );
        let (reference, masking) = if compared.is_some() {
            (self.spectrum.reference(), self.spectrum.masking())
        } else {
            (&[][..], 0)
        };

        let legend = response_legend(&inputs, locale, p);
        let view = cx.weak_entity();
        let bounds_cell = self.eq.graph.bounds.clone();
        let curves = self.eq.graph.curves.clone();
        {
            let mut curves = curves.borrow_mut();
            curves.input.clear();
            curves.input.extend_from_slice(self.spectrum.input());
            curves.output.clear();
            curves.output.extend_from_slice(self.spectrum.output());
            curves.reference.clear();
            curves.reference.extend_from_slice(reference);
            curves.masking = masking;
        }
        let surface = canvas(
            move |bounds, _, _| bounds_cell.set(bounds),
            move |bounds, _, window, _| {
                let columns = (f32::from(bounds.size.width).ceil() as usize).max(1);
                let mut curves = curves.borrow_mut();
                curves.update(inputs, columns);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint_plot(bounds, range, &curves, p, window);
                });
                if pointer {
                    follow_pointer(view, window);
                }
            },
        )
        .absolute()
        .size_full();

        let db_step = if range <= 6. {
            3.
        } else if range <= 12. {
            6.
        } else {
            10.
        };
        let marks = (range / db_step) as i32;
        let plot = div()
            .id("eq-plot")
            .absolute()
            .top(unit(16.))
            .bottom(unit(24.))
            .left(unit(40.))
            .right(unit(16.))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press_plot))
            .child(surface)
            .when(points.is_empty(), |plot| {
                plot.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(p.secondary)
                        .child(m::EQ_GRAPH_EMPTY.in_locale(locale)),
                )
            })
            .when_some(locked, |plot, locked| {
                plot.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(unit(8.))
                        .text_color(p.secondary)
                        .child(locked),
                )
            })
            .when_some(compared, |plot, name| {
                plot.child(
                    div()
                        .id("eq-compare-legend")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(m::COMPARISON_SPECTRUM.in_locale(locale))
                        .aria_value(name.clone())
                        .absolute()
                        .top_0()
                        .right_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(p.secondary)
                        .child(
                            div()
                                .w(unit(24.))
                                .border_t_1()
                                .border_dashed()
                                .border_color(p.secondary),
                        )
                        .child(div().max_w(unit(200.)).truncate().child(name)),
                )
            })
            .when(masking != 0, |plot| {
                let text = m::POSSIBLE_MASKING.in_locale(locale);
                plot.child(
                    div()
                        .id("eq-masking")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(text)
                        .aria_value(m::MASKING_HELP.in_locale(locale))
                        .tooltip(move |window, cx| {
                            Tooltip::new(m::MASKING_HELP.in_locale(locale)).build(window, cx)
                        })
                        .absolute()
                        .bottom(unit(8.))
                        .left(unit(8.))
                        .text_color(p.secondary)
                        .child(text),
                )
            })
            .children(legend)
            .children(dots)
            .children(handle);

        div()
            .id("eq-graph")
            .test_support()
            .role(Role::Group)
            .aria_label(m::EQ_GRAPH.in_locale(locale))
            .track_focus(&root)
            .relative()
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(p.well)
            .text_size(BODY_SIZE)
            .children((-marks..=marks).map(|mark| {
                let db = mark as f32 * db_step;
                // The labels share the plot's vertical inset so they line up with its grid.
                div()
                    .absolute()
                    .top(unit(16.))
                    .bottom(unit(24.))
                    .left_0()
                    .w(unit(32.))
                    .child(
                        div()
                            .absolute()
                            .top(relative(y_of(db, range)))
                            .mt(unit(-8.))
                            .h(unit(16.))
                            .line_height(unit(16.))
                            .w_full()
                            .flex()
                            .justify_end()
                            .font_family(MONO)
                            .text_color(p.secondary)
                            .child(match mark {
                                0 => "0".to_owned(),
                                mark if mark < 0 => format!("−{}", -db),
                                _ => format!("+{db}"),
                            }),
                    )
            }))
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(unit(40.))
                    .right(unit(16.))
                    .h(unit(24.))
                    .children(FREQUENCY_MARKS.map(|(hz, label)| {
                        div()
                            .absolute()
                            .top(unit(4.))
                            .left(relative(x_of(hz)))
                            .ml(unit(-16.))
                            .w(unit(32.))
                            .flex()
                            .justify_center()
                            .font_family(MONO)
                            .text_color(p.secondary)
                            .child(label)
                    })),
            )
            .child(plot)
            .into_any_element()
    }

    fn point_element(
        &self,
        point: &BandPoint,
        range: f32,
        locale: Locale,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let band = point.band;
        let (focus, _) = self.eq.graph.points.get(&band)?;
        let selected = self.eq.selected == Some(band);
        let mut name = m::band_name(locale, band + 1, point.shape);
        if !point.on {
            name = m::band_off(locale, &name);
        }
        let gain = if point.has_gain() { point.gain } else { 0. };
        Some(
            div()
                .id(SharedString::from(format!("eq-band-{}", band + 1)))
                .test_support()
                .role(Role::Slider)
                .aria_label(name)
                .aria_value(point_value(point))
                .track_focus(focus)
                .absolute()
                .left(relative(x_of(f64::from(point.frequency))))
                .top(relative(y_of(gain, range)))
                .ml(unit(-12.))
                .mt(unit(-12.))
                .size(unit(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_2()
                .border_color(transparent_black())
                .focus_visible(|style| style.border_color(p.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event, window, cx| {
                        this.press_point(band, false, event, window, cx);
                    }),
                )
                .on_scroll(cx.listener(move |this, event, window, cx| {
                    this.wheel_point(band, event, window, cx);
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    this.point_key(band, &event.keystroke, window, cx);
                }))
                .child(
                    div()
                        .size(unit(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { p.text } else { p.outline })
                        .bg(if selected { p.selected } else { p.control })
                        .font_family(MONO)
                        .line_height(unit(16.))
                        .text_color(if point.on { p.text } else { p.faint })
                        .child((band + 1).to_string()),
                ),
        )
    }

    /// The handle under a point that drags its dynamic range. It is for the pointer only; the
    /// range slider below the graph is the keyboard's way.
    fn range_handle(
        &self,
        point: &BandPoint,
        range: f32,
        locale: Locale,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let band = point.band;
        let name = m::control_name(locale, band_parameter(band, RANGE)?);
        Some(
            div()
                .id(SharedString::from(format!("eq-band-{}-range", band + 1)))
                .test_support()
                .role(Role::Slider)
                .aria_label(name)
                .aria_value(format!("{} dB", signed(point.range)))
                .absolute()
                .left(relative(x_of(f64::from(point.frequency))))
                .top(relative(y_of(point.gain, range)))
                .ml(unit(-12.))
                .mt(unit(12.))
                .w(unit(24.))
                .h(unit(16.))
                .flex()
                .items_center()
                .justify_center()
                .when(!point.locked[R], |handle| handle.cursor_ns_resize())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event, window, cx| {
                        this.press_point(band, true, event, window, cx);
                    }),
                )
                .child(
                    div()
                        .w(unit(12.))
                        .h(unit(4.))
                        .rounded_full()
                        .bg(if point.locked[R] {
                            p.faint
                        } else {
                            p.secondary
                        }),
                ),
        )
    }
}

/// Follows a pressed pointer anywhere in the window, and beyond it while the button is held.
fn follow_pointer(view: WeakEntity<EffectWindow>, window: &mut Window) {
    let moving = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture {
            moving
                .update(cx, |this, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.move_pointer(event.position, event.modifiers, window, cx);
                    } else {
                        // The release happened where the window could not see it.
                        this.commit_graph(window, cx);
                    }
                })
                .ok();
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            view.update(cx, |this, cx| {
                this.move_pointer(event.position, event.modifiers, window, cx);
                this.commit_graph(window, cx);
            })
            .ok();
        }
    });
}

/// Dash lengths that tell the channel responses apart, in the order of `Inputs::channels`.
const DASHES: [&[f32]; 4] = [&[], &[8., 4.], &[2., 3.], &[8., 3., 2., 3.]];

fn dashed_stroke(thickness: Pixels, dashes: &[f32]) -> PathBuilder {
    let path = PathBuilder::stroke(thickness);
    if dashes.is_empty() {
        path
    } else {
        let mut lengths = [px(0.); 4];
        for (length, &dash) in lengths.iter_mut().zip(dashes) {
            *length = px(dash);
        }
        path.dash_array(&lengths[..dashes.len()])
    }
}

/// Names each channel response by its line, once one curve no longer describes the signal.
fn response_legend(
    inputs: &Inputs,
    locale: Locale,
    p: Palette,
) -> Option<impl IntoElement + use<>> {
    let channels = inputs.channels();
    if channels.len() == 1 {
        return None;
    }
    let item = |dashes: &'static [f32], thickness: f32, color: Hsla, name: &'static str| {
        let key = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let mut path = dashed_stroke(px(thickness), dashes);
                let middle = bounds.center().y;
                path.move_to(point(bounds.left(), middle));
                path.line_to(point(bounds.right(), middle));
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            },
        )
        .w(unit(24.))
        .h(unit(8.));
        div().flex().items_center().gap_1().child(key).child(name)
    };
    let names = channels
        .iter()
        .map(|&channel| m::PLACEMENTS[channel as usize].in_locale(locale))
        .collect::<Vec<_>>();
    Some(
        div()
            .id("eq-response-legend")
            .test_support()
            .role(Role::Label)
            .aria_label(m::CHANNEL_RESPONSES.in_locale(locale))
            .aria_value(names.join(", "))
            .absolute()
            .bottom(unit(8.))
            .right_0()
            .flex()
            .gap_2()
            .text_color(p.secondary)
            .children(
                names
                    .into_iter()
                    .zip(DASHES)
                    .map(|(name, dashes)| item(dashes, 2., p.text, name)),
            )
            .when(inputs.has_reach(), |legend| {
                legend.child(item(&[], 1., p.faint, m::DYNAMIC_REACH.in_locale(locale)))
            }),
    )
}

/// Grid, the 0 dB line, the spectra, the masking marks, the selected band, the dynamic reach and
/// the channel responses.
fn paint_plot(
    bounds: Bounds<Pixels>,
    range: f32,
    curves: &Curves,
    p: Palette,
    window: &mut Window,
) {
    let line = px(1.);
    let width = bounds.size.width;
    let height = bounds.size.height;
    let across = |fraction: f32| bounds.left() + (width - line) * fraction;
    let level = |db: f32| bounds.top() + (height - line) * y_of(db, range);
    for (hz, _) in FREQUENCY_MARKS {
        window.paint_quad(fill(
            Bounds::new(point(across(x_of(hz)), bounds.top()), size(line, height)),
            p.hairline,
        ));
    }
    let db_step = if range <= 6. {
        3.
    } else if range <= 12. {
        6.
    } else {
        10.
    };
    let marks = (range / db_step) as i32;
    for mark in -marks..=marks {
        let color = if mark == 0 { p.faint } else { p.hairline };
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left(), level(mark as f32 * db_step)),
                size(width, line),
            ),
            color,
        ));
    }

    // Spectrum points are spaced evenly on the frequency axis.
    let dashes = [px(4.), px(3.)];
    for (values, color, dashed) in [
        (&curves.input, p.faint, false),
        (&curves.output, p.secondary, false),
        (&curves.reference, p.secondary, true),
    ] {
        let Some(last) = values.len().checked_sub(1).filter(|&last| last > 0) else {
            continue;
        };
        let at = |index: usize, db: f32| {
            point(
                bounds.left() + width * (index as f32 / last as f32),
                bounds.top() + (height - line) * (db / SPECTRUM_FLOOR_DB).clamp(0., 1.),
            )
        };
        let mut path = PathBuilder::stroke(line);
        if dashed {
            path = path.dash_array(&dashes);
        }
        path.move_to(at(0, values[0]));
        for (index, &db) in values.iter().enumerate().skip(1) {
            path.line_to(at(index, db));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }

    let third = width / MASKING_BANDS as f32;
    let mark = px(4.);
    for band in (0..MASKING_BANDS).filter(|band| curves.masking & (1 << band) != 0) {
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + third * band as f32, bounds.bottom() - mark),
                size(third, mark),
            ),
            p.outline,
        ));
    }

    // Unclamped, so a response beyond the range leaves the plot instead of running along its edge.
    let at = |column: usize, columns: usize, db: f32| {
        let db = db.clamp(-4. * range, 4. * range);
        point(
            bounds.left() + width * (column as f32 / columns as f32),
            bounds.top() + height * (0.5 - db / (2. * range)),
        )
    };
    let stroke =
        |values: &[f32], color: Hsla, thickness: Pixels, dashes: &[f32], window: &mut Window| {
            let Some(columns) = values.len().checked_sub(1).filter(|&columns| columns > 0) else {
                return;
            };
            let mut path = dashed_stroke(thickness, dashes);
            path.move_to(at(0, columns, values[0]));
            for (column, &db) in values.iter().enumerate().skip(1) {
                path.line_to(at(column, columns, db));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        };
    if let Some(columns) = curves
        .selected
        .len()
        .checked_sub(1)
        .filter(|&columns| columns > 0)
    {
        let mut area = PathBuilder::fill();
        area.move_to(at(0, columns, 0.));
        for (column, &db) in curves.selected.iter().enumerate() {
            area.line_to(at(column, columns, db));
        }
        area.line_to(at(columns, columns, 0.));
        area.close();
        if let Ok(area) = area.build() {
            window.paint_path(area, p.secondary.opacity(0.12));
        }
        stroke(&curves.selected, p.secondary, line, &[], window);
    }
    for (values, dashes) in curves.reach.iter().zip(DASHES) {
        stroke(values, p.faint, line, dashes, window);
    }
    for (values, dashes) in curves.total.iter().zip(DASHES) {
        stroke(values, p.text, px(2.), dashes, window);
    }
}

#[cfg(test)]
mod curve_tests {
    // A glob would bring in GPUI's `test` attribute, which expands `#[test]` into itself.
    use super::{Band, Curves, Inputs, Placement, Response, Shape, frequency_at};

    const RATE: u32 = 48_000;
    /// The column of 1 kHz in a plot with this many.
    const COLUMNS: usize = 300;
    const CENTER: usize = 170;

    fn response_at_center(placement: Placement, gain_db: f64, range_db: f64) -> Response {
        let band = Band {
            shape: Shape::Bell,
            frequency: frequency_at(CENTER as f64 / COLUMNS as f64),
            gain_db,
            q: 1.,
            sections: 1,
            placement,
        };
        Response {
            band: 0,
            actual: band,
            reach: (range_db != 0.).then_some(Band {
                gain_db: gain_db + range_db,
                ..band
            }),
            linear: false,
        }
    }

    fn levels(bands: Vec<Response>) -> (&'static [Placement], Curves) {
        let inputs = Inputs {
            bands,
            selected: None,
            output_gain: 0.,
            rate_hz: RATE,
        };
        let channels = inputs.channels();
        let mut curves = Curves::default();
        curves.update(inputs, COLUMNS);
        (channels, curves)
    }

    fn assert_levels(curves: &[Vec<f32>; 4], expected: &[f64]) {
        for (curve, &expected) in curves.iter().zip(expected) {
            let db = f64::from(curve[CENTER]);
            assert!((db - expected).abs() < 0.05, "{db} dB, not {expected}");
        }
    }

    #[test]
    fn opposite_single_channel_gains_are_not_summed_flat() {
        use Placement::{Left, Mid, Right, Side};
        for pair in [[Left, Right], [Mid, Side]] {
            let (channels, curves) = levels(vec![
                response_at_center(pair[0], 6., 0.),
                response_at_center(pair[1], -6., 0.),
            ]);
            assert_eq!(channels, pair);
            assert_levels(&curves.total, &[6., -6.]);
            assert!(curves.reach.iter().all(Vec::is_empty));
        }
    }

    #[test]
    fn dynamic_reach_stays_on_its_channel() {
        let (channels, curves) = levels(vec![response_at_center(Placement::Right, 3., -9.)]);
        assert_eq!(channels, [Placement::Left, Placement::Right]);
        assert_levels(&curves.total, &[0., 3.]);
        assert_levels(&curves.reach, &[0., -6.]);
    }

    #[test]
    fn mixed_placements_show_both_pairs() {
        let (channels, curves) = levels(vec![
            response_at_center(Placement::Left, 6., 0.),
            response_at_center(Placement::Side, -60., 0.),
        ]);
        assert_eq!(channels.len(), 4);
        // At the center the side cut averages what the left boost left into both outputs.
        let left = 10f64.powf(6. / 20.);
        let cut = 0.001;
        let after = |l: f64, r: f64| {
            let mid = (l + r) * 0.5;
            let side = (l - r) * 0.5 * cut;
            10. * ((mid + side).powi(2) + (mid - side).powi(2)).log10()
        };
        let half = std::f64::consts::FRAC_1_SQRT_2;
        assert_levels(
            &curves.total,
            &[
                after(left, 0.),
                after(0., 1.),
                after(left * half, half),
                after(left * half, -half),
            ],
        );
    }
}
