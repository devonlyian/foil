//! The Live rack panel: a song's vocal preset, the Talk preset, their scenes, the plug-in approval
//! of a set and the plug-in windows.

mod copy;
mod editor;
mod inserts;
mod params;
mod pitch;
mod scenes;

use std::collections::{BTreeMap, BTreeSet};

use foil_project::session::{
    effects::BuiltInEffect,
    routing::{PluginKey, PluginState},
};

use super::*;
use crate::theme::{self, palette};

use editor::{EditorSession, Staged};
use inserts::Scan;
use params::{Field, Numeric, ParamDraft, Scope};

/// What the panel shows and edits.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Target {
    /// The song whose preset is loaded.
    #[default]
    Current,
    /// Another song's preset, edited without loading it.
    Song(SongId),
    Talk,
}

/// The preset a draft was made for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Talk,
    Song(SongId),
}

/// Why a preset can't be prepared yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RackGate {
    /// An external plug-in was not approved since this set was opened.
    Approval,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Slot(SlotId),
    Scene(SceneId),
}

#[derive(Default)]
pub(crate) struct RackState {
    pitch: pitch::Panel,
    target: Target,
    /// The scene being edited of a song that is not loaded.
    draft_scene: Option<Scene>,
    params: Option<ParamDraft>,
    confirm: Option<Confirm>,
    name_edit: Option<scenes::NameEdit>,
    numeric: BTreeMap<Field, Numeric>,
    /// Keys of external plug-ins the user allowed to load, for this opening of the set only.
    approved: Vec<PluginKey>,
    excluded: BTreeSet<SlotId>,
    picker: Option<inserts::Picker>,
    scan: Option<Scan>,
    catalogue: Option<inserts::Found>,
    editor: Option<EditorSession>,
    staged: Option<Staged>,
    return_focus: Option<FocusHandle>,
}

impl RackState {
    /// Play, the mic and document work wait for an open plug-in window.
    pub(crate) fn busy(&self) -> bool {
        self.editor.is_some() || self.pitch.mapping.busy()
    }

    pub(crate) fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    pub(crate) fn talk_open(&self) -> bool {
        self.target == Target::Talk
    }

    /// Drops an open plug-in window and what it has not reported; the slot keeps its saved
    /// settings. Settings a closed window left still wait to be applied.
    pub(crate) fn cancel_editor(&mut self) {
        self.pitch.mapping.cancel();
        self.editor = None;
    }

    /// The preset to prepare: without the slots left out this time, and only once every plug-in in it
    /// was approved.
    pub(crate) fn preset_to_load(&self, preset: &SongPreset) -> Result<SongPreset, RackGate> {
        let mut loaded = preset.clone();
        for slot in preset.inserts() {
            if self.excluded.contains(&slot.id) {
                loaded = loaded.without_slot(slot.id).unwrap_or(loaded);
            }
        }
        if loaded
            .inserts()
            .iter()
            .any(|slot| slot.is_external() && !self.approved.contains(slot.plugin.key()))
        {
            return Err(RackGate::Approval);
        }
        Ok(loaded)
    }

    fn close_layers(&mut self) {
        self.pitch = pitch::Panel::default();
        self.params = None;
        self.confirm = None;
        self.name_edit = None;
        self.picker = None;
        self.draft_scene = None;
    }

    fn approve(&mut self, key: &PluginKey) {
        if !self.approved.contains(key) {
            self.approved.push(key.clone());
        }
    }
}

/// The parts of a song preset, to change some of them and build it again.
struct Parts {
    pitch: PitchEngine,
    inserts: Vec<RackSlot>,
    reverb: PluginState,
    delay: PluginState,
    initial_scene: SceneId,
    scenes: Vec<Scene>,
}

fn element(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    cx: &mut Context<FoilApp>,
    click: impl Fn(&mut FoilApp, &mut Window, &mut Context<FoilApp>) + 'static,
) -> AnyElement {
    live_button(id, label, selected, enabled, click, cx).into_any_element()
}

fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(theme::LABEL_SIZE)
        .text_color(palette(cx).caption)
        .child(text.into())
}

fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::BODY_SIZE)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

fn column() -> Div {
    crate::arrange::column().gap_2().min_w_0()
}

fn row() -> Div {
    crate::arrange::row().gap_1().min_w_0()
}

impl FoilApp {
    /// A plug-in window's result is not part of the saved set until Apply succeeds.
    pub(super) fn live_plugin_decision_pending(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.live.rack.staged.is_none() {
            return false;
        }
        if self.live.rack.target == Target::Talk {
            self.show_live_rack_target(Target::Current, window, cx);
        } else {
            self.live_show_rack(window, cx);
        }
        self.live_notice(copy::APPLY_FIRST.text(cx), cx);
        true
    }

    pub(crate) fn open_live_talk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_live_rack_target(Target::Talk, window, cx);
    }

    pub(crate) fn open_live_song_settings(
        &mut self,
        id: SongId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.live.active.as_ref().is_some_and(|song| song.id == id);
        let target = if current {
            Target::Current
        } else {
            Target::Song(id)
        };
        self.show_live_rack_target(target, window, cx);
    }

    fn show_live_rack_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live.rack.return_focus = window.focused(cx);
        self.live.rack.close_layers();
        self.live.rack.target = target;
        self.live_show_rack(window, cx);
        cx.notify();
    }

    /// Closes the topmost layer of the panel for Esc. `false` when there is none.
    pub(crate) fn close_live_rack_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let rack = &mut self.live.rack;
        if rack.confirm.take().is_some() || rack.name_edit.take().is_some() {
            cx.notify();
            return true;
        }
        if rack.params.take().is_none() && rack.picker.take().is_none() {
            if rack.pitch.open {
                self.dismiss_pitch(window, cx);
                return true;
            }
            if rack.target == Target::Current {
                return false;
            }
            rack.close_layers();
            rack.target = Target::Current;
        }
        self.restore_live_rack_focus(window, cx);
        cx.notify();
        true
    }

    fn restore_live_rack_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.live.rack.return_focus.clone() {
            Some(focus) => focus.focus(window, cx),
            None => self.live.focus.focus(window, cx),
        }
    }

    /// The song whose preset and scenes are edited. The Talk editor leaves the current song's
    /// scenes in reach.
    fn live_rack_song(&self) -> Option<&LiveSong> {
        let id = match self.live.rack.target {
            Target::Current | Target::Talk => self.live.active.as_ref()?.id,
            Target::Song(id) => id,
        };
        self.live.set()?.song(id)
    }

    fn live_rack_is_current(&self, song: SongId) -> bool {
        self.live
            .active
            .as_ref()
            .is_some_and(|active| active.id == song)
    }

    /// Whose inserts and settings the panel shows.
    fn live_rack_owner(&self) -> Option<Owner> {
        if self.live.rack.target == Target::Talk {
            Some(Owner::Talk)
        } else {
            self.live_rack_song().map(|song| Owner::Song(song.id()))
        }
    }

    /// The scene the faders show: the one playing, or a draft for a song that is not loaded.
    fn live_rack_scene(&self) -> Option<Scene> {
        self.live_rack_scene_ref().cloned()
    }

    fn live_rack_scene_ref(&self) -> Option<&Scene> {
        let song = self.live_rack_song()?;
        if let Some(active) = self.live.active.as_ref()
            && active.id == song.id()
        {
            return Some(&active.scene);
        }
        let preset = song.preset();
        self.live
            .rack
            .draft_scene
            .as_ref()
            .filter(|draft| preset.scene(draft.id).is_some())
            .or_else(|| preset.scene(preset.initial_scene()))
    }

    /// Drops what was typed or chosen for a preset or scene the panel no longer shows, so that
    /// none of it can reach another one.
    fn retire_live_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stale: Vec<Field> = self
            .live
            .rack
            .numeric
            .iter()
            .filter(|(field, control)| self.live_field_scope(**field) != Some(control.scope))
            .map(|(field, _)| *field)
            .collect();
        let owner = self.live_rack_owner();
        let song = self.live_rack_song().map(LiveSong::id);
        let rack = &mut self.live.rack;
        let mut refocus = false;
        rack.pitch.mapping.retire(song);
        if rack.pitch.open && rack.pitch.song != song {
            rack.pitch = pitch::Panel::default();
        }
        for field in stale {
            if let Some(control) = rack.numeric.remove(&field) {
                refocus |= control.input.focus_handle(cx).is_focused(window);
            }
        }
        if rack
            .params
            .as_ref()
            .is_some_and(|draft| Some(draft.owner) != owner)
        {
            rack.params = None;
            rack.return_focus = None;
        }
        if let Some(picker) = rack.picker.take_if(|picker| Some(picker.owner) != owner) {
            refocus |= picker.filter.focus_handle(cx).is_focused(window);
            rack.return_focus = None;
        }
        if let Some(edit) = rack.name_edit.take_if(|edit| Some(edit.song) != song) {
            refocus |= edit.input.focus_handle(cx).is_focused(window);
        }
        // The focused field is gone with its draft.
        if refocus {
            self.live.focus.focus(window, cx);
        }
    }

    /// Recalls or changes levels and switches without touching the document.
    fn set_live_rack_scene(&mut self, scene: Scene, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.live_rack_song().map(LiveSong::id) else {
            return;
        };
        if self.live_rack_is_current(id) {
            self.live_set_scene(scene, window, cx);
        } else {
            self.live.rack.draft_scene = Some(scene);
            self.prepare_pitch_fields(window, cx);
        }
        cx.notify();
    }

    /// Changes the saved preset of the panel's song.
    fn change_live_preset(
        &mut self,
        change: impl FnOnce(&mut Parts),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(song) = self.live_rack_song().cloned() else {
            return;
        };
        self.change_live_song_preset(song, change, window, cx);
    }

    fn change_live_song_preset(
        &mut self,
        song: LiveSong,
        change: impl FnOnce(&mut Parts),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preset = song.preset();
        let mut parts = Parts {
            pitch: preset.pitch().clone(),
            inserts: preset.inserts().to_vec(),
            reverb: preset.reverb().clone(),
            delay: preset.delay().clone(),
            initial_scene: preset.initial_scene(),
            scenes: preset.scenes().to_vec(),
        };
        change(&mut parts);
        if let Some(id) = parts.pitch.slot()
            && preset
                .inserts()
                .iter()
                .find(|slot| slot.id == id)
                .map(|slot| slot.plugin.key())
                != parts
                    .inserts
                    .iter()
                    .find(|slot| slot.id == id)
                    .map(|slot| slot.plugin.key())
        {
            if self.pitch_unsaved(&song) {
                self.live_notice(copy::SAVE_PITCH_FIRST.text(cx), cx);
                return;
            }
            parts.pitch = PitchEngine::None;
            for scene in &mut parts.scenes {
                scene.bypassed.insert(id);
                scene.pitch.enabled = false;
            }
        }
        // A removed slot leaves every bypass list.
        let slots: BTreeSet<SlotId> = parts.inserts.iter().map(|slot| slot.id).collect();
        for scene in &mut parts.scenes {
            scene.bypassed.retain(|id| slots.contains(id));
        }
        match SongPreset::new(
            parts.inserts,
            parts.reverb,
            parts.delay,
            parts.initial_scene,
            parts.scenes,
        )
        .and_then(|preset| preset.with_pitch(parts.pitch))
        {
            Ok(preset) => {
                self.live_change(
                    LiveChange::ReplaceSong(song.with_preset(preset)),
                    window,
                    cx,
                );
            }
            Err(error) => self.live_notice(error, cx),
        }
    }

    fn live_talk(&self) -> Option<&TalkPreset> {
        match self.live.set()?.talk() {
            VocalPreset::Talk(talk) => Some(talk),
            VocalPreset::Song(_) => None,
        }
    }

    fn change_live_talk(
        &mut self,
        change: impl FnOnce(&mut Vec<RackSlot>, &mut f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(talk) = self.live_talk() else {
            return;
        };
        let mut inserts = talk.inserts().to_vec();
        let mut mic_db = talk.mic_db();
        change(&mut inserts, &mut mic_db);
        match TalkPreset::new(inserts, mic_db) {
            Ok(talk) => {
                self.live_change(LiveChange::SetTalk(VocalPreset::Talk(talk)), window, cx);
            }
            Err(error) => self.live_notice(error, cx),
        }
    }

    pub(crate) fn render_live_rack(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.retire_live_drafts(window, cx);
        if self.live.rack.target == Target::Talk {
            return self.render_live_talk(window, cx);
        }
        // A selection refused for want of approval asks for it here, above the preset still in use.
        let blocked = (self.live.rack.target == Target::Current)
            .then(|| self.live.playback.blocked())
            .flatten()
            .and_then(|id| self.live.set()?.song(id))
            .cloned();
        let approval = blocked.and_then(|song| self.render_live_approval(&song, window, cx));
        let Some(song) = self.live_rack_song().cloned() else {
            // The edited song left the set.
            self.live.rack.target = Target::Current;
            return column()
                .children(self.render_live_editor_state(cx))
                .children(approval)
                .child(caption(copy::NO_SONG.text(cx), cx))
                .child(row().child(element(
                    "live-rack-talk",
                    copy::TALK_PRESET_OPEN.text(cx),
                    false,
                    self.live.document.is_some(),
                    cx,
                    |app, window, cx| app.open_live_talk(window, cx),
                )))
                .into_any_element();
        };
        let current = self.live_rack_is_current(song.id());
        let name: SharedString = song.name().to_owned().into();
        let close = if self.live.rack.target == Target::Current {
            element(
                "live-rack-talk",
                copy::TALK_PRESET_OPEN.text(cx),
                false,
                true,
                cx,
                |app, window, cx| app.open_live_talk(window, cx),
            )
        } else {
            element(
                "live-rack-done",
                copy::DONE.text(cx),
                false,
                true,
                cx,
                |app, window, cx| {
                    app.live.rack.close_layers();
                    app.close_live_rack_layer(window, cx);
                },
            )
        };
        column()
            .child(
                row()
                    .justify_between()
                    .child(
                        crate::arrange::column()
                            .min_w_0()
                            .child(caption(copy::PRESET.text(cx), cx))
                            .child(heading(name).truncate()),
                    )
                    .child(close),
            )
            .when(!current, |panel| {
                panel.child(caption(copy::SETTINGS_NOTE.text(cx), cx))
            })
            .children(self.render_live_editor_state(cx))
            .map(|panel| match approval {
                Some(approval) => panel.child(approval),
                None => panel.children(self.render_live_approval(&song, window, cx)),
            })
            .child(self.render_live_pitch(&song, window, cx))
            .child(self.render_live_inserts(&song, window, cx))
            .children(self.render_live_picker(window, cx))
            .children(self.render_live_params(window, cx))
            .into_any_element()
    }

    fn render_live_talk(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(mic_db) = self.live_talk().map(TalkPreset::mic_db) else {
            return column().into_any_element();
        };
        let can_edit = self.live_can_edit();
        column()
            .child(
                row()
                    .justify_between()
                    .child(heading(copy::TALK_PRESET.text(cx)))
                    .child(element(
                        "live-rack-done",
                        copy::DONE.text(cx),
                        false,
                        true,
                        cx,
                        |app, window, cx| {
                            app.live.rack.params = None;
                            app.live.rack.confirm = None;
                            app.close_live_rack_layer(window, cx);
                        },
                    )),
            )
            .child(caption(copy::TALK_NOTE.text(cx), cx))
            .when(!can_edit, |panel| {
                panel.child(caption(copy::STOP_TO_EDIT.text(cx), cx))
            })
            .child(self.live_numeric(
                (Field::Talk, Scope::Talk),
                copy::MIC_GAIN.text(cx),
                (params::GAIN, mic_db),
                can_edit,
                window,
                cx,
            ))
            .child(self.render_live_talk_inserts(window, cx))
            .children(self.render_live_params(window, cx))
            .into_any_element()
    }
}

/// Whether `effect` can be added to a rack of these slots.
fn talk_has(inserts: &[RackSlot], effect: BuiltInEffect) -> bool {
    inserts
        .iter()
        .any(|slot| slot.plugin.key().built_in() == Some(effect))
}
