use foil_project::session::{
    EditError,
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Envelope, Interpolation},
};

use super::*;

mod pointer;
mod surface;

use pointer::PointDrag;

#[derive(Default)]
pub(super) struct AutomationLane {
    pub(super) location: Option<AutomationLocation>,
    pub(super) drag: Option<PointDrag>,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) caller: Option<FocusHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AutomationLocation {
    pub(crate) param: Param,
    pub(crate) selected: Option<u64>,
}

const KEY_CONTEXT: &str = "FoilAutomation";

actions!(
    foil_automation,
    [
        PreviousPoint,
        NextPoint,
        FirstPoint,
        LastPoint,
        InsertPoint,
        PointEarlier,
        PointLater,
        PointUp,
        PointDown,
        FinePointUp,
        FinePointDown,
        DeletePoint,
        DismissPoint
    ]
);

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", PreviousPoint, Some(KEY_CONTEXT)),
        KeyBinding::new("right", NextPoint, Some(KEY_CONTEXT)),
        KeyBinding::new("home", FirstPoint, Some(KEY_CONTEXT)),
        KeyBinding::new("end", LastPoint, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", InsertPoint, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-left", PointEarlier, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-right", PointLater, Some(KEY_CONTEXT)),
        KeyBinding::new("up", PointUp, Some(KEY_CONTEXT)),
        KeyBinding::new("down", PointDown, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-up", FinePointUp, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-down", FinePointDown, Some(KEY_CONTEXT)),
        KeyBinding::new("delete", DeletePoint, Some(KEY_CONTEXT)),
        KeyBinding::new("backspace", DeletePoint, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", DismissPoint, Some(KEY_CONTEXT)),
    ]);
}

enum PointNav {
    Previous,
    Next,
    First,
    Last,
}

enum PointChange {
    Insert,
    Move { later: bool },
    Adjust(f32),
    Delete,
}

impl FoilApp {
    fn automation_keys(&self, lane: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        lane.key_context(KEY_CONTEXT)
            .on_action(cx.listener(|app, _: &PreviousPoint, w, cx| {
                app.navigate_automation_point(PointNav::Previous, w, cx)
            }))
            .on_action(cx.listener(|app, _: &NextPoint, w, cx| {
                app.navigate_automation_point(PointNav::Next, w, cx)
            }))
            .on_action(cx.listener(|app, _: &FirstPoint, w, cx| {
                app.navigate_automation_point(PointNav::First, w, cx)
            }))
            .on_action(cx.listener(|app, _: &LastPoint, w, cx| {
                app.navigate_automation_point(PointNav::Last, w, cx)
            }))
            .on_action(cx.listener(|app, _: &InsertPoint, w, cx| {
                app.change_automation_point(PointChange::Insert, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PointEarlier, w, cx| {
                app.change_automation_point(PointChange::Move { later: false }, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PointLater, w, cx| {
                app.change_automation_point(PointChange::Move { later: true }, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PointUp, w, cx| {
                app.change_automation_point(PointChange::Adjust(1.), w, cx)
            }))
            .on_action(cx.listener(|app, _: &PointDown, w, cx| {
                app.change_automation_point(PointChange::Adjust(-1.), w, cx)
            }))
            .on_action(cx.listener(|app, _: &FinePointUp, w, cx| {
                app.change_automation_point(PointChange::Adjust(0.1), w, cx)
            }))
            .on_action(cx.listener(|app, _: &FinePointDown, w, cx| {
                app.change_automation_point(PointChange::Adjust(-0.1), w, cx)
            }))
            .on_action(cx.listener(|app, _: &DeletePoint, w, cx| {
                app.change_automation_point(PointChange::Delete, w, cx)
            }))
            .on_action(
                cx.listener(|app, _: &DismissPoint, w, cx| app.dismiss_automation_point(w, cx)),
            )
    }

    fn automation_allowed(&self, window: &Window, cx: &App) -> bool {
        self.clip_input_allowed(window, cx) && !self.music_audition_playing()
    }

    fn edit_automation(
        &mut self,
        edit: AutomationEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (param, op) = (edit.param(), edit.op());
        let Some(location) = self
            .time
            .automation
            .location
            .filter(|loc| loc.param == param)
        else {
            return;
        };
        if !self.automation_allowed(window, cx)
            || self.session.channel(location.channel()).is_none()
            || self.session.value(param).is_none()
        {
            return;
        }
        if let Err(error) = self.session.check_automation(&edit) {
            self.error = Some(if matches!(error, EditError::Invalid) {
                m::INVALID_AUTOMATION.into()
            } else {
                messages::notice!(edit_copy::edit_error, captured_error = error => ref)
            });
            cx.notify();
            return;
        }
        let revision = self.session.revision();
        self.execute(Command::Automation(edit), window, cx);
        // An audio install error can follow a successful project edit.
        if revision == self.session.revision() && self.error.is_some() {
            return;
        }
        let selected = match op {
            AutomationOp::Insert(point) | AutomationOp::Replace { point, .. } => {
                Some(point.pulse())
            }
            AutomationOp::Remove { .. } => None,
            AutomationOp::SetEnabled(_) => return,
        };
        if let Some(location) = self.time.automation.location.as_mut()
            && location.param == param
            && location.selected != selected
        {
            location.selected = selected;
            cx.notify();
        }
    }

    fn automation_points(&self, param: Param) -> &[AutomationPoint] {
        self.session.envelope(param).map_or(&[], Envelope::points)
    }

    pub(super) fn automation_at_cursor(&self, param: Param) -> Option<AutomationPoint> {
        let tempo = self.session.tempo();
        let pulse = tempo
            .pulse_at(tempo.time_at(self.transport.beat).ok()?)
            .ok()?;
        let points = self.automation_points(param);
        if let Ok(ix) = points.binary_search_by_key(&pulse, AutomationPoint::pulse) {
            return Some(points[ix]);
        }
        let mut value = match self.session.envelope(param) {
            Some(envelope) => envelope.value_at(pulse as f64),
            None => self.session.value(param)?,
        };
        if param.integral() {
            value = value.round();
        }
        Some(AutomationPoint::new(pulse, value, Interpolation::Linear))
    }

    fn navigate_automation_point(
        &mut self,
        nav: PointNav,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.clip_input_allowed(window, cx) || self.time.gesturing() {
            return;
        }
        let Some(location) = self.time.automation.location else {
            return;
        };
        let points = self.automation_points(location.param);
        let selected = location.selected.and_then(|pulse| {
            points
                .binary_search_by_key(&pulse, AutomationPoint::pulse)
                .ok()
        });
        let point = match (nav, selected) {
            (PointNav::Previous, Some(ix)) => points.get(ix.saturating_sub(1)),
            (PointNav::Next, Some(ix)) => points.get(ix + 1).or_else(|| points.get(ix)),
            (PointNav::Previous | PointNav::Last, _) => points.last(),
            (PointNav::Next | PointNav::First, _) => points.first(),
        };
        if let Some(point) = point {
            self.reveal_automation_point(point.pulse(), window, cx);
        }
    }

    fn reveal_automation_point(&mut self, pulse: u64, window: &Window, cx: &mut Context<Self>) {
        let Some(location) = self.time.automation.location.as_mut() else {
            return;
        };
        let changed = location.selected.replace(pulse) != Some(pulse);
        let first = self.time.viewport.first;
        self.reveal_beat(pulse as f64 / MIDI_PPQ as f64);
        let panned = self.time.viewport.first != first;
        if panned {
            self.refresh_waveforms(window);
        }
        if changed || panned {
            cx.notify();
        }
    }

    fn change_automation_point(
        &mut self,
        change: PointChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.automation_allowed(window, cx) || self.time.gesturing() {
            return;
        }
        let Some(location) = self.time.automation.location else {
            return;
        };
        let param = location.param;
        let points = self.automation_points(param);
        let op = if matches!(change, PointChange::Insert) {
            let Some(point) = self.automation_at_cursor(param) else {
                return;
            };
            if points
                .binary_search_by_key(&point.pulse(), AutomationPoint::pulse)
                .is_ok()
            {
                self.reveal_automation_point(point.pulse(), window, cx);
                return;
            }
            AutomationOp::Insert(point)
        } else {
            let Some(pulse) = location.selected else {
                return;
            };
            let Ok(ix) = points.binary_search_by_key(&pulse, AutomationPoint::pulse) else {
                return;
            };
            let point = points[ix];
            match change {
                PointChange::Delete => AutomationOp::Remove { pulse },
                PointChange::Move { later } => {
                    let view = self.time.viewport;
                    let next = if view.snap_enabled {
                        view.arrange_grid().next_pulse(i128::from(pulse), later)
                    } else {
                        i128::from(pulse) + if later { 1 } else { -1 }
                    };
                    let Ok(next) = u64::try_from(next) else {
                        return;
                    };
                    AutomationOp::Replace {
                        pulse,
                        point: AutomationPoint::new(next, point.value(), point.interpolation()),
                    }
                }
                PointChange::Adjust(delta) => {
                    let (min, max) = param.bounds();
                    let step = if param.integral() {
                        delta.signum()
                    } else {
                        delta
                    };
                    let value = (point.value() + step).clamp(min, max);
                    AutomationOp::Replace {
                        pulse,
                        point: AutomationPoint::new(pulse, value, point.interpolation()),
                    }
                }
                PointChange::Insert => unreachable!(),
            }
        };
        self.edit_automation(AutomationEdit::new(&self.session, param, op), window, cx);
        let target = match op {
            AutomationOp::Insert(point) | AutomationOp::Replace { point, .. } => point.pulse(),
            _ => return,
        };
        if self
            .time
            .automation
            .location
            .is_some_and(|location| location.param == param && location.selected == Some(target))
        {
            self.reveal_automation_point(target, window, cx);
        }
    }

    fn dismiss_automation_point(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_input_allowed(window, cx) {
            cx.propagate();
            return;
        }
        if self.cancel_point_drag() {
            cx.notify();
            return;
        }
        let Some(location) = self.time.automation.location.as_mut() else {
            return;
        };
        if location.selected.take().is_some() {
            cx.notify();
        } else if let Some(track) = self.time.tracks.get(&location.channel()) {
            track.name_focus.focus(window, cx);
        }
    }
}
