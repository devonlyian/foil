use std::{collections::btree_map::Entry, ops::RangeInclusive};

use serde::{Deserialize, Serialize};

use super::*;

/// Bounds how many values one external plug-in can receive in an audio block. Built-in effects
/// are bounded by their typed parameters instead.
pub const MAX_DEVICE_CURVES: usize = 64;
pub const MAX_PARAMETER_TEXT_BYTES: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    Linear,
    Smooth,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutomationPoint {
    pulse: u64,
    value: f32,
    interpolation: Interpolation,
}

impl AutomationPoint {
    pub const fn new(pulse: u64, value: f32, interpolation: Interpolation) -> Self {
        Self {
            pulse,
            value,
            interpolation,
        }
    }

    pub const fn pulse(&self) -> u64 {
        self.pulse
    }

    pub const fn value(&self) -> f32 {
        self.value
    }

    pub const fn interpolation(&self) -> Interpolation {
        self.interpolation
    }

    fn validate(self, param: Param, tempo: &TempoMap) -> Result<(), EditError> {
        if !param.accepts(self.value) || tempo.time_at_pulse(self.pulse).is_err() {
            return Err(EditError::Invalid);
        }
        Ok(())
    }

    /// Evaluate the outgoing segment from this point to the next point.
    pub fn interpolate(self, next: Self, pulse: f64) -> f32 {
        if pulse <= self.pulse as f64 {
            return self.value;
        }
        if pulse >= next.pulse as f64 {
            return next.value;
        }
        let t =
            ((pulse - self.pulse as f64) / (next.pulse as f64 - self.pulse as f64)).clamp(0., 1.);
        let t = match self.interpolation {
            Interpolation::Linear => t,
            Interpolation::Smooth => t * t * (3. - 2. * t),
        };
        let from = f64::from(self.value);
        (from + (f64::from(next.value) - from) * t) as f32
    }
}

/// What a plug-in parameter is called and how its curve reads. Stored with the curve, so a song
/// shows and edits it without the plug-in.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginParameter {
    name: Arc<str>,
    unit: Arc<str>,
    minimum: f64,
    maximum: f64,
    stepped: bool,
    logarithmic: bool,
}

impl PluginParameter {
    pub fn new(
        name: impl Into<Arc<str>>,
        unit: impl Into<Arc<str>>,
        range: Range<f64>,
        stepped: bool,
    ) -> Result<Self, EditError> {
        let (name, unit) = (name.into(), unit.into());
        let Range {
            start: minimum,
            end: maximum,
        } = range;
        let width = maximum - minimum;
        if name.len().max(unit.len()) > MAX_PARAMETER_TEXT_BYTES
            || !versions::valid_name(&name)
            || unit.chars().any(char::is_control)
            || !width.is_finite()
            || width <= 0.
        {
            return Err(EditError::Invalid);
        }
        Ok(Self {
            name,
            unit,
            minimum,
            maximum,
            stepped,
            logarithmic: false,
        })
    }

    /// Spaces the curve by ratio, so equal steps multiply the value by equal amounts.
    pub fn logarithmic(self) -> Result<Self, EditError> {
        if self.minimum <= 0. || self.stepped {
            return Err(EditError::Invalid);
        }
        Ok(Self {
            logarithmic: true,
            ..self
        })
    }

    pub const fn is_logarithmic(&self) -> bool {
        self.logarithmic
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn unit(&self) -> &str {
        &self.unit
    }

    pub const fn minimum(&self) -> f64 {
        self.minimum
    }

    pub const fn maximum(&self) -> f64 {
        self.maximum
    }

    /// Whether the parameter only takes whole numbers. Its curve holds each point until the next.
    pub const fn stepped(&self) -> bool {
        self.stepped
    }

    /// The plug-in's own value for a point on the curve.
    pub fn plain(&self, value: f32) -> f64 {
        let value = f64::from(value);
        let value = if self.logarithmic {
            self.minimum * (self.maximum / self.minimum).powf(value)
        } else {
            self.minimum + (self.maximum - self.minimum) * value
        };
        let value = if self.stepped { value.round() } else { value };
        value.clamp(self.minimum, self.maximum)
    }

    pub fn normalized(&self, plain: f64) -> f32 {
        let value = if self.logarithmic {
            (plain.max(self.minimum) / self.minimum).ln() / (self.maximum / self.minimum).ln()
        } else {
            (plain - self.minimum) / (self.maximum - self.minimum)
        };
        (value as f32).clamp(0., 1.)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    enabled: bool,
    points: Arc<Vec<AutomationPoint>>,
    /// Set exactly when the curve moves a plug-in parameter.
    parameter: Option<Arc<PluginParameter>>,
}

impl Envelope {
    pub(super) fn from_points(
        param: Param,
        parameter: Option<Arc<PluginParameter>>,
        enabled: bool,
        points: Vec<AutomationPoint>,
        tempo: &TempoMap,
    ) -> Result<Self, EditError> {
        let supported = match param {
            Param::Gain(ChannelId::Track(_) | ChannelId::Group(_))
            | Param::Pan(ChannelId::Track(_) | ChannelId::Group(_)) => parameter.is_none(),
            Param::Plugin { .. } => parameter.is_some(),
            _ => false,
        };
        if !supported {
            return Err(EditError::Invalid);
        }
        let last = points.last().ok_or(EditError::Invalid)?;
        last.validate(param, tempo)?;
        // A strictly increasing curve fits in time if its last pulse does.
        if points
            .windows(2)
            .any(|pair| pair[0].pulse >= pair[1].pulse || !param.accepts(pair[0].value))
        {
            return Err(EditError::Invalid);
        }
        Ok(Self {
            enabled,
            points: Arc::new(points),
            parameter,
        })
    }

    pub const fn parameter(&self) -> Option<&Arc<PluginParameter>> {
        self.parameter.as_ref()
    }

    pub fn stepped(&self) -> bool {
        self.parameter
            .as_ref()
            .is_some_and(|parameter| parameter.stepped)
    }

    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn points(&self) -> &[AutomationPoint] {
        &self.points
    }

    fn left_at(&self, pulse: f64) -> usize {
        self.points
            .partition_point(|point| point.pulse as f64 <= pulse)
            .saturating_sub(1)
    }

    /// Evaluate the curve whether or not automation read is enabled.
    pub fn value_at(&self, pulse: f64) -> f32 {
        self.value_from(self.left_at(pulse), pulse)
    }

    /// Evaluate with a segment hint. Stale hints fall back to a binary search.
    pub fn value_from(&self, left: usize, pulse: f64) -> f32 {
        let points = self.points();
        let left = if left < points.len()
            && (left == 0 || pulse >= points[left].pulse as f64)
            && !points
                .get(left + 1)
                .is_some_and(|next| next.pulse as f64 <= pulse)
        {
            left
        } else {
            self.left_at(pulse)
        };
        let point = points[left];
        match points.get(left + 1) {
            Some(&next) if !self.stepped() => point.interpolate(next, pulse),
            _ => point.value,
        }
    }
}

/// What a parameter plays: an enabled curve, or its base value.
#[derive(Clone, Copy)]
pub(super) struct Curve<'a> {
    pub(super) points: &'a [AutomationPoint],
    pub(super) base: f32,
    pub(super) stepped: bool,
}

impl Curve<'_> {
    /// The value and outgoing shape at `pulse`, if splitting there leaves both sides unchanged.
    fn cut(self, pulse: u64) -> Option<AutomationPoint> {
        let flat = |value| Some(AutomationPoint::new(pulse, value, Interpolation::Linear));
        let after = self.points.partition_point(|point| point.pulse <= pulse);
        let Some(left) = after.checked_sub(1).map(|ix| self.points[ix]) else {
            return flat(self.points.first().map_or(self.base, |point| point.value));
        };
        if left.pulse == pulse {
            return Some(left);
        }
        match self.points.get(after) {
            None => flat(left.value),
            Some(_) if self.stepped => flat(left.value),
            Some(right) if left.value == right.value => flat(left.value),
            Some(right) if left.interpolation == Interpolation::Linear => {
                flat(left.interpolate(*right, pulse as f64))
            }
            Some(_) => None,
        }
    }
}

/// Plays `source` over `from` at `at` in `target`. The value steps within one pulse of each
/// boundary, and the target keeps its curve everywhere else. Fails if a boundary would cut
/// through a shape that no point can reproduce.
pub(super) fn splice(
    param: Param,
    parameter: Option<Arc<PluginParameter>>,
    target: Curve<'_>,
    source: Curve<'_>,
    from: Range<u64>,
    at: u64,
    tempo: &TempoMap,
) -> Result<Envelope, EditError> {
    let cut = |curve: Curve<'_>, pulse| curve.cut(pulse).ok_or(EditError::Invalid);
    let last = from
        .end
        .checked_sub(1)
        .filter(|&last| last >= from.start)
        .ok_or(EditError::Invalid)?;
    let end = at
        .checked_add(from.end - from.start)
        .ok_or(EditError::Invalid)?;
    let mut points = Vec::with_capacity(target.points.len() + source.points.len() + 4);
    if let Some(before) = at.checked_sub(1) {
        points.extend(target.points.iter().filter(|point| point.pulse < before));
        points.push(cut(target, before)?);
    }
    let mut inside = vec![cut(source, from.start)?];
    inside.extend(
        source
            .points
            .iter()
            .filter(|point| from.start < point.pulse && point.pulse < last),
    );
    if last > from.start {
        inside.push(cut(source, last)?);
    }
    points.extend(inside.into_iter().map(|point| AutomationPoint {
        pulse: point.pulse - from.start + at,
        ..point
    }));
    points.push(cut(target, end)?);
    points.extend(target.points.iter().filter(|point| point.pulse > end));
    Envelope::from_points(param, parameter, true, points, tempo)
}

#[derive(Debug, Clone, Copy)]
pub enum AutomationOp {
    Insert(AutomationPoint),
    Replace { pulse: u64, point: AutomationPoint },
    Remove { pulse: u64 },
    SetEnabled(bool),
}

#[derive(Debug, Clone)]
pub struct AutomationEdit {
    origin: u64,
    base_revision: u64,
    param: Param,
    parameter: Option<Arc<PluginParameter>>,
    op: AutomationOp,
}

impl AutomationEdit {
    pub fn new(session: &Session, param: Param, op: AutomationOp) -> Self {
        Self {
            origin: session.origin,
            base_revision: session.revision,
            param,
            parameter: None,
            op,
        }
    }

    /// An edit that can also start a plug-in parameter's curve. A curve that already exists keeps
    /// the description it was drawn with.
    pub fn plugin(
        session: &Session,
        param: Param,
        parameter: Arc<PluginParameter>,
        op: AutomationOp,
    ) -> Self {
        Self {
            parameter: Some(parameter),
            ..Self::new(session, param, op)
        }
    }

    pub const fn param(&self) -> Param {
        self.param
    }

    pub const fn op(&self) -> AutomationOp {
        self.op
    }
}

#[derive(Debug, Clone)]
pub struct AutomationDelta {
    param: Param,
    parameter: Option<Arc<PluginParameter>>,
    before: Option<AutomationPoint>,
    after: Option<AutomationPoint>,
    enabled_before: bool,
    enabled_after: bool,
}

impl AutomationDelta {
    pub const fn param(&self) -> Param {
        self.param
    }

    pub const fn parameter(&self) -> Option<&Arc<PluginParameter>> {
        self.parameter.as_ref()
    }
}

/// The track whose lane shows a parameter's curve. FX returns and Master have none.
pub(super) fn automation_channel(channels: &[Channel], param: Param) -> Option<ChannelId> {
    let track = match param {
        Param::Gain(id) | Param::Pan(id) => channels.iter().find(|channel| channel.id == id),
        Param::Plugin { device, .. } => {
            let device = DeviceId::Plugin(device);
            channels.iter().find(|channel| {
                channel.instrument_device() == Some(device) || channel.inserts.contains(&device)
            })
        }
        _ => None,
    }?;
    matches!(track.id, ChannelId::Track(_) | ChannelId::Group(_)).then_some(track.id)
}

impl Mix {
    fn device_range(device: Uuid) -> RangeInclusive<Param> {
        let param = |address| Param::Plugin { device, address };
        param(0)..=param(u64::MAX)
    }

    /// The curves that move one plug-in's parameters, in address order.
    pub(super) fn device_curves(&self, device: Uuid) -> impl Iterator<Item = (u64, &Envelope)> {
        self.envelopes
            .range(Self::device_range(device))
            .map(|(param, envelope)| {
                let Param::Plugin { address, .. } = *param else {
                    unreachable!("plug-in parameter range");
                };
                (address, envelope)
            })
    }

    pub(super) fn take_device_curves(&mut self, device: Uuid) -> Vec<(u64, Envelope)> {
        let curves: Vec<_> = self
            .device_curves(device)
            .map(|(address, envelope)| (address, envelope.clone()))
            .collect();
        for &(address, _) in &curves {
            self.envelopes.remove(&Param::Plugin { device, address });
        }
        curves
    }
}

impl Session {
    /// The track whose lane edits this parameter, or `None` if it cannot be automated.
    pub fn automation_channel(&self, param: Param) -> Option<ChannelId> {
        automation_channel(&self.channels, param)
    }

    /// The curves that move one plug-in's parameters, in address order.
    pub fn device_curves(&self, device: Uuid) -> impl Iterator<Item = (u64, &Envelope)> {
        self.mix.device_curves(device)
    }

    pub fn envelope(&self, param: Param) -> Option<&Envelope> {
        self.mix.envelopes.get(&param.curve())
    }

    pub fn effective_value(&self, param: Param, beat: f64) -> Option<f32> {
        let Some(envelope) = self.envelope(param).filter(|curve| curve.enabled()) else {
            return self.value(param);
        };
        let value = envelope.value_at(beat * MIDI_PPQ as f64);
        Some(match (param, envelope.parameter()) {
            (Param::Effect { .. }, Some(parameter)) => parameter.plain(value) as f32,
            _ => value,
        })
    }

    pub fn check_automation(&self, edit: &AutomationEdit) -> Result<(), EditError> {
        self.prepare_automation(edit).map(|_| ())
    }

    pub(super) fn prepare_automation(
        &self,
        edit: &AutomationEdit,
    ) -> Result<Option<AutomationDelta>, EditError> {
        if self.origin != edit.origin || self.revision != edit.base_revision {
            return Err(EditError::StaleAutomation);
        }
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let param = edit.param;
        self.automation_channel(param).ok_or(EditError::Invalid)?;
        let envelope = self.envelope(param);
        let parameter = match param {
            Param::Plugin { device, address } => {
                let parameter = envelope
                    .map_or(edit.parameter.as_ref(), Envelope::parameter)
                    .ok_or(EditError::Invalid)?;
                // A built-in effect says what its parameters are, so a new curve must match.
                if let Some(effect) = self
                    .mix
                    .units
                    .get(&device)
                    .and_then(|unit| unit.key().built_in())
                {
                    let built_in = effect
                        .parameter(address)
                        .filter(|parameter| parameter.spec().automatable)
                        .ok_or(EditError::Invalid)?;
                    if envelope.is_none() && **parameter != built_in.description()? {
                        return Err(EditError::Invalid);
                    }
                } else if envelope.is_none()
                    && self.device_curves(device).count() >= MAX_DEVICE_CURVES
                {
                    return Err(EditError::AutomationLimit(MAX_DEVICE_CURVES));
                }
                Some(Arc::clone(parameter))
            }
            _ => None,
        };
        let enabled_before = envelope.is_some_and(Envelope::enabled);
        let points = envelope.map_or(&[][..], Envelope::points);
        let search = |pulse| points.binary_search_by_key(&pulse, AutomationPoint::pulse);
        let locate = |pulse| search(pulse).map_err(|_| EditError::Invalid);
        let (before, after, enabled_after) = match edit.op {
            AutomationOp::Insert(point) => {
                point.validate(param, &self.tempo)?;
                if search(point.pulse).is_ok() {
                    return Err(EditError::Invalid);
                }
                (None, Some(point), points.is_empty() || enabled_before)
            }
            AutomationOp::Replace { pulse, point } => {
                let index = locate(pulse)?;
                point.validate(param, &self.tempo)?;
                if (index > 0 && points[index - 1].pulse >= point.pulse)
                    || points
                        .get(index + 1)
                        .is_some_and(|next| next.pulse <= point.pulse)
                {
                    return Err(EditError::Invalid);
                }
                (Some(points[index]), Some(point), enabled_before)
            }
            AutomationOp::Remove { pulse } => {
                let index = locate(pulse)?;
                (
                    Some(points[index]),
                    None,
                    points.len() > 1 && enabled_before,
                )
            }
            AutomationOp::SetEnabled(enabled) => {
                if envelope.is_none() {
                    return Err(EditError::Invalid);
                }
                (None, None, enabled)
            }
        };
        Ok(
            (before != after || enabled_before != enabled_after).then_some(AutomationDelta {
                param,
                parameter,
                before,
                after,
                enabled_before,
                enabled_after,
            }),
        )
    }

    pub(super) fn write_automation(&mut self, delta: &AutomationDelta, forward: bool) {
        let (before, after, enabled) = if forward {
            (delta.before, delta.after, delta.enabled_after)
        } else {
            (delta.after, delta.before, delta.enabled_before)
        };
        let envelopes = &mut Arc::make_mut(&mut self.mix).envelopes;
        match envelopes.entry(delta.param) {
            Entry::Vacant(entry) => {
                entry.insert(Envelope {
                    enabled,
                    points: Arc::new(vec![after.expect("first automation point")]),
                    parameter: delta.parameter.clone(),
                });
            }
            Entry::Occupied(entry)
                if after.is_none() && before.is_some() && entry.get().points.len() == 1 =>
            {
                entry.remove();
            }
            Entry::Occupied(mut entry) => {
                let envelope = entry.get_mut();
                if before.is_some() || after.is_some() {
                    let points = Arc::make_mut(&mut envelope.points);
                    if let Some(point) = before {
                        let index = points
                            .binary_search_by_key(&point.pulse, AutomationPoint::pulse)
                            .expect("existing automation point");
                        points.remove(index);
                    }
                    if let Some(point) = after {
                        let index = points
                            .binary_search_by_key(&point.pulse, AutomationPoint::pulse)
                            .expect_err("unique automation pulse");
                        points.insert(index, point);
                    }
                }
                envelope.enabled = enabled;
            }
        }
        // A plug-in curve plays through the graph that is already running.
        if !matches!(delta.param, Param::Plugin { .. }) {
            self.structure_revision += 1;
        }
    }
}

#[cfg(test)]
mod tests;
