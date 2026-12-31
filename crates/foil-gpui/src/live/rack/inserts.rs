//! The insert list, adding and replacing effects, the plug-in search and the approval of a set's
//! plug-ins.

use foil_audio::plugin::{self, Cancellation, PluginInfo, PluginKind, ScanMode};
use gpui_kit::component::{
    input::{InputEvent, InputState},
    tooltip::Tooltip,
};
use std::sync::Arc;

use super::params::ParamTarget;
use super::*;

/// A running plug-in search. Dropping it stops the search.
pub(super) struct Scan {
    cancel: Cancellation,
    _task: Task<()>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Found {
    pub(super) plugins: Vec<PluginInfo>,
    problems: usize,
    au_failed: bool,
}

/// The list of installed effects, to add one or to put one in the place of a slot.
pub(super) struct Picker {
    pub(super) owner: Owner,
    replace: Option<SlotId>,
    pub(super) filter: Entity<InputState>,
    _subscription: Subscription,
}

#[derive(Clone, Copy)]
enum RowChoice {
    Up(SlotId),
    Down(SlotId),
    Remove(SlotId),
    Replace(SlotId),
    Without(SongId, SlotId),
}

const BUILT_IN: [BuiltInEffect; 4] = [
    BuiltInEffect::Gate,
    BuiltInEffect::Equalizer,
    BuiltInEffect::Compressor,
    BuiltInEffect::DeEsser,
];

fn format_name(key: &PluginKey) -> &'static str {
    match key {
        PluginKey::AudioUnit { .. } => "AU",
        PluginKey::Clap { .. } => "CLAP",
        PluginKey::Vst3 { .. } => "VST3",
        PluginKey::BuiltIn(_) => "Foil",
    }
}

fn format_and_version(key: &PluginKey) -> String {
    match key.saved_version().filter(|version| !version.is_empty()) {
        Some(version) => format!("{} {version}", format_name(key)),
        None => format_name(key).to_owned(),
    }
}

/// A truncated name with the whole of it in a tooltip.
fn name_cell(id: SharedString, name: SharedString) -> AnyElement {
    let full = name.clone();
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(theme::BODY_SIZE)
        .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        .child(name)
        .into_any_element()
}

impl FoilApp {
    fn installation_note(&self, key: &PluginKey) -> Option<crate::messages::Message> {
        let found = self.live.rack.catalogue.as_ref()?;
        match installation(key, &found.plugins) {
            Installation::Installed(_) => None,
            Installation::VersionMismatch(_) => Some(copy::VERSION),
            Installation::Missing => Some(copy::MISSING),
            Installation::Unsupported => Some(copy::UNSUPPORTED),
        }
    }

    pub(super) fn render_live_inserts(
        &mut self,
        song: &LiveSong,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let inserts = song.preset().inserts();
        let can_edit = self.live_can_edit();
        let scene = self.live_rack_scene();
        let pitch_slot = song.preset().pitch().slot();
        let mut panel = column().child(heading(copy::INSERTS.text(cx)));
        if !can_edit {
            panel = panel.child(caption(copy::STOP_TO_EDIT.text(cx), cx));
        }
        if inserts.is_empty() {
            panel = panel.child(caption(copy::NO_INSERTS.text(cx), cx));
        }
        for (index, slot) in inserts.iter().enumerate() {
            let id = slot.id;
            let external = slot.is_external();
            let excluded = self.live.rack.excluded.contains(&id);
            let status = if excluded {
                Some(copy::EXCLUDED)
            } else if external {
                self.installation_note(slot.plugin.key()).or_else(|| {
                    (!self.live.rack.approved.contains(slot.plugin.key()))
                        .then_some(copy::NEEDS_APPROVAL)
                })
            } else {
                None
            };
            // The assigned slot has one switch: the scene's pitch correction.
            let pitch = pitch_slot == Some(id);
            let bypassed = scene.as_ref().is_some_and(|scene| {
                if pitch {
                    !scene.pitch.enabled
                } else {
                    scene.bypassed.contains(&id)
                }
            });
            let slot_id = |part: &str| SharedString::from(format!("live-slot-{part}{}", id.0));
            panel = panel.child(
                crate::arrange::column()
                    .id(slot_id(""))
                    .min_w_0()
                    .child(
                        row()
                            .child(name_cell(
                                slot_id("name-"),
                                format!("{}. {}", index + 1, slot.plugin.name()).into(),
                            ))
                            .child(caption(format_name(slot.plugin.key()), cx))
                            .child(element(
                                slot_id("bypass-"),
                                copy::BYPASS.text(cx),
                                bypassed,
                                !excluded && (!pitch || self.pitch_editable()),
                                cx,
                                move |app, window, cx| {
                                    if pitch {
                                        app.change_pitch(window, cx, |settings| {
                                            settings.enabled = !settings.enabled;
                                        });
                                        return;
                                    }
                                    let Some(mut scene) = app.live_rack_scene() else {
                                        return;
                                    };
                                    if !scene.bypassed.remove(&id) {
                                        scene.bypassed.insert(id);
                                    }
                                    app.set_live_rack_scene(scene, window, cx);
                                },
                            ))
                            .child(element(
                                slot_id("edit-"),
                                copy::EDIT.text(cx),
                                false,
                                if external {
                                    !excluded && self.live_can_edit_plugin()
                                } else {
                                    can_edit
                                },
                                cx,
                                move |app, window, cx| {
                                    if external {
                                        app.open_live_plugin_window(id, window, cx);
                                    } else {
                                        app.edit_live_params(ParamTarget::Slot(id), window, cx);
                                    }
                                },
                            ))
                            .child(self.live_slot_menu(slot, index, inserts.len(), can_edit, cx)),
                    )
                    .children(status.map(|status| caption(status.text(cx), cx))),
            );
            if self.live.rack.confirm == Some(Confirm::Slot(id)) {
                panel = panel.child(self.live_slot_confirm(id, cx));
            }
        }
        let room = inserts.len() < MAX_INSERTS;
        let external_room =
            inserts.iter().filter(|slot| slot.is_external()).count() < MAX_EXTERNAL_INSERTS;
        if !room || !external_room {
            panel = panel.child(caption(copy::LIMIT.text(cx), cx));
        }
        let add = self.live_add_menu(&[], can_edit && room, cx);
        panel = panel.child(
            row()
                .flex_wrap()
                .child(add)
                .child(element(
                    "live-add-plugin",
                    copy::ADD_PLUGIN.text(cx),
                    false,
                    can_edit && room && external_room,
                    cx,
                    |app, window, cx| app.add_pitch_plugin(window, cx),
                ))
                .when(inserts.iter().any(RackSlot::is_external), |actions| {
                    let id = song.id();
                    actions.child(element(
                        "live-rack-retry",
                        copy::RETRY.text(cx),
                        false,
                        self.live_rack_is_prepared(id) && can_edit,
                        cx,
                        move |app, window, cx| app.reprepare_live_rack(id, window, cx),
                    ))
                }),
        );
        panel.child(heading(copy::SPATIAL.text(cx))).child(
            row()
                .flex_wrap()
                .child(element(
                    "live-reverb",
                    format!("{} · {}", copy::REVERB.text(cx), copy::EDIT.text(cx)),
                    false,
                    can_edit,
                    cx,
                    |app, window, cx| app.edit_live_params(ParamTarget::Reverb, window, cx),
                ))
                .child(element(
                    "live-delay",
                    format!("{} · {}", copy::DELAY.text(cx), copy::EDIT.text(cx)),
                    false,
                    can_edit,
                    cx,
                    |app, window, cx| app.edit_live_params(ParamTarget::Delay, window, cx),
                )),
        )
    }

    pub(super) fn render_live_talk_inserts(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(inserts) = self.live_talk().map(|talk| talk.inserts().to_vec()) else {
            return column();
        };
        let can_edit = self.live_can_edit();
        let mut panel = column().child(heading(copy::INSERTS.text(cx)));
        if inserts.is_empty() {
            panel = panel.child(caption(copy::NO_INSERTS.text(cx), cx));
        }
        for (index, slot) in inserts.iter().enumerate() {
            let id = slot.id;
            let slot_id = |part: &str| SharedString::from(format!("live-slot-{part}{}", id.0));
            panel = panel.child(
                row()
                    .id(slot_id(""))
                    .child(name_cell(
                        slot_id("name-"),
                        format!("{}. {}", index + 1, slot.plugin.name()).into(),
                    ))
                    .child(element(
                        slot_id("edit-"),
                        copy::EDIT.text(cx),
                        false,
                        can_edit,
                        cx,
                        move |app, window, cx| {
                            app.edit_live_params(ParamTarget::Slot(id), window, cx)
                        },
                    ))
                    .child(self.live_slot_menu(slot, index, inserts.len(), can_edit, cx)),
            );
            if self.live.rack.confirm == Some(Confirm::Slot(id)) {
                panel = panel.child(self.live_slot_confirm(id, cx));
            }
        }
        let add = self.live_add_menu(&inserts, can_edit, cx);
        panel.child(row().child(add))
    }

    /// Adds a built-in effect. The Talk preset holds each only once.
    fn live_add_menu(
        &mut self,
        talk: &[RackSlot],
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choices: Vec<_> = BUILT_IN
            .into_iter()
            .map(|effect| {
                (
                    effect.name().to_owned(),
                    false,
                    (!talk_has(talk, effect)).then_some(effect),
                )
            })
            .collect();
        crate::output::choice_button(
            crate::arrange::button("live-add-effect", copy::ADD_BUILT_IN.text(cx)),
            copy::ADD_BUILT_IN.text(cx).to_owned(),
            choices,
            !enabled,
            FoilApp::add_live_effect,
            cx,
        )
        .into_any_element()
    }

    fn add_live_effect(
        &mut self,
        effect: BuiltInEffect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = match RackSlot::built_in(effect) {
            Ok(slot) => slot,
            Err(error) => return self.live_notice(error, cx),
        };
        if self.live.rack.target == Target::Talk {
            self.change_live_talk(|inserts, _| inserts.push(slot), window, cx);
        } else {
            self.change_live_preset(|parts| parts.inserts.push(slot), window, cx);
        }
        cx.notify();
    }

    /// The insert the panel's song corrects pitch with.
    fn live_pitch_slot(&self) -> Option<SlotId> {
        self.live_rack_song()?.preset().pitch().slot()
    }

    /// Removing or replacing the pitch slot changes the pitch engine too.
    fn live_may_change_slot(&self, id: SlotId) -> bool {
        self.live_can_edit()
            && (self.live_pitch_slot() != Some(id) || self.pitch_structure_editable())
    }

    fn live_slot_menu(
        &mut self,
        slot: &RackSlot,
        index: usize,
        count: usize,
        can_edit: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = slot.id;
        let may_change = self.live_may_change_slot(id);
        let mut choices = vec![
            (
                copy::MOVE_UP.text(cx).to_owned(),
                false,
                (can_edit && index > 0).then_some(RowChoice::Up(id)),
            ),
            (
                copy::MOVE_DOWN.text(cx).to_owned(),
                false,
                (can_edit && index + 1 < count).then_some(RowChoice::Down(id)),
            ),
            (
                copy::REMOVE.text(cx).to_owned(),
                false,
                may_change.then_some(RowChoice::Remove(id)),
            ),
        ];
        if slot.is_external()
            && let Some(song) = self.live_rack_song().map(LiveSong::id)
        {
            let excluded = self.live.rack.excluded.contains(&id);
            choices.push((
                copy::REPLACE.text(cx).to_owned(),
                false,
                may_change.then_some(RowChoice::Replace(id)),
            ));
            let without = if excluded {
                copy::INCLUDE
            } else {
                copy::WITHOUT
            };
            choices.push((
                without.text(cx).to_owned(),
                excluded,
                self.live_rack_may_change_chain(song)
                    .then_some(RowChoice::Without(song, id)),
            ));
        }
        let label = format!("{}: {}", copy::MORE.text(cx), slot.plugin.name());
        crate::output::choice_button(
            crate::arrange::button(SharedString::from(format!("live-slot-more-{}", id.0)), "⋯"),
            label,
            choices,
            false,
            FoilApp::live_slot_choice,
            cx,
        )
        .into_any_element()
    }

    fn live_slot_choice(&mut self, choice: RowChoice, window: &mut Window, cx: &mut Context<Self>) {
        match choice {
            RowChoice::Up(id) => self.move_live_slot(id, false, window, cx),
            RowChoice::Down(id) => self.move_live_slot(id, true, window, cx),
            RowChoice::Remove(id) => self.live.rack.confirm = Some(Confirm::Slot(id)),
            RowChoice::Replace(id) => self.open_live_picker(Some(id), window, cx),
            RowChoice::Without(song, id) => self.toggle_live_exclusion(song, id, window, cx),
        }
        cx.notify();
    }

    fn toggle_live_exclusion(
        &mut self,
        song: SongId,
        id: SlotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Playback may have started since the control was drawn.
        if !self.live_rack_may_change_chain(song) {
            self.live_notice(copy::STOP_TO_EDIT.text(cx), cx);
            return;
        }
        if !self.live.rack.excluded.remove(&id) {
            self.live.rack.excluded.insert(id);
        }
        self.reprepare_live_rack(song, window, cx);
    }

    /// Whether `song`'s chain is in use, on its way or refused and waiting.
    fn live_rack_is_prepared(&self, song: SongId) -> bool {
        self.live_rack_is_current(song)
            || self.live.playback.blocked() == Some(song)
            || self
                .live
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == song)
    }

    /// Rebuilding that chain stops the backing, so it waits until nothing plays or prepares.
    fn live_rack_may_change_chain(&self, song: SongId) -> bool {
        !self.live_rack_is_prepared(song) || self.live_can_edit()
    }

    /// Builds `song`'s chain again if it is the refused or the current one.
    fn reprepare_live_rack(&mut self, song: SongId, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.playback.blocked() == Some(song) {
            self.live_reprepare(window, cx);
        } else if self.live_rack_is_current(song) {
            // Keeps another song's refusal, unlike preparing whatever is blocked.
            self.live_reload_current(window, cx);
        }
    }

    fn move_live_slot(
        &mut self,
        id: SlotId,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let swap = move |inserts: &mut Vec<RackSlot>| {
            if let Some(from) = inserts.iter().position(|slot| slot.id == id) {
                let to = if down {
                    Some(from + 1)
                } else {
                    from.checked_sub(1)
                };
                if let Some(to) = to.filter(|&to| to < inserts.len()) {
                    inserts.swap(from, to);
                }
            }
        };
        if self.live.rack.target == Target::Talk {
            self.change_live_talk(|inserts, _| swap(inserts), window, cx);
        } else {
            self.change_live_preset(|parts| swap(&mut parts.inserts), window, cx);
        }
    }

    fn live_slot_confirm(&mut self, id: SlotId, cx: &mut Context<Self>) -> Div {
        row()
            .flex_wrap()
            .child(caption(copy::REMOVE_QUESTION.text(cx), cx))
            .when(self.live_pitch_slot() == Some(id), |confirm| {
                confirm.child(caption(copy::PITCH_REMOVE_NOTICE.text(cx), cx))
            })
            .child(element(
                "live-slot-remove",
                copy::REMOVE_CONFIRM.text(cx),
                false,
                self.live_may_change_slot(id),
                cx,
                move |app, window, cx| {
                    // Playback or the mic may have started since the control was drawn.
                    if !app.live_may_change_slot(id) {
                        app.live_notice(copy::PITCH_CHANGE.text(cx), cx);
                        return;
                    }
                    app.live.rack.confirm = None;
                    if app.live.rack.target == Target::Talk {
                        app.change_live_talk(
                            |inserts, _| inserts.retain(|slot| slot.id != id),
                            window,
                            cx,
                        );
                    } else {
                        app.change_live_preset(
                            |parts| parts.inserts.retain(|slot| slot.id != id),
                            window,
                            cx,
                        );
                    }
                    cx.notify();
                },
            ))
            .child(element(
                "live-slot-keep",
                copy::CANCEL.text(cx),
                false,
                true,
                cx,
                |app, _, cx| {
                    app.live.rack.confirm = None;
                    cx.notify();
                },
            ))
    }

    fn scan_live_plugins(&mut self, mode: ScanMode, cx: &mut Context<Self>) {
        let cancel = Cancellation::default();
        let search = cx.background_spawn({
            let cancel = cancel.clone();
            async move { plugin::catalogue(PluginKind::Effect, mode, &cancel) }
        });
        let generation = self.live.generation;
        let task = cx.spawn(async move |app, cx| {
            let result = search.await;
            app.update(cx, |app, cx| {
                if app.live.generation != generation {
                    return;
                }
                app.live.rack.scan = None;
                match result {
                    Ok(found) => {
                        let mut plugins = found.plugins;
                        plugins.sort_by_cached_key(|info| {
                            (info.name.to_lowercase(), info.maker.to_lowercase())
                        });
                        app.live.rack.catalogue = Some(Found {
                            plugins,
                            problems: found.problems.len(),
                            au_failed: found.au_error.is_some(),
                        });
                    }
                    // Only a cancelled search fails.
                    Err(plugin::Error::Cancelled) => {}
                    Err(error) => app.live_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        });
        self.live.rack.scan = Some(Scan {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    /// Adds an external effect to the panel's song, as the insert list's button does.
    pub(super) fn add_pitch_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inserts) = self.live_rack_song().map(|song| song.preset().inserts()) else {
            return;
        };
        let full = inserts.len() >= MAX_INSERTS
            || inserts.iter().filter(|slot| slot.is_external()).count() >= MAX_EXTERNAL_INSERTS;
        if full {
            self.live_notice(copy::LIMIT.text(cx), cx);
        } else if !self.live_can_edit() {
            self.live_notice(copy::STOP_TO_EDIT.text(cx), cx);
        } else {
            self.open_live_picker(None, window, cx);
        }
    }

    fn open_live_picker(
        &mut self,
        replace: Option<SlotId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.live_rack_owner() else {
            return;
        };
        self.live.rack.return_focus = window.focused(cx);
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(copy::SEARCH_FILTER.text(cx)));
        let subscription = cx.subscribe_in(&filter, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        filter.update(cx, |filter, cx| filter.focus(window, cx));
        self.live.rack.params = None;
        self.live.rack.picker = Some(Picker {
            owner,
            replace,
            filter,
            _subscription: subscription,
        });
        if self.live.rack.catalogue.is_none() && self.live.rack.scan.is_none() {
            self.scan_live_plugins(ScanMode::Changed, cx);
        }
        cx.notify();
    }

    fn pick_live_plugin(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.retire_live_drafts(window, cx);
        let replace = self
            .live
            .rack
            .picker
            .as_ref()
            .and_then(|picker| picker.replace);
        if replace.is_some_and(|id| !self.live_may_change_slot(id)) {
            self.live_notice(copy::PITCH_CHANGE.text(cx), cx);
            return;
        }
        let Some(info) = self
            .live
            .rack
            .catalogue
            .as_ref()
            .and_then(|found| found.plugins.get(index))
            .cloned()
        else {
            return;
        };
        let Some(picker) = self.live.rack.picker.take() else {
            return;
        };
        let plugin = PluginState::new(info.key.clone(), info.name, Arc::default());
        // Choosing it here is the approval to load it.
        self.live.rack.approve(&info.key);
        self.change_live_preset(
            |parts| match picker.replace {
                Some(id) => {
                    if let Some(slot) = parts.inserts.iter_mut().find(|slot| slot.id == id) {
                        slot.plugin = plugin;
                    }
                }
                None => parts.inserts.push(RackSlot {
                    id: SlotId::new(),
                    plugin,
                }),
            },
            window,
            cx,
        );
        self.restore_live_rack_focus(window, cx);
        cx.notify();
    }

    fn live_scan_status(&mut self, cx: &mut Context<Self>) -> Div {
        if self.live.rack.scan.is_some() {
            return row()
                .child(caption(copy::SEARCHING.text(cx), cx))
                .child(element(
                    "live-scan-cancel",
                    copy::CANCEL.text(cx),
                    false,
                    true,
                    cx,
                    |app, _, cx| {
                        app.live.rack.scan = None;
                        cx.notify();
                    },
                ));
        }
        let mut status = row().flex_wrap();
        if let Some(found) = &self.live.rack.catalogue {
            if found.problems > 0 {
                status = status.child(caption(
                    format!("{}: {}", copy::PROBLEMS.text(cx), found.problems),
                    cx,
                ));
            }
            if found.au_failed {
                status = status.child(caption(copy::AU_FAILED.text(cx), cx));
            }
        }
        status
            .child(element(
                "live-scan-again",
                copy::SEARCH_AGAIN.text(cx),
                false,
                true,
                cx,
                |app, _, cx| app.scan_live_plugins(ScanMode::Changed, cx),
            ))
            .child(element(
                "live-scan-failed",
                copy::RETRY_FAILED.text(cx),
                false,
                true,
                cx,
                |app, _, cx| app.scan_live_plugins(ScanMode::RetryFailed, cx),
            ))
    }

    pub(super) fn render_live_picker(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let picker = self.live.rack.picker.as_ref()?;
        let filter = picker.filter.clone();
        let replaces_pitch = picker.replace.is_some() && picker.replace == self.live_pitch_slot();
        let wanted = filter.read(cx).value().trim().to_lowercase();
        let rows: Vec<(usize, SharedString, bool)> = self
            .live
            .rack
            .catalogue
            .iter()
            .flat_map(|found| found.plugins.iter().enumerate())
            .filter(|(_, info)| {
                wanted.is_empty()
                    || info.name.to_lowercase().contains(&wanted)
                    || info.maker.to_lowercase().contains(&wanted)
            })
            .map(|(index, info)| {
                let mut label = format!(
                    "{} — {} ({})",
                    info.name,
                    info.maker,
                    format_and_version(&info.key)
                );
                if !info.stereo {
                    label = format!("{label} · {}", copy::MONO_ONLY.text(cx));
                }
                (index, label.into(), info.stereo)
            })
            .collect();
        let empty = rows.is_empty() && self.live.rack.scan.is_none();
        let mut list = crate::arrange::column()
            .id("live-plugin-list")
            .max_h_64()
            .overflow_y_scroll();
        for (index, label, usable) in rows {
            list = list.child(element(
                ("live-plugin", index),
                label,
                false,
                usable,
                cx,
                move |app, window, cx| app.pick_live_plugin(index, window, cx),
            ));
        }
        Some(
            column()
                .when(replaces_pitch, |panel| {
                    panel.child(caption(copy::PITCH_REPLACE_NOTICE.text(cx), cx))
                })
                .child(
                    crate::arrange::text_input(&filter, cx)
                        .aria_label(copy::SEARCH_FILTER.text(cx)),
                )
                .child(self.live_scan_status(cx))
                .when(empty, |panel| {
                    panel.child(caption(copy::NONE_FOUND.text(cx), cx))
                })
                .child(list)
                .child(row().child(element(
                    "live-picker-close",
                    copy::CLOSE.text(cx),
                    false,
                    true,
                    cx,
                    |app, window, cx| {
                        app.live.rack.picker = None;
                        app.restore_live_rack_focus(window, cx);
                        cx.notify();
                    },
                ))),
        )
    }

    pub(super) fn render_live_approval(
        &mut self,
        song: &LiveSong,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let pending: Vec<RackSlot> = song
            .preset()
            .inserts()
            .iter()
            .filter(|slot| {
                slot.is_external()
                    && !self.live.rack.excluded.contains(&slot.id)
                    && !self.live.rack.approved.contains(slot.plugin.key())
            })
            .cloned()
            .collect();
        if pending.is_empty() {
            return None;
        }
        let checked = self.live.rack.catalogue.is_some();
        let id = song.id();
        let may_change = self.live_rack_may_change_chain(id);
        let mut panel = column()
            .child(heading(copy::APPROVAL_TITLE.text(cx)))
            .child(caption(song.name().to_owned(), cx))
            .when(!may_change, |panel| {
                panel.child(caption(copy::STOP_TO_EDIT.text(cx), cx))
            });
        let mut blocked = false;
        for slot in &pending {
            let note = self.installation_note(slot.plugin.key());
            blocked |= note.is_some();
            let mut line = format!(
                "{} · {}",
                slot.plugin.name(),
                format_and_version(slot.plugin.key())
            );
            if let Some(note) = note {
                line = format!("{line} — {}", note.text(cx));
            }
            let slot_id = slot.id;
            panel = panel.child(row().flex_wrap().child(caption(line, cx)).child(element(
                SharedString::from(format!("live-approval-without-{}", slot_id.0)),
                copy::WITHOUT.text(cx),
                false,
                may_change,
                cx,
                move |app, window, cx| {
                    app.toggle_live_exclusion(id, slot_id, window, cx);
                    cx.notify();
                },
            )));
        }
        if blocked {
            panel = panel.child(caption(copy::APPROVAL_BLOCKED.text(cx), cx));
        }
        if self.live.rack.picker.is_none() {
            panel = panel.child(self.live_scan_status_or_check(checked, cx));
        }
        let keys: Vec<PluginKey> = pending
            .iter()
            .map(|slot| slot.plugin.key().clone())
            .collect();
        let mut actions = row().flex_wrap().child(element(
            "live-approve",
            copy::APPROVAL_LOAD.text(cx),
            false,
            checked && !blocked && may_change,
            cx,
            move |app, window, cx| {
                if !app.live_rack_may_change_chain(id) {
                    app.live_notice(copy::STOP_TO_EDIT.text(cx), cx);
                    return;
                }
                for key in &keys {
                    app.live.rack.approve(key);
                }
                app.reprepare_live_rack(id, window, cx);
                cx.notify();
            },
        ));
        // A refused song is not the one on the panel; its settings replace a plug-in.
        if self.live_rack_song().is_none_or(|shown| shown.id() != id) {
            actions = actions.child(element(
                "live-approval-settings",
                format!("{} · {}", copy::PRESET.text(cx), copy::EDIT.text(cx)),
                false,
                true,
                cx,
                move |app, window, cx| app.open_live_song_settings(id, window, cx),
            ));
        }
        Some(panel.child(actions))
    }

    /// Nothing is searched until the user asks.
    fn live_scan_status_or_check(&mut self, checked: bool, cx: &mut Context<Self>) -> Div {
        if checked || self.live.rack.scan.is_some() {
            return self.live_scan_status(cx);
        }
        row().child(element(
            "live-approval-check",
            copy::APPROVAL_CHECK.text(cx),
            false,
            true,
            cx,
            |app, _, cx| app.scan_live_plugins(ScanMode::Changed, cx),
        ))
    }
}
