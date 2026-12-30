use super::*;
use super::{Marker, Transition};
use crate::arrange::FoilApp;
use foil_project::{
    session::Session,
    time::{TICKS_PER_SECOND, Time},
};

actions!(
    foil_global,
    [
        AddMarker,
        AddNamedMarker,
        PreviousMarker,
        NextMarker,
        AddGlobalPoint,
        EditGlobalPoint,
        DeleteGlobalPoint,
        PreviousGlobalPoint,
        NextGlobalPoint,
        FirstGlobalPoint,
        LastGlobalPoint,
        NextGlobalLane,
        PreviousGlobalLane
    ]
);

const TIMELINE: &str = "FoilTimeline";
const LANE: &str = "FoilGlobalTrack";
/// Bend of a segment first turned into a curve.
const DEFAULT_BEND: i8 = 50;
/// The longest frame at a supported rate. The engine reports the cursor in whole frames.
const CURSOR_SLACK: u64 = TICKS_PER_SECOND / 8_000;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("y", AddMarker, Some(TIMELINE)),
        KeyBinding::new("shift-y", AddNamedMarker, Some(TIMELINE)),
        KeyBinding::new("shift-b", PreviousMarker, Some(TIMELINE)),
        KeyBinding::new("shift-n", NextMarker, Some(TIMELINE)),
        KeyBinding::new("y", NoAction, Some("Input")),
        KeyBinding::new("shift-y", NoAction, Some("Input")),
        KeyBinding::new("shift-b", NoAction, Some("Input")),
        KeyBinding::new("shift-n", NoAction, Some("Input")),
        KeyBinding::new("insert", AddGlobalPoint, Some(LANE)),
        KeyBinding::new("enter", EditGlobalPoint, Some(LANE)),
        KeyBinding::new("delete", DeleteGlobalPoint, Some(LANE)),
        KeyBinding::new("backspace", DeleteGlobalPoint, Some(LANE)),
        KeyBinding::new("left", PreviousGlobalPoint, Some(LANE)),
        KeyBinding::new("right", NextGlobalPoint, Some(LANE)),
        KeyBinding::new("home", FirstGlobalPoint, Some(LANE)),
        KeyBinding::new("end", LastGlobalPoint, Some(LANE)),
        KeyBinding::new("tab", NextGlobalLane, Some(LANE)),
        KeyBinding::new("shift-tab", PreviousGlobalLane, Some(LANE)),
    ]);
}

/// How the tempo moves from a point to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TempoShape {
    Jump,
    Linear,
    Curve,
}

impl TempoShape {
    pub(crate) fn of(point: TempoPoint) -> Self {
        match point.transition() {
            Transition::Hold => Self::Jump,
            Transition::Ramp { bend: 0, .. } => Self::Linear,
            Transition::Ramp { .. } | Transition::Section { .. } => Self::Curve,
        }
    }

    /// Keeps a detached end value, and the bend of a segment that is already curved.
    fn transition(self, current: Transition) -> Transition {
        let (bend, end) = match current {
            Transition::Hold => (0, None),
            Transition::Ramp { bend, end } => (bend, end),
            Transition::Section { bend, end, .. } => (bend, Some(end)),
        };
        match self {
            Self::Jump => Transition::Hold,
            Self::Linear => Transition::Ramp { bend: 0, end },
            Self::Curve => Transition::Ramp {
                bend: if bend == 0 { DEFAULT_BEND } else { bend },
                end,
            },
        }
    }
}

fn len(session: &Session, lane: Lane) -> usize {
    match lane {
        Lane::Markers => session.markers().items().len(),
        Lane::Signature => session.tempo().meters().len(),
        Lane::Tempo => session.tempo().points().len(),
    }
}

fn key_at(session: &Session, lane: Lane, index: usize) -> Option<Key> {
    match lane {
        Lane::Markers => session
            .markers()
            .items()
            .get(index)
            .map(|marker| Key::Marker(marker.id())),
        Lane::Signature => session
            .tempo()
            .meters()
            .get(index)
            .map(|meter| Key::Signature(meter.bar())),
        Lane::Tempo => session
            .tempo()
            .points()
            .get(index)
            .map(|point| Key::Tempo(point.pulse())),
    }
}

fn index_of(session: &Session, key: Key) -> Option<usize> {
    match key {
        Key::Marker(id) => session
            .markers()
            .items()
            .iter()
            .position(|marker| marker.id() == id),
        Key::Signature(bar) => session
            .tempo()
            .meters()
            .binary_search_by_key(&bar, |meter| meter.bar())
            .ok(),
        Key::Tempo(pulse) => session
            .tempo()
            .points()
            .binary_search_by_key(&pulse, |point| point.pulse())
            .ok(),
    }
}

fn marker_time(session: &Session, marker: &Marker) -> Option<Time> {
    match session.markers().base() {
        MarkerBase::Musical => session.tempo().time_at_pulse(marker.at()).ok(),
        MarkerBase::Seconds => Some(Time::from_ticks(marker.at())),
    }
}

impl FoilApp {
    pub(crate) fn global_handlers(
        &self,
        root: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        root.on_action(
            cx.listener(|app, _: &AddMarker, window, cx| app.add_marker(false, window, cx)),
        )
        .on_action(
            cx.listener(|app, _: &AddNamedMarker, window, cx| app.add_marker(true, window, cx)),
        )
        .on_action(
            cx.listener(|app, _: &PreviousMarker, window, cx| app.seek_marker(false, window, cx)),
        )
        .on_action(cx.listener(|app, _: &NextMarker, window, cx| app.seek_marker(true, window, cx)))
        .on_action(cx.listener(|app, _: &AddGlobalPoint, window, cx| {
            if let Some(lane) = app.focused_lane(window, cx) {
                app.add_global(lane, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &EditGlobalPoint, window, cx| {
            if let Some(key) = app.focused_key(window, cx) {
                app.edit_global(key, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &DeleteGlobalPoint, window, cx| {
            if let Some(key) = app.focused_key(window, cx) {
                app.delete_global(key, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &PreviousGlobalPoint, window, cx| {
            if let Some(lane) = app.focused_lane(window, cx) {
                app.navigate_global(lane, false, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &NextGlobalPoint, window, cx| {
            if let Some(lane) = app.focused_lane(window, cx) {
                app.navigate_global(lane, true, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &FirstGlobalPoint, window, cx| {
            if let Some(lane) = app.focused_lane(window, cx) {
                app.show_global(key_at(&app.session, lane, 0), window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &LastGlobalPoint, window, cx| {
            if let Some(lane) = app.focused_lane(window, cx) {
                let last = len(&app.session, lane).checked_sub(1);
                let key = last.and_then(|index| key_at(&app.session, lane, index));
                app.show_global(key, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &NextGlobalLane, window, cx| {
            app.focus_adjacent_lane(true, window, cx)
        }))
        .on_action(cx.listener(|app, _: &PreviousGlobalLane, window, cx| {
            app.focus_adjacent_lane(false, window, cx)
        }))
    }

    fn focused_lane(&self, window: &Window, cx: &App) -> Option<Lane> {
        Lane::ALL
            .into_iter()
            .find(|&lane| self.time.globals.focus(lane).contains_focused(window, cx))
    }

    /// The selection of the focused lane, unless it no longer is in the song.
    fn focused_key(&self, window: &Window, cx: &App) -> Option<Key> {
        let lane = self.focused_lane(window, cx)?;
        self.time
            .globals
            .selected(lane)
            .filter(|&key| index_of(&self.session, key).is_some())
    }

    /// Leaving the first or last row keeps the window's own tab order.
    fn focus_adjacent_lane(&mut self, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.focused_lane(window, cx).and_then(|current| {
            let visible = |lane: &Lane| self.time.globals.visible(*lane);
            let index = current.index();
            if later {
                Lane::ALL[index + 1..].iter().copied().find(visible)
            } else {
                Lane::ALL[..index].iter().copied().rfind(visible)
            }
        });
        let Some(lane) = next else {
            cx.propagate();
            return;
        };
        self.time.globals.focus(lane).clone().focus(window, cx);
        cx.notify();
    }

    fn show_global(&mut self, key: Option<Key>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = key else {
            return;
        };
        self.select_global(key, window, cx);
    }

    /// The marker the cursor stands on, and the cursor in the track's own unit.
    fn marker_at_cursor(&self) -> Result<(Option<Uuid>, u64), EditError> {
        let now = self.cursor_time();
        let at = match self.session.markers().base() {
            MarkerBase::Musical => self
                .session
                .tempo()
                .pulse_at(now)
                .map_err(EditError::InvalidTiming)?,
            MarkerBase::Seconds => now.ticks(),
        };
        let existing = self.session.markers().items().iter().find(|marker| {
            marker.at() == at
                || marker_time(&self.session, marker)
                    .is_some_and(|time| time.ticks().abs_diff(now.ticks()) <= CURSOR_SLACK)
        });
        Ok((existing.map(Marker::id), at))
    }

    /// Selects the marker under the cursor, or adds one there.
    fn add_marker(&mut self, named: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_allowed(cx) {
            return;
        }
        let (existing, at) = match self.marker_at_cursor() {
            Ok(found) => found,
            Err(error) => return self.global_error(error, cx),
        };
        if let Some(id) = existing {
            self.select_global(Key::Marker(id), window, cx);
        } else if named {
            self.open_global_form(GlobalDialog::Marker { old: None, at }, window, cx);
        } else {
            let id = Uuid::new_v4();
            let change = Marker::new(id, next_marker_name(&self.session), at)
                .and_then(|marker| marker_change(&self.session, None, marker));
            let result = change
                .and_then(|change| self.commit_global(change, Some(Key::Marker(id)), window, cx));
            if let Err(error) = result {
                self.global_error(error, cx);
            }
        }
    }

    /// Adds at the cursor. Tempo and signature values are typed into their form first.
    pub(crate) fn add_global(&mut self, lane: Lane, window: &mut Window, cx: &mut Context<Self>) {
        if lane == Lane::Markers {
            return self.add_marker(false, window, cx);
        }
        if !self.global_allowed(cx) {
            return;
        }
        let map = self.session.tempo();
        let pulse = match map.pulse_at(self.cursor_time()) {
            Ok(pulse) => pulse,
            Err(error) => return self.global_error(EditError::InvalidTiming(error), cx),
        };
        let dialog = if lane == Lane::Tempo {
            let old = index_of(&self.session, Key::Tempo(pulse)).map(|_| pulse);
            GlobalDialog::Tempo { old, pulse }
        } else {
            let bar = map.position(pulse).bar();
            let old = index_of(&self.session, Key::Signature(bar)).map(|_| bar);
            GlobalDialog::Signature { old, bar }
        };
        self.open_global_form(dialog, window, cx);
    }

    pub(crate) fn edit_global(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_allowed(cx) {
            return;
        }
        let Some(dialog) = GlobalDialog::edit(key, &self.session) else {
            return;
        };
        self.select_global(key, window, cx);
        self.open_global_form(dialog, window, cx);
    }

    /// Deletes and moves the selection to the item before. The origins cannot be deleted.
    pub(crate) fn delete_global(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_allowed(cx) {
            return;
        }
        let Some(index) = index_of(&self.session, key) else {
            return;
        };
        let lane = key.lane();
        let next = match index.checked_sub(1) {
            Some(previous) => key_at(&self.session, lane, previous),
            None => key_at(&self.session, lane, index + 1),
        };
        let change = match key {
            Key::Marker(id) => {
                let track = self.session.markers();
                let items = track
                    .items()
                    .iter()
                    .filter(|marker| marker.id() != id)
                    .cloned()
                    .collect();
                MarkerTrack::new(track.base(), items).map(TimingChange::Markers)
            }
            Key::Signature(bar) => self
                .session
                .tempo()
                .without_meter(bar)
                .map(TimingChange::Map)
                .map_err(EditError::InvalidTiming),
            Key::Tempo(pulse) => self
                .session
                .tempo()
                .without_point(pulse)
                .map(TimingChange::Map)
                .map_err(EditError::InvalidTiming),
        };
        let result = change.and_then(|change| self.commit_global(change, next, window, cx));
        if let Err(error) = result {
            self.global_error(error, cx);
        }
    }

    /// Moves the selection one item along the lane without wrapping.
    pub(crate) fn navigate_global(
        &mut self,
        lane: Lane,
        later: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = len(&self.session, lane).checked_sub(1) else {
            return;
        };
        let current = self
            .time
            .globals
            .selected(lane)
            .and_then(|key| index_of(&self.session, key));
        let index = match current {
            Some(index) if later => (index + 1).min(last),
            Some(index) => index.saturating_sub(1),
            None if later => 0,
            None => last,
        };
        self.show_global(key_at(&self.session, lane, index), window, cx);
    }

    /// Seeks to the marker after or before the cursor, without wrapping.
    pub(crate) fn seek_marker(&mut self, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.music_pointer_allowed(cx) {
            return;
        }
        let now = self.cursor_time().ticks();
        let items = self.session.markers().items();
        let time = |marker: &Marker| marker_time(&self.session, marker);
        let found = if later {
            items.iter().find_map(|marker| {
                let at = time(marker)?;
                (at.ticks() > now.saturating_add(CURSOR_SLACK)).then_some((marker.id(), at))
            })
        } else {
            items.iter().rev().find_map(|marker| {
                let at = time(marker)?;
                (at.ticks().saturating_add(CURSOR_SLACK) < now).then_some((marker.id(), at))
            })
        };
        let Some((id, at)) = found else {
            return;
        };
        let beat = self.session.tempo().beat_at(at);
        self.reveal_beat(beat);
        self.seek(beat, cx);
        self.select_global(Key::Marker(id), window, cx);
    }

    /// Switches the marker track between musical positions and elapsed time.
    pub(crate) fn toggle_marker_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_allowed(cx) {
            return;
        }
        let track = self.session.markers();
        let base = match track.base() {
            MarkerBase::Musical => MarkerBase::Seconds,
            MarkerBase::Seconds => MarkerBase::Musical,
        };
        let selected = self.time.globals.selected(Lane::Markers);
        let result = track
            .with_base(base, self.session.tempo())
            .and_then(|track| {
                self.commit_global(TimingChange::Markers(track), selected, window, cx)
            });
        if let Err(error) = result {
            self.global_error(error, cx);
        }
    }

    /// Changes the segment after the selected tempo point. The last point has none.
    pub(crate) fn set_tempo_shape(
        &mut self,
        shape: TempoShape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.global_allowed(cx) {
            return;
        }
        let Some(key @ Key::Tempo(pulse)) = self.time.globals.selected(Lane::Tempo) else {
            return;
        };
        let map = self.session.tempo();
        let Some(index) = index_of(&self.session, key) else {
            return;
        };
        if index + 1 == map.points().len() {
            return;
        }
        let point = map.points()[index];
        if TempoShape::of(point) == shape {
            return;
        }
        let point = TempoPoint::new(pulse, point.rate(), shape.transition(point.transition()));
        let result = tempo_change(map, Some(pulse), point, false)
            .and_then(|change| self.commit_global(change, Some(key), window, cx));
        if let Err(error) = result {
            self.global_error(error, cx);
        }
    }

    /// Fits the displayed tempo range around every value of the map. A view setting, not an edit.
    pub(crate) fn fit_tempo_range(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_allowed(cx) {
            return;
        }
        let (min, max) = super::form::range_of(self.session.tempo());
        if let Err(error) = self.apply_tempo_range(min, max, window, cx) {
            self.global_error(error, cx);
        }
    }
}
