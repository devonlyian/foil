//! The panel owns only drafts. A performance edit always goes through the rack scene.
mod fields;
pub(super) mod mapping;
use super::*;
use crate::live::backing::ROOTS;
use crate::messages::Message;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Main,
    Notes,
    Tone,
    Vibrato,
}
#[derive(Default)]
pub(super) struct Panel {
    pub(super) open: bool,
    pub(super) song: Option<SongId>,
    pub(super) tab: Tab,
    pub(super) mapping: mapping::Mapping,
    pub(super) manual: Option<(Option<u8>, Option<ScaleKind>)>,
    pub(super) scene: Option<SceneId>,
    engine: Option<PitchEngine>,
    applying: Option<PitchEngine>,
    focus: Option<FocusHandle>,
}
fn engine_name(engine: &PitchEngine, song: &LiveSong, cx: &App) -> String {
    match engine {
        PitchEngine::None => copy::PITCH_NONE.text(cx).into(),
        PitchEngine::BuiltIn => copy::PITCH_BUILT_IN.text(cx).into(),
        PitchEngine::External { slot, .. } => song
            .preset()
            .inserts()
            .iter()
            .find(|s| s.id == *slot)
            .map_or_else(
                || copy::MISSING.text(cx).to_owned(),
                |s| format!("{}: {}", copy::PITCH_EXTERNAL.text(cx), s.plugin.name()),
            ),
    }
}
fn note_name(midi: i32) -> String {
    format!(
        "{}{}",
        ROOTS[midi.rem_euclid(12) as usize],
        midi.div_euclid(12) - 1
    )
}
fn reading(r: PitchReading, reference: u16, cx: &App) -> String {
    let p = 69. + 12. * (r.hz * 10. / f64::from(reference)).log2();
    let input = format!(
        "{} {} ({:+.0}¢)",
        copy::PITCH_INPUT.text(cx),
        note_name(p.round() as i32),
        100. * (p - p.round())
    );
    if r.bypassed {
        format!("{input} · {}", copy::PITCH_BYPASS.text(cx))
    } else {
        format!(
            "{input} → {} {} · {} {:+.0}¢",
            copy::PITCH_TARGET.text(cx),
            note_name(r.target),
            copy::PITCH_AMOUNT_APPLIED.text(cx),
            r.cents
        )
    }
}
fn scale_label(scale: ResolvedScale, cx: &App) -> String {
    let kind = match scale.kind {
        None => Message::new("Chromatic", "반음계"),
        Some(ScaleKind::Major) => Message::new("Major", "장조"),
        Some(ScaleKind::NaturalMinor) => Message::new("Natural minor", "자연단조"),
        Some(ScaleKind::HarmonicMinor) => Message::new("Harmonic minor", "화성단조"),
        Some(ScaleKind::MelodicMinor) => Message::new("Melodic minor", "가락단조"),
    };
    let mut text = if scale.kind.is_some() {
        format!("{} {}", ROOTS[scale.root as usize], kind.text(cx))
    } else {
        kind.text(cx).to_owned()
    };
    if scale.estimated {
        text.push_str(" · ");
        text.push_str(copy::PITCH_ESTIMATED.text(cx));
    }
    text
}
impl FoilApp {
    pub(super) fn pitch_editable(&self) -> bool {
        self.live.pending.is_none()
            && self.live.playback.incoming.is_none()
            && !self.live.applying_edit()
            && self.live_rack_song().is_some_and(|s| {
                s.preset()
                    .pitch()
                    .slot()
                    .is_none_or(|id| !self.live.rack.excluded.contains(&id))
            })
    }
    pub(super) fn pitch_structure_editable(&self) -> bool {
        self.live_can_edit_plugin()
            && !self.live.busy()
            && self.live.playback.incoming.is_none()
            && self.live.rack.staged.is_none()
            && self.live.set().is_some_and(|s| !s.is_read_only())
    }
    pub(super) fn pitch_unsaved(&self, song: &LiveSong) -> bool {
        self.live_rack_scene_ref().is_some_and(|scene| {
            song.preset()
                .scene(scene.id)
                .is_some_and(|saved| saved.pitch != scene.pitch)
        })
    }
    pub(super) fn change_pitch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut PitchSettings),
    ) {
        if !self.pitch_editable() {
            return;
        }
        let (Some(mut scene), Some(song)) = (self.live_rack_scene(), self.live_rack_song()) else {
            return;
        };
        let engine = song.preset().pitch();
        if matches!(engine, PitchEngine::None) {
            return;
        }
        change(&mut scene.pitch);
        if scene.pitch.validate().is_err() {
            self.live_notice(copy::PITCH_INVALID.text(cx), cx);
            return;
        }
        if engine.validate_scene(&scene).is_err() {
            self.live_notice(copy::PITCH_INCOMPATIBLE.text(cx), cx);
            return;
        }
        self.set_live_rack_scene(scene, window, cx);
    }
    fn toggle_pitch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.rack.pitch.open {
            self.live.rack.pitch = Panel::default();
        } else {
            self.live.rack.pitch = Panel {
                open: true,
                song: self.live_rack_song().map(LiveSong::id),
                focus: window.focused(cx),
                ..Panel::default()
            };
            self.prepare_pitch_fields(window, cx);
        }
        cx.notify();
    }
    pub(super) fn dismiss_pitch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &mut self.live.rack.pitch;
        if panel.mapping.cancel() {
            self.restore_live_rack_focus(window, cx);
        } else if panel.engine.take().is_none() && panel.manual.take().is_none() {
            let previous = std::mem::take(panel);
            previous
                .focus
                .as_ref()
                .unwrap_or(&self.live.focus)
                .focus(window, cx);
        }
        cx.notify();
    }
    fn stage_engine(&mut self, engine: PitchEngine, _: &mut Window, cx: &mut Context<Self>) {
        if !self.pitch_structure_editable() {
            return;
        }
        let Some(song) = self.live_rack_song() else {
            return;
        };
        let old = song.preset().pitch();
        let changed = old != &engine && !(old.slot().is_some() && old.slot() == engine.slot());
        self.live.rack.pitch.engine = changed.then_some(engine);
        cx.notify();
    }
    fn apply_pitch_engine(
        &mut self,
        engine: PitchEngine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pitch_structure_editable() {
            return;
        }
        let Some(song) = self.live_rack_song().cloned() else {
            return;
        };
        if self.pitch_unsaved(&song) {
            self.live_notice(copy::SAVE_PITCH_FIRST.text(cx), cx);
            return;
        }
        let Ok(preset) = song.preset().clone().switch_pitch(engine.clone()) else {
            self.live_notice(copy::PITCH_INCOMPATIBLE.text(cx), cx);
            return;
        };
        self.live.rack.pitch.applying = Some(engine);
        self.live_change(
            LiveChange::ReplaceSong(song.with_preset(preset)),
            window,
            cx,
        );
    }
    pub(in crate::live) fn pitch_committed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.live_rack_song() else {
            return;
        };
        let panel = &self.live.rack.pitch;
        if panel.song != Some(song.id()) || panel.applying.as_ref() != Some(song.preset().pitch()) {
            return;
        }
        let panel = &mut self.live.rack.pitch;
        panel.applying = None;
        panel.engine = None;
        panel.manual = None;
        panel.mapping.cancel();
        panel.tab = Tab::Main;
        self.prepare_pitch_fields(window, cx);
    }
    fn pitch_summary(&self, song: &LiveSong, scene: &Scene, cx: &App) -> String {
        let engine = song.preset().pitch();
        let p = scene.pitch;
        let mut parts = vec![engine_name(engine, song, cx)];
        let managed = if let PitchEngine::External { bindings, slot } = engine {
            if self.live.rack.excluded.contains(slot) {
                return copy::EXCLUDED.text(cx).into();
            }
            parts.push(format!("{} {}", copy::PITCH_LINKS.text(cx), bindings.len()));
            bindings.iter().any(|b| b.control() == PitchControl::Root)
        } else {
            true
        };
        let resolved = p.resolve(song.media().analysis().key, song.semitones());
        if managed {
            if let Some(scale) = resolved {
                parts.push(scale_label(scale, cx));
            }
        } else {
            parts.push(copy::PITCH_ORIGINAL.text(cx).into());
        }
        let current = self.live.active.as_ref().filter(|a| a.id == song.id());
        let status = current.and_then(|a| {
            self.live
                .status
                .as_ref()
                .filter(|s| s.song == Some(a.id) && s.generation == a.generation)
        });
        if current.is_some() && (self.live.talk || status.is_some_and(|s| s.talk)) {
            parts.push(format!("{}: {}", copy::PITCH_TALK.text(cx), scene.name));
        } else if current.is_some() && !self.live.fx {
            parts.push(copy::PITCH_FX.text(cx).into());
        } else if !p.enabled {
            parts.push(copy::PITCH_BYPASS.text(cx).into());
        } else if managed && resolved.is_none() {
            parts.push(copy::PITCH_UNKNOWN.text(cx).into());
        } else if status.is_some_and(|s| s.pitch == PitchStatus::Unavailable || s.vocal_failed) {
            parts.push(copy::PITCH_ERROR.text(cx).into());
        } else if current.is_some() && matches!(engine, PitchEngine::BuiltIn) {
            let text = match status
                .filter(|s| s.mic_on && s.fx && !s.mic_muted && self.pitch_editable())
                .map(|s| s.pitch)
            {
                Some(PitchStatus::Correcting(r)) => reading(r, p.reference_tenths_hz, cx),
                _ => copy::PITCH_WAIT.text(cx).into(),
            };
            parts.push(text);
        }
        parts.join(" · ")
    }
    pub(super) fn render_live_pitch(
        &mut self,
        song: &LiveSong,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(scene) = self.live_rack_scene() else {
            return column();
        };
        let preset = song.preset();
        let engine = preset.pitch();
        let none = matches!(engine, PitchEngine::None);
        let open = self.live.rack.pitch.open;
        let mut header = row().flex_wrap().child(element(
            "live-pitch",
            if none {
                copy::CHOOSE_PITCH
            } else {
                copy::PITCH
            }
            .text(cx),
            open,
            true,
            cx,
            Self::toggle_pitch,
        ));
        if !none {
            header = header.child(element(
                "live-pitch-enable",
                if scene.pitch.enabled {
                    copy::PITCH_BYPASS
                } else {
                    copy::PITCH_ENABLE
                }
                .text(cx),
                scene.pitch.enabled,
                self.pitch_editable(),
                cx,
                |app, w, cx| app.change_pitch(w, cx, |p| p.enabled = !p.enabled),
            ));
        }
        let mut panel = column().flex_none().child(header);
        if !none {
            let text = self.pitch_summary(song, &scene, cx);
            panel = panel.child(
                caption(text.clone(), cx)
                    .id("live-pitch-reading")
                    .role(Role::Label)
                    .test_support()
                    .aria_label(text)
                    .whitespace_normal(),
            );
        }
        if !open {
            return panel;
        }
        let edit = self.pitch_structure_editable();
        let staged = self.live.rack.pitch.engine.clone();
        let choices = [PitchEngine::None, PitchEngine::BuiltIn]
            .into_iter()
            .chain(
                preset
                    .inserts()
                    .iter()
                    .filter(|s| s.is_external())
                    .map(|s| PitchEngine::External {
                        slot: s.id,
                        bindings: Arc::from([]),
                    }),
            )
            .map(|option| {
                let selected = staged.as_ref().unwrap_or(engine);
                let checked = selected == &option
                    || (option.slot().is_some() && option.slot() == selected.slot());
                (engine_name(&option, song, cx), checked, Some(option))
            })
            .collect();
        let label = engine_name(staged.as_ref().unwrap_or(engine), song, cx);
        let changed = preset
            .scene(scene.id)
            .is_some_and(|stored| stored != &scene);
        let mut actions = row().flex_wrap().child(crate::output::choice_button(
            crate::arrange::button("live-pitch-engine", label.clone()),
            label,
            choices,
            !edit || self.live.rack.pitch.mapping.active(),
            Self::stage_engine,
            cx,
        ));
        if !preset.inserts().iter().any(RackSlot::is_external) {
            actions = actions.child(element(
                "live-pitch-add-plugin",
                copy::ADD_PLUGIN.text(cx),
                false,
                edit && preset.inserts().len() < MAX_INSERTS,
                cx,
                Self::add_pitch_plugin,
            ));
        }
        panel = panel.child(actions).child(
            row()
                .flex_wrap()
                .child(heading(scene.name.to_string()))
                .when(changed, |r| r.child(caption(copy::UNSAVED.text(cx), cx)))
                .child(element(
                    "live-pitch-save",
                    copy::SAVE_SCENE.text(cx),
                    false,
                    changed
                        && self.pitch_editable()
                        && self.live.set().is_some_and(|s| !s.is_read_only()),
                    cx,
                    Self::save_live_scene,
                )),
        );
        if !self.live_rack_is_current(song.id()) {
            panel = panel.child(caption(copy::PITCH_BUDGET.text(cx), cx));
        }
        if !self.live_can_edit_plugin() {
            panel = panel.child(caption(copy::PITCH_CHANGE.text(cx), cx));
        }
        if let Some(next) = staged {
            if engine.slot().is_some() {
                panel = panel.child(caption(
                    format!(
                        "{}: {}",
                        copy::PITCH_RELEASE.text(cx),
                        engine_name(engine, song, cx)
                    ),
                    cx,
                ));
            }
            let dirty = self.pitch_unsaved(song);
            if dirty {
                panel = panel
                    .child(caption(copy::SAVE_PITCH_FIRST.text(cx), cx))
                    .child(row().child(element(
                        "live-pitch-discard",
                        copy::DISCARD.text(cx),
                        false,
                        edit,
                        cx,
                        |app, w, cx| {
                            if let Some(mut scene) = app.live_rack_scene()
                                && let Some(saved) = app
                                    .live_rack_song()
                                    .and_then(|s| s.preset().scene(scene.id))
                            {
                                scene.pitch = saved.pitch;
                                app.set_live_rack_scene(scene, w, cx);
                            }
                        },
                    )));
            }
            return panel.child(
                row()
                    .flex_wrap()
                    .child(element(
                        "live-pitch-apply",
                        copy::APPLY.text(cx),
                        false,
                        edit && !dirty,
                        cx,
                        move |app, w, cx| app.apply_pitch_engine(next.clone(), w, cx),
                    ))
                    .child(element(
                        "live-pitch-cancel",
                        copy::CANCEL.text(cx),
                        false,
                        !self.live.applying_edit(),
                        cx,
                        |app, _, cx| {
                            app.live.rack.pitch.engine = None;
                            app.live.rack.pitch.applying = None;
                            cx.notify();
                        },
                    )),
            );
        }
        if none {
            return panel;
        }
        if let PitchEngine::External { slot, bindings } = engine {
            let id = *slot;
            let approved = preset
                .inserts()
                .iter()
                .any(|s| s.id == id && self.live.rack.approved.contains(s.plugin.key()));
            panel = panel
                .child(row().child(element(
                    "live-pitch-window",
                    copy::PITCH_WINDOW.text(cx),
                    false,
                    edit && approved && !self.live.rack.excluded.contains(slot),
                    cx,
                    move |app, w, cx| app.open_live_plugin_window(id, w, cx),
                )))
                .child(self.render_pitch_mapping(song, window, cx));
            if bindings.is_empty() || self.live.rack.pitch.mapping.active() {
                return panel;
            }
            panel = panel.child(caption(copy::PITCH_MAPPED.text(cx), cx));
        }
        let mut tabs = row().flex_wrap();
        for (tab, id, name) in [
            (Tab::Main, "live-pitch-main", copy::PITCH_MAIN),
            (Tab::Notes, "live-pitch-notes", copy::PITCH_NOTES),
            (Tab::Tone, "live-pitch-tone", copy::PITCH_TONE),
            (Tab::Vibrato, "live-pitch-vibrato", copy::PITCH_VIBRATO),
        ] {
            tabs = tabs.child(element(
                id,
                name.text(cx),
                tab == self.live.rack.pitch.tab,
                true,
                cx,
                move |app, w, cx| {
                    app.live.rack.pitch.tab = tab;
                    app.live.rack.pitch.manual = None;
                    app.prepare_pitch_fields(w, cx);
                    cx.notify();
                },
            ));
        }
        panel
            .child(tabs)
            .child(self.render_pitch_fields(song, window, cx))
    }
}
