//! Shared automation snapshots and external plug-in worker events.

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{
        AtomicU64,
        Ordering::{Acquire, Release},
    },
};

use foil_project::session::{DeviceId, automation::Envelope};

use super::TransportClock;
use crate::{
    plugin::{MAX_PARAMETER_EVENTS, ParameterEvent, UnitInfo},
    recording::BeatGrid,
};

/// How often a continuous curve sends its value: every 1.3 ms at 48 kHz.
const STEP: u64 = 64;
/// How many values one curve may send in a block, so that every curve of a plug-in fits.
const MAX_CURVE_EVENTS: usize =
    MAX_PARAMETER_EVENTS / foil_project::session::automation::MAX_DEVICE_CURVES;

/// The enabled curves of one plug-in, in address order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DeviceCurves {
    pub device: DeviceId,
    pub curves: Vec<(u64, Envelope)>,
}

/// The curves that every graph of an arrangement plays, those still being prepared included.
#[derive(Default)]
pub(crate) struct CurveTable {
    revision: AtomicU64,
    curves: Mutex<Snapshots>,
}

#[derive(Default)]
struct Snapshots {
    current: Arc<[DeviceCurves]>,
    // Retain every published snapshot so replacing it on the callback never frees it.
    // Only the publishing thread reclaims snapshots after the last reader has gone.
    issued: Vec<Arc<[DeviceCurves]>>,
}

impl CurveTable {
    pub fn new(curves: &[DeviceCurves]) -> Arc<Self> {
        let table = Self::default();
        table.publish(curves);
        Arc::new(table)
    }

    pub fn publish(&self, curves: &[DeviceCurves]) {
        let mut stored = self.curves.lock().unwrap_or_else(PoisonError::into_inner);
        if *stored.current != *curves {
            let previous = std::mem::replace(&mut stored.current, curves.into());
            stored.issued.push(previous);
            self.revision.fetch_add(1, Release);
        }
        stored
            .issued
            .retain(|snapshot| Arc::strong_count(snapshot) > 1);
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Acquire)
    }

    pub(super) fn read(&self) -> (u64, Arc<[DeviceCurves]>) {
        let curves = self.curves.lock().unwrap_or_else(PoisonError::into_inner);
        (self.revision(), Arc::clone(&curves.current))
    }

    pub(super) fn try_read(&self) -> Option<(u64, Arc<[DeviceCurves]>)> {
        let curves = self.curves.try_lock().ok()?;
        Some((self.revision(), Arc::clone(&curves.current)))
    }

    /// The parameters that move, for each of `devices`.
    pub fn addresses(&self, devices: &[DeviceId]) -> Vec<Arc<[u64]>> {
        let curves = self.read().1;
        let addresses = |device: &DeviceId| {
            curves
                .iter()
                .find(|entry| entry.device == *device)
                .map_or_else(Arc::default, |entry| {
                    entry.curves.iter().map(|(address, _)| *address).collect()
                })
        };
        devices.iter().map(addresses).collect()
    }
}

/// Where the material in a unit comes from, `consumed` frames after playback began at `anchor`
/// and with `latency` frames of plug-in delay ahead of it.
pub(crate) fn compensated(
    anchor: u64,
    consumed: u64,
    latency: u64,
    cycle: Option<[u64; 2]>,
) -> u64 {
    let position = anchor + consumed.saturating_sub(latency);
    match cycle {
        Some([start, end]) if anchor < end && position >= end => {
            start + (position - start) % (end - start)
        }
        _ => position,
    }
}

struct Curve {
    address: u64,
    envelope: Envelope,
    /// What the plug-in was last sent, or nothing if it has to hear the next value.
    sent: Option<f64>,
    count: usize,
}

struct Unit {
    device: DeviceId,
    /// Frames of delay between the timeline and what this unit hears.
    latency: u64,
    curves: Vec<Curve>,
}

/// Turns the curves of one chain into the values for its next block.
pub(super) struct BlockCurves {
    table: Arc<CurveTable>,
    /// Rises when a host starts to accept other parameters or has lost the values it was sent.
    accepted: Arc<AtomicU64>,
    seen: Option<(u64, u64)>,
    units: Vec<Unit>,
    anchor: Option<Anchor>,
    events: Vec<ParameterEvent>,
}

struct Anchor {
    timeline: u64,
    consumed: u64,
    next: TransportClock,
}

impl BlockCurves {
    /// `upstream` includes all stages ahead of this run.
    pub fn new(
        table: Arc<CurveTable>,
        accepted: Arc<AtomicU64>,
        devices: &[DeviceId],
        infos: &[UnitInfo],
        upstream: usize,
        rate_hz: u32,
    ) -> Self {
        let mut latency = upstream as u64;
        let units = devices
            .iter()
            .zip(infos)
            .map(|(&device, info)| {
                let unit = Unit {
                    device,
                    latency,
                    curves: Vec::new(),
                };
                latency += (info.latency_seconds * f64::from(rate_hz)).round() as u64;
                unit
            })
            .collect();
        Self {
            table,
            accepted,
            seen: None,
            units,
            anchor: None,
            events: Vec::new(),
        }
    }

    /// Forgets the position, as after a seek. The next block sends every value again.
    pub fn reset(&mut self) {
        self.anchor = None;
    }

    fn refresh(&mut self) {
        let seen = (self.table.revision(), self.accepted.load(Acquire));
        if self.seen == Some(seen) {
            return;
        }
        let (revision, table) = self.table.read();
        self.seen = Some((revision, seen.1));
        for unit in &mut self.units {
            unit.curves.clear();
            let entry = table.iter().find(|entry| entry.device == unit.device);
            unit.curves
                .extend(entry.into_iter().flat_map(|entry| &entry.curves).map(
                    |(address, envelope)| Curve {
                        address: *address,
                        envelope: envelope.clone(),
                        sent: None,
                        count: 0,
                    },
                ));
        }
    }

    /// The values that change within the block that starts at `clock`, in time order. Nothing
    /// moves while the transport stands still.
    pub fn block(
        &mut self,
        clock: TransportClock,
        grid: &BeatGrid,
        frames: usize,
    ) -> std::vec::Drain<'_, ParameterEvent> {
        self.events.clear();
        self.refresh();
        if clock.moving && self.units.iter().any(|unit| !unit.curves.is_empty()) {
            let frames = frames as u64;
            let continues = self.anchor.as_ref().is_some_and(|anchor| {
                (anchor.next.timeline, anchor.next.cycle) == (clock.timeline, clock.cycle)
            });
            let (timeline, consumed) = match &self.anchor {
                Some(anchor) if continues => (anchor.timeline, anchor.consumed),
                _ => {
                    let curves = self.units.iter_mut().flat_map(|unit| &mut unit.curves);
                    curves.for_each(|curve| curve.sent = None);
                    (clock.timeline, 0)
                }
            };
            for (index, unit) in self.units.iter_mut().enumerate() {
                let playback = (timeline, consumed);
                unit.render(index, clock, grid, playback, frames, &mut self.events);
            }
            self.events
                .sort_unstable_by_key(|event| (event.offset, event.unit, event.address));
            self.anchor = Some(Anchor {
                timeline,
                consumed: consumed + frames,
                next: clock.advance(frames),
            });
        } else {
            self.anchor = None;
        }
        self.events.drain(..)
    }
}

impl Unit {
    fn render(
        &mut self,
        index: usize,
        clock: TransportClock,
        grid: &BeatGrid,
        (anchor, consumed): (u64, u64),
        frames: u64,
        events: &mut Vec<ParameterEvent>,
    ) {
        self.curves.iter_mut().for_each(|curve| curve.count = 0);
        let mut offset = 0;
        while offset < frames {
            let at = consumed + offset;
            let position = compensated(anchor, at, self.latency, clock.cycle);
            // The delay before the first material holds the value at which playback begins.
            let run = if at < self.latency {
                self.latency - at
            } else {
                match clock.cycle {
                    Some([_, end]) if anchor < end => end - position,
                    _ => u64::MAX,
                }
            }
            .min(frames - offset);
            let held = at < self.latency;
            let wrapped = matches!(clock.cycle, Some([start, _]) if position == start);
            for curve in &mut self.curves {
                let span = Span {
                    position,
                    frames: if held { 1 } else { run },
                    offset,
                    grid,
                };
                curve.render(index, span, wrapped, events);
            }
            offset += run;
        }
    }
}

/// Frames of a block that play one stretch of the timeline.
#[derive(Clone, Copy)]
struct Span<'a> {
    position: u64,
    frames: u64,
    offset: u64,
    grid: &'a BeatGrid,
}

impl Span<'_> {
    /// The frame on which `pulse` takes effect.
    fn position_of(self, pulse: u64) -> u64 {
        // A pulse past the representable song is never reached.
        self.grid.frame_at_pulse(pulse).unwrap_or(u64::MAX)
    }
}

impl Curve {
    fn render(
        &mut self,
        unit: usize,
        span: Span<'_>,
        wrapped: bool,
        events: &mut Vec<ParameterEvent>,
    ) {
        let end = span.position.saturating_add(span.frames);
        if self.sent.is_none() || wrapped {
            self.send(unit, span, span.position, events);
        }
        if self.envelope.stepped() {
            let points = self.envelope.points();
            let mut next = points.partition_point(|p| span.position_of(p.pulse()) < span.position);
            while let Some(position) = self
                .envelope
                .points()
                .get(next)
                .map(|point| span.position_of(point.pulse()))
                .filter(|&position| position < end)
            {
                self.send(unit, span, position, events);
                next += 1;
            }
        } else {
            // A grid on the timeline, not on the block, makes live playback and exports agree.
            let mut position = span.position.next_multiple_of(STEP);
            while position < end {
                self.send(unit, span, position, events);
                position += STEP;
            }
        }
    }

    fn send(
        &mut self,
        unit: usize,
        span: Span<'_>,
        position: u64,
        events: &mut Vec<ParameterEvent>,
    ) {
        if self.count == MAX_CURVE_EVENTS {
            // Too many to follow. The next block starts with the value it should have by then.
            self.sent = None;
            return;
        }
        let Some(parameter) = self.envelope.parameter() else {
            return;
        };
        let pulse = if self.envelope.stepped() {
            // The rounded frame of a point may lie just before its pulse.
            let points = self.envelope.points();
            let reached = points.partition_point(|p| span.position_of(p.pulse()) <= position);
            points[reached.saturating_sub(1)].pulse() as f64
        } else {
            span.grid.pulse_at_frame(position)
        };
        let value = parameter.plain(self.envelope.value_at(pulse));
        if self.sent == Some(value) {
            return;
        }
        self.sent = Some(value);
        self.count += 1;
        let offset = (span.offset + position - span.position) as u32;
        events.push(ParameterEvent::new(unit, offset, self.address, value));
    }
}

#[cfg(test)]
mod tests;
