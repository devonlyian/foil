//! Scenes: the levels, mutes and sends of one, and saving, naming and deleting them.

use gpui_kit::component::input::{InputEvent, InputState};

use super::*;
use crate::live::selection::rebase_pitch;
use foil_project::session::routing::SEND_SILENCE_DB;

/// The name field of a new scene, or of the one being renamed.
pub(super) struct NameEdit {
    pub(super) song: SongId,
    scene: Option<SceneId>,
    pub(super) input: Entity<InputState>,
    _subscription: Subscription,
}

#[derive(Clone)]
enum SceneChoice {
    Rename(SceneId),
    Start(SceneId),
    Delete(SceneId),
}

impl FoilApp {
    pub(crate) fn render_live_scenes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.retire_live_drafts(window, cx);
        let (Some(song), Some(scene)) = (self.live_rack_song().cloned(), self.live_rack_scene())
        else {
            return column().into_any_element();
        };
        let preset = song.preset();
        let stored = preset.scene(scene.id);
        let changed = stored.is_some_and(|stored| *stored != self.keeping_excluded(&scene, stored));
        let mut chips = row().flex_wrap();
        for saved in preset.scenes() {
            let id = saved.id;
            let mut label = saved.name.to_string();
            if id == preset.initial_scene() {
                label = format!("{label} · {}", copy::IS_START.text(cx));
            }
            chips = chips.child(element(
                SharedString::from(format!("live-scene-{}", id.0)),
                label,
                id == scene.id,
                true,
                cx,
                move |app, window, cx| app.recall_live_scene(id, window, cx),
            ));
        }
        let id = scene.id;
        let choices = vec![
            (
                copy::RENAME.text(cx).to_owned(),
                false,
                Some(SceneChoice::Rename(id)),
            ),
            (
                copy::START_SCENE.text(cx).to_owned(),
                id == preset.initial_scene(),
                (id != preset.initial_scene()).then_some(SceneChoice::Start(id)),
            ),
            (
                copy::DELETE_SCENE.text(cx).to_owned(),
                false,
                (preset.scenes().len() > 1).then_some(SceneChoice::Delete(id)),
            ),
        ];
        let actions = row()
            .flex_wrap()
            .child(element(
                "live-scene-save",
                copy::SAVE_SCENE.text(cx),
                false,
                changed,
                cx,
                |app, window, cx| app.save_live_scene(window, cx),
            ))
            .child(element(
                "live-scene-new",
                copy::NEW_SCENE.text(cx),
                false,
                preset.scenes().len() < MAX_SCENES,
                cx,
                |app, window, cx| app.name_live_scene(None, window, cx),
            ))
            .child(
                crate::output::choice_button(
                    crate::arrange::button("live-scene-more", copy::MORE.text(cx)),
                    copy::MORE.text(cx).to_owned(),
                    choices,
                    false,
                    FoilApp::live_scene_choice,
                    cx,
                )
                .into_any_element(),
            );
        let confirm = match self.live.rack.confirm {
            Some(Confirm::Scene(id)) if preset.scene(id).is_some() => Some(
                row()
                    .flex_wrap()
                    .child(caption(copy::DELETE_QUESTION.text(cx), cx))
                    .child(element(
                        "live-scene-delete",
                        copy::DELETE.text(cx),
                        false,
                        true,
                        cx,
                        move |app, window, cx| app.delete_live_scene(id, window, cx),
                    ))
                    .child(element(
                        "live-scene-keep",
                        copy::CANCEL.text(cx),
                        false,
                        true,
                        cx,
                        |app, _, cx| {
                            app.live.rack.confirm = None;
                            cx.notify();
                        },
                    )),
            ),
            Some(_) | None => None,
        };
        let name_edit = self.live.rack.name_edit.as_ref().map(|edit| {
            crate::arrange::text_input(&edit.input, cx).aria_label(copy::SCENE_NAME.text(cx))
        });
        let name_edit = name_edit.map(|input| {
            row()
                .child(div().flex_1().min_w_0().child(input))
                .child(element(
                    "live-scene-name-save",
                    copy::SAVE.text(cx),
                    false,
                    true,
                    cx,
                    |app, window, cx| app.commit_live_scene_name(window, cx),
                ))
                .child(element(
                    "live-scene-name-cancel",
                    copy::CANCEL.text(cx),
                    false,
                    true,
                    cx,
                    |app, _, cx| {
                        app.live.rack.name_edit = None;
                        cx.notify();
                    },
                ))
        });
        // The panel may show a song other than the one in use.
        let other = (!self.live_rack_is_current(song.id())).then(|| song.name().to_owned());
        let scope = Scope::Scene(song.id(), scene.id);
        column()
            .child(heading(copy::SCENES.text(cx)))
            .children(other.map(|name| caption(name, cx)))
            .child(chips)
            .when(changed, |panel| {
                panel.child(caption(copy::UNSAVED.text(cx), cx))
            })
            .child(actions)
            .children(confirm)
            .children(name_edit)
            .child(self.live_fader(
                (Field::Mic, scope),
                copy::MIC_GAIN.text(cx),
                scene.mic_db,
                scene.mic_muted,
                window,
                cx,
            ))
            .child(self.live_fader(
                (Field::Backing, scope),
                copy::BACKING_GAIN.text(cx),
                scene.backing_db,
                scene.backing_muted,
                window,
                cx,
            ))
            .child(self.live_send_control(
                Field::Reverb,
                scope,
                copy::REVERB_SEND.text(cx),
                scene.reverb_send_db,
                window,
                cx,
            ))
            .child(self.live_send_control(
                Field::Delay,
                scope,
                copy::DELAY_SEND.text(cx),
                scene.delay_send_db,
                window,
                cx,
            ))
            .into_any_element()
    }

    fn live_fader(
        &mut self,
        (field, scope): (Field, Scope),
        label: &'static str,
        db: f32,
        muted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = if field == Field::Mic {
            "live-mute-mic"
        } else {
            "live-mute-backing"
        };
        row()
            .child(div().flex_1().min_w_0().child(self.live_numeric(
                (field, scope),
                label,
                (params::GAIN, db),
                true,
                window,
                cx,
            )))
            .child(element(
                id,
                copy::MUTE.text(cx),
                muted,
                true,
                cx,
                move |app, window, cx| {
                    let Some(mut scene) = app.live_rack_scene() else {
                        return;
                    };
                    if field == Field::Mic {
                        scene.mic_muted = !scene.mic_muted;
                    } else {
                        scene.backing_muted = !scene.backing_muted;
                    }
                    app.set_live_rack_scene(scene, window, cx);
                },
            ))
    }

    fn live_send_control(
        &mut self,
        field: Field,
        scope: Scope,
        label: &'static str,
        db: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let on = db != SEND_SILENCE_DB;
        let (id, text) = match (field == Field::Reverb, on) {
            (true, true) => ("live-send-reverb", copy::SEND_ON),
            (true, false) => ("live-send-reverb", copy::SEND_OFF),
            (false, true) => ("live-send-delay", copy::SEND_ON),
            (false, false) => ("live-send-delay", copy::SEND_OFF),
        };
        let shown = if on { db } else { MIN_GAIN_DB };
        row()
            .child(div().flex_1().min_w_0().child(self.live_numeric(
                (field, scope),
                label,
                (params::SEND, shown),
                on,
                window,
                cx,
            )))
            .child(element(
                id,
                text.text(cx),
                on,
                true,
                cx,
                move |app, window, cx| {
                    let Some(mut scene) = app.live_rack_scene() else {
                        return;
                    };
                    let send = if field == Field::Reverb {
                        &mut scene.reverb_send_db
                    } else {
                        &mut scene.delay_send_db
                    };
                    *send = if *send == SEND_SILENCE_DB {
                        -12.
                    } else {
                        SEND_SILENCE_DB
                    };
                    app.set_live_rack_scene(scene, window, cx);
                },
            ))
    }

    fn recall_live_scene(&mut self, id: SceneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self
            .live_rack_song()
            .and_then(|song| song.preset().scene(id))
            .cloned()
        else {
            return;
        };
        self.live.rack.confirm = None;
        self.set_live_rack_scene(scene, window, cx);
    }

    /// The temporary scene of `song`: the one playing, or the draft of a song not loaded.
    fn live_temporary_scene(&self, song: SongId) -> Option<&Scene> {
        match &self.live.active {
            Some(active) if active.id == song => Some(&active.scene),
            _ => self.live.rack.draft_scene.as_ref(),
        }
    }

    /// Whether replacing the corrector of `old` with that of `new` would drop unsaved pitch
    /// settings of the temporary scene.
    pub(in crate::live) fn live_pitch_unsaved(
        &self,
        song: SongId,
        old: &SongPreset,
        new: &SongPreset,
    ) -> bool {
        let Some(scene) = self.live_temporary_scene(song) else {
            return false;
        };
        let Some(stored) = old.scene(scene.id) else {
            return false;
        };
        scene.pitch != stored.pitch
            || [old.pitch().slot(), new.pitch().slot()]
                .into_iter()
                .flatten()
                .filter(|slot| !self.live.rack.excluded.contains(slot))
                .any(|slot| scene.bypassed.contains(&slot) != stored.bypassed.contains(&slot))
    }

    /// Carries a replaced corrector into the draft scene of a song that is not loaded.
    pub(in crate::live) fn rebase_live_draft(&mut self, old: &SongPreset, new: &SongPreset) {
        if let Some(draft) = &mut self.live.rack.draft_scene
            && old.scene(draft.id).is_some()
        {
            rebase_pitch(draft, old, new);
        }
    }

    /// `scene` as it would be saved over `stored`: a left-out slot keeps its saved bypass, and a
    /// left-out pitch corrector its saved settings.
    fn keeping_excluded(&self, scene: &Scene, stored: &Scene) -> Scene {
        let mut saved = scene.clone();
        saved.name = stored.name.clone();
        if self
            .live_rack_song()
            .and_then(|song| song.preset().pitch().slot())
            .is_some_and(|slot| self.live.rack.excluded.contains(&slot))
        {
            saved.pitch = stored.pitch;
        }
        for id in &self.live.rack.excluded {
            if stored.bypassed.contains(id) {
                saved.bypassed.insert(*id);
            } else {
                saved.bypassed.remove(id);
            }
        }
        saved
    }

    pub(super) fn save_live_scene(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(scene), Some(song)) = (self.live_rack_scene(), self.live_rack_song()) else {
            return;
        };
        let Some(stored) = song.preset().scene(scene.id) else {
            return;
        };
        let saved = self.keeping_excluded(&scene, stored);
        self.change_live_preset(
            |parts| {
                if let Some(old) = parts.scenes.iter_mut().find(|old| old.id == saved.id) {
                    *old = saved;
                }
            },
            window,
            cx,
        );
    }

    fn live_scene_choice(
        &mut self,
        choice: SceneChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match choice {
            SceneChoice::Rename(id) => self.name_live_scene(Some(id), window, cx),
            SceneChoice::Start(id) => {
                self.change_live_preset(|parts| parts.initial_scene = id, window, cx);
            }
            SceneChoice::Delete(id) => self.live.rack.confirm = Some(Confirm::Scene(id)),
        }
        cx.notify();
    }

    fn delete_live_scene(&mut self, id: SceneId, window: &mut Window, cx: &mut Context<Self>) {
        self.live.rack.confirm = None;
        let Some(preset) = self.live_rack_song().map(|song| song.preset().clone()) else {
            return;
        };
        let Some(first) = preset.scenes().iter().find(|scene| scene.id != id) else {
            return;
        };
        let start = if preset.initial_scene() == id {
            first.id
        } else {
            preset.initial_scene()
        };
        if self.live_rack_scene().is_some_and(|scene| scene.id == id)
            && let Some(next) = preset.scene(start)
        {
            self.set_live_rack_scene(next.clone(), window, cx);
        }
        self.change_live_preset(
            |parts| {
                parts.scenes.retain(|scene| scene.id != id);
                parts.initial_scene = start;
            },
            window,
            cx,
        );
    }

    fn name_live_scene(
        &mut self,
        scene: Option<SceneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(song) = self.live_rack_song() else {
            return;
        };
        let name = scene
            .and_then(|id| song.preset().scene(id))
            .map(|scene| scene.name.to_string())
            .unwrap_or_default();
        let song = song.id();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(copy::SCENE_NAME.text(cx))
                .default_value(name)
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, |app, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                app.commit_live_scene_name(window, cx);
            }
        });
        self.live.rack.name_edit = Some(NameEdit {
            song,
            scene,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn commit_live_scene_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retire_live_drafts(window, cx);
        let Some(edit) = self.live.rack.name_edit.as_ref() else {
            return;
        };
        let id = edit.scene;
        let name = edit.input.read(cx).value();
        // Validates and trims the name the way the document does.
        let named = match Scene::new(&name) {
            Ok(scene) => scene.name,
            Err(error) => {
                self.live_notice(error, cx);
                return;
            }
        };
        let Some(current) = self.live_rack_scene() else {
            return;
        };
        self.live.rack.name_edit = None;
        match id {
            Some(id) => {
                if current.id == id {
                    let mut playing = current;
                    playing.name = named.clone();
                    self.set_live_rack_scene(playing, window, cx);
                }
                self.change_live_preset(
                    |parts| {
                        if let Some(scene) = parts.scenes.iter_mut().find(|scene| scene.id == id) {
                            scene.name = named;
                        }
                    },
                    window,
                    cx,
                );
            }
            None => {
                let mut scene = current;
                scene.id = SceneId::new();
                scene.name = named;
                let added = scene.clone();
                self.change_live_preset(|parts| parts.scenes.push(added), window, cx);
                // Only if the change was accepted.
                if self
                    .live_rack_song()
                    .is_some_and(|song| song.preset().scene(scene.id).is_some())
                {
                    self.set_live_rack_scene(scene, window, cx);
                }
            }
        }
        cx.notify();
    }
}
