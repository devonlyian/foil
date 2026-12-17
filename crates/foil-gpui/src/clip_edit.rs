use std::sync::Arc;

use foil_project::{
    session::{
        ChannelId, ClipId, Command, EditError,
        editing::{ClipClipboard, ClipEdit, Edge, Operation, Selection},
    },
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{prelude::*, *};

use crate::{arrange::FoilApp, messages::clip_edit as m, timeline::SNAP};

mod menu;
mod replace;
mod selection;

use replace::PendingReplace;

const TIMELINE: &str = "FoilTimeline";
const RULER: &str = "FoilTimeline > FoilRuler";
const CLIP: &str = "FoilTimeline > FoilClip";
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Tool {
    #[default]
    Pointer,
    Range,
    Split,
}

impl Tool {
    pub(crate) fn label(self, cx: &App) -> &'static str {
        match self {
            Self::Pointer => m::POINTER.text(cx),
            Self::Range => m::RANGE.text(cx),
            Self::Split => m::SPLIT.text(cx),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RangeEnds {
    pub(crate) anchor: (ChannelId, Time),
    pub(crate) active: (ChannelId, Time),
}

pub(crate) struct ClipEditing {
    pub(crate) tool: Tool,
    pub(crate) selection: Option<Selection>,
    pub(crate) primary: Option<ClipId>,
    pub(crate) range: Option<RangeEnds>,
    pub(crate) pending: Option<PendingReplace>,
    pub(crate) timeline_focus: FocusHandle,
    clipboard: Option<Arc<ClipClipboard>>,
    last_timeline_focus: Option<WeakFocusHandle>,
    replace_trap: FocusHandle,
    replace_cancel: FocusHandle,
    _timeline_blur: Subscription,
}

impl ClipEditing {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let timeline_focus = cx.focus_handle();
        let timeline_blur = cx.on_focus_out(&timeline_focus, window, |app, event, _, _| {
            if let Some(editing) = &mut app.clip_edit {
                editing.last_timeline_focus = Some(event.blurred);
                if editing.selection.is_none() {
                    editing.range = None;
                }
            }
        });
        Self {
            tool: Tool::default(),
            selection: None,
            primary: None,
            range: None,
            pending: None,
            timeline_focus,
            clipboard: None,
            last_timeline_focus: None,
            replace_trap: cx.focus_handle(),
            replace_cancel: cx.focus_handle().tab_stop(true),
            _timeline_blur: timeline_blur,
        }
    }

    fn timeline_target(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        window
            .focused(cx)
            .filter(|handle| self.timeline_focus.contains(handle, window))
            .or_else(|| {
                self.last_timeline_focus
                    .as_ref()
                    .and_then(WeakFocusHandle::upgrade)
                    .filter(|handle| self.timeline_focus.contains(handle, window))
            })
    }
}

actions!(
    foil_clip,
    [
        PointerTool,
        RangeTool,
        SplitTool,
        ToggleSnap,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        CopyClips,
        PasteClips,
        DuplicateClips,
        DeleteClips,
        SplitClips,
        NudgeEarlier,
        NudgeLater,
        MoveUpTrack,
        MoveDownTrack,
        TrimStart,
        TrimEnd,
        ToggleClipSelection,
        ExtendRangeLeft,
        ExtendRangeRight,
        ExtendRangeUp,
        ExtendRangeDown
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let (copy, paste) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-v")
    } else {
        ("ctrl-c", "ctrl-v")
    };
    cx.bind_keys([
        KeyBinding::new("1", PointerTool, Some(TIMELINE)),
        KeyBinding::new("2", RangeTool, Some(TIMELINE)),
        KeyBinding::new("3", SplitTool, Some(TIMELINE)),
        KeyBinding::new("n", ToggleSnap, Some(TIMELINE)),
        KeyBinding::new("=", ZoomIn, Some(TIMELINE)),
        KeyBinding::new("-", ZoomOut, Some(TIMELINE)),
        KeyBinding::new("0", ResetZoom, Some(TIMELINE)),
        KeyBinding::new(copy, CopyClips, Some(TIMELINE)),
        KeyBinding::new(paste, PasteClips, Some(TIMELINE)),
        KeyBinding::new("d", DuplicateClips, Some(TIMELINE)),
        KeyBinding::new("backspace", DeleteClips, Some(TIMELINE)),
        KeyBinding::new("delete", DeleteClips, Some(TIMELINE)),
        KeyBinding::new("alt-x", SplitClips, Some(TIMELINE)),
        KeyBinding::new("alt-left", NudgeEarlier, Some(TIMELINE)),
        KeyBinding::new("alt-right", NudgeLater, Some(TIMELINE)),
        KeyBinding::new("alt-up", MoveUpTrack, Some(TIMELINE)),
        KeyBinding::new("alt-down", MoveDownTrack, Some(TIMELINE)),
        KeyBinding::new("shift-enter", ToggleClipSelection, Some(CLIP)),
        KeyBinding::new("shift-left", ExtendRangeLeft, Some(RULER)),
        KeyBinding::new("shift-right", ExtendRangeRight, Some(RULER)),
        KeyBinding::new("shift-up", ExtendRangeUp, Some(RULER)),
        KeyBinding::new("shift-down", ExtendRangeDown, Some(RULER)),
    ]);
}

#[derive(Clone, Copy)]
enum Direction {
    Earlier,
    Later,
    Up,
    Down,
}

#[derive(Clone, Copy)]
enum EditIntent {
    Copy,
    Paste,
    Duplicate,
    Delete,
    Split,
    Move(Direction),
    Trim(Edge),
}

#[derive(Clone, Copy)]
enum ViewIntent {
    Tool(Tool),
    Snap,
    Zoom(i32),
}

#[derive(Clone, Copy)]
struct ClipGroup {
    start: Time,
    end: Time,
    top: usize,
    bottom: usize,
}

impl FoilApp {
    pub(crate) fn clip_handlers(&self, root: Div, cx: &mut Context<Self>) -> Div {
        macro_rules! handle {
            ($action:ty, $method:ident, $intent:expr) => {
                cx.listener(|app, _: &$action, w, cx| app.$method($intent, w, cx))
            };
        }
        root.on_action(handle!(
            PointerTool,
            edit_view,
            ViewIntent::Tool(Tool::Pointer)
        ))
        .on_action(handle!(RangeTool, edit_view, ViewIntent::Tool(Tool::Range)))
        .on_action(handle!(SplitTool, edit_view, ViewIntent::Tool(Tool::Split)))
        .on_action(handle!(ToggleSnap, edit_view, ViewIntent::Snap))
        .on_action(handle!(ZoomIn, edit_view, ViewIntent::Zoom(1)))
        .on_action(handle!(ZoomOut, edit_view, ViewIntent::Zoom(-1)))
        .on_action(handle!(ResetZoom, edit_view, ViewIntent::Zoom(0)))
        .on_action(handle!(CopyClips, edit_clips, EditIntent::Copy))
        .on_action(handle!(PasteClips, edit_clips, EditIntent::Paste))
        .on_action(handle!(DuplicateClips, edit_clips, EditIntent::Duplicate))
        .on_action(handle!(DeleteClips, edit_clips, EditIntent::Delete))
        .on_action(handle!(SplitClips, edit_clips, EditIntent::Split))
        .on_action(handle!(
            NudgeEarlier,
            edit_clips,
            EditIntent::Move(Direction::Earlier)
        ))
        .on_action(handle!(
            NudgeLater,
            edit_clips,
            EditIntent::Move(Direction::Later)
        ))
        .on_action(handle!(
            MoveUpTrack,
            edit_clips,
            EditIntent::Move(Direction::Up)
        ))
        .on_action(handle!(
            MoveDownTrack,
            edit_clips,
            EditIntent::Move(Direction::Down)
        ))
        .on_action(handle!(
            TrimStart,
            edit_clips,
            EditIntent::Trim(Edge::Start)
        ))
        .on_action(handle!(TrimEnd, edit_clips, EditIntent::Trim(Edge::End)))
        .on_action(handle!(ExtendRangeLeft, extend_range, Direction::Earlier))
        .on_action(handle!(ExtendRangeRight, extend_range, Direction::Later))
        .on_action(handle!(ExtendRangeUp, extend_range, Direction::Up))
        .on_action(handle!(ExtendRangeDown, extend_range, Direction::Down))
        .on_modifiers_changed(cx.listener(|app, event: &ModifiersChangedEvent, _, _| {
            app.reset_zoom_wheel(event.modifiers);
        }))
    }

    fn clip_actions_allowed(&self, w: &Window, cx: &App) -> bool {
        self.clip_input_allowed(w, cx) && !self.time.gesturing()
    }

    fn edit_view(&mut self, intent: ViewIntent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) {
            cx.propagate();
            return;
        }
        let Some(editing) = &mut self.clip_edit else {
            return;
        };
        match intent {
            ViewIntent::Tool(tool) => {
                if editing.tool != tool {
                    editing.tool = tool;
                    cx.notify();
                }
            }
            ViewIntent::Snap => self.toggle_snap(cx),
            ViewIntent::Zoom(direction) => self.zoom_timeline(direction, w, cx),
        }
        let editing = self.clip_edit.as_ref().expect("audio editing is enabled");
        self.timeline_action_target(editing, w, cx).focus(w, cx);
    }

    fn timeline_action_target(&self, editing: &ClipEditing, w: &Window, cx: &App) -> FocusHandle {
        editing
            .timeline_target(w, cx)
            .unwrap_or_else(|| self.time.ruler_focus().clone())
    }

    fn editable_selection(&self) -> Option<&Selection> {
        self.clip_edit
            .as_ref()?
            .selection
            .as_ref()
            .filter(|selection| match selection {
                Selection::Clips(ids) => ids.iter().any(|&id| {
                    self.time
                        .clip(id)
                        .is_some_and(|clip| clip.time_range().is_some())
                }),
                Selection::Range { tracks, time } => self.time.range_contains_clips(tracks, time),
            })
    }

    fn trim_target(&self) -> Option<ClipId> {
        match self.clip_edit.as_ref()?.selection.as_ref()? {
            Selection::Clips(ids) if ids.len() == 1 => ids.first().copied(),
            _ => None,
        }
    }

    fn paste_content(&self) -> Option<&Arc<ClipClipboard>> {
        self.clip_edit
            .as_ref()?
            .clipboard
            .as_ref()
            .filter(|content| content.can_paste(&self.session, self.selected))
    }

    fn edit_clips(&mut self, intent: EditIntent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) {
            cx.propagate();
            return;
        }
        if matches!(intent, EditIntent::Copy) {
            let Some(selection) = self.editable_selection() else {
                return;
            };
            match self.session.copy_clips(selection) {
                Ok(content) => {
                    if let Some(editing) = &mut self.clip_edit {
                        editing.clipboard = Some(Arc::new(content));
                        cx.notify();
                    }
                }
                Err(error) => self.report_clip_error(error, cx),
            }
            return;
        }
        match self.clip_operation(intent) {
            Ok(Some(operation)) => {
                self.request_clip_edit(ClipEdit::new(&self.session, operation), w, cx)
            }
            Ok(None) => {}
            Err(error) => self.report_clip_error(error, cx),
        }
    }

    fn clip_operation(&self, intent: EditIntent) -> Result<Option<Operation>, EditError> {
        let cursor = || {
            self.session
                .tempo()
                .time_at(self.transport.beat)
                .map_err(|_| EditError::ClipBounds)
        };
        if matches!(intent, EditIntent::Paste) {
            let Some(content) = self.paste_content() else {
                return Ok(None);
            };
            return Ok(Some(Operation::Paste {
                content: Arc::clone(content),
                at: cursor()?,
                track: self.selected,
            }));
        }
        let Some(selection) = self.editable_selection() else {
            return Ok(None);
        };
        Ok(Some(match intent {
            EditIntent::Duplicate => Operation::Duplicate(selection.clone()),
            EditIntent::Delete => Operation::Delete(selection.clone()),
            EditIntent::Split => match selection {
                Selection::Clips(clips) => Operation::Split {
                    clips: clips.clone(),
                    at: cursor()?,
                },
                Selection::Range { tracks, time } => Operation::SplitRange {
                    tracks: tracks.clone(),
                    time: time.clone(),
                },
            },
            EditIntent::Trim(edge) => {
                let Some(clip) = self.trim_target() else {
                    return Ok(None);
                };
                Operation::Trim {
                    clip,
                    edge,
                    at: cursor()?,
                }
            }
            EditIntent::Move(direction) => {
                let group = self
                    .clip_group(selection)
                    .ok_or(EditError::EmptySelection)?;
                let (at, track) = self.move_target(group, direction)?;
                Operation::Move {
                    selection: selection.clone(),
                    at,
                    track,
                }
            }
            EditIntent::Copy | EditIntent::Paste => unreachable!(),
        }))
    }

    fn clip_group(&self, selection: &Selection) -> Option<ClipGroup> {
        match selection {
            Selection::Clips(ids) => {
                let mut group = ClipGroup {
                    start: Time::from_ticks(u64::MAX),
                    end: Time::ZERO,
                    top: usize::MAX,
                    bottom: 0,
                };
                for id in ids {
                    let clip = self.time.clip(*id)?;
                    let range = clip.time_range()?;
                    let row = self.time.track_index(clip.channel())?;
                    group.start = group.start.min(range.start);
                    group.end = group.end.max(range.end);
                    group.top = group.top.min(row);
                    group.bottom = group.bottom.max(row);
                }
                (group.start < group.end).then_some(group)
            }
            Selection::Range { tracks, time } => Some(ClipGroup {
                start: time.start,
                end: time.end,
                top: self.time.track_index(*tracks.first()?)?,
                bottom: self.time.track_index(*tracks.last()?)?,
            }),
        }
    }

    fn edit_step(&self) -> u64 {
        if self.time.viewport().snap_enabled {
            self.session
                .tempo()
                .time_at(SNAP)
                .expect("a sixteenth note fits in project time")
                .ticks()
        } else {
            TICKS_PER_SECOND / 1_000
        }
    }

    fn move_target(
        &self,
        group: ClipGroup,
        direction: Direction,
    ) -> Result<(Time, ChannelId), EditError> {
        let rows = self.time.tracks();
        let (at, top) = match direction {
            Direction::Earlier => (
                Time::from_ticks(
                    group
                        .start
                        .ticks()
                        .checked_sub(self.edit_step())
                        .ok_or(EditError::ClipBounds)?,
                ),
                group.top,
            ),
            Direction::Later => {
                let step = self.edit_step();
                group
                    .end
                    .ticks()
                    .checked_add(step)
                    .ok_or(EditError::ClipBounds)?;
                (Time::from_ticks(group.start.ticks() + step), group.top)
            }
            Direction::Up => (
                group.start,
                group.top.checked_sub(1).ok_or(EditError::TrackBounds)?,
            ),
            Direction::Down => {
                if group.bottom + 1 == rows.len() {
                    return Err(EditError::TrackBounds);
                }
                (group.start, group.top + 1)
            }
        };
        Ok((at, rows[top]))
    }

    fn extend_range(&mut self, direction: Direction, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) || !self.time.ruler_focus().is_focused(w) {
            cx.propagate();
            return;
        }
        let Some(editing) = &self.clip_edit else {
            return;
        };
        let mut ends = if let Some(ends) = editing.range {
            ends
        } else {
            if !self.selected.is_source() || matches!(direction, Direction::Up | Direction::Down) {
                return;
            }
            let Ok(at) = self.session.tempo().time_at(self.transport.beat) else {
                return;
            };
            let end = (self.selected, at);
            RangeEnds {
                anchor: end,
                active: end,
            }
        };
        let (Some(anchor), Some(mut active)) = (
            self.time.track_index(ends.anchor.0),
            self.time.track_index(ends.active.0),
        ) else {
            return;
        };
        let tracks = self.time.tracks();
        let (track, time) = ends.active;
        match direction {
            Direction::Earlier | Direction::Later => {
                let step = self.edit_step();
                let end = self
                    .session
                    .tempo()
                    .time_at(self.time.viewport().pan_end())
                    .unwrap_or(Time::from_ticks(u64::MAX));
                let next = match direction {
                    Direction::Earlier => time.ticks().saturating_sub(step),
                    _ => time.ticks().saturating_add(step),
                };
                ends.active.1 = Time::from_ticks(next).min(end);
            }
            Direction::Up | Direction::Down if ends.anchor.1 != time => {
                active = match direction {
                    Direction::Up => active.saturating_sub(1),
                    _ => (active + 1).min(tracks.len() - 1),
                };
                ends.active.0 = tracks[active];
            }
            Direction::Up | Direction::Down => return,
        }
        if ends.active == (track, time) {
            return;
        }
        let start = ends.anchor.1.min(ends.active.1);
        let end = ends.anchor.1.max(ends.active.1);
        let selection = (start < end).then(|| Selection::Range {
            tracks: tracks[anchor.min(active)..=anchor.max(active)].to_vec(),
            time: start..end,
        });
        self.set_clip_selection(selection, None, w, cx);
        if let Some(editing) = &mut self.clip_edit {
            // Keep the fixed point even when the moving edge crosses it.
            editing.range = Some(ends);
        }
        self.reveal_timeline_channel(ends.active.0, w);
        self.reveal_beat(self.session.tempo().beat_at(ends.active.1));
        self.refresh_waveforms(w);
        cx.notify();
    }

    fn report_clip_error(&mut self, error: EditError, cx: &mut Context<Self>) {
        self.error = Some(crate::messages::notice!(m::edit_error, captured_error = error => ref));
        cx.notify();
    }
}
