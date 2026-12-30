use super::*;
use crate::messages::globals as g;
use foil_project::{
    session::{
        EditError,
        timing::{AudioTempo, Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
    },
    time::{MeterChange, TempoPoint, TempoRate, Transition},
};
use uuid::Uuid;

pub(crate) mod actions;
mod form;
pub(crate) use form::{bpm_text, parse_bpm, parse_position, position_text};
mod pointer;
mod rows;
use self::{form::Form, pointer::Drag};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lane {
    Markers,
    Signature,
    Tempo,
}

impl Lane {
    pub(crate) const ALL: [Self; 3] = [Self::Markers, Self::Signature, Self::Tempo];
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
    pub(crate) fn label(self) -> messages::Message {
        match self {
            Self::Markers => g::MARKERS,
            Self::Signature => g::SIGNATURE,
            Self::Tempo => g::TEMPO,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Key {
    Marker(Uuid),
    Signature(u64),
    Tempo(u64),
}
impl Key {
    pub(crate) fn lane(self) -> Lane {
        match self {
            Self::Marker(_) => Lane::Markers,
            Self::Signature(_) => Lane::Signature,
            Self::Tempo(_) => Lane::Tempo,
        }
    }
    pub(crate) fn beat(self, session: &Session) -> Option<f64> {
        let map = session.tempo();
        let ppq = MIDI_PPQ as f64;
        match self {
            Self::Marker(id) => {
                let marker = session
                    .markers()
                    .items()
                    .iter()
                    .find(|marker| marker.id() == id)?;
                Some(match session.markers().base() {
                    MarkerBase::Musical => marker.at() as f64 / ppq,
                    MarkerBase::Seconds => map.beat_at(Time::from_ticks(marker.at())),
                })
            }
            Self::Signature(bar) => {
                map.meters().binary_search_by_key(&bar, |m| m.bar()).ok()?;
                Some(map.bar_start(bar).ok()? as f64 / ppq)
            }
            Self::Tempo(pulse) => {
                map.points()
                    .binary_search_by_key(&pulse, |p| p.pulse())
                    .ok()?;
                Some(pulse as f64 / ppq)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalDialog {
    Tempo { old: Option<u64>, pulse: u64 },
    Signature { old: Option<u64>, bar: u64 },
    Marker { old: Option<Uuid>, at: u64 },
    Range,
    BarFit { bar: u64 },
}
impl GlobalDialog {
    pub(crate) fn edit(key: Key, session: &Session) -> Option<Self> {
        key.beat(session)?;
        Some(match key {
            Key::Tempo(pulse) => Self::Tempo {
                old: Some(pulse),
                pulse,
            },
            Key::Signature(bar) => Self::Signature {
                old: Some(bar),
                bar,
            },
            Key::Marker(id) => Self::Marker {
                old: Some(id),
                at: session
                    .markers()
                    .items()
                    .iter()
                    .find(|m| m.id() == id)?
                    .at(),
            },
        })
    }
}

pub(crate) struct GlobalTracks {
    pub(crate) visible: [bool; 3],
    pub(crate) selection: [Option<Key>; 3],
    pub(crate) focus: [FocusHandle; 3],
    pub(crate) scroll: ScrollHandle,
    pub(crate) bounds: [Rc<Cell<Bounds<Pixels>>>; 3],
    drag: Option<Drag>,
    form: Option<Form>,
}
impl GlobalTracks {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            visible: [false; 3],
            selection: [None; 3],
            focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            scroll: ScrollHandle::new(),
            bounds: std::array::from_fn(|_| Rc::default()),
            drag: None,
            form: None,
        }
    }
    pub(crate) fn visible(&self, lane: Lane) -> bool {
        self.visible[lane.index()]
    }
    pub(crate) fn selected(&self, lane: Lane) -> Option<Key> {
        self.selection[lane.index()]
    }
    pub(crate) fn focus(&self, lane: Lane) -> &FocusHandle {
        &self.focus[lane.index()]
    }
    pub(crate) fn reconcile(&mut self, session: &Session) {
        self.drag = None;
        for selected in &mut self.selection {
            if selected.is_some_and(|key| key.beat(session).is_none()) {
                *selected = None;
            }
        }
    }
    pub(crate) fn modal(&self) -> bool {
        self.form.is_some()
    }
    pub(crate) fn busy(&self) -> bool {
        self.drag.is_some() || self.modal()
    }
    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.form.as_ref().is_some_and(|form| form.composing(cx))
    }
}

impl FoilApp {
    pub(crate) fn global_allowed(&mut self, cx: &mut Context<Self>) -> bool {
        !self.refuse_during_recording(cx)
            && !self.session.is_demo()
            && self.music_pointer_allowed(cx)
    }
    /// Whether an audio waveform used as a timing reference moves with the tempo map: the
    /// selected audio clip's track, or without one any track holding audio.
    pub(crate) fn bar_fit_reference_moves(&self) -> bool {
        let moves = |clip: &Arc<Clip>| {
            self.session
                .channel(clip.channel())
                .is_some_and(|track| track.tempo_mode() != AudioTempo::Fixed)
        };
        match self
            .selected_clip()
            .filter(|clip| clip.placement().is_some())
        {
            Some(clip) => moves(clip),
            None => self
                .session
                .clips()
                .iter()
                .any(|clip| clip.placement().is_some() && moves(clip)),
        }
    }
    pub(crate) fn global_error(&mut self, error: EditError, cx: &mut Context<Self>) {
        self.error =
            Some(messages::notice!(messages::clip_edit::edit_error,captured_error=error=>ref));
        cx.notify();
    }
    pub(crate) fn select_global(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let Some(beat) = key.beat(&self.session) else {
            return;
        };
        let lane = key.lane();
        self.time.globals.selection[lane.index()] = Some(key);
        if self.time.globals.visible(lane) {
            self.time.globals.focus(lane).focus(window, cx);
            self.reveal_beat(beat);
            self.refresh_waveforms(window);
        }
        cx.notify();
    }
    pub(crate) fn commit_global(
        &mut self,
        change: TimingChange,
        selection: Option<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), EditError> {
        if !self.global_allowed(cx) || self.window != window.window_handle() {
            return Err(EditError::Unavailable);
        }
        let edit = TimingEdit::new(&self.session, change)?;
        self.execute(Command::Timing(Box::new(edit)), window, cx);
        if let Some(key) = selection {
            self.select_global(key, window, cx);
        }
        Ok(())
    }
    pub(crate) fn toggle_global(
        &mut self,
        lane: Lane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_demo() || self.time.globals.form.is_some() {
            return;
        }
        let globals = &mut self.time.globals;
        let open = !globals.visible(lane);
        globals.visible[lane.index()] = open;
        globals.drag = None;
        if open {
            globals.focus(lane).focus(window, cx);
        } else {
            self.time.focus_ruler(window, cx);
        }
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        cx.notify();
    }
    pub(crate) fn set_axis_scale(
        &mut self,
        scale: AxisScale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.time.viewport.scale != scale {
            self.time.viewport.scale = scale;
            self.refresh_waveforms(window);
            cx.notify();
        }
    }
    fn apply_tempo_range(
        &mut self,
        min: u16,
        max: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), EditError> {
        if self.session.tempo_view() != (min, max) {
            self.session.set_tempo_view(min, max)?;
            self.sync_title(window, cx);
            self.schedule_autosave(window, cx);
            cx.notify();
        }
        Ok(())
    }
    pub(crate) fn cancel_global_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = self.time.globals.drag.take().is_some();
        if cancelled {
            cx.notify();
        }
        cancelled
    }
}

fn marker_change(
    session: &Session,
    old: Option<Uuid>,
    marker: Marker,
) -> Result<TimingChange, EditError> {
    let mut items = session.markers().items().to_vec();
    if let Some(id) = old {
        let item = items
            .iter_mut()
            .find(|item| item.id() == id)
            .ok_or(EditError::StaleTiming)?;
        if marker.id() != id {
            return Err(EditError::InvalidMarker);
        }
        *item = marker;
    } else {
        items.push(marker);
    }
    MarkerTrack::new(session.markers().base(), items).map(TimingChange::Markers)
}

pub(crate) fn tempo_change(
    map: &TempoMap,
    old: Option<u64>,
    point: TempoPoint,
    linear_from_previous: bool,
) -> Result<TimingChange, EditError> {
    // A point placed on the existing line subdivides it without changing the music.
    if old.is_none()
        && !linear_from_previous
        && matches!(point.transition(), Transition::Ramp { bend: 0, end: None })
        && TempoRate::from_bpm(map.bpm_at_pulse(point.pulse())) == Ok(point.rate())
    {
        return map
            .split_at_pulse(point.pulse())
            .map(TimingChange::Map)
            .map_err(EditError::InvalidTiming);
    }
    let mut updated = map
        .with_point(old, point)
        .map_err(EditError::InvalidTiming)?;
    if old.is_none() {
        let ix = updated
            .points()
            .partition_point(|p| p.pulse() < point.pulse());
        let previous = updated.points()[ix - 1];
        let transition = if linear_from_previous {
            Transition::Ramp { bend: 0, end: None }
        } else {
            Transition::Hold
        };
        if previous.transition() != transition {
            updated = updated
                .with_point(
                    Some(previous.pulse()),
                    TempoPoint::new(previous.pulse(), previous.rate(), transition),
                )
                .map_err(EditError::InvalidTiming)?;
        }
    }
    Ok(TimingChange::Map(updated))
}

fn next_marker_name(session: &Session) -> Arc<str> {
    let highest = session
        .markers()
        .items()
        .iter()
        .map(|marker| marker.name().trim_start_matches('0'))
        .filter(|name| name.bytes().all(|b| b.is_ascii_digit()))
        .max_by_key(|name| (name.len(), *name))
        .unwrap_or("");
    let mut name = String::with_capacity(highest.len() + 1);
    if let Some(ix) = highest.rfind(|digit| digit != '9') {
        name.push_str(&highest[..ix]);
        name.push(char::from(highest.as_bytes()[ix] + 1));
        name.extend(std::iter::repeat_n('0', highest.len() - ix - 1));
    } else {
        name.push('1');
        name.extend(std::iter::repeat_n('0', highest.len()));
    }
    name.into()
}
