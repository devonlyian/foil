use foil_project::{
    session::{
        EditError, Session,
        timing::{Marker, MarkerBase, TimingChange},
    },
    time::{
        MeterChange, TICKS_PER_SECOND, TempoMap, TempoPoint, TempoRate, Time, TimeError, Transition,
    },
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        Disableable, Selectable,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        input::{Escape as InputEscape, InputEvent, InputState},
    },
};
use uuid::Uuid;

use super::Key;
use super::actions::DEFAULT_BEND;
use super::pointer::nearest_bar;
use super::*;
use crate::{
    adjustment::CancelValue,
    arrange::{FoilApp, button, row, text_input},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{Locale, Message, clip_edit::edit_error, globals as g},
    theme::{palette, unit},
};

/// The one modal entry of the global tracks. Nothing reaches the song before it is applied.
pub(crate) struct Form {
    window: AnyWindowHandle,
    /// Origin and revision of the song the entry was opened on.
    stamp: (u64, u64),
    fields: Fields,
    problem: Option<Problem>,
    restore: Option<FocusHandle>,
    trap: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// An input and the text it opened with. Unchanged text keeps the exact stored value.
struct Field {
    input: Entity<InputState>,
    initial: String,
}

impl Field {
    fn text(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    fn unchanged(&self, cx: &App) -> bool {
        *self.text(cx) == *self.initial
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Jump,
    Linear,
    Curve,
}

enum Fields {
    Tempo {
        old: Option<u64>,
        pulse: u64,
        position: Field,
        bpm: Field,
        bend: Field,
        end: Field,
        shape: Shape,
        initial_shape: Shape,
        from_previous: bool,
    },
    Signature {
        old: Option<u64>,
        bar: Field,
        numerator: Field,
        denominator: Field,
    },
    Marker {
        id: Uuid,
        old: bool,
        base: MarkerBase,
        at: u64,
        position: Field,
        name: Field,
    },
    Range {
        min: Field,
        max: Field,
    },
    BarFit {
        bar: Field,
        time: Field,
        anchor: bool,
    },
}

enum Problem {
    Bar,
    BarTime,
    Position,
    Tempo,
    Signature,
    Range,
    Edit(EditError),
}

enum Outcome {
    Timing(TimingChange, Option<Key>),
    Range(u16, u16),
}

impl Form {
    /// The marker name field, when this is a marker entry.
    #[cfg(test)]
    pub(crate) fn name_input(&self) -> Option<&Entity<InputState>> {
        match &self.fields {
            Fields::Marker { name, .. } => Some(&name.input),
            _ => None,
        }
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        let composing = |field: &Field| field.input.read(cx).is_composing();
        match &self.fields {
            Fields::Tempo {
                position,
                bpm,
                bend,
                end,
                ..
            } => [position, bpm, bend, end].into_iter().any(composing),
            Fields::Signature {
                bar,
                numerator,
                denominator,
                ..
            } => [bar, numerator, denominator].into_iter().any(composing),
            Fields::Marker { position, name, .. } => [position, name].into_iter().any(composing),
            Fields::Range { min, max } => [min, max].into_iter().any(composing),
            Fields::BarFit { bar, time, .. } => [bar, time].into_iter().any(composing),
        }
    }
}

#[cfg(test)]
impl GlobalTracks {
    pub(crate) fn name_input(&self) -> Option<&Entity<InputState>> {
        self.form.as_ref()?.name_input()
    }
}

/// `bar.beat.sixteenth.pulses`, counted in the beat of the meter at `pulse`.
pub(crate) fn position_text(map: &TempoMap, pulse: u64) -> String {
    let position = map.position(pulse);
    let step = map.meter_at(pulse).beat_pulses() / 4;
    let offset = u64::from(position.offset());
    format!(
        "{}.{}.{}.{}",
        position.bar(),
        position.beat(),
        offset / step + 1,
        offset % step,
    )
}

/// The reverse of [`position_text`]. Trailing parts may be left out.
pub(crate) fn parse_position(map: &TempoMap, text: &str) -> Option<u64> {
    let mut parts = [1, 1, 1, 0];
    let mut given = text.trim().split('.');
    for (part, text) in parts.iter_mut().zip(&mut given) {
        *part = text.parse::<u64>().ok()?;
    }
    if given.next().is_some() {
        return None;
    }
    let [bar, beat, sixteenth, rest] = parts;
    let step = map.meter_at(map.bar_start(bar).ok()?).beat_pulses() / 4;
    if !(1..=4).contains(&sixteenth) || rest >= step {
        return None;
    }
    let offset = u16::try_from((sixteenth - 1) * step + rest).ok()?;
    let pulse = map.pulse_for(bar, u8::try_from(beat).ok()?, offset).ok()?;
    map.time_at_pulse(pulse).ok()?;
    Some(pulse)
}

fn parse_seconds(text: &str) -> Option<u64> {
    let seconds = text.trim().parse::<f64>().ok()?;
    let ticks = (seconds * TICKS_PER_SECOND as f64).round();
    (seconds >= 0. && ticks < u64::MAX as f64).then_some(ticks as u64)
}

/// The bar a fit entry names. The first bar has no tempo point before it to adjust.
fn fit_bar(map: &TempoMap, text: &str) -> Option<(u64, u64)> {
    let bar = text.trim().parse::<u64>().ok().filter(|&bar| bar > 1)?;
    Some((bar, map.bar_start(bar).ok()?))
}

/// Seconds at which `bar` now starts, without trailing zeros.
fn bar_seconds(map: &TempoMap, pulse: u64) -> String {
    let Ok(time) = map.time_at_pulse(pulse) else {
        return String::new();
    };
    let mut text = format!("{:.6}", time.seconds());
    text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    text
}

fn bar_fit_outcome(map: &TempoMap, fields: &Fields, cx: &App) -> Result<Outcome, Problem> {
    let Fields::BarFit { bar, time, anchor } = fields else {
        unreachable!("bar fit entry")
    };
    let (bar, pulse) = fit_bar(map, &bar.text(cx)).ok_or(Problem::Bar)?;
    let to = if time.unchanged(cx) {
        map.time_at_pulse(pulse).map_err(|_| Problem::Bar)?
    } else {
        Time::from_ticks(parse_seconds(&time.text(cx)).ok_or(Problem::BarTime)?)
    };
    let map = map
        .scale_bar(bar, to, *anchor)
        .map_err(|error| match error {
            TimeError::MapLimit => Problem::Edit(EditError::InvalidTiming(error)),
            _ => Problem::BarTime,
        })?;
    Ok(Outcome::Timing(TimingChange::Map(map), None))
}

/// The new text of the bend field when `next` is chosen. A straight segment carries no bend,
/// so a curve offers one instead of saving a line; leaving the curve takes the offer back,
/// which keeps the stored values of an otherwise untouched entry.
fn shape_bend(next: Shape, text: &str, initial: &str) -> Option<String> {
    let offered = DEFAULT_BEND.to_string();
    if next == Shape::Curve {
        (text.trim().parse() == Ok(0_i8)).then_some(offered)
    } else {
        (initial == "0" && text == offered).then(|| initial.to_owned())
    }
}

/// Two decimals, or three when the third carries a value.
pub(crate) fn bpm_text(bpm: f64) -> String {
    let mut text = format!("{bpm:.3}");
    if text.ends_with('0') {
        text.pop();
    }
    text
}

pub(crate) fn parse_bpm(text: &str) -> Option<TempoRate> {
    let text = text.trim();
    if text
        .split_once('.')
        .is_some_and(|(_, decimals)| decimals.len() > 3)
    {
        return None;
    }
    TempoRate::from_bpm(text.parse().ok()?).ok()
}

/// Whether a point at `pulse` has a later one to ramp to.
fn has_next(map: &TempoMap, old: Option<u64>, pulse: u64) -> bool {
    map.points()
        .iter()
        .rev()
        .take_while(|point| point.pulse() > pulse)
        .any(|point| Some(point.pulse()) != old)
}

/// A moved point stays between its neighbors.
fn between_neighbors(map: &TempoMap, old: u64, pulse: u64) -> bool {
    let points = map.points();
    points
        .binary_search_by_key(&old, |point| point.pulse())
        .is_ok_and(|index| {
            index > 0
                && points[index - 1].pulse() < pulse
                && points
                    .get(index + 1)
                    .is_none_or(|next| pulse < next.pulse())
        })
}

pub(super) fn range_of(map: &TempoMap) -> (u16, u16) {
    let mut low = f64::MAX;
    let mut high = f64::MIN;
    for point in map.points() {
        let end = match point.transition() {
            Transition::Ramp { end, .. } => end,
            Transition::Section { end, .. } => Some(end),
            Transition::Hold => None,
        };
        for rate in [Some(point.rate()), end].into_iter().flatten() {
            low = low.min(rate.bpm());
            high = high.max(rate.bpm());
        }
    }
    let margin = ((high - low) * 0.1).max(5.);
    (
        (low - margin).floor().max(1.) as u16,
        (high + margin).ceil().min(f64::from(u16::MAX)) as u16,
    )
}

fn tempo_outcome(map: &TempoMap, fields: &Fields, cx: &App) -> Result<Outcome, Problem> {
    let Fields::Tempo {
        old,
        pulse: initial_pulse,
        position,
        bpm,
        bend,
        end,
        shape,
        initial_shape,
        from_previous,
    } = fields
    else {
        unreachable!("tempo entry")
    };
    let old = *old;
    let pulse = if position.unchanged(cx) {
        *initial_pulse
    } else {
        parse_position(map, &position.text(cx)).ok_or(Problem::Position)?
    };
    if old != Some(pulse)
        && (map
            .points()
            .binary_search_by_key(&pulse, |point| point.pulse())
            .is_ok()
            || old.is_some_and(|old| !between_neighbors(map, old, pulse)))
    {
        return Err(Problem::Position);
    }
    let original = old.and_then(|old| {
        let index = map
            .points()
            .binary_search_by_key(&old, |point| point.pulse())
            .ok()?;
        Some(map.points()[index])
    });
    let rate = match original {
        Some(point) if bpm.unchanged(cx) => point.rate(),
        None if pulse == *initial_pulse && bpm.unchanged(cx) => {
            TempoRate::from_bpm(map.bpm_at_pulse(pulse)).map_err(|_| Problem::Tempo)?
        }
        _ => parse_bpm(&bpm.text(cx)).ok_or(Problem::Tempo)?,
    };
    let transition = if !has_next(map, old, pulse) {
        Transition::Hold
    } else if let Some(point) = original
        && shape == initial_shape
        && bend.unchanged(cx)
        && end.unchanged(cx)
    {
        point.transition()
    } else if *shape == Shape::Jump {
        Transition::Hold
    } else {
        let text = end.text(cx);
        let end = if text.trim().is_empty() {
            None
        } else {
            Some(parse_bpm(&text).ok_or(Problem::Tempo)?)
        };
        let bend = if *shape == Shape::Linear {
            0
        } else {
            bend.text(cx)
                .trim()
                .parse::<i8>()
                .ok()
                .filter(|bend| (-100..=100).contains(bend))
                .ok_or(Problem::Tempo)?
        };
        Transition::Ramp { bend, end }
    };
    let change = tempo_change(
        map,
        old,
        TempoPoint::new(pulse, rate, transition),
        old.is_none() && *from_previous,
    )
    .map_err(Problem::Edit)?;
    Ok(Outcome::Timing(change, Some(Key::Tempo(pulse))))
}

fn signature_outcome(map: &TempoMap, fields: &Fields, cx: &App) -> Result<Outcome, Problem> {
    let Fields::Signature {
        old,
        bar,
        numerator,
        denominator,
    } = fields
    else {
        unreachable!("signature entry")
    };
    let at = bar
        .text(cx)
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&at| at > 0)
        .ok_or(Problem::Position)?;
    if *old != Some(at)
        && map
            .meters()
            .binary_search_by_key(&at, |meter| meter.bar())
            .is_ok()
    {
        return Err(Problem::Position);
    }
    let number = |field: &Field| {
        field
            .text(cx)
            .trim()
            .parse::<u8>()
            .map_err(|_| Problem::Signature)
    };
    let meter = MeterChange::new(at, number(numerator)?, number(denominator)?)
        .map_err(|_| Problem::Signature)?;
    let map = map.with_meter(*old, meter).map_err(|error| match error {
        TimeError::Overflow => Problem::Position,
        error => Problem::Edit(EditError::InvalidTiming(error)),
    })?;
    Ok(Outcome::Timing(
        TimingChange::Map(map),
        Some(Key::Signature(at)),
    ))
}

fn marker_outcome(session: &Session, fields: &Fields, cx: &App) -> Result<Outcome, Problem> {
    let Fields::Marker {
        id,
        old,
        base,
        at,
        position,
        name,
    } = fields
    else {
        unreachable!("marker entry")
    };
    let at = if position.unchanged(cx) {
        *at
    } else {
        let text = position.text(cx);
        match base {
            MarkerBase::Musical => parse_position(session.tempo(), &text),
            MarkerBase::Seconds => parse_seconds(&text),
        }
        .ok_or(Problem::Position)?
    };
    if session
        .markers()
        .items()
        .iter()
        .any(|marker| marker.at() == at && marker.id() != *id)
    {
        return Err(Problem::Position);
    }
    let marker = Marker::new(*id, (*name.text(cx)).into(), at).map_err(Problem::Edit)?;
    let change = marker_change(session, old.then_some(*id), marker).map_err(Problem::Edit)?;
    Ok(Outcome::Timing(change, Some(Key::Marker(*id))))
}

fn outcome(session: &Session, fields: &Fields, cx: &App) -> Result<Outcome, Problem> {
    match fields {
        Fields::Tempo { .. } => tempo_outcome(session.tempo(), fields, cx),
        Fields::Signature { .. } => signature_outcome(session.tempo(), fields, cx),
        Fields::Marker { .. } => marker_outcome(session, fields, cx),
        Fields::BarFit { .. } => bar_fit_outcome(session.tempo(), fields, cx),
        Fields::Range { min, max } => {
            let number = |field: &Field| field.text(cx).trim().parse::<u16>().ok();
            match (number(min), number(max)) {
                (Some(min), Some(max)) if min > 0 && min < max => Ok(Outcome::Range(min, max)),
                _ => Err(Problem::Range),
            }
        }
    }
}

impl FoilApp {
    /// Numerical bar fit, starting at the bar line nearest the cursor.
    pub(crate) fn open_bar_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let map = self.session.tempo();
        let bar = match map.pulse_at(self.cursor_time()) {
            Ok(pulse) => nearest_bar(map, pulse).max(2),
            Err(error) => return self.global_error(EditError::InvalidTiming(error), cx),
        };
        self.open_global_form(GlobalDialog::BarFit { bar }, window, cx);
    }

    /// An untouched target time follows the bar being entered.
    fn follow_fit_bar(
        &mut self,
        changed: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form {
            fields: Fields::BarFit { bar, time, .. },
            ..
        }) = &mut self.time.globals.form
        else {
            return;
        };
        if bar.input != *changed || !time.unchanged(cx) {
            return;
        }
        let map = self.session.tempo();
        let Some((_, pulse)) = fit_bar(map, &bar.text(cx)) else {
            return;
        };
        time.initial = bar_seconds(map, pulse);
        let text = time.initial.clone();
        time.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    pub(crate) fn open_global_form(
        &mut self,
        dialog: GlobalDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.global_allowed(cx) {
            return;
        }
        let mut subscriptions = Vec::new();
        let mut field = |initial: String, window: &mut Window, cx: &mut Context<Self>| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.clone()));
            subscriptions.push(cx.subscribe_in(&input, window, |app, input, event, w, cx| {
                match event {
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    } => app.apply_global_form(w, cx),
                    InputEvent::Change => {
                        if let Some(form) = &mut app.time.globals.form {
                            form.problem = None;
                        }
                        app.follow_fit_bar(input, w, cx);
                        // The tempo entry offers a transition only before another point.
                        cx.notify();
                    }
                    _ => {}
                }
            }));
            Field { input, initial }
        };
        let session = &self.session;
        let map = session.tempo();
        let (fields, focus) = match dialog {
            GlobalDialog::Tempo { old, pulse } => {
                let point = old.and_then(|old| {
                    let index = map
                        .points()
                        .binary_search_by_key(&old, |point| point.pulse())
                        .ok()?;
                    Some(map.points()[index])
                });
                let (shape, bend, end) = match point.map(TempoPoint::transition) {
                    None => (Shape::Linear, 0, None),
                    Some(Transition::Hold) => (Shape::Jump, 0, None),
                    Some(Transition::Ramp { bend: 0, end }) => (Shape::Linear, 0, end),
                    Some(Transition::Ramp { bend, end }) => (Shape::Curve, bend, end),
                    Some(Transition::Section { bend: 0, end, .. }) => (Shape::Linear, 0, Some(end)),
                    Some(Transition::Section { bend, end, .. }) => (Shape::Curve, bend, Some(end)),
                };
                let bpm = point.map_or_else(|| map.bpm_at_pulse(pulse), |point| point.rate().bpm());
                let position = field(position_text(map, pulse), window, cx);
                let bpm = field(bpm_text(bpm), window, cx);
                let focus = if old == Some(0) { &bpm } else { &position }.input.clone();
                let fields = Fields::Tempo {
                    old,
                    pulse,
                    position,
                    bpm,
                    bend: field(bend.to_string(), window, cx),
                    end: field(
                        end.map_or_else(String::new, |end| bpm_text(end.bpm())),
                        window,
                        cx,
                    ),
                    shape,
                    initial_shape: shape,
                    from_previous: old.is_none() && !has_next(map, None, pulse),
                };
                (fields, focus)
            }
            GlobalDialog::Signature { old, bar } => {
                let meter = map.meter_at(map.bar_start(bar).unwrap_or(u64::MAX));
                let bar = field(bar.to_string(), window, cx);
                let numerator = field(meter.numerator().to_string(), window, cx);
                let focus = if old == Some(1) { &numerator } else { &bar }.input.clone();
                let fields = Fields::Signature {
                    old,
                    bar,
                    numerator,
                    denominator: field(meter.denominator().to_string(), window, cx),
                };
                (fields, focus)
            }
            GlobalDialog::Marker { old, at } => {
                let track = session.markers();
                let base = track.base();
                let name = match old {
                    Some(old) => {
                        let Some(marker) = track.items().iter().find(|marker| marker.id() == old)
                        else {
                            return;
                        };
                        marker.name().to_owned()
                    }
                    None => next_marker_name(session).to_string(),
                };
                let text = match base {
                    MarkerBase::Musical => position_text(map, at),
                    MarkerBase::Seconds => format!("{:.3}", Time::from_ticks(at).seconds()),
                };
                let position = field(text, window, cx);
                let name = field(name, window, cx);
                let focus = name.input.clone();
                let fields = Fields::Marker {
                    id: old.unwrap_or_else(Uuid::new_v4),
                    old: old.is_some(),
                    base,
                    at,
                    position,
                    name,
                };
                (fields, focus)
            }
            GlobalDialog::Range => {
                let (min, max) = session.tempo_view();
                let min = field(min.to_string(), window, cx);
                let focus = min.input.clone();
                let fields = Fields::Range {
                    min,
                    max: field(max.to_string(), window, cx),
                };
                (fields, focus)
            }
            GlobalDialog::BarFit { bar } => {
                let Ok(pulse) = map.bar_start(bar) else {
                    return;
                };
                let time = field(bar_seconds(map, pulse), window, cx);
                let focus = time.input.clone();
                let fields = Fields::BarFit {
                    bar: field(bar.to_string(), window, cx),
                    time,
                    anchor: true,
                };
                (fields, focus)
            }
        };
        self.time.clear_drop_preview();
        self.time.globals.form = Some(Form {
            window: window.window_handle(),
            stamp: (session.origin(), session.revision()),
            fields,
            problem: None,
            restore: window.focused(cx),
            trap: cx.focus_handle(),
            _subscriptions: subscriptions,
        });
        focus.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn cancel_global_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(form) = self.time.globals.form.take() else {
            return false;
        };
        RequestFocus(form.restore).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn apply_global_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The song accepts no edit while an entry is open, so the entry is taken out first.
        let Some(mut form) = self.time.globals.form.take() else {
            return;
        };
        if form.composing(cx) {
            self.time.globals.form = Some(form);
            return;
        }
        let result = if !self.global_allowed(cx) {
            Err(Problem::Edit(EditError::Unavailable))
        } else if form.stamp != (self.session.origin(), self.session.revision()) {
            Err(Problem::Edit(EditError::StaleTiming))
        } else {
            outcome(&self.session, &form.fields, cx)
        };
        let result = result.and_then(|outcome| match outcome {
            Outcome::Timing(change, key) => {
                self.commit_global(change, key, window, cx)
                    .map_err(Problem::Edit)?;
                Ok(key.map(Key::lane))
            }
            Outcome::Range(min, max) => {
                self.apply_tempo_range(min, max, window, cx)
                    .map_err(Problem::Edit)?;
                Ok(None)
            }
        });
        match result {
            // A shown lane has taken focus with its new selection.
            Ok(lane) => {
                if lane.is_none_or(|lane| !self.time.globals.visible(lane)) {
                    RequestFocus(form.restore).restore(&self.focus, window, cx);
                }
            }
            Err(problem) => {
                form.problem = Some(problem);
                form.trap.focus(window, cx);
                self.time.globals.form = Some(form);
            }
        }
        cx.notify();
    }

    fn set_global_shape(&mut self, next: Shape, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Form {
            fields: Fields::Tempo { shape, bend, .. },
            problem,
            ..
        }) = &mut self.time.globals.form
        {
            if let Some(value) = shape_bend(next, &bend.text(cx), &bend.initial) {
                bend.input
                    .update(cx, |input, cx| input.set_value(value, window, cx));
            }
            *shape = next;
            *problem = None;
            cx.notify();
        }
    }

    fn fit_global_range(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (low, high) = range_of(self.session.tempo());
        if let Some(Form {
            fields: Fields::Range { min, max },
            problem,
            ..
        }) = &mut self.time.globals.form
        {
            for (field, value) in [(min, low), (max, high)] {
                field.input.update(cx, |input, cx| {
                    input.set_value(value.to_string(), window, cx)
                });
            }
            *problem = None;
            cx.notify();
        }
    }

    pub(crate) fn global_form_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let form = self
            .time
            .globals
            .form
            .as_ref()
            .filter(|form| form.window == window.window_handle())?;
        let p = palette(cx);
        let input_row =
            |id: &'static str, label: Message, field: &Field, disabled: bool, cx: &App| {
                let label = label.text(cx);
                row()
                    .gap_2()
                    .child(
                        div()
                            .w(unit(128.))
                            .flex_none()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(label),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            text_input(&field.input, cx)
                                .id(id)
                                .accessibility_id(id)
                                .aria_label(label)
                                .disabled(disabled),
                        ),
                    )
            };
        let title = match &form.fields {
            Fields::Tempo { old: Some(_), .. } => g::EDIT_TEMPO,
            Fields::Tempo { old: None, .. } => g::TEMPO,
            Fields::Signature { old: Some(_), .. } => g::EDIT_SIGNATURE,
            Fields::Signature { old: None, .. } => g::SIGNATURE,
            Fields::Marker { .. } => g::MARKERS,
            Fields::Range { .. } => g::TEMPO_RANGE,
            Fields::BarFit { .. } => g::FIT_BAR,
        };
        let card = import_card(p).w(unit(360.)).child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.text(cx)),
        );
        let card = match &form.fields {
            Fields::Tempo {
                old,
                pulse,
                position,
                bpm,
                bend,
                end,
                shape,
                from_previous,
                ..
            } => {
                let map = self.session.tempo();
                let at = parse_position(map, &position.text(cx)).unwrap_or(*pulse);
                let ramps = has_next(map, *old, at);
                let shown = if ramps { *shape } else { Shape::Jump };
                let checked = *from_previous;
                card.child(input_row(
                    "global-form-position",
                    g::POSITION,
                    position,
                    *old == Some(0),
                    cx,
                ))
                .child(input_row("global-form-bpm", g::BPM, bpm, false, cx))
                .child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .w(unit(128.))
                                .flex_none()
                                .text_xs()
                                .text_color(p.secondary)
                                .child(g::TRANSITION.text(cx)),
                        )
                        .children(
                            [
                                (Shape::Jump, "global-form-jump", g::JUMP),
                                (Shape::Linear, "global-form-linear", g::LINEAR),
                                (Shape::Curve, "global-form-curve", g::CURVE),
                            ]
                            .map(|(next, id, label)| {
                                button(id, label.text(cx))
                                    .selected(shown == next)
                                    .disabled(!ramps && next != Shape::Jump)
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.set_global_shape(next, window, cx)
                                    }))
                            }),
                        ),
                )
                .when(!ramps, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(g::LAST_HOLDS.text(cx)),
                    )
                })
                .when(shown == Shape::Curve, |d| {
                    d.child(input_row("global-form-bend", g::BEND, bend, false, cx))
                })
                .when(shown != Shape::Jump, |d| {
                    d.child(input_row("global-form-end-bpm", g::END_BPM, end, false, cx))
                })
                .when(old.is_none(), |d| {
                    d.child(
                        Checkbox::new("global-form-from-previous")
                            .checked(checked)
                            .label(g::FROM_PREVIOUS.text(cx))
                            .on_click(cx.listener(|app, checked: &bool, _, cx| {
                                if let Some(Form {
                                    fields: Fields::Tempo { from_previous, .. },
                                    ..
                                }) = &mut app.time.globals.form
                                {
                                    *from_previous = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                })
            }
            Fields::Signature {
                old,
                bar,
                numerator,
                denominator,
            } => card
                .child(input_row(
                    "global-form-bar",
                    g::POSITION,
                    bar,
                    *old == Some(1),
                    cx,
                ))
                .child(input_row(
                    "global-form-numerator",
                    g::NUMERATOR,
                    numerator,
                    false,
                    cx,
                ))
                .child(input_row(
                    "global-form-denominator",
                    g::DENOMINATOR,
                    denominator,
                    false,
                    cx,
                )),
            Fields::Marker {
                base,
                position,
                name,
                ..
            } => {
                let unit_label = match base {
                    MarkerBase::Musical => g::POSITION,
                    MarkerBase::Seconds => g::SECONDS,
                };
                card.child(input_row(
                    "global-form-name",
                    g::MARKER_NAME,
                    name,
                    false,
                    cx,
                ))
                .child(input_row(
                    "global-form-position",
                    unit_label,
                    position,
                    false,
                    cx,
                ))
            }
            Fields::Range { min, max } => card
                .child(input_row("global-form-min", g::MINIMUM, min, false, cx))
                .child(input_row("global-form-max", g::MAXIMUM, max, false, cx))
                .child(
                    row().child(
                        button("global-form-fit", g::FIT.text(cx))
                            .on_click(cx.listener(|app, _, w, cx| app.fit_global_range(w, cx))),
                    ),
                ),
            Fields::BarFit { bar, time, anchor } => card
                .child(input_row("global-form-bar", g::BAR, bar, false, cx))
                .child(input_row(
                    "global-form-time",
                    g::TARGET_TIME,
                    time,
                    false,
                    cx,
                ))
                .child(
                    Checkbox::new("global-form-anchor")
                        .checked(*anchor)
                        .label(g::ADD_ANCHOR.text(cx))
                        .on_click(cx.listener(|app, checked: &bool, _, cx| {
                            if let Some(Form {
                                fields: Fields::BarFit { anchor, .. },
                                problem,
                                ..
                            }) = &mut app.time.globals.form
                            {
                                *anchor = *checked;
                                *problem = None;
                                cx.notify();
                            }
                        })),
                )
                .when(self.bar_fit_reference_moves(), |d| {
                    d.child(
                        div()
                            .id("global-form-reference")
                            .test_support()
                            .text_xs()
                            .text_color(p.warn)
                            .role(Role::Label)
                            .aria_label(g::REFERENCE_FIXED.text(cx))
                            .child(g::REFERENCE_FIXED.text(cx)),
                    )
                }),
        };
        let error = form.problem.as_ref().map(|problem| match problem {
            Problem::Bar => g::INVALID_BAR.text(cx).to_string(),
            Problem::BarTime => g::INVALID_BAR_TIME.text(cx).to_string(),
            Problem::Position => g::INVALID_POSITION.text(cx).to_string(),
            Problem::Tempo => g::INVALID_TEMPO.text(cx).to_string(),
            Problem::Signature => g::INVALID_SIGNATURE.text(cx).to_string(),
            Problem::Range => g::INVALID_RANGE.text(cx).to_string(),
            Problem::Edit(error) => edit_error(Locale::get(cx), error),
        });
        let card = card
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .id("global-form-error")
                        .test_support()
                        .text_xs()
                        .text_color(p.danger)
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .child(error),
                )
            })
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("global-form-cancel", g::CANCEL.text(cx)).on_click(cx.listener(
                            |app, _, w, cx| {
                                app.cancel_global_form(w, cx);
                            },
                        )),
                    )
                    .child(
                        button("global-form-apply", g::APPLY.text(cx))
                            .primary()
                            .on_click(cx.listener(|app, _, w, cx| app.apply_global_form(w, cx))),
                    ),
            )
            .key_context("FoilAdjustmentEntry")
            .on_action(cx.listener(|app, _: &CancelValue, w, cx| {
                if app
                    .time
                    .globals
                    .form
                    .as_ref()
                    .is_some_and(|form| form.composing(cx))
                {
                    w.dispatch_action(Box::new(InputEscape), cx);
                } else {
                    app.cancel_global_form(w, cx);
                }
                cx.stop_propagation();
            }))
            .focus_trap("global-form-trap", &form.trap);
        Some(
            import_backdrop(p)
                .id("global-form")
                .test_support()
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Shape, shape_bend};

    #[test]
    fn tempo_map_review_choosing_a_curve_never_keeps_a_zero_bend() {
        assert_eq!(shape_bend(Shape::Curve, "0", "0").as_deref(), Some("50"));
        // A bend already entered stays.
        assert_eq!(shape_bend(Shape::Curve, "-30", "0"), None);
        // Leaving the curve restores an untouched entry, and only the offered value.
        assert_eq!(shape_bend(Shape::Linear, "50", "0").as_deref(), Some("0"));
        assert_eq!(shape_bend(Shape::Linear, "-30", "0"), None);
        assert_eq!(shape_bend(Shape::Jump, "50", "50"), None);
    }
}
