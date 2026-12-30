use std::sync::Arc;

use foil_audio::TempoOperation;
use foil_project::{
    session::{
        ChannelId, Clip, ClipId, Command, EditError, Material,
        editing::{ClipClipboard, ClipEdit, Edge, Operation, Selection},
        print::PrintEdit,
        timing::AudioTempo,
    },
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{
    component::slider::{SliderEvent, SliderState, SliderValue},
    prelude::*,
    *,
};

use crate::{
    arrange::FoilApp,
    document::PrintRequest,
    layout::Panels,
    messages::{clip_edit as m, print},
    timeline::{AxisScale, Grid, RulerUnit},
};

pub(crate) mod audio_timing;
pub(crate) mod menu;
mod replace;
mod selection;

use replace::PendingReplace;

const TIMELINE: &str = "FoilTimeline";
const RULER: &str = "FoilTimeline > FoilRuler";
const CLIP: &str = "FoilTimeline > FoilClip";
pub(crate) const POOL_CLIP: &str = "FoilPoolClip";
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Tool {
    #[default]
    Pointer,
    Range,
    Split,
    Eraser,
    Paint,
}

impl Tool {
    pub(crate) fn label(self, cx: &App) -> &'static str {
        match self {
            Self::Pointer => m::POINTER.text(cx),
            Self::Range => m::RANGE.text(cx),
            Self::Split => m::SPLIT.text(cx),
            Self::Eraser => m::ERASER.text(cx),
            Self::Paint => m::PAINT.text(cx),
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
    pub(crate) timing: Option<audio_timing::TimingForm>,
    pub(crate) timeline_focus: FocusHandle,
    pub(crate) lane_slider: Entity<SliderState>,
    /// WAV edits replace the material they land on instead of layering over it.
    pub(crate) no_overlap: bool,
    clipboard: Option<Arc<ClipClipboard>>,
    last_timeline_focus: Option<WeakFocusHandle>,
    replace_trap: FocusHandle,
    replace_cancel: FocusHandle,
    _timeline_blur: Subscription,
    _lane_slider_change: Subscription,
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
        let lane_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max((Panels::LANE_HEIGHTS.len() - 1) as f32)
                .step(1.)
                .default_value(Panels::DEFAULT_LANE_HEIGHT_INDEX as f32)
        });
        let lane_slider_change = cx.subscribe_in(&lane_slider, window, |app, _, event, w, cx| {
            if let SliderEvent::Change(SliderValue::Single(index)) = event
                && let Some(&height) = Panels::LANE_HEIGHTS.get(*index as usize)
            {
                app.change_lane_height(height, w, cx);
            }
        });
        Self {
            tool: Tool::default(),
            selection: None,
            primary: None,
            range: None,
            pending: None,
            timing: None,
            timeline_focus,
            lane_slider,
            no_overlap: false,
            clipboard: None,
            last_timeline_focus: None,
            replace_trap: cx.focus_handle(),
            replace_cancel: cx.focus_handle().tab_stop(true),
            _timeline_blur: timeline_blur,
            _lane_slider_change: lane_slider_change,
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
        EraserTool,
        PaintTool,
        ToggleSnap,
        ToggleNoOverlap,
        ZoomIn,
        ZoomOut,
        TallerTracks,
        ShorterTracks,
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
        ExtendRangeDown,
        BounceTracks,
        BounceSelection,
        MuteParts,
        EditFileTempo,
        EditClipSpeed,
        DetectTempo,
        ExtractTempo,
        FitBarToTime,
        FitClipToTime,
        DefineFileTempo
    ]
);

#[derive(Clone, Copy)]
pub(crate) enum TempoCommand {
    Detect,
    Extract,
    FitBar,
    FitClip,
    DefineFile,
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_clip, no_json)]
pub(crate) struct SetGrid {
    pub(crate) grid: Grid,
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_clip, no_json)]
pub(crate) struct SetRulerUnit {
    pub(crate) unit: RulerUnit,
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_clip, no_json)]
pub(crate) struct SetAxisScale {
    pub(crate) scale: AxisScale,
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_clip, no_json)]
pub(crate) struct SetAdaptiveSnap {
    pub(crate) enabled: bool,
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_clip, no_json)]
pub(crate) struct SetLaneHeight {
    pub(crate) height: f32,
}

pub(crate) fn bind_keys(cx: &mut App) {
    let (copy, paste, bounce_tracks, bounce) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-v", "cmd-alt-b", "cmd-b")
    } else {
        ("ctrl-c", "ctrl-v", "ctrl-alt-b", "ctrl-b")
    };
    cx.bind_keys([
        KeyBinding::new("1", PointerTool, Some(TIMELINE)),
        KeyBinding::new("2", RangeTool, Some(TIMELINE)),
        KeyBinding::new("3", SplitTool, Some(TIMELINE)),
        KeyBinding::new("4", EraserTool, Some(TIMELINE)),
        KeyBinding::new("5", PaintTool, Some(TIMELINE)),
        KeyBinding::new("n", ToggleSnap, Some(TIMELINE)),
        KeyBinding::new("e", ZoomIn, Some(TIMELINE)),
        KeyBinding::new("w", ZoomOut, Some(TIMELINE)),
        KeyBinding::new("shift-e", TallerTracks, Some(TIMELINE)),
        KeyBinding::new("shift-w", ShorterTracks, Some(TIMELINE)),
        KeyBinding::new("=", ZoomIn, Some(TIMELINE)),
        KeyBinding::new("-", ZoomOut, Some(TIMELINE)),
        KeyBinding::new("0", ResetZoom, Some(TIMELINE)),
        KeyBinding::new(copy, CopyClips, Some(TIMELINE)),
        KeyBinding::new(paste, PasteClips, Some(TIMELINE)),
        KeyBinding::new("d", DuplicateClips, Some(TIMELINE)),
        KeyBinding::new(bounce_tracks, BounceTracks, Some(TIMELINE)),
        KeyBinding::new(bounce, BounceSelection, Some(TIMELINE)),
        KeyBinding::new("shift-m", MuteParts, Some(TIMELINE)),
        KeyBinding::new("backspace", DeleteClips, Some(TIMELINE)),
        KeyBinding::new("delete", DeleteClips, Some(TIMELINE)),
        KeyBinding::new("alt-x", SplitClips, Some(TIMELINE)),
        KeyBinding::new("alt-shift-d", DetectTempo, Some(TIMELINE)),
        KeyBinding::new("alt-shift-x", ExtractTempo, Some(TIMELINE)),
        KeyBinding::new("alt-shift-b", FitBarToTime, Some(TIMELINE)),
        KeyBinding::new("alt-shift-f", FitClipToTime, Some(TIMELINE)),
        KeyBinding::new("alt-shift-t", DefineFileTempo, Some(TIMELINE)),
        KeyBinding::new("alt-left", NudgeEarlier, Some(TIMELINE)),
        KeyBinding::new("alt-right", NudgeLater, Some(TIMELINE)),
        KeyBinding::new("alt-up", MoveUpTrack, Some(TIMELINE)),
        KeyBinding::new("alt-down", MoveDownTrack, Some(TIMELINE)),
        KeyBinding::new("shift-enter", ToggleClipSelection, Some(CLIP)),
        KeyBinding::new("shift-enter", ToggleClipSelection, Some(POOL_CLIP)),
        KeyBinding::new("shift-left", ExtendRangeLeft, Some(RULER)),
        KeyBinding::new("shift-right", ExtendRangeRight, Some(RULER)),
        KeyBinding::new("shift-up", ExtendRangeUp, Some(RULER)),
        KeyBinding::new("shift-down", ExtendRangeDown, Some(RULER)),
    ]);
    crate::timeline::globals::actions::bind_keys(cx);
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
    NoOverlap,
    Grid(Grid),
    RulerUnit(RulerUnit),
    AxisScale(AxisScale),
    Adaptive(bool),
    Zoom(i32),
    StepHeight(bool),
    LaneHeight(f32),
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
        .on_action(handle!(
            EraserTool,
            edit_view,
            ViewIntent::Tool(Tool::Eraser)
        ))
        .on_action(handle!(PaintTool, edit_view, ViewIntent::Tool(Tool::Paint)))
        .on_action(handle!(ToggleSnap, edit_view, ViewIntent::Snap))
        .on_action(handle!(ToggleNoOverlap, edit_view, ViewIntent::NoOverlap))
        .on_action(cx.listener(|app, action: &SetGrid, w, cx| {
            app.edit_view(ViewIntent::Grid(action.grid), w, cx)
        }))
        .on_action(cx.listener(|app, action: &SetRulerUnit, w, cx| {
            app.edit_view(ViewIntent::RulerUnit(action.unit), w, cx)
        }))
        .on_action(cx.listener(|app, action: &SetAxisScale, w, cx| {
            app.edit_view(ViewIntent::AxisScale(action.scale), w, cx)
        }))
        .on_action(cx.listener(|app, action: &SetAdaptiveSnap, w, cx| {
            app.edit_view(ViewIntent::Adaptive(action.enabled), w, cx)
        }))
        .on_action(handle!(ZoomIn, edit_view, ViewIntent::Zoom(1)))
        .on_action(handle!(ZoomOut, edit_view, ViewIntent::Zoom(-1)))
        .on_action(handle!(ResetZoom, edit_view, ViewIntent::Zoom(0)))
        .on_action(handle!(
            TallerTracks,
            edit_view,
            ViewIntent::StepHeight(true)
        ))
        .on_action(handle!(
            ShorterTracks,
            edit_view,
            ViewIntent::StepHeight(false)
        ))
        .on_action(cx.listener(|app, action: &SetLaneHeight, w, cx| {
            app.edit_view(ViewIntent::LaneHeight(action.height), w, cx)
        }))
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
        .on_action(cx.listener(|app, _: &BounceSelection, w, cx| app.bounce_selection(w, cx)))
        .on_action(cx.listener(|app, _: &MuteParts, w, cx| app.toggle_parts(w, cx)))
        .on_action(cx.listener(|app, _: &EditFileTempo, w, cx| app.open_file_tempo(w, cx)))
        .on_action(cx.listener(|app, _: &EditClipSpeed, w, cx| app.open_clip_speed(w, cx)))
        .on_action(cx.listener(|app, _: &DetectTempo, w, cx| {
            app.run_tempo_command(TempoCommand::Detect, w, cx)
        }))
        .on_action(cx.listener(|app, _: &ExtractTempo, w, cx| {
            app.run_tempo_command(TempoCommand::Extract, w, cx)
        }))
        .on_action(cx.listener(|app, _: &FitBarToTime, w, cx| {
            app.run_tempo_command(TempoCommand::FitBar, w, cx)
        }))
        .on_action(cx.listener(|app, _: &FitClipToTime, w, cx| {
            app.run_tempo_command(TempoCommand::FitClip, w, cx)
        }))
        .on_action(cx.listener(|app, _: &DefineFileTempo, w, cx| {
            app.run_tempo_command(TempoCommand::DefineFile, w, cx)
        }))
        .on_action(cx.listener(|app, _: &BounceTracks, w, cx| {
            if app.clip_actions_allowed(w, cx) && !app.automation_focused(w, cx) {
                app.open_print(PrintRequest::Bounce, app.selected, None, w, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_modifiers_changed(cx.listener(|app, event: &ModifiersChangedEvent, _, _| {
            app.reset_zoom_wheel(event.modifiers);
        }))
    }

    fn clip_actions_allowed(&self, w: &Window, cx: &App) -> bool {
        self.clip_input_allowed(w, cx) && !self.time.gesturing()
    }

    /// The only subject of tempo analysis: one selected WAV clip whose file is online.
    pub(crate) fn tempo_analysis_target(&self) -> Option<&Clip> {
        let Selection::Clips(ids) = self.editable_selection()? else {
            return None;
        };
        self.timing_clip().filter(|clip| {
            ids.as_slice() == [clip.id()] && self.tempo_command_fits(TempoCommand::Detect, clip)
        })
    }

    /// Whether `command` can act on this WAV clip once it is the selected one.
    fn tempo_command_fits(&self, command: TempoCommand, clip: &Clip) -> bool {
        match command {
            TempoCommand::Detect | TempoCommand::Extract => {
                matches!(clip.material(), Material::Wav(media)
                    if self.session.media(*media).is_some_and(|media| !media.is_offline()))
            }
            // A file tempo only changes the length of a clip that stretches to the song.
            TempoCommand::DefineFile => self
                .session
                .channel(clip.channel())
                .is_some_and(|track| track.tempo_mode() == AudioTempo::Stretch),
            TempoCommand::FitBar | TempoCommand::FitClip => true,
        }
    }

    fn tempo_command_available(&self, command: TempoCommand) -> bool {
        !self.session.is_demo()
            && match command {
                TempoCommand::Detect | TempoCommand::Extract => {
                    self.tempo_analysis_target().is_some()
                }
                TempoCommand::FitClip | TempoCommand::DefineFile => self
                    .timing_clip()
                    .is_some_and(|clip| self.tempo_command_fits(command, clip)),
                TempoCommand::FitBar => true,
            }
    }

    fn run_tempo_command(&mut self, command: TempoCommand, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) || self.automation_focused(w, cx) {
            cx.propagate();
            return;
        }
        if !self.tempo_command_available(command) {
            return;
        }
        match command {
            TempoCommand::Detect => self.show_tempo_analysis(TempoOperation::Detect, w, cx),
            TempoCommand::Extract => self.show_tempo_analysis(TempoOperation::Extract, w, cx),
            TempoCommand::FitBar => self.open_bar_fit(w, cx),
            TempoCommand::FitClip => self.open_clip_fit(false, None, w, cx),
            TempoCommand::DefineFile => self.open_clip_fit(true, None, w, cx),
        }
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
            ViewIntent::NoOverlap => {
                editing.no_overlap = !editing.no_overlap;
                cx.notify();
            }
            ViewIntent::Grid(grid) => self.set_grid(grid, w, cx),
            ViewIntent::RulerUnit(unit) => self.set_ruler_unit(unit, cx),
            ViewIntent::AxisScale(scale) => self.set_axis_scale(scale, w, cx),
            ViewIntent::Adaptive(enabled) => self.set_adaptive_snap(enabled, w, cx),
            ViewIntent::Zoom(direction) => self.zoom_timeline(direction, w, cx),
            ViewIntent::StepHeight(taller) => self.step_lane_height(taller, w, cx),
            ViewIntent::LaneHeight(height) => self.change_lane_height(height, w, cx),
        }
        let editing = self.clip_edit.as_ref().expect("audio editing is enabled");
        if !self.automation_focused(w, cx) {
            self.timeline_action_target(editing, w, cx).focus(w, cx);
        }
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

    /// The selected clips if all are MIDI, and whether all of them are muted.
    fn selected_parts(&self) -> Option<(&[ClipId], bool)> {
        let Some(Selection::Clips(ids)) = self.editable_selection() else {
            return None;
        };
        let mut muted = true;
        for &id in ids {
            let clip = self.time.clip(id).filter(|clip| clip.is_midi())?;
            muted &= clip.muted();
        }
        Some((ids, muted))
    }

    fn bounce_selection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) || self.automation_focused(w, cx) {
            cx.propagate();
            return;
        }
        match self.editable_selection() {
            Some(Selection::Clips(ids)) => self.bounce_clips(ids.clone(), w, cx),
            Some(Selection::Range { .. }) => {
                self.error = Some(print::SELECT_CLIPS.into());
                cx.notify();
            }
            None => {}
        }
    }

    /// Mutes the selected parts, or brings them back if none of them plays.
    fn toggle_parts(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.clip_actions_allowed(w, cx) || self.automation_focused(w, cx) {
            cx.propagate();
            return;
        }
        let Some((ids, muted)) = self.selected_parts() else {
            return;
        };
        match PrintEdit::mute_parts(&self.session, ids, !muted) {
            Ok(edit) => self.execute(Command::Print(Box::new(edit)), w, cx),
            Err(error) => self.report_clip_error(error, cx),
        }
    }

    pub(crate) fn clip_selection(&self) -> Option<&Selection> {
        self.clip_edit.as_ref()?.selection.as_ref()
    }

    /// Whether placed audio layers over existing clips rather than replacing them.
    pub(crate) fn audio_layers(&self) -> bool {
        self.clip_edit
            .as_ref()
            .is_none_or(|editing| !editing.no_overlap)
    }

    pub(crate) fn clip_request(&self, operation: Operation) -> ClipEdit {
        ClipEdit::new(&self.session, operation).with_layers(self.audio_layers())
    }

    fn trim_target(&self) -> Option<ClipId> {
        match self.clip_selection()? {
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
        if self.automation_focused(w, cx) {
            return;
        }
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
            Ok(Some(operation)) => self.request_clip_edit(self.clip_request(operation), w, cx),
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

    fn step_edit_time(&self, at: Time, later: bool, midi: bool) -> Result<Time, EditError> {
        let view = self.time.viewport();
        let tempo = self.session.tempo();
        if view.snap_enabled {
            tempo
                .time_at(
                    view.arrange_grid()
                        .next_beat(tempo.beat_at(at), later, tempo),
                )
                .map_err(|_| EditError::ClipBounds)
        } else if midi {
            let pulse = tempo.pulse_at(at).map_err(|_| EditError::ClipBounds)?;
            let next = pulse
                .checked_add_signed(if later { 1 } else { -1 })
                .ok_or(EditError::ClipBounds)?;
            tempo.time_at_pulse(next).map_err(|_| EditError::ClipBounds)
        } else {
            let step = (TICKS_PER_SECOND / 1_000) as i64;
            at.ticks()
                .checked_add_signed(if later { step } else { -step })
                .map(Time::from_ticks)
                .ok_or(EditError::ClipBounds)
        }
    }

    fn move_target(
        &self,
        group: ClipGroup,
        direction: Direction,
    ) -> Result<(Time, ChannelId), EditError> {
        let rows = self.time.tracks();
        let (at, top) = match direction {
            Direction::Earlier | Direction::Later => {
                let midi = rows[group.top..=group.bottom].iter().all(|id| {
                    self.session
                        .channel(*id)
                        .is_some_and(foil_project::session::Channel::is_instrument)
                });
                let at =
                    self.step_edit_time(group.start, matches!(direction, Direction::Later), midi)?;
                if at > group.start {
                    group
                        .end
                        .checked_add(Time::from_ticks(at.ticks() - group.start.ticks()))
                        .map_err(|_| EditError::ClipBounds)?;
                }
                (at, group.top)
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
        if self.automation_focused(w, cx) {
            return;
        }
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
                let end = self
                    .session
                    .tempo()
                    .time_at(self.time.viewport().pan_end())
                    .unwrap_or(Time::from_ticks(u64::MAX));
                let later = matches!(direction, Direction::Later);
                let midi = self
                    .session
                    .channel(track)
                    .is_some_and(foil_project::session::Channel::is_instrument);
                ends.active.1 = self
                    .step_edit_time(time, later, midi)
                    .unwrap_or(if later { end } else { Time::ZERO })
                    .min(end);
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
