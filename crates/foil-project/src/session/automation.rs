use std::collections::btree_map::Entry;

use serde::{Deserialize, Serialize};

use super::*;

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

    fn validate(self, param: Param, tempo: TempoMap) -> Result<(), EditError> {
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

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    enabled: bool,
    points: Arc<Vec<AutomationPoint>>,
}

impl Envelope {
    pub(super) fn from_points(
        param: Param,
        enabled: bool,
        points: Vec<AutomationPoint>,
        tempo: TempoMap,
    ) -> Result<Self, EditError> {
        automation_track(param)?;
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
        })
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
            Some(&next) => point.interpolate(next, pulse),
            None => point.value,
        }
    }
}

/// What a parameter plays: an enabled curve, or its base value.
#[derive(Clone, Copy)]
pub(super) struct Curve<'a> {
    pub(super) points: &'a [AutomationPoint],
    pub(super) base: f32,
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
    target: Curve<'_>,
    source: Curve<'_>,
    from: Range<u64>,
    at: u64,
    tempo: TempoMap,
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
    Envelope::from_points(param, true, points, tempo)
}

#[derive(Debug, Clone, Copy)]
pub enum AutomationOp {
    Insert(AutomationPoint),
    Replace { pulse: u64, point: AutomationPoint },
    Remove { pulse: u64 },
    SetEnabled(bool),
}

#[derive(Debug, Clone, Copy)]
pub struct AutomationEdit {
    origin: u64,
    base_revision: u64,
    param: Param,
    op: AutomationOp,
}

impl AutomationEdit {
    pub fn new(session: &Session, param: Param, op: AutomationOp) -> Self {
        Self {
            origin: session.origin,
            base_revision: session.revision,
            param,
            op,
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
    before: Option<AutomationPoint>,
    after: Option<AutomationPoint>,
    enabled_before: bool,
    enabled_after: bool,
}

impl AutomationDelta {
    pub const fn param(&self) -> Param {
        self.param
    }
}

fn automation_track(param: Param) -> Result<ChannelId, EditError> {
    match param {
        Param::Gain(id @ ChannelId::Track(_)) | Param::Pan(id @ ChannelId::Track(_)) => Ok(id),
        _ => Err(EditError::Invalid),
    }
}

impl Session {
    pub fn envelope(&self, param: Param) -> Option<&Envelope> {
        self.mix.envelopes.get(&param)
    }

    pub fn effective_value(&self, param: Param, beat: f64) -> Option<f32> {
        if let Some(envelope) = self.envelope(param).filter(|curve| curve.enabled()) {
            Some(envelope.value_at(beat * MIDI_PPQ as f64))
        } else {
            self.value(param)
        }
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
        let id = automation_track(param)?;
        if self.channel(id).is_none() || self.value(param).is_none() {
            return Err(EditError::Invalid);
        }

        let envelope = self.envelope(param);
        let enabled_before = envelope.is_some_and(Envelope::enabled);
        let points = envelope.map_or(&[][..], Envelope::points);
        let search = |pulse| points.binary_search_by_key(&pulse, AutomationPoint::pulse);
        let locate = |pulse| search(pulse).map_err(|_| EditError::Invalid);
        let (before, after, enabled_after) = match edit.op {
            AutomationOp::Insert(point) => {
                point.validate(param, self.tempo)?;
                if search(point.pulse).is_ok() {
                    return Err(EditError::Invalid);
                }
                (None, Some(point), points.is_empty() || enabled_before)
            }
            AutomationOp::Replace { pulse, point } => {
                let index = locate(pulse)?;
                point.validate(param, self.tempo)?;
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
        self.structure_revision += 1;
    }
}

#[cfg(test)]
mod tests;
