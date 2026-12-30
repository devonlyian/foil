use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, column, row, text_input},
    editor::fades::{FadeDrag, FadeTarget, milliseconds},
    messages::{Locale, adjustment as m, transport},
    theme::{MONO, palette, unit},
    timeline::globals::{GlobalDialog, tempo_change},
    transport::{FOOTER_CAPTION_LINE, footer_caption},
};
use foil_project::{
    session::{
        ChannelId, ClipId, Command, DeviceId, EditError, Param, Session,
        effects::{BuiltInEffect, EffectParameter, MASTERING_LIMITER, Scale},
    },
    time::{TempoPoint, TempoRate, Time},
};
use gpui_kit::{
    base::{ElementExt as _, FocusTrapElement as _, Slider, SliderTrack},
    component::{
        Disableable, IconName, Sizable,
        button::{Button, ButtonVariants as _},
        input::{Escape as InputEscape, InputEvent, InputState},
        slider::{SliderEvent, SliderState, ValueMapping},
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

const GAIN_MARKS: [(f32, f32); 6] = [
    (-48., 0.),
    (-24., 0.18),
    (-12., 0.38),
    (-6., 0.58),
    (0., 0.78),
    (6., 1.),
];
const END_INSET: f32 = 6.;
/// A longer pause starts a new tap tempo measurement.
const TAP_TIMEOUT: Duration = Duration::from_secs(2);
/// How many of the latest intervals a tapped tempo is the median of.
const TAP_INTERVALS: usize = 8;

actions!(foil_adjustment, [OpenValue, CancelValue]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", OpenValue, Some("FoilAdjustment")),
        KeyBinding::new("escape", CancelValue, Some("FoilAdjustmentEntry")),
        KeyBinding::new("escape", CancelValue, Some("FoilAdjustmentEntry > Input")),
    ]);
}

fn interpolate(value: f32, coordinates: impl Fn((f32, f32)) -> (f32, f32)) -> f32 {
    let (first, base) = coordinates(GAIN_MARKS[0]);
    if value <= first {
        return base;
    }
    for pair in GAIN_MARKS.windows(2) {
        let (a, x) = coordinates(pair[0]);
        let (b, y) = coordinates(pair[1]);
        if value <= b {
            return x + (y - x) * ((value - a) / (b - a));
        }
    }
    coordinates(GAIN_MARKS[GAIN_MARKS.len() - 1]).1
}

pub(crate) fn ratio(db: f32) -> f32 {
    interpolate(db, |pair| pair)
}

fn gain_at(fraction: f32) -> f32 {
    interpolate(fraction, |(db, normalized)| (normalized, db))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Site {
    Strip,
    Inspector,
    Editor,
    Slots,
    Transport,
    Header,
    Mastering,
    /// A built-in effect's window. Keep it last: it closes each parameter's range.
    Effect,
}

impl Site {
    fn key(self) -> &'static str {
        match self {
            Self::Strip => "strip",
            Self::Inspector => "inspector",
            Self::Editor => "editor",
            Self::Slots => "slots",
            Self::Transport => "transport",
            Self::Header => "header",
            Self::Mastering => "mastering",
            Self::Effect => "effect",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ControlId(Param, Site);

impl ControlId {
    fn id(self, kind: &str) -> SharedString {
        fn channel(c: ChannelId) -> Cow<'static, str> {
            Cow::Borrowed(match c {
                ChannelId::Vocal => "vocal",
                ChannelId::Piano => "piano",
                ChannelId::Strings => "strings",
                ChannelId::Bass => "bass",
                ChannelId::Drums => "drums",
                ChannelId::Guitar => "guitar",
                ChannelId::Pad => "pad",
                ChannelId::Harmony => "harmony",
                ChannelId::Reverb => "reverb",
                ChannelId::Delay => "delay",
                ChannelId::Master => "master",
                ChannelId::Mastering => "mastering",
                ChannelId::Track(id) => return Cow::Owned(format!("audio-{id}")),
                ChannelId::Fx(id) => return Cow::Owned(format!("fx-{id}")),
                ChannelId::Group(id) => return Cow::Owned(format!("group-{id}")),
            })
        }
        let site = self.1.key();
        let id = match self.0 {
            Param::Gain(c) => format!("{kind}-{site}-{}-gain", channel(c)),
            Param::Send(c, to) => format!("{kind}-{site}-{}-send-{}", channel(c), channel(to)),
            Param::SendPan(c, to) => {
                format!("{kind}-{site}-{}-send-pan-{}", channel(c), channel(to))
            }
            Param::Pan(c) => format!("{kind}-{site}-{}-pan", channel(c)),
            Param::Plugin { device, address } => {
                format!("{kind}-{site}-plugin-{device}-{address}")
            }
            Param::Effect { device, parameter } => {
                format!("{kind}-{site}-effect-{device}-{}", parameter.address())
            }
            Param::ClipGain(c) | Param::Velocity(c) => {
                let clip = match c {
                    ClipId::Take3 => Cow::Borrowed("take3"),
                    ClipId::Take4 => Cow::Borrowed("take4"),
                    ClipId::Piano => Cow::Borrowed("piano"),
                    ClipId::Strings => Cow::Borrowed("strings"),
                    ClipId::Bass => Cow::Borrowed("bass"),
                    ClipId::Drums => Cow::Borrowed("drums"),
                    ClipId::Guitar => Cow::Borrowed("guitar"),
                    ClipId::Pad => Cow::Borrowed("pad"),
                    ClipId::Harmony => Cow::Borrowed("harmony"),
                    ClipId::Project(id) => Cow::Owned(format!("clip-{id}")),
                };
                let kind_of_value = if matches!(self.0, Param::ClipGain(_)) {
                    "clip-gain"
                } else {
                    "velocity"
                };
                format!("{kind}-{site}-{clip}-{kind_of_value}")
            }
            Param::MasteringTarget => format!("{kind}-{site}-mastering-target"),
        };
        id.into()
    }
}

fn name(session: &Session, param: Param, cx: &App) -> Option<String> {
    Some(match param {
        Param::Gain(c) => m::parameter(session.channel(c)?.name(), m::GAIN.text(cx)),
        Param::Send(c, to) => m::parameter(
            session.channel(c)?.name(),
            &m::send(
                crate::messages::Locale::get(cx),
                session.channel(to)?.name(),
            ),
        ),
        Param::SendPan(c, to) => m::parameter(
            session.channel(c)?.name(),
            &m::send_pan(Locale::get(cx), session.channel(to)?.name()),
        ),
        Param::Pan(c) => m::parameter(session.channel(c)?.name(), m::PAN.text(cx)),
        Param::ClipGain(c) => m::parameter(session.clip(c)?.name(), m::CLIP_GAIN.text(cx)),
        Param::Velocity(c) => m::parameter(session.clip(c)?.name(), m::VELOCITY.text(cx)),
        Param::Plugin { device, .. } => m::parameter(
            session.device_name(DeviceId::Plugin(device))?,
            session.envelope(param)?.parameter()?.name(),
        ),
        Param::Effect { device, parameter } => m::parameter(
            session.device_name(DeviceId::Plugin(device))?,
            &crate::messages::effects::control_name(Locale::get(cx), parameter),
        ),
        Param::MasteringTarget => crate::messages::mastering::TARGET.text(cx).to_owned(),
    })
}

fn suffix(param: Param) -> &'static str {
    match param {
        Param::Pan(_) | Param::SendPan(..) | Param::Plugin { .. } => "",
        Param::Effect { parameter, .. } => match parameter.spec().unit {
            "dB" => " dB",
            "dBTP" => " dBTP",
            "Hz" => " Hz",
            "ms" => " ms",
            "s" => " s",
            "%" => "%",
            _ => "",
        },
        Param::Velocity(_) => "%",
        Param::MasteringTarget => " LUFS",
        _ => " dB",
    }
}

pub(crate) fn readout_text(param: Param, value: f32, units: bool) -> String {
    match param {
        Param::Pan(_) | Param::SendPan(..) => {
            let rounded = value.round();
            if rounded < 0. {
                format!("L{:.0}", -rounded)
            } else if rounded > 0. {
                format!("R{rounded:.0}")
            } else {
                "C".into()
            }
        }
        Param::Effect { parameter, .. } => m::effect_value(parameter, value, units),
        _ if param.is_silent_send(value) => if units { "−∞ dB" } else { "−∞" }.into(),
        Param::Velocity(_) => format!("{value:.0}%"),
        _ => {
            let sign = if value < 0. {
                "−"
            } else if value > 0. {
                "+"
            } else {
                ""
            };
            let units = if units { suffix(param) } else { "" };
            format!("{sign}{:.1}{units}", value.abs())
        }
    }
}

/// A frequency may be typed as `1200`, `1.2k` or `1.2 kHz`.
fn frequency_text(text: &str) -> (&str, f64) {
    let text = match text.len().checked_sub(2) {
        Some(at) if text.as_bytes()[at..].eq_ignore_ascii_case(b"hz") => text[..at].trim_end(),
        _ => text,
    };
    match text.strip_suffix(['k', 'K']) {
        Some(thousands) => (thousands.trim_end(), 1_000.),
        None => (text, 1.),
    }
}

fn parse_value(param: Param, text: &str) -> Option<f32> {
    let text = text.trim();
    let (min, max) = param.bounds();
    if matches!(text, "−∞" | "-∞") && param.is_silent_send(min) {
        return Some(min);
    }
    let (text, scale) = match param {
        Param::Effect { parameter, .. } if parameter.spec().unit == "Hz" => frequency_text(text),
        _ => (text, 1.),
    };
    let value: f64 = if let Some(magnitude) = text.strip_prefix('−') {
        if magnitude.starts_with(['-', '+']) {
            return None;
        }
        -magnitude.parse::<f64>().ok()?
    } else {
        text.parse().ok()?
    };
    let value = value * scale;
    // An effect's bounds are decimals such as 0.025 held in `f32`, a hair off the typed `f64`.
    let in_range = match param {
        Param::Effect { .. } => (min..=max).contains(&(value as f32)),
        _ => (f64::from(min)..=f64::from(max)).contains(&value),
    };
    (in_range && (!param.integral() || value.fract() == 0.)).then(|| match param {
        Param::Effect { parameter, .. } => parameter.quantize(value as f32),
        _ => value as f32,
    })
}

/// One key step of a continuous effect setting: a twelfth of an octave on a logarithmic scale
/// (a forty-eighth with Shift), otherwise one unit (a tenth with Shift).
/// A typed tempo: plain digits with at most three decimals, within the supported range.
fn parse_tempo(text: &str) -> Option<TempoRate> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 3
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    TempoRate::from_bpm(text.parse().ok()?).ok()
}

fn effect_step(parameter: EffectParameter, current: f32, key: &str, fine: bool) -> Option<f32> {
    let spec = parameter.spec();
    let steps: f32 = match key {
        "left" | "down" => -1.,
        "right" | "up" => 1.,
        "pagedown" => -10.,
        "pageup" => 10.,
        "home" => return Some(spec.minimum),
        "end" => return Some(spec.maximum),
        _ => return None,
    };
    let next = if spec.scale == Scale::Logarithmic {
        current * (steps / if fine { 48. } else { 12. }).exp2()
    } else {
        current + steps * if fine { 0.1 } else { 1. }
    };
    Some(parameter.quantize(next))
}

fn keyboard_value(param: Param, current: f32, key: &str, fine: bool) -> Option<f32> {
    if let Param::Effect { parameter, .. } = param
        && !param.integral()
    {
        return effect_step(parameter, current, key, fine);
    }
    let (min, max) = param.bounds();
    let step = if fine && !param.integral() { 0.1 } else { 1. };
    let next = match key {
        "left" | "down" => current - step,
        "right" | "up" => current + step,
        "pageup" => current + step * 10.,
        "pagedown" => current - step * 10.,
        "home" => min,
        "end" => max,
        _ => return None,
    };
    // Starting on the normal tenth-dB grid should stay on it; a more precise
    // typed value keeps its precision when nudged.
    let next = if current == (current * 10.).round() / 10. {
        (next * 10.).round() / 10.
    } else {
        next
    };
    Some(next.clamp(min, max))
}

struct Control {
    /// The window whose events the subscription and focus belong to.
    window: AnyWindowHandle,
    state: Entity<SliderState>,
    _subscription: Subscription,
    focus: FocusHandle,
    name: SharedString,
    slider_id: SharedString,
    readout_id: SharedString,
}

struct LiveValue {
    control: ControlId,
    original: f32,
    value: f32,
}

struct PointerDrag {
    control: ControlId,
    axis: Axis,
    last: Point<Pixels>,
    position: Pixels,
    fine_at_press: bool,
    moved: bool,
}

impl PointerDrag {
    fn along(axis: Axis, point: Point<Pixels>) -> Pixels {
        if axis == Axis::Vertical {
            point.y
        } else {
            point.x
        }
    }

    fn move_to(
        &mut self,
        point: Point<Pixels>,
        fine: bool,
        bounds: Bounds<Pixels>,
    ) -> Point<Pixels> {
        let at = Self::along(self.axis, point);
        let delta = at - Self::along(self.axis, self.last);
        let (start, end) = if self.axis == Axis::Vertical {
            (bounds.top(), bounds.bottom())
        } else {
            (bounds.left(), bounds.right())
        };
        self.position = if !self.moved && !fine {
            at
        } else {
            self.position + delta * if fine { 0.1 } else { 1. }
        };
        self.last = point;
        self.moved = true;
        let position = self.position.clamp(start, end);
        if self.axis == Axis::Vertical {
            gpui_kit::point(point.x, position)
        } else {
            gpui_kit::point(position, point.y)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct SliderDrag(ControlId);

impl Render for SliderDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericTarget {
    Parameter(ControlId),
    /// The tempo point that was in effect when the editor opened.
    Tempo {
        pulse: u64,
    },
    Fade(FadeTarget, u64),
}

struct NumericEdit {
    window: AnyWindowHandle,
    target: NumericTarget,
    restore: Option<FocusHandle>,
    invalid: bool,
    fade_error: Option<EditError>,
    fade_impact: Vec<ClipId>,
    /// Present when the tempo entry is being measured by tapping.
    taps: Option<Taps>,
}

/// Quarter-note taps of one tempo entry.
struct Taps {
    last: Instant,
    intervals: VecDeque<Duration>,
}

impl Taps {
    fn new(now: Instant) -> Self {
        Self {
            last: now,
            intervals: VecDeque::with_capacity(TAP_INTERVALS),
        }
    }

    /// Records a tap and returns the measured tempo once there is an interval.
    fn tap(&mut self, now: Instant) -> Option<TempoRate> {
        let interval = now.saturating_duration_since(self.last);
        self.last = now;
        if interval > TAP_TIMEOUT {
            self.intervals.clear();
            return None;
        }
        if self.intervals.len() == TAP_INTERVALS {
            self.intervals.pop_front();
        }
        self.intervals.push_back(interval);
        let mut sorted = [Duration::ZERO; TAP_INTERVALS];
        let count = self.intervals.len();
        for (slot, &interval) in sorted.iter_mut().zip(&self.intervals) {
            *slot = interval;
        }
        let sorted = &mut sorted[..count];
        sorted.sort_unstable();
        let median = (sorted[(count - 1) / 2] + sorted[count / 2]) / 2;
        // A draft has the precision that can be typed.
        let bpm = (60_000. / median.as_secs_f64()).round() / 1000.;
        TempoRate::from_bpm(bpm).ok()
    }
}

pub(crate) struct Adjustments {
    controls: BTreeMap<ControlId, Control>,
    _input_subscription: Subscription,
    pointer: Option<PointerDrag>,
    releasing: Option<ControlId>,
    live: Option<LiveValue>,
    /// Effect settings a graph gesture is auditioning, by device.
    previews: BTreeMap<Uuid, Vec<(EffectParameter, f32)>>,
    pub(crate) fade_drag: Option<FadeDrag>,
    input: Entity<InputState>,
    input_window: AnyWindowHandle,
    main_window: AnyWindowHandle,
    entry: Option<NumericEdit>,
    trap: FocusHandle,
    tempo_focus: FocusHandle,
    /// Holds the tempo control and its caption; focus leaving it drops the entry.
    tempo_scope: FocusHandle,
    _tempo_scope_subscription: Subscription,
    meter_focus: FocusHandle,
}

impl Adjustments {
    /// The numeric entry field reports to the window it was made in, so each window needs its own.
    fn numeric_field(
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription =
            cx.subscribe_in(&input, window, |app, input, event, w, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => app.confirm_numeric(w, cx),
                InputEvent::Blur
                    if !input.focus_handle(cx).is_focused(w)
                        && app.adjustments.editing_tempo()
                        && !app.adjustments.tempo_scope.contains_focused(w, cx) =>
                {
                    app.adjustments.entry = None;
                    cx.notify();
                }
                InputEvent::Change => {
                    if let Some(NumericEdit {
                        target: NumericTarget::Fade(target, revision),
                        ..
                    }) = &app.adjustments.entry
                    {
                        let value = input.read(cx).value();
                        let result = target.check(&app.session, *revision, &value);
                        if let Some(entry) = &mut app.adjustments.entry {
                            entry.invalid = result.is_err();
                            match result {
                                Ok((_, affected)) => {
                                    entry.fade_error = None;
                                    entry.fade_impact = affected;
                                }
                                Err(error) => {
                                    entry.fade_error = Some(error);
                                    entry.fade_impact.clear();
                                }
                            }
                            cx.notify();
                        }
                    }
                    if let Some(entry) = &mut app.adjustments.entry
                        && matches!(entry.target, NumericTarget::Tempo { .. })
                        && std::mem::take(&mut entry.invalid)
                    {
                        cx.notify();
                    }
                }
                _ => {}
            });
        (input, subscription)
    }

    pub(crate) fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let (input, subscription) = Self::numeric_field(window, cx);
        let tempo_scope = cx.focus_handle();
        // A keyboard tap leaves the field unfocused, so its blur cannot end the entry.
        let scope_subscription = cx.on_focus_out(&tempo_scope, window, |app, _, _, cx| {
            if app.adjustments.editing_tempo() {
                app.adjustments.entry = None;
                cx.notify();
            }
        });
        let mut adjustments = Self {
            controls: BTreeMap::new(),
            _input_subscription: subscription,
            pointer: None,
            releasing: None,
            live: None,
            previews: BTreeMap::new(),
            fade_drag: None,
            input,
            input_window: window.window_handle(),
            main_window: window.window_handle(),
            entry: None,
            trap: cx.focus_handle(),
            tempo_focus: cx.focus_handle().tab_stop(true),
            tempo_scope,
            _tempo_scope_subscription: scope_subscription,
            meter_focus: cx.focus_handle().tab_stop(true),
        };
        adjustments.reconcile(session, window, cx);
        adjustments
    }

    pub(crate) fn relocalize(&mut self, session: &Session, cx: &App) {
        for (id, control) in &mut self.controls {
            if let Some(label) = name(session, id.0, cx) {
                control.name = label.into();
            }
        }
    }

    pub(crate) fn reconcile(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        self.controls.retain(|id, _| session.value(id.0).is_some());
        self.previews
            .retain(|&device, _| session.plugin_state(DeviceId::Plugin(device)).is_some());
        use Site::*;
        for c in session.channels() {
            self.add(
                session,
                Param::Gain(c.id()),
                &[Strip, Inspector, Header],
                window,
                cx,
            );
            self.add(session, Param::Pan(c.id()), &[Strip, Inspector], window, cx);
            for &(to, _) in c.sends() {
                let send = Param::Send(c.id(), to);
                self.add(session, send, &[Strip, Inspector, Slots], window, cx);
                if matches!(to, ChannelId::Fx(_)) {
                    self.add(session, Param::SendPan(c.id(), to), &[Slots], window, cx);
                }
            }
        }
        for clip in session.clips() {
            self.add(session, clip.param(), &[Inspector, Editor], window, cx);
        }
        if session.mastering().is_some()
            && let Some(ceiling) = BuiltInEffect::Limiter.parameter(1)
        {
            let ceiling = Param::Effect {
                device: MASTERING_LIMITER,
                parameter: ceiling,
            };
            for param in [Param::MasteringTarget, ceiling] {
                self.add(session, param, &[Mastering], window, cx);
            }
        }
    }

    /// Makes the controls of `param` that `sites` don't have yet.
    fn add(
        &mut self,
        session: &Session,
        param: Param,
        sites: &[Site],
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        let (min, max) = param.bounds();
        let Some(initial) = session.value(param) else {
            return;
        };
        let mut caption: Option<SharedString> = None;
        for &site in sites {
            let id = ControlId(param, site);
            let std::collections::btree_map::Entry::Vacant(entry) = self.controls.entry(id) else {
                continue;
            };
            let caption = match &caption {
                Some(caption) => caption.clone(),
                None => {
                    let Some(name) = name(session, param, cx) else {
                        return;
                    };
                    caption.insert(name.into()).clone()
                }
            };
            let state = cx.new(|_| {
                let state = SliderState::new().min(min).max(max).default_value(initial);
                match param {
                    Param::Gain(_) | Param::ClipGain(_) => state
                        .step(0.1)
                        .mapping(ValueMapping::custom(ratio, gain_at)),
                    // Continuous: `quantize` rounds what the pointer picks.
                    Param::Effect { parameter, .. } => match parameter.spec().scale {
                        Scale::Logarithmic => state.step(0.).mapping(ValueMapping::Logarithmic),
                        Scale::Linear => state.step(0.),
                        Scale::Stepped => state.step(1.),
                    },
                    _ => state.step(if param.integral() { 1. } else { 0.1 }),
                }
            });
            let subscription =
                cx.subscribe_in(&state, window, move |app, sender, event, window, cx| {
                    if app
                        .adjustments
                        .controls
                        .get(&id)
                        .is_some_and(|control| control.state == *sender)
                    {
                        app.slider_event(id, event, window, cx);
                    }
                });
            entry.insert(Control {
                window: window.window_handle(),
                state,
                _subscription: subscription,
                focus: cx.focus_handle().tab_stop(true),
                name: caption,
                slider_id: id.id("slider"),
                readout_id: id.id("readout"),
            });
        }
    }

    pub(crate) fn focus_comparison_value(&self, param: Param, window: &mut Window, cx: &mut App) {
        if let Some(control) = self.controls.get(&ControlId(param, Site::Strip)) {
            control.focus.focus(window, cx);
        }
    }

    pub(crate) fn focus_comparison_tempo(&self, window: &mut Window, cx: &mut App) {
        self.tempo_focus.focus(window, cx);
    }

    pub(crate) fn editing(&self) -> bool {
        self.entry.is_some()
    }

    fn editing_tempo(&self) -> bool {
        self.tempo_entry_pulse().is_some()
    }

    fn tempo_entry_pulse(&self) -> Option<u64> {
        match self.entry.as_ref()?.target {
            NumericTarget::Tempo { pulse } => Some(pulse),
            _ => None,
        }
    }

    pub(crate) fn dragging(&self) -> bool {
        self.pointer.is_some()
            || self.releasing.is_some()
            || self.live.is_some()
            || self.fade_drag.is_some()
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.editing() && self.input.read(cx).is_composing()
    }

    #[cfg(test)]
    pub(crate) fn numeric_input(&self) -> Entity<InputState> {
        self.input.clone()
    }

    fn set_control_value(control: &Control, value: f32, window: &mut Window, cx: &mut App) {
        if control.state.read(cx).value().end() != value {
            control
                .state
                .update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    fn sync_param(&self, param: Param, value: f32, window: &mut Window, cx: &mut App) {
        for (_, control) in self
            .controls
            .range(ControlId(param, Site::Strip)..=ControlId(param, Site::Effect))
        {
            Self::set_control_value(control, value, window, cx);
        }
    }
}

impl FoilApp {
    pub(crate) fn live_audio_adjustment(&self) -> Option<(Param, f32)> {
        self.adjustments
            .live
            .as_ref()
            .map(|live| (live.control.0, live.value))
    }

    pub(crate) fn reads_automation(&self, param: Param) -> bool {
        matches!(
            param,
            Param::Gain(ChannelId::Track(_))
                | Param::Pan(ChannelId::Track(_))
                | Param::Effect { .. }
        ) && self
            .session
            .envelope(param)
            .is_some_and(|curve| curve.enabled())
    }

    pub(crate) fn value(&self, param: Param) -> Option<f32> {
        if self.reads_automation(param) {
            let value = self.session.effective_value(param, self.transport.beat)?;
            // A curve passes between the values an edit can store.
            return Some(match param {
                Param::Effect { parameter, .. } => parameter.quantize(value),
                _ => value,
            });
        }
        self.previewed(param).or_else(|| self.manual_value(param))
    }

    fn previewed(&self, param: Param) -> Option<f32> {
        let Param::Effect { device, parameter } = param else {
            return None;
        };
        self.adjustments
            .previews
            .get(&device)?
            .iter()
            .find(|(previewed, _)| *previewed == parameter)
            .map(|&(_, value)| value)
    }

    /// Plays and shows the values of a gesture that has not become an edit. `None` ends it.
    pub(crate) fn audition_effect(
        &mut self,
        device: DeviceId,
        values: Option<Vec<(EffectParameter, f32)>>,
        cx: &mut Context<Self>,
    ) {
        let DeviceId::Plugin(uuid) = device else {
            return;
        };
        self.preview_effect(device, values.as_deref(), cx);
        match values {
            Some(values) => {
                self.adjustments.previews.insert(uuid, values);
            }
            None => {
                if self.adjustments.previews.remove(&uuid).is_some() {
                    cx.notify();
                }
            }
        }
    }

    fn manual_value(&self, param: Param) -> Option<f32> {
        let committed = self.session.value(param)?;
        Some(
            self.adjustments
                .live
                .as_ref()
                .filter(|live| live.control.0 == param)
                .map_or(committed, |live| live.value),
        )
    }

    pub(crate) fn reconcile_adjustment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_adjustment_drag(window, cx);
        match self.adjustments.entry.as_ref().map(|entry| entry.target) {
            Some(NumericTarget::Parameter(control)) if self.reads_automation(control.0) => {
                self.close_numeric(window, cx);
            }
            Some(NumericTarget::Parameter(control))
                if !self.adjustments.controls.contains_key(&control) =>
            {
                self.drop_numeric(window, cx);
            }
            Some(NumericTarget::Fade(_, revision)) if revision != self.session.revision() => {
                self.drop_numeric(window, cx);
            }
            _ => {}
        }
    }

    /// Discards an entry whose target is gone. An effect window moves its own focus.
    fn drop_numeric(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.adjustments.entry.take()
            && entry.window == self.adjustments.main_window
        {
            focus_in(entry.window, self.focus.clone(), window, cx);
        }
    }

    /// Keeps the effect window's controls to the global parameters and those of the selected
    /// band. Controls made for an earlier window of the device are made again.
    pub(crate) fn ensure_effect_controls(
        &mut self,
        device: DeviceId,
        band: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DeviceId::Plugin(uuid) = device else {
            return;
        };
        let Some(effect) = self
            .session
            .plugin_state(device)
            .and_then(|unit| unit.key().built_in())
        else {
            return;
        };
        let handle = window.window_handle();
        let before = self.adjustments.controls.len();
        let mut reopened = false;
        self.adjustments.controls.retain(|id, control| match id {
            ControlId(Param::Effect { device, parameter }, Site::Effect) if *device == uuid => {
                let stale = control.window != handle;
                reopened |= stale;
                !stale && parameter.band().is_none_or(|b| Some(b) == band)
            }
            _ => true,
        });
        // An earlier window may have closed in the middle of a gesture.
        if reopened {
            self.adjustments.previews.remove(&uuid);
        }
        if self.adjustments.controls.len() != before {
            let a = &self.adjustments;
            let entry = a.entry.as_ref().and_then(|entry| match entry.target {
                NumericTarget::Parameter(id) => Some(id),
                _ => None,
            });
            let orphaned = [
                a.pointer.as_ref().map(|drag| drag.control),
                a.releasing,
                a.live.as_ref().map(|live| live.control),
                entry,
            ]
            .into_iter()
            .flatten()
            .any(|id| !a.controls.contains_key(&id));
            if orphaned {
                self.reconcile_adjustment(window, cx);
                cx.notify();
            }
        }
        for parameter in effect.parameters() {
            if parameter.spec().scale != Scale::Stepped
                && parameter.band().is_none_or(|b| Some(b) == band)
            {
                let param = Param::Effect {
                    device: uuid,
                    parameter,
                };
                self.adjustments
                    .add(&self.session, param, &[Site::Effect], window, cx);
            }
        }
    }

    /// Opens the numeric entry of an effect setting in `window`.
    pub(crate) fn open_effect_value(
        &mut self,
        param: Param,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Param::Effect { device, parameter } = param else {
            return;
        };
        let id = ControlId(param, Site::Effect);
        if self
            .adjustments
            .controls
            .get(&id)
            .is_none_or(|control| control.window != window.window_handle())
        {
            self.ensure_effect_controls(DeviceId::Plugin(device), parameter.band(), window, cx);
        }
        if self.adjustments.controls.contains_key(&id) {
            self.open_numeric(id, window, cx);
        }
    }

    fn reject_automation_input(
        &mut self,
        param: Param,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.reads_automation(param) {
            return false;
        }
        let a = &self.adjustments;
        if a.pointer
            .as_ref()
            .is_some_and(|drag| drag.control.0 == param)
            || a.releasing.is_some_and(|id| id.0 == param)
            || a.live.as_ref().is_some_and(|live| live.control.0 == param)
            || matches!(a.entry.as_ref().map(|entry| entry.target),
                Some(NumericTarget::Parameter(id)) if id.0 == param)
        {
            self.reconcile_adjustment(window, cx);
            cx.notify();
        }
        true
    }

    pub(crate) fn sync_adjustments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let adjusted_param_changed = self.adjustments.live.as_ref().is_some_and(|live| {
            self.reads_automation(live.control.0)
                || self.session.value(live.control.0) != Some(live.original)
        });
        if adjusted_param_changed {
            self.end_adjustment_drag(window, cx);
        }
        for (id, control) in &self.adjustments.controls {
            // Keep the input state on the base (or manual preview), not the
            // playback curve, so disabling read restores the editable value.
            if let Some(value) = self.manual_value(id.0) {
                Adjustments::set_control_value(control, value, window, cx);
            }
        }
    }

    fn slider_event(
        &mut self,
        id: ControlId,
        event: &SliderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reject_automation_input(id.0, window, cx) || self.recording_busy() {
            return;
        }
        match event {
            SliderEvent::Change(value) => {
                if self.adjustments.releasing != Some(id)
                    && !self
                        .adjustments
                        .pointer
                        .as_ref()
                        .is_some_and(|drag| drag.control == id)
                {
                    return;
                }
                // Base snaps from the minimum; quantize decimal dB here so returning
                // to the original tenth really is a no-op in the project history.
                let value = value.end();
                let value = match id.0 {
                    Param::Effect { parameter, .. } => parameter.quantize(value),
                    param if param.integral() => value,
                    _ => (value * 10.).round() / 10.,
                };
                let Some(original) = self.session.value(id.0) else {
                    return;
                };
                let previous = self.value(id.0);
                self.adjustments.live = Some(LiveValue {
                    control: id,
                    original,
                    value,
                });
                self.adjustments.sync_param(id.0, value, window, cx);
                if previous != Some(value) {
                    self.sync_audio_mix(Some((id.0, value)));
                    cx.notify();
                }
            }
            SliderEvent::Release(_) => {
                if self
                    .adjustments
                    .releasing
                    .take_if(|control| *control == id)
                    .is_some()
                    && let Some(live) = self.adjustments.live.take_if(|live| live.control == id)
                {
                    self.execute(Command::Set(id.0, live.value), window, cx);
                }
            }
        }
    }

    pub(crate) fn end_adjustment_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pointer = self.adjustments.pointer.take().map(|drag| drag.control);
        let releasing = self.adjustments.releasing.take();
        let live = self.adjustments.live.take().map(|live| live.control);
        let fade_canceled = self.adjustments.fade_drag.take().is_some();
        let Some(control) = live.or(releasing).or(pointer) else {
            return fade_canceled;
        };
        if pointer.is_some() {
            cx.stop_active_drag(window);
        }
        if let Some(slider) = self.adjustments.controls.get(&control) {
            slider
                .state
                .update(cx, |state, cx| state.handle_release(cx));
        }
        if let Some(committed) = self.session.value(control.0) {
            self.adjustments
                .sync_param(control.0, committed, window, cx);
        }
        if live.is_some() {
            self.sync_audio_mix(None);
        }
        true
    }

    fn press_slider(
        &mut self,
        id: ControlId,
        axis: Axis,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reject_automation_input(id.0, window, cx)
            || self.version_pending()
            || self.version_dialog_open()
            || self.refuse_during_recording(cx)
        {
            return;
        }
        self.end_adjustment_drag(window, cx);
        let Some(control) = self.adjustments.controls.get(&id) else {
            return;
        };
        control.focus.focus(window, cx);
        if event.click_count == 2 {
            if let Some(value) = self.session.reset_value(id.0) {
                self.execute(Command::Set(id.0, value), window, cx);
            }
            return;
        }
        let state = control.state.read(cx);
        let bounds = state.bounds();
        let fraction = state.percentage().end;
        let position = if axis == Axis::Vertical {
            bounds.bottom() - bounds.size.height * fraction
        } else {
            bounds.left() + bounds.size.width * fraction
        };
        self.adjustments.pointer = Some(PointerDrag {
            control: id,
            axis,
            last: event.position,
            position,
            fine_at_press: event.modifiers.shift,
            moved: false,
        });
    }

    fn move_slider(
        &mut self,
        id: ControlId,
        point: Point<Pixels>,
        fine: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reject_automation_input(id.0, window, cx) {
            return;
        }
        let Some(pointer) = self
            .adjustments
            .pointer
            .as_mut()
            .filter(|p| p.control == id)
        else {
            return;
        };
        if pointer.moved && pointer.last == point {
            return;
        }
        let state = &self.adjustments.controls[&id].state;
        let bounds = state.read(cx).bounds();
        if (if pointer.axis == Axis::Vertical {
            bounds.size.height
        } else {
            bounds.size.width
        }) <= Pixels::ZERO
        {
            return;
        }
        let position = pointer.move_to(point, fine, bounds);
        let axis = pointer.axis;
        state.update(cx, |state, cx| {
            state.update_value_by_position(axis, position, false, window, cx)
        });
    }

    fn release_slider(
        &mut self,
        id: ControlId,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .adjustments
            .pointer
            .as_ref()
            .is_some_and(|p| p.control == id)
            || self.reject_automation_input(id.0, window, cx)
        {
            return;
        }
        if self.adjustments.pointer.as_ref().is_some_and(|p| p.moved) {
            self.move_slider(id, event.position, event.modifiers.shift, window, cx);
        }
        self.adjustments.pointer = None;
        self.adjustments.releasing = Some(id);
        self.adjustments.controls[&id]
            .state
            .update(cx, |state, cx| state.handle_release(cx));
    }

    pub(crate) fn slider(
        &self,
        site: Site,
        param: Param,
        vertical: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = ControlId(param, site);
        let Some(control) = self.adjustments.controls.get(&id) else {
            return div().into_any_element();
        };
        let state = &control.state;
        let p = palette(cx);
        let axis = if vertical {
            Axis::Vertical
        } else {
            Axis::Horizontal
        };
        let automation = if self.reads_automation(param) {
            self.session.effective_value(param, self.transport.beat)
        } else {
            None
        };
        let pan = matches!(param, Param::Pan(_) | Param::SendPan(..));
        let fraction = match automation.or_else(|| self.previewed(param)) {
            Some(value) if pan => (value + 100.) / 200.,
            Some(value) => match param {
                Param::Effect { parameter, .. } => parameter
                    .description()
                    .map_or(0., |scale| scale.normalized(f64::from(value))),
                _ => ratio(value),
            },
            None => state.read(cx).percentage().end,
        };
        let channel_strip = matches!(site, Site::Strip | Site::Inspector);
        let console_pan = channel_strip && !vertical && matches!(param, Param::Pan(_));
        let console_fader = channel_strip && vertical && matches!(param, Param::Gain(_));
        let master_fader = console_fader && param == Param::Gain(ChannelId::Master);
        let header_gain = site == Site::Header && !vertical && matches!(param, Param::Gain(_));
        let bar_start = if pan { fraction.min(0.5) } else { 0. };
        let bar_end = if pan { fraction.max(0.5) } else { fraction };
        let rail = div()
            .absolute()
            .bg(p.well)
            .rounded_sm()
            .when(vertical, |d| {
                d.left(relative(0.5)).ml(unit(-2.)).top_0().bottom_0().w_1()
            })
            .when(!vertical, |d| {
                d.top(relative(0.5)).mt(unit(-2.)).left_0().right_0().h_1()
            })
            .when(console_fader, |d| {
                d.w(unit(14.)).ml(unit(-7.)).bg(p.fader_track).child(
                    div()
                        .absolute()
                        .left(relative(0.5))
                        .ml(unit(-1.))
                        .top_0()
                        .bottom_0()
                        .w(unit(2.))
                        .bg(p.well),
                )
            })
            .when(console_pan, |d| {
                d.mt(unit(-8.))
                    .h_4()
                    .bg(p.console_pan_well)
                    .border_1()
                    .border_color(p.gutter_edge)
            })
            .when(header_gain, |d| d.mt(unit(-2.5)).h(unit(5.)).rounded_full());
        let thumb = div()
            .id(("slider-thumb", 0_u32))
            .test_support()
            .absolute()
            .rounded_sm()
            .bg(p.control)
            .border_1()
            .border_color(p.secondary)
            .flex()
            .items_center()
            .justify_center()
            .when(automation.is_none(), |d| d.hover(|d| d.bg(p.hover)))
            .when(vertical, |d| {
                d.w_6()
                    .h_3()
                    .left(relative(0.5))
                    .ml(unit(-12.))
                    .bottom(relative(fraction))
                    .mb(unit(-6.))
            })
            .when(!vertical, |d| {
                d.w_3()
                    .h_3()
                    .top(relative(0.5))
                    .mt(unit(-6.))
                    .left(relative(fraction))
                    .ml(unit(-6.))
            })
            .when(console_fader, |d| {
                d.w(unit(18.))
                    .ml(unit(-9.))
                    .h(unit(26.))
                    .mb(unit(-13.))
                    .border_color(p.gutter_edge)
            })
            .when(master_fader, |d| d.bg(p.tool_selected))
            .when(console_fader && !master_fader, |d| {
                d.bg(linear_gradient(
                    180.,
                    linear_color_stop(p.fader_grip, 0.),
                    linear_color_stop(p.fader_cap, 1.),
                ))
            })
            .when(console_pan, |d| {
                d.w(unit(2.))
                    .ml(unit(-1.))
                    .h(unit(14.))
                    .mt(unit(-7.))
                    .border_0()
                    .bg(p.console_pan_marker)
            })
            .when(header_gain, |d| {
                d.border_0().rounded_full().when_else(
                    automation.is_some(),
                    |d| {
                        d.size_3()
                            .ml(unit(-6.))
                            .mt(unit(-6.))
                            .bg(p.panel)
                            .child(automation_icon())
                    },
                    |d| {
                        d.w_1()
                            .ml(unit(-2.))
                            .h(unit(5.))
                            .mt(unit(-2.5))
                            .bg(p.fader_cap)
                    },
                )
            })
            .when(!console_pan && !header_gain, |d| {
                d.child(
                    div()
                        .bg(if master_fader {
                            p.tool_selected_icon
                        } else if console_fader {
                            p.fader_grip
                        } else {
                            p.secondary
                        })
                        .when(vertical, |d| d.w_4().h(unit(1.)))
                        .when(!vertical, |d| d.w(unit(1.)).h_2()),
                )
            });
        let indicator = div()
            .absolute()
            .when(vertical, |d| {
                d.top(unit(END_INSET))
                    .bottom(unit(END_INSET))
                    .left_0()
                    .right_0()
            })
            .when(!vertical, |d| {
                d.left(unit(END_INSET))
                    .right(unit(END_INSET))
                    .top_0()
                    .bottom_0()
            })
            .child(rail)
            .when(!vertical && !console_pan, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(relative(0.5))
                        .mt(unit(-2.))
                        .h_1()
                        .left(relative(bar_start))
                        .right(relative(1. - bar_end))
                        .bg(p.secondary)
                        .when(header_gain, |d| {
                            d.mt(unit(-2.5)).h(unit(5.)).rounded_full().bg(p.fader_cap)
                        }),
                )
            })
            .when(pan, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(relative(0.5))
                        .mt(unit(-4.))
                        .w(unit(1.))
                        .h_2()
                        .left(relative(0.5))
                        .bg(p.outline),
                )
            })
            .child(thumb);
        let focus = control.focus.clone();
        if let Some(value) = automation {
            let help = self.automation_read_status(param, cx);
            let label = div()
                .id(control.slider_id.clone())
                .test_support()
                .role(Role::Label)
                .aria_label(control.name.clone())
                .aria_value(readout_text(param, value, true))
                .aria_description(help.clone())
                .track_focus(&focus)
                .size_full()
                .relative()
                .when(console_fader, |d| d.overflow_hidden())
                .tooltip(move |w, cx| Tooltip::new(help.clone()).build(w, cx))
                .child(indicator);
            return SliderFocus {
                focus,
                slider: label.into_any_element(),
            }
            .into_any_element();
        }
        let track = SliderTrack::new(state)
            .axis(axis)
            .disabled(true)
            .relative()
            .size_full()
            .when(console_fader, |d| d.overflow_hidden())
            .child(indicator.id("slider-bar").on_prepaint({
                let state = state.clone();
                move |bounds, _, cx| {
                    if state.read(cx).bounds() != bounds {
                        state.update(cx, |state, _| state.set_bounds(bounds));
                    }
                }
            }));
        let body = Slider::new(state)
            .axis(axis)
            .disabled(self.recording_busy())
            .track_focus(&control.focus)
            .accessibility_label(control.name.clone())
            .size_full()
            .child(track);
        let app = cx.weak_entity();
        let pointer = div()
            .id(control.slider_id.clone())
            .test_support()
            .size_full()
            .key_context("FoilAdjustment")
            .on_action(cx.listener(move |app, _: &OpenValue, w, cx| app.open_numeric(id, w, cx)))
            .capture_key_down(cx.listener(move |app, event: &KeyDownEvent, w, cx| {
                let keys = &event.keystroke;
                let mut m = keys.modifiers;
                m.shift = false;
                if m.modified() || app.reject_automation_input(param, w, cx) {
                    return;
                }
                if let Some(next) = app
                    .session
                    .value(param)
                    .and_then(|value| keyboard_value(param, value, &keys.key, keys.modifiers.shift))
                {
                    app.end_adjustment_drag(w, cx);
                    app.execute(Command::Set(param, next), w, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, e, w, cx| app.press_slider(id, axis, e, w, cx)),
            )
            .on_drag(SliderDrag(id), move |drag, _, w, cx| {
                let position = w.mouse_position();
                let fine = w.modifiers().shift;
                if let Some(app) = app.upgrade() {
                    app.update(cx, |app, cx| {
                        let fine = fine
                            || app
                                .adjustments
                                .pointer
                                .as_ref()
                                .is_some_and(|p| p.fine_at_press);
                        app.move_slider(id, position, fine, w, cx);
                    });
                }
                cx.new(|_| *drag)
            })
            .on_drag_move(
                cx.listener(move |app, e: &DragMoveEvent<SliderDrag>, w, cx| {
                    if e.drag(cx).0 == id {
                        app.move_slider(id, e.event.position, e.event.modifiers.shift, w, cx);
                    }
                }),
            )
            // Capture before Base's mouse-up forwards Release, so the final
            // pointer position and release belong to the same transaction.
            .capture_any_mouse_up(cx.listener(move |app, e: &MouseUpEvent, w, cx| {
                if e.button == MouseButton::Left {
                    app.release_slider(id, e, w, cx);
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |app, e, w, cx| app.release_slider(id, e, w, cx)),
            )
            .child(body);
        SliderFocus {
            focus: control.focus.clone(),
            slider: pointer.into_any_element(),
        }
        .into_any_element()
    }

    pub(crate) fn readout(
        &self,
        site: Site,
        param: Param,
        value: f32,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let id = ControlId(param, site);
        let control = self.adjustments.controls.get(&id)?;
        if self.reads_automation(param) {
            let help = self.automation_read_status(param, cx);
            let label = m::parameter(&control.name, &readout_text(param, value, true));
            let units = matches!(
                site,
                Site::Inspector | Site::Editor | Site::Slots | Site::Mastering | Site::Effect
            ) || site == Site::Strip && matches!(param, Param::Gain(_));
            return Some(
                Button::new(control.readout_id.clone())
                    .ghost()
                    .xsmall()
                    .compact()
                    .h_6()
                    .min_w_6()
                    .px_1()
                    .font_family(MONO)
                    .text_color(palette(cx).text)
                    .disabled(true)
                    .accessibility_label(label)
                    .tooltip(help)
                    .child(
                        row()
                            .gap(unit(2.))
                            .child(automation_icon())
                            .child(readout_text(param, value, units)),
                    ),
            );
        }
        let label = SharedString::from(m::edit(
            crate::messages::Locale::get(cx),
            &control.name,
            &readout_text(param, value, true),
        ));
        use foil_project::review::music::{ChannelProperty, ClipProperty, MusicChangeKey};
        let key = match param {
            Param::Gain(track)
            | Param::Pan(track)
            | Param::Send(track, _)
            | Param::SendPan(track, _) => {
                MusicChangeKey::Channel(track, ChannelProperty::Value(param))
            }
            Param::Plugin { .. } => MusicChangeKey::Channel(
                self.session.automation_channel(param)?,
                ChannelProperty::Automation(param),
            ),
            Param::Effect { device, .. } => MusicChangeKey::Channel(
                self.session
                    .channels()
                    .iter()
                    .chain(self.session.mastering())
                    .find(|channel| channel.inserts().contains(&DeviceId::Plugin(device)))?
                    .id(),
                ChannelProperty::Value(param),
            ),
            Param::ClipGain(clip) | Param::Velocity(clip) => {
                MusicChangeKey::Clip(clip, ClipProperty::Value(param))
            }
            Param::MasteringTarget => {
                MusicChangeKey::Channel(ChannelId::Mastering, ChannelProperty::Value(param))
            }
        };
        let mark = self.comparison_parameter_mark(key, cx);
        let colors = palette(cx);
        Some(
            button(
                control.readout_id.clone(),
                mark.clone().unwrap_or_else(|| {
                    readout_text(
                        param,
                        value,
                        matches!(
                            site,
                            Site::Inspector
                                | Site::Editor
                                | Site::Slots
                                | Site::Mastering
                                | Site::Effect
                        ),
                    )
                }),
            )
            .when(mark.is_some(), |b| {
                b.border_1()
                    .border_dashed()
                    .border_color(colors.ink)
                    .text_color(colors.ink)
            })
            .when(site == Site::Strip, |b| b.xsmall())
            .font_family(MONO)
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |app, _, w, cx| app.open_numeric(id, w, cx))),
        )
    }

    fn automation_read_status(&self, param: Param, cx: &App) -> SharedString {
        let base = self
            .session
            .value(param)
            .expect("automation has a base value");
        m::reading_automation(Locale::get(cx), &readout_text(param, base, true)).into()
    }

    fn open_numeric(&mut self, control: ControlId, window: &mut Window, cx: &mut Context<Self>) {
        if self.reject_automation_input(control.0, window, cx)
            || self.version_pending()
            || self.version_dialog_open()
            || self.refuse_during_recording(cx)
        {
            return;
        }
        self.end_adjustment_drag(window, cx);
        let Some(value) = self.session.value(control.0) else {
            return;
        };
        self.begin_numeric(
            NumericTarget::Parameter(control),
            if control.0.is_silent_send(value) {
                "−∞".into()
            } else {
                value.to_string()
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_fade_numeric(
        &mut self,
        target: FadeTarget,
        value: Time,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_pending()
            || self.version_dialog_open()
            || self.refuse_during_recording(cx)
            || self.replacing()
            || self.adjustments.editing()
        {
            return;
        }
        self.end_adjustment_drag(window, cx);
        self.begin_numeric(
            NumericTarget::Fade(target, self.session.revision()),
            milliseconds(value).to_string(),
            window,
            cx,
        );
    }

    /// The point in effect at the cursor; a point's own instant belongs to it.
    fn cursor_tempo_point(&self) -> TempoPoint {
        let tempo = self.session.tempo();
        let time = self.cursor_time();
        let points = tempo.points();
        let after = points.partition_point(|point| {
            tempo
                .time_at_pulse(point.pulse())
                .is_ok_and(|start| start <= time)
        });
        points[after - 1]
    }

    /// The tempo point a numeric edit replaces: the pinned one while the editor is open.
    fn edited_tempo_point(&self) -> TempoPoint {
        self.adjustments
            .tempo_entry_pulse()
            .and_then(|pulse| self.tempo_point(pulse))
            .unwrap_or_else(|| self.cursor_tempo_point())
    }

    fn tempo_point(&self, pulse: u64) -> Option<TempoPoint> {
        let points = self.session.tempo().points();
        let index = points
            .binary_search_by_key(&pulse, |point| point.pulse())
            .ok()?;
        Some(points[index])
    }

    /// The bar a tempo edit starts in, when the song has more than one tempo point.
    fn edited_tempo_bar(&self, point: TempoPoint) -> Option<u64> {
        let tempo = self.session.tempo();
        (!tempo.is_constant()).then(|| tempo.position(point.pulse()).bar())
    }

    fn tempo_caption(&self, cx: &App) -> SharedString {
        match self.edited_tempo_bar(self.edited_tempo_point()) {
            Some(bar) => transport::tempo_bar_caption(Locale::get(cx), bar).into(),
            None => transport::TEMPO_CAPTION.text(cx).into(),
        }
    }

    /// The tempo control over its caption. Clicking the caption taps a tempo into the entry.
    pub(crate) fn tempo_column(&self, cx: &mut Context<Self>) -> AnyElement {
        let caption = footer_caption(self.tempo_caption(cx), palette(cx));
        let group = column()
            .items_center()
            .justify_center()
            .child(self.tempo_field(cx));
        if self.session.is_demo() {
            return group.child(caption).into_any_element();
        }
        let tapping = self
            .adjustments
            .entry
            .as_ref()
            .is_some_and(|entry| entry.taps.is_some());
        let label = transport::TAP_TEMPO.text(cx);
        group
            .id("tempo-group")
            .track_focus(&self.adjustments.tempo_scope)
            // Keyboard taps keep focus on the caption, outside the field's own context.
            .when(tapping, |group| {
                group.key_context("FoilAdjustmentEntry").on_action(
                    cx.listener(|app, _: &CancelValue, w, cx| app.cancel_numeric_action(w, cx)),
                )
            })
            .child(
                Button::new("tap-tempo")
                    .ghost()
                    .xsmall()
                    .h(unit(FOOTER_CAPTION_LINE))
                    .px_1()
                    .child(caption)
                    .accessibility_label(label)
                    .tooltip(label)
                    .on_click(cx.listener(|app, event: &ClickEvent, w, cx| {
                        app.tap_tempo(event.is_keyboard(), w, cx)
                    })),
            )
            .into_any_element()
    }

    /// One tap of the tempo. The entry stays pinned to the point of the first tap until it is
    /// applied or cancelled. A keyboard tap leaves focus where the next tap comes from.
    fn tap_tempo(&mut self, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if !self.adjustments.editing_tempo() {
            let caption = window.focused(cx);
            self.open_tempo(window, cx);
            if keyboard
                && self.adjustments.editing_tempo()
                && let Some(caption) = caption
            {
                caption.focus(window, cx);
            }
        }
        let Some(entry) = &mut self.adjustments.entry else {
            return;
        };
        if !matches!(entry.target, NumericTarget::Tempo { .. }) {
            return;
        }
        let rate = match &mut entry.taps {
            Some(taps) => taps.tap(now),
            None => {
                entry.taps = Some(Taps::new(now));
                None
            }
        };
        if let Some(rate) = rate {
            entry.invalid = false;
            let value = transport::tempo_value(rate.bpm());
            self.adjustments
                .input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn meter_focus(&self) -> &FocusHandle {
        &self.adjustments.meter_focus
    }

    pub(crate) fn edit_meter(&mut self, bar: u64, window: &mut Window, cx: &mut Context<Self>) {
        // The form returns focus to whatever holds it when it opens.
        self.adjustments.meter_focus.focus(window, cx);
        self.open_global_form(
            GlobalDialog::Signature {
                old: Some(bar),
                bar,
            },
            window,
            cx,
        );
    }

    fn open_tempo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_demo() || !self.global_allowed(cx) {
            return;
        }
        self.end_adjustment_drag(window, cx);
        let point = self.cursor_tempo_point();
        self.begin_numeric(
            NumericTarget::Tempo {
                pulse: point.pulse(),
            },
            transport::tempo_value(point.rate().bpm()),
            window,
            cx,
        );
    }

    fn confirm_tempo(&mut self, pulse: u64, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.adjustments.input.read(cx);
        if input.is_composing() {
            return;
        }
        let value = input.value();
        let point = self.tempo_point(pulse);
        // The field rounds finer rates, so an untouched value must not rewrite them.
        let untouched = point.is_some_and(|point| {
            value.as_ref() == transport::tempo_value(point.rate().bpm()).as_str()
        });
        if untouched {
            self.close_numeric(window, cx);
            cx.notify();
            return;
        }
        let Some(rate) = parse_tempo(&value) else {
            if let Some(entry) = &mut self.adjustments.entry
                && !entry.invalid
            {
                entry.invalid = true;
                cx.notify();
            }
            self.adjustments
                .input
                .update(cx, |input, cx| input.focus(window, cx));
            return;
        };
        self.close_numeric(window, cx);
        cx.notify();
        let Some(point) = point else {
            self.global_error(EditError::StaleTiming, cx);
            return;
        };
        if point.rate() == rate || !self.global_allowed(cx) {
            return;
        }
        let result = tempo_change(
            self.session.tempo(),
            Some(pulse),
            TempoPoint::new(pulse, rate, point.transition()),
            false,
        )
        .and_then(|change| self.commit_global(change, None, window, cx));
        if let Err(error) = result {
            self.global_error(error, cx);
        }
    }

    fn begin_numeric(
        &mut self,
        target: NumericTarget,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.time.clear_drop_preview();
        let handle = window.window_handle();
        if self.adjustments.input_window != handle {
            let (input, subscription) = Adjustments::numeric_field(window, cx);
            self.adjustments.input = input;
            self.adjustments._input_subscription = subscription;
            self.adjustments.input_window = handle;
        }
        self.adjustments.entry = Some(NumericEdit {
            window: handle,
            target,
            restore: match target {
                NumericTarget::Parameter(_) | NumericTarget::Fade(..) => window.focused(cx),
                NumericTarget::Tempo { .. } => Some(self.adjustments.tempo_focus.clone()),
            },
            invalid: false,
            fade_error: None,
            fade_impact: Vec::new(),
            taps: None,
        });
        self.adjustments.input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn close_numeric(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.adjustments.entry.take() else {
            return false;
        };
        let fallback = (entry.window == self.adjustments.main_window).then(|| self.focus.clone());
        if let Some(focus) = entry.restore.or(fallback) {
            focus_in(entry.window, focus, window, cx);
        }
        true
    }

    fn confirm_numeric(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(NumericTarget::Parameter(control)) =
            self.adjustments.entry.as_ref().map(|entry| entry.target)
            && self.reject_automation_input(control.0, window, cx)
        {
            return;
        }
        if let Some(pulse) = self.adjustments.tempo_entry_pulse() {
            self.confirm_tempo(pulse, window, cx);
            return;
        }
        let Some(entry) = &mut self.adjustments.entry else {
            return;
        };
        let input = self.adjustments.input.read(cx);
        if input.is_composing() {
            return;
        }
        let value = input.value();
        let command = match entry.target {
            NumericTarget::Parameter(control) => {
                parse_value(control.0, &value).map(|value| Command::Set(control.0, value))
            }
            NumericTarget::Tempo { .. } => unreachable!("tempo edits are confirmed separately"),
            NumericTarget::Fade(target, revision) => {
                match target.check(&self.session, revision, &value) {
                    Ok((command, _)) => Some(command),
                    Err(error) => {
                        entry.fade_error = Some(error);
                        None
                    }
                }
            }
        };
        let Some(command) = command else {
            if !entry.invalid {
                entry.invalid = true;
                cx.notify();
            }
            self.adjustments
                .input
                .update(cx, |input, cx| input.focus(window, cx));
            return;
        };
        let unchanged = match command {
            Command::Set(param, value) => self.session.value(param) == Some(value),
            Command::EditClips(_) => false,
            _ => unreachable!("numeric editors only set parameters and fades"),
        };
        self.close_numeric(window, cx);
        if unchanged {
            cx.notify();
        } else {
            self.execute(command, window, cx);
        }
    }

    pub(crate) fn cancel_adjustment(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let handled = self.close_numeric(window, cx) || self.end_adjustment_drag(window, cx);
        if handled {
            cx.notify();
        }
        handled
    }

    fn cancel_numeric_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adjustments.input.read(cx).is_composing() {
            window.dispatch_action(Box::new(InputEscape), cx);
        } else {
            self.cancel_adjustment(window, cx);
        }
        cx.stop_propagation();
    }

    pub(crate) fn tempo_field(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::{layout::FOOTER_TEMPO_WIDTH, theme::VALUE_SIZE};

        let tempo = self.session.tempo();
        // The label names the point an edit replaces; the field shows the cursor's tempo.
        let point = self.edited_tempo_point();
        let current = tempo.bpm_at(self.cursor_time());
        let display = transport::tempo_value(current);
        let colors = palette(cx);
        let width = unit(FOOTER_TEMPO_WIDTH);
        let tempo_value = |text: String, foreground| {
            row()
                .justify_center()
                .gap_1()
                .text_color(foreground)
                .child(StudioIcon::Tempo.icon().size(unit(16.)))
                .child(div().text_size(VALUE_SIZE).text_ellipsis().child(text))
        };
        if self.session.is_demo() {
            return div()
                .id("tempo")
                .test_support()
                .role(Role::Label)
                .aria_label(transport::TEMPO.text(cx))
                .aria_value(format!("{current} BPM"))
                .w(width)
                .text_center()
                .font(crate::theme::numeric_font())
                .text_size(VALUE_SIZE)
                .line_height(unit(crate::transport::FOOTER_VALUE_LINE))
                .child(tempo_value(display, colors.value))
                .into_any_element();
        }
        if let Some(entry) = self.adjustments.entry.as_ref()
            && matches!(entry.target, NumericTarget::Tempo { .. })
        {
            let error = transport::INVALID_TEMPO.text(cx);
            return div()
                .id("tempo-entry")
                .w(width)
                .key_context("FoilAdjustmentEntry")
                .on_action(
                    cx.listener(|app, _: &CancelValue, w, cx| app.cancel_numeric_action(w, cx)),
                )
                .child(
                    text_input(&self.adjustments.input, cx)
                        .id("tempo-input")
                        .accessibility_id("tempo-input")
                        .aria_label(transport::TEMPO.text(cx))
                        .xsmall()
                        .h_6()
                        .font_family(MONO)
                        .suffix(if entry.taps.is_some() && !entry.invalid {
                            let apply = transport::APPLY_TEMPO.text(cx);
                            Button::new("tempo-apply")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Check)
                                .accessibility_label(apply)
                                .tooltip(apply)
                                .on_click(cx.listener(|app, _, w, cx| app.confirm_numeric(w, cx)))
                                .into_any_element()
                        } else {
                            div()
                                .id("tempo-unit")
                                .font_family(MONO)
                                .text_xs()
                                .text_color(colors.secondary)
                                .when(entry.invalid, |d| {
                                    d.role(Role::Alert)
                                        .aria_label(error)
                                        .text_color(colors.danger)
                                        .tooltip(move |w, cx| Tooltip::new(error).build(w, cx))
                                })
                                .child(if entry.invalid { "BPM !" } else { "BPM" })
                                .into_any_element()
                        }),
                )
                .into_any_element();
        }
        let mark =
            self.comparison_parameter_mark(foil_project::review::music::MusicChangeKey::Tempo, cx);
        let mut label = transport::edit_tempo(
            Locale::get(cx),
            point.rate().bpm(),
            self.edited_tempo_bar(point),
        );
        if let Some(mark) = &mark {
            label.push_str(" · ");
            label.push_str(mark);
        }
        let label = SharedString::from(label);
        let marked = mark.is_some();
        Button::new("tempo")
            .ghost()
            .small()
            .h_6()
            .child(tempo_value(
                mark.unwrap_or(display),
                if marked { colors.ink } else { colors.value },
            ))
            .when(marked, |b| {
                b.outline().border_dashed().border_color(colors.ink)
            })
            .w(width)
            .track_focus(&self.adjustments.tempo_focus)
            .font(crate::theme::numeric_font())
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(|app, _, w, cx| app.open_tempo(w, cx)))
            .into_any_element()
    }

    pub(crate) fn numeric_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let entry = self
            .adjustments
            .entry
            .as_ref()
            .filter(|entry| entry.window == window.window_handle())?;
        let locale = Locale::get(cx);
        let (title, help) = match entry.target {
            NumericTarget::Parameter(control) => {
                let param = control.0;
                let (min, max) = param.bounds();
                (
                    self.adjustments.controls.get(&control)?.name.clone(),
                    if param.is_silent_send(min) {
                        m::allowed_send(locale, min, max, entry.invalid)
                    } else {
                        m::allowed(
                            locale,
                            min,
                            max,
                            suffix(param),
                            param.integral(),
                            entry.invalid,
                        )
                    },
                )
            }
            NumericTarget::Fade(target, _) => {
                let (_, maximum) = target.value(&self.session).ok()?;
                let help = if let Some(EditError::Invalid) = &entry.fade_error {
                    m::MS_INPUT.text(cx).to_owned()
                } else if let Some(error) = &entry.fade_error {
                    crate::messages::clip_edit::edit_error(locale, error)
                } else if entry.invalid {
                    m::MS_INPUT.text(cx).to_owned()
                } else if !entry.fade_impact.is_empty() {
                    let clips = entry
                        .fade_impact
                        .iter()
                        .filter_map(|&id| self.session.clip(id))
                        .map(|clip| clip.name())
                        .collect::<Vec<_>>()
                        .join(", ");
                    m::affected_fades(locale, &clips)
                } else {
                    m::fade_limit(locale, milliseconds(maximum))
                };
                (target.caption(&self.session, cx)?.into(), help)
            }
            NumericTarget::Tempo { .. } => return None,
        };
        let p = palette(cx);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.bg.opacity(0.72))
                .child(
                    column()
                        .w(unit(300.))
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(p.outline)
                        .bg(p.panel)
                        .key_context("FoilAdjustmentEntry")
                        .on_action(cx.listener(|app, _: &CancelValue, w, cx| {
                            app.cancel_numeric_action(w, cx)
                        }))
                        .focus_trap("adjustment-entry", &self.adjustments.trap)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.clone()),
                        )
                        .child(
                            text_input(&self.adjustments.input, cx)
                                .id("adjustment-input")
                                .accessibility_id("adjustment-input")
                                .aria_label(title),
                        )
                        .child(
                            div()
                                .id("adjustment-range")
                                .test_support()
                                .text_xs()
                                .font_family(MONO)
                                .text_color(if entry.invalid { p.text } else { p.secondary })
                                .when(entry.invalid, |d| {
                                    d.role(Role::Alert)
                                        .border_l_2()
                                        .border_color(p.danger)
                                        .pl_2()
                                })
                                .child(help),
                        )
                        .child(
                            row()
                                .justify_end()
                                .gap_2()
                                .child(button("adjustment-cancel", m::CANCEL.text(cx)).on_click(
                                    cx.listener(|app, _, w, cx| {
                                        app.cancel_adjustment(w, cx);
                                    }),
                                ))
                                .child(
                                    button("adjustment-confirm", m::CONFIRM.text(cx))
                                        .primary()
                                        .on_click(
                                            cx.listener(|app, _, w, cx| app.confirm_numeric(w, cx)),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn focus_in(owner: AnyWindowHandle, focus: FocusHandle, window: &mut Window, cx: &mut App) {
    if owner == window.window_handle() {
        focus.focus(window, cx);
    } else {
        cx.defer(move |cx| {
            // A window that has closed has no focus left to restore.
            owner
                .update(cx, |_, window, cx| focus.focus(window, cx))
                .ok();
        });
    }
}

fn automation_icon() -> impl IntoElement {
    StudioIcon::Automation.icon().size(unit(12.))
}

#[derive(IntoElement)]
struct SliderFocus {
    focus: FocusHandle,
    slider: AnyElement,
}

impl RenderOnce for SliderFocus {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let show_ring = self.focus.is_focused(window) && window.last_input_was_keyboard();
        div()
            .relative()
            .size_full()
            .child(self.slider)
            .when(show_ring, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_sm()
                        .border_2()
                        .border_color(palette(cx).accent),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ChannelId, ClipId, ControlId, Param, PointerDrag, Site, Taps, gain_at, keyboard_value,
        parse_value, ratio, readout_text,
    };
    use foil_project::session::effects::BuiltInEffect;
    use gpui_kit::{AppContext as _, Axis, Bounds, point, px, size};
    use std::time::{Duration, Instant};

    #[test]
    fn tempo_map_tap_is_the_median_of_the_latest_eight_intervals() {
        let mut now = Instant::now();
        let mut taps = Taps::new(now);
        let mut after = |millis| {
            now += Duration::from_millis(millis);
            taps.tap(now).map(|rate| rate.bpm())
        };
        // Eight slow intervals, then fast ones push them out one by one.
        for _ in 0..8 {
            assert_eq!(after(1_000), Some(60.));
        }
        for _ in 0..3 {
            assert_eq!(after(500), Some(60.));
        }
        // Four of each: the median is the mean of the middle two, 750 ms.
        assert_eq!(after(500), Some(80.));
        assert_eq!(after(500), Some(120.));
        // Exactly two seconds still counts; anything longer starts over.
        assert_eq!(after(2_000), Some(120.));
        assert_eq!(after(2_001), None);
        assert_eq!(after(400), Some(150.));
    }

    fn eq(address: u64) -> Param {
        Param::Effect {
            device: Default::default(),
            parameter: BuiltInEffect::Equalizer.parameter(address).unwrap(),
        }
    }

    #[test]
    fn effect_entry_reads_kilohertz_and_rounds_like_an_edit() {
        let (frequency, gain) = (eq(34), eq(35));
        for text in ["1.2k", "1.2 kHz", "1200", "1200 Hz", "1.2K"] {
            assert_eq!(parse_value(frequency, text), Some(1_200.), "{text}");
        }
        assert_eq!(parse_value(frequency, "1234.56"), Some(1_235.));
        assert_eq!(parse_value(frequency, "31k"), None);
        assert_eq!(parse_value(frequency, "k"), None);
        assert_eq!(parse_value(gain, "−3.04"), Some(-3.));
        assert_eq!(parse_value(gain, "1k"), None);
    }

    #[test]
    fn effect_entry_accepts_decimal_minima() {
        let compressor_attack = Param::Effect {
            device: Default::default(),
            parameter: BuiltInEffect::Compressor.parameter(2).unwrap(),
        };
        for (param, text, value) in [
            (eq(36), "0.025", 0.025),
            (eq(41), "0.1", 0.1),
            (compressor_attack, "0.05", 0.05),
        ] {
            assert_eq!(parse_value(param, text), Some(value), "{text}");
        }
        assert_eq!(parse_value(eq(36), "0.0249"), None);
        assert_eq!(parse_value(compressor_attack, "0.0499"), None);
    }

    #[test]
    fn effect_keys_step_by_ratio_on_logarithmic_settings() {
        let frequency = eq(34);
        let octave_up = (0..12).fold(1_000., |value, _| {
            keyboard_value(frequency, value, "right", false).unwrap()
        });
        assert!((octave_up - 2_000_f32).abs() <= 2., "{octave_up}");
        assert_eq!(keyboard_value(frequency, 1_000., "left", true), Some(985.7));
        assert_eq!(
            keyboard_value(frequency, 30_000., "up", false),
            Some(30_000.)
        );
        assert_eq!(keyboard_value(eq(35), 0., "up", false), Some(1.));
        assert_eq!(keyboard_value(eq(35), 0., "down", true), Some(-0.1));
    }

    #[gpui_kit::test]
    async fn an_effect_window_holds_controls_for_the_selected_band_only(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use foil_audio::{AudioEngine, AudioError};
        use foil_project::session::{Command, DeviceId, routing::RoutingOp};

        cx.update(crate::initialize).unwrap();
        let (retry, _) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) = crate::tests::open_mode(
            cx,
            1280.,
            800.,
            crate::SessionMode::ManualAudioRecovery {
                initial: AudioError::Plan("Test output disconnected"),
                retry: Box::new(retry),
            },
        )
        .await;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| {
                app.execute(Command::AddAudioTrack, window, cx);
                let channel = app.selected;
                app.routing_edit(
                    RoutingOp::Insert {
                        channel,
                        index: 0,
                        unit: BuiltInEffect::Equalizer.unit(),
                    },
                    window,
                    cx,
                );
                let device = app.session.channel(channel).unwrap().inserts()[0];
                let DeviceId::Plugin(uuid) = device else {
                    panic!("a built-in effect is a plug-in device");
                };
                let addresses = |app: &crate::arrange::FoilApp| {
                    app.adjustments
                        .controls
                        .keys()
                        .filter_map(|id| match id {
                            ControlId(Param::Effect { device, parameter }, Site::Effect)
                                if *device == uuid =>
                            {
                                Some(parameter.address())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                let expected = |band| {
                    BuiltInEffect::Equalizer
                        .parameters()
                        .filter(|p| p.spec().automatable && p.band().is_none_or(|b| b == band))
                        .map(|p| p.address())
                        .collect::<Vec<_>>()
                };
                app.ensure_effect_controls(device, Some(0), window, cx);
                assert_eq!(addresses(app), expected(0));
                app.ensure_effect_controls(device, Some(1), window, cx);
                assert_eq!(addresses(app), expected(1));
                // A project edit made elsewhere keeps them.
                app.execute(Command::AddAudioTrack, window, cx);
                assert_eq!(addresses(app), expected(1));
                app.ensure_effect_controls(device, None, window, cx);
                assert_eq!(addresses(app), [0]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn composing_korean_does_not_dismiss_or_start_transport(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            AppContext, ElementInputHandler,
            test::{TestInput, TestWindowExt},
        };
        cx.update(crate::initialize).unwrap();
        let (handle, view) = crate::tests::open(cx, 1280., 800.).await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("readout-strip-vocal-gain", cx);
            let input = view.read(cx).adjustments.input.clone();
            let bounds = window.find("adjustment-input").bounds();
            let compose = |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
                let mut ime =
                    TestInput::new(ElementInputHandler::new(bounds, input.clone()), window);
                ime.compose_text(None, "한", Some(1..1), cx);
                assert!(input.read(cx).is_composing());
            };
            compose(window, cx);
            window.press("space", cx);
            assert!(!view.read(cx).transport.playing);
            compose(window, cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("adjustment-input").visible());
            assert!(!view.read(cx).adjustments.input.read(cx).is_composing());
            window.press("escape", cx);
            assert!(window.try_find("adjustment-input").is_none());
            assert!(!view.read(cx).session.dirty());
        })
        .unwrap();
    }

    #[test]
    fn gain_ticks_and_intermediate_positions_share_one_scale() {
        for (db, fraction) in [
            (-48., 0.),
            (-24., 0.18),
            (-12., 0.38),
            (-6., 0.58),
            (0., 0.78),
            (6., 1.),
        ] {
            assert!((ratio(db) - fraction).abs() < 0.0001);
            assert!((gain_at(fraction) - db).abs() < 0.0001);
        }
        assert!((ratio(-3.) - 0.68).abs() < 0.0001);
        assert!((gain_at(0.89) - 3.).abs() < 0.0001);
        assert_eq!(ratio(f32::NEG_INFINITY), 0.);
    }

    #[test]
    fn automation_pan_readout_rounds_before_choosing_direction() {
        let pan = Param::Pan(ChannelId::Track(0));
        for (value, expected) in [(-0.5, "L1"), (-0.49, "C"), (0.49, "C"), (0.5, "R1")] {
            assert_eq!(readout_text(pan, value, false), expected);
        }
    }

    #[test]
    fn numeric_entry_does_not_coerce_invalid_or_out_of_range_text() {
        let gain = Param::Gain(ChannelId::Vocal);
        for invalid in [
            "",
            "word",
            "NaN",
            "inf",
            "-inf",
            "7",
            "-48.1",
            "6.00000001",
            "−-3",
        ] {
            assert_eq!(parse_value(gain, invalid), None, "{invalid}");
        }
        assert_eq!(parse_value(gain, " −2.45 "), Some(-2.45));
        assert_eq!(
            parse_value(Param::Send(ChannelId::Vocal, ChannelId::Reverb), "0.1"),
            None
        );
        let velocity = Param::Velocity(ClipId::Piano);
        assert_eq!(parse_value(velocity, "50.5"), None);
        assert_eq!(parse_value(velocity, "200"), Some(200.));
    }

    #[test]
    fn keyboard_steps_preserve_bounds_and_parameter_units() {
        let send = Param::Send(ChannelId::Vocal, ChannelId::Reverb);
        assert_eq!(keyboard_value(send, -12., "right", false), Some(-11.));
        assert_eq!(keyboard_value(send, -12., "left", true), Some(-12.1));
        assert_eq!(keyboard_value(send, -0.1, "right", false), Some(0.));
        assert_eq!(keyboard_value(send, -12., "home", false), Some(-48.));
        assert_eq!(keyboard_value(send, -12., "end", false), Some(0.));
        let pan = Param::Pan(ChannelId::Vocal);
        assert_eq!(keyboard_value(pan, 0., "right", true), Some(1.));
    }

    #[test]
    fn fine_drag_scales_motion_from_the_thumb_without_jumping_when_released() {
        let mut drag = PointerDrag {
            control: ControlId(Param::Gain(ChannelId::Vocal), Site::Strip),
            axis: Axis::Vertical,
            last: point(px(12.), px(52.)),
            position: px(50.),
            fine_at_press: true,
            moved: false,
        };
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(24.), px(100.)));
        assert_eq!(
            drag.move_to(point(px(12.), px(32.)), true, bounds).y,
            px(48.)
        );
        assert_eq!(
            drag.move_to(point(px(12.), px(30.)), false, bounds).y,
            px(46.)
        );
        assert_eq!(
            drag.move_to(point(px(12.), px(-50.)), false, bounds).y,
            px(0.)
        );
        assert_eq!(
            drag.move_to(point(px(12.), px(-45.)), false, bounds).y,
            px(0.)
        );
    }
}
