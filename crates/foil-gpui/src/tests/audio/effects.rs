mod compare;
mod compressor;
mod de_esser;
mod dynamic_bands;
mod gate;
mod groups;
mod limiter;
mod parameters;
mod phase;
mod sidechain;
mod spatial;
mod spectrum_mode;
mod window;

use super::*;
use foil_audio::{AudioError, EffectFailureKind, PluginEditorState, plugin};
use foil_project::session::{
    DeviceId,
    effects::BuiltInEffect,
    midi::{MidiClipInput, MidiEdit},
    routing::{AuKey, PluginKey, PluginState, RoutingOp, SEND_SILENCE_DB},
};
use gpui_kit::ElementId;
use std::sync::Arc;

const SAVE: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};
const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};
const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};
const PASTE: &str = if cfg!(target_os = "macos") {
    "cmd-v"
} else {
    "ctrl-v"
};

async fn unavailable_audio(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FoilApp>) {
    cx.update(crate::initialize).unwrap();
    let (retry, _) = AudioEngine::with_manual_output(48_000).unwrap();
    open_mode(
        cx,
        1280.,
        800.,
        SessionMode::ManualAudioRecovery {
            initial: AudioError::Plan("Test output disconnected"),
            retry: Box::new(retry),
        },
    )
    .await
}

pub(super) fn add_track(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> ChannelId {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::AddAudioTrack, w, cx);
            app.selected
        })
    })
}

fn unit(name: &str) -> PluginState {
    PluginState::new(
        PluginKey::AudioUnit {
            component: AuKey::new(
                u32::from_be_bytes(*b"aufx"),
                u32::from_be_bytes(*b"lpas"),
                u32::from_be_bytes(*b"appl"),
            ),
            version: 1,
        },
        name,
        Arc::from([]),
    )
}

fn inserts(cx: &mut TestAppContext, view: &Entity<FoilApp>, id: ChannelId) -> Vec<DeviceId> {
    cx.update(|cx| {
        view.read(cx)
            .session
            .channel(id)
            .unwrap()
            .inserts()
            .to_vec()
    })
}

pub(super) fn add_insert(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    id: ChannelId,
    name: &str,
) -> DeviceId {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let index = app.session.channel(id).unwrap().inserts().len();
            app.routing_edit(
                RoutingOp::Insert {
                    channel: id,
                    index,
                    unit: unit(name),
                },
                w,
                cx,
            );
            app.session.channel(id).unwrap().inserts()[index]
        })
    })
}

fn choose(w: &mut Window, cx: &mut App, trigger: impl Into<ElementId>, label: &str) {
    w.click(trigger, cx);
    let mut menu = w.within("popup-menu");
    let item = menu.find_by_label(label).path().last().unwrap().clone();
    menu.click(item, cx);
}

fn open_inserts(w: &mut Window, cx: &mut App, id: ChannelId) {
    show_mix(w, cx);
    w.click(format!("overview-inserts-{id:?}"), cx);
    assert!(w.find("mixer-overlay-close").visible());
}

#[gpui_kit::test]
async fn activate_all_inserts_restores_only_the_inserts_it_turned_off(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let off = add_insert(cx, h, &view, track, "Already off");
    let running = add_insert(cx, h, &view, track, "Running");
    let master = add_insert(cx, h, &view, ChannelId::Master, "Master filter");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Bypass(track, off), w, cx)
        });
        let edits = view.read(cx).session.history().past().len();
        assert_eq!(w.find("activate-all-inserts").checked(), Some(true));
        w.click("activate-all-inserts", cx);
        let app = view.read(cx);
        assert!(app.session.active_inserts().is_empty());
        assert_eq!(app.session.history().past().len(), edits + 1);
        assert_eq!(w.find("activate-all-inserts").checked(), Some(false));
        w.click("activate-all-inserts", cx);
        let app = view.read(cx);
        assert_eq!(
            app.session.active_inserts(),
            vec![(track, running), (ChannelId::Master, master)]
        );
        assert!(app.session.bypassed(track, off));
        assert_eq!(app.session.history().past().len(), edits + 2);
    });
}

#[gpui_kit::test]
async fn routing_slot_moves_bypasses_and_removes_with_one_undo_each(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let first = add_insert(cx, h, &view, track, "First filter");
    let second = add_insert(cx, h, &view, track, "Second filter");
    let commands = format!("slots-insert-commands-{track:?}-{second:?}");
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        w.drag_to(
            format!("slots-insert-slot-{track:?}-{first:?}"),
            format!("slots-insert-slot-{track:?}-{second:?}"),
            cx,
        );
        w.press("escape", cx);
    });
    assert_eq!(inserts(cx, &view, track), [second, first]);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(inserts(cx, &view, track), [first, second]);
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        choose(w, cx, commands.clone(), "Move earlier");
    });
    assert_eq!(inserts(cx, &view, track), [second, first]);
    act(cx, h, |w, cx| {
        w.click("mixer-overlay-close", cx);
        w.press(UNDO, cx);
    });
    assert_eq!(inserts(cx, &view, track), [first, second]);
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        w.click(format!("slots-bypass-{track:?}-{second:?}"), cx);
        w.press("escape", cx);
    });
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, second)));
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.bypassed(track, second)));
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        choose(w, cx, commands, "Remove insert");
    });
    assert_eq!(inserts(cx, &view, track), [first]);
    act(cx, h, |w, cx| {
        w.click("mixer-overlay-close", cx);
        w.press(UNDO, cx);
    });
    assert_eq!(inserts(cx, &view, track), [first, second]);
}

#[gpui_kit::test]
async fn mixer_filter_preserves_channel_identity_through_resize_and_undo(cx: &mut TestAppContext) {
    use crate::messages::mixer as m;

    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "Twin.wav", 48_000, 4_800);
    let (h, view, _) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![path.clone(), path]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 2).await;

    let (origin, mut fixture) = cx.update(|cx| {
        let session = &view.read(cx).session;
        (
            session.origin(),
            serde_json::to_value(session.to_project_file().unwrap()).unwrap(),
        )
    });
    // Import disambiguates labels, but a saved project can have duplicate names.
    for track in fixture["tracks"].as_array_mut().unwrap() {
        track["name"] = serde_json::json!("Twin");
    }
    fixture.as_object_mut().unwrap().remove("versions");
    let file = dir.path().join("Twins.foil");
    std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
    act(cx, h, |w, cx| w.press(super::document::OPEN, cx));
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    super::document::choose_open_path(cx, &file);
    cx.wait_for(h, TIMEOUT, |_, cx| view.read(cx).session.origin() != origin)
        .await;

    let (first, second, bus, clip, revision, beat) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::AddReturn {
                    source: None,
                    unit: unit("Twin return"),
                },
                w,
                cx,
            );
            let clips = app.session.clips();
            let bus = app
                .session
                .channels()
                .iter()
                .find(|channel| matches!(channel.id(), ChannelId::Fx(_)))
                .unwrap()
                .id();
            (
                clips[0].channel(),
                clips[1].channel(),
                bus,
                clips[1].id(),
                app.session.revision(),
                app.transport.beat,
            )
        })
    });
    let row = |id: ChannelId| format!("mix-list-channel-{id:?}");
    let master = act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.press("f4", cx);
        assert!(w.find("inspector-heading").visible());
        let master = w.find("mix-strip-Master").bounds();
        let audio = m::FILTER_AUDIO.text(cx);
        choose(w, cx, "mix-filter-kind", audio);
        w.click("mix-filter", cx);
        w.input(" tWIN ", cx);
        master
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let first_row = w.find(row(first));
        let second_row = w.find(row(second));
        assert_eq!(first_row.label(), second_row.label());
        assert!(first_row.bounds().top() < second_row.bounds().top());
        assert!(w.try_find(row(bus)).is_none());
        let first_strip = w.find(format!("mix-strip-{first:?}")).bounds();
        let second_strip = w.find(format!("mix-strip-{second:?}")).bounds();
        let bus_strip = w.find(format!("mix-strip-{bus:?}")).bounds();
        assert!(
            first_strip.right() <= second_strip.left() && second_strip.right() <= bus_strip.left()
        );
        assert_eq!(w.find("mix-strip-Master").bounds(), master);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).selected, first));
    act(cx, h, |w, cx| {
        w.click(row(second), cx);
        let app = view.read(cx);
        assert_eq!(app.selected, second);
        assert_eq!(app.clip_id(), Some(clip));
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.transport.beat, beat);
        assert!(!app.transport.playing);
        assert!(w.find(format!("inspector-channel-{second:?}")).visible());
        assert!(w.find("inspector-recording-setup").visible());
        assert!(w.find("inspector-clip-start").visible());
        let ChannelId::Track(number) = second else {
            unreachable!();
        };
        assert!(
            w.find(format!("slider-strip-audio-{number}-gain"))
                .visible()
        );
    });

    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        assert!(w.try_find("mix-filter").is_none());
    });
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        assert_eq!(w.find("mix-filter").value(), Some(" tWIN "));
        assert!(w.find(row(second)).visible());
        assert!(w.try_find(row(bus)).is_none());
        assert_eq!(view.read(cx).selected, second);
        let fx = m::FX.text(cx);
        choose(w, cx, "mix-filter-kind", fx);
        w.click("mix-filter", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).selected, bus);
        assert!(view.read(cx).clip_id().is_none());
        assert!(w.try_find("inspector-clip-start").is_none());
        w.click("undo", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let selected = app.selected;
        assert!(app.session.channel(bus).is_none());
        assert!(app.session.channel(selected).is_some());
        assert!(w.find("mix-no-matches").visible());
        assert_eq!(w.find("mix-strip-Master").bounds(), master);
        w.click("mix-filter", cx);
        w.press("enter", cx);
        assert_eq!(view.read(cx).selected, selected);
        w.click("mix-clear-filter", cx);
        assert_eq!(w.find("mix-filter").focused(), Some(true));
        assert_eq!(w.find("mix-filter").value(), Some(""));
        assert!(w.find(row(first)).visible());
        assert!(w.find(row(second)).visible());
    });
}

#[gpui_kit::test]
async fn fx_return_and_send_controls_share_project_values_and_history(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let bus = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::AddReturn {
                    source: None,
                    unit: unit("Test return"),
                },
                w,
                cx,
            );
            app.session
                .channels()
                .iter()
                .map(|channel| channel.id())
                .find(|id| matches!(id, ChannelId::Fx(_)))
                .unwrap()
        })
    });
    let ChannelId::Fx(bus_uuid) = bus else {
        unreachable!();
    };
    let ChannelId::Track(track_number) = track else {
        unreachable!();
    };
    let send = Param::Send(track, bus);
    let send_pan = Param::SendPan(track, bus);
    let send_level = format!("readout-slots-audio-{track_number}-send-fx-{bus_uuid}");
    let send_pan_value = format!("readout-slots-audio-{track_number}-send-pan-fx-{bus_uuid}");
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        let source = w.find(format!("mix-strip-{track:?}")).bounds();
        let returned = w.find(format!("mix-strip-{bus:?}")).bounds();
        let master = w.find("mix-strip-Master").bounds();
        assert!(source.right() <= returned.left() && returned.right() <= master.left());
        assert!(w.try_find(format!("timeline-lane-{bus:?}")).is_none());
        choose(w, cx, format!("overview-add-send-{track:?}"), "Test return");
        w.click(format!("overview-sends-{track:?}"), cx);
        w.double_click(format!("slots-send-detail-{track:?}-{bus:?}"), cx);
        w.click("send-pre-post", cx);
        w.click("send-pan-lock", cx);
    });
    cx.update(|cx| {
        let mode = view.read(cx).session.send_mode(track, bus).unwrap();
        assert!(mode.enabled && mode.pre_fader && !mode.pan_locked);
    });
    act(cx, h, |w, cx| {
        w.click(send_level.clone(), cx);
        w.press("secondary-a", cx);
        w.input("10", cx);
        w.press("escape", cx);
    });
    cx.update(|cx| assert_eq!(view.read(cx).session.value(send), Some(0.)));
    act(cx, h, |w, cx| {
        w.click(send_level, cx);
        w.press("secondary-a", cx);
        w.input("−∞", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).session.value(send), Some(SEND_SILENCE_DB)));
    act(cx, h, |w, cx| {
        w.press("escape", cx);
        w.press("escape", cx);
        w.press(UNDO, cx);
    });
    cx.update(|cx| assert_eq!(view.read(cx).session.value(send), Some(0.)));
    act(cx, h, |w, cx| {
        w.click(format!("overview-sends-{track:?}"), cx);
        w.double_click(format!("slots-send-detail-{track:?}-{bus:?}"), cx);
        w.click(send_pan_value, cx);
        w.press("secondary-a", cx);
        w.input("-55", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).session.value(send_pan), Some(-55.)));
    act(cx, h, |w, cx| {
        w.press("escape", cx);
        w.press("escape", cx);
        w.click(format!("mix-channel-{bus:?}"), cx);
        w.click(format!("mix-mute-{bus:?}"), cx);
        w.click(format!("readout-strip-fx-{bus_uuid}-gain"), cx);
        w.press("secondary-a", cx);
        w.input("-6.5", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.selected, bus);
        assert!(app.session.muted(bus));
        assert_eq!(app.session.value(Param::Gain(bus)), Some(-6.5));
    });
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        w.press(UNDO, cx);
    });
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(!app.session.muted(bus));
        assert_eq!(app.session.value(Param::Gain(bus)), Some(0.));
    });
}

pub(super) fn editor_event(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    device: DeviceId,
    bytes: &[u8],
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.audio
                .as_mut()
                .unwrap()
                .receive_test_plugin_event(PluginEditorState {
                    device,
                    origin: app.session.origin(),
                    revision: app.session.revision(),
                    state: Arc::from(bytes),
                    own: Arc::default(),
                    version: None,
                });
            app.audio_update(w, cx);
        })
    });
}

#[gpui_kit::test]
async fn late_editor_state_cannot_resurrect_a_removed_insert(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Editor filter");
    editor_event(cx, h, &view, device, b"first gesture");
    cx.update(|cx| {
        assert_eq!(
            view.read(cx)
                .session
                .plugin_state(device)
                .unwrap()
                .state()
                .as_ref(),
            b"first gesture"
        )
    });
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        choose(
            w,
            cx,
            format!("slots-insert-commands-{track:?}-{device:?}"),
            "Remove insert",
        );
    });
    let revision = cx.update(|cx| view.read(cx).session.revision());
    editor_event(cx, h, &view, device, b"late gesture");
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.plugin_state(device).is_none());
        assert_eq!(session.revision(), revision);
    });
}

fn add_test_instrument(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> (ChannelId, DeviceId) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new_plugin_track(
                &app.session,
                PluginState::new(
                    PluginKey::AudioUnit {
                        component: AuKey::new(
                            u32::from_be_bytes(*b"aumu"),
                            u32::from_be_bytes(*b"ftst"),
                            u32::from_be_bytes(*b"foil"),
                        ),
                        version: 1,
                    },
                    "Test instrument",
                    Arc::from([]),
                ),
                MidiClipInput::new("Original clip", 0, 7680, Vec::new(), Vec::new()),
            );
            app.execute(Command::Midi(edit), w, cx);
            let track = app.session.clips()[0].channel();
            let device = app
                .session
                .channel(track)
                .unwrap()
                .instrument_device()
                .unwrap();
            (track, device)
        })
    })
}

#[gpui_kit::test]
async fn au_instrument_editor_state_survives_replacement_undo_but_late_events_do_not(
    cx: &mut TestAppContext,
) {
    let (h, view) = unavailable_audio(cx).await;
    let (track, device) = add_test_instrument(cx, h, &view);
    editor_event(cx, h, &view, device, b"last editor gesture");
    let stale = cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(
            app.session.plugin_state(device).unwrap().state().as_ref(),
            b"last editor gesture"
        );
        PluginEditorState {
            device,
            origin: app.session.origin(),
            revision: app.session.revision(),
            state: Arc::from(&b"late host update"[..]),
            own: Arc::default(),
            version: None,
        }
    });
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::SetInstrument {
                    channel: track,
                    unit: None,
                },
                w,
                cx,
            );
            assert!(
                app.session
                    .channel(track)
                    .unwrap()
                    .instrument_device()
                    .is_none()
            );
        });
        w.press(UNDO, cx);
    });
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let revision = app.session.revision();
            assert_eq!(
                app.session.channel(track).unwrap().instrument_device(),
                Some(device)
            );
            let clip = app.session.clips()[0].id();
            app.audio.as_mut().unwrap().receive_test_plugin_event(stale);
            app.audio_update(w, cx);
            assert_eq!(app.session.revision(), revision);
            assert_eq!(app.session.clips()[0].id(), clip);
            assert_eq!(
                app.session.plugin_state(device).unwrap().state().as_ref(),
                b"last editor gesture"
            );
        });
    });
}

#[gpui_kit::test]
async fn au_instrument_failed_editor_open_allows_piano_replacement(cx: &mut TestAppContext) {
    let (h, view, mut output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let (track, device) = add_test_instrument(cx, h, &view);
    let (clip, revision) = act(cx, h, |w, cx| {
        let ids = view.update(cx, |app, cx| {
            app.open_plugin_editor(device, cx);
            (app.session.clips()[0].id(), app.session.revision())
        });
        w.render_frame(cx);
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
        assert!(
            view.read(cx)
                .audio
                .as_ref()
                .unwrap()
                .plugin_editor_open(device)
        );
        choose(w, cx, "inspector-instrument", "Replace instrument…");
        ids
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).audio.as_ref().unwrap().plugin_flush_pending());
        assert!(w.try_find("browser-replace-instrument").is_none());
    });
    // Process the actual asynchronous open for an unavailable component.
    pump(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
    });
    cx.wait_for(h, Duration::from_secs(1), |w, _| {
        w.try_find("browser-replace-instrument")
            .is_some_and(|button| button.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.revision(), revision);
        w.click("browser-foil-piano", cx);
        w.click("browser-replace-instrument", cx);
    });
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(
            session.channel(track).unwrap().instrument(),
            Some("Foil Piano")
        );
        assert!(session.plugin_state(device).is_none());
        assert_eq!(session.clips()[0].id(), clip);
        assert_eq!(session.revision(), revision + 1);
    });
}

#[gpui_kit::test]
async fn au_instrument_editor_close_waits_for_host_acknowledgement(cx: &mut TestAppContext) {
    let (h, view, mut output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let (track, device) = add_test_instrument(cx, h, &view);
    // Deliver the application-side event without opening a native host panel.
    // Flushing succeeds, but there is no editor to acknowledge the pending close.
    editor_event(cx, h, &view, device, b"captured edit");
    let revision = cx.update(|cx| view.read(cx).session.revision());
    let result = std::rc::Rc::new(std::cell::Cell::new(None));
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let result = result.clone();
            app.after_plugin_close(device, w, cx, move |_, close, _, _| {
                result.set(Some(close.is_ok()));
            });
        });
    });
    pump(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert_eq!(result.get(), None);
    });
    pump(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert_eq!(result.get(), Some(false));
        assert!(
            view.read(cx)
                .audio
                .as_ref()
                .unwrap()
                .plugin_editor_open(device)
        );
        w.render_frame(cx);
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
        choose(w, cx, "inspector-instrument", "Replace instrument…");
    });
    cx.run_until_parked();
    for _ in 0..2 {
        pump(&mut output);
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| app.audio_update(w, cx));
        });
    }
    act(cx, h, |w, cx| {
        assert!(w.try_find("browser-replace-instrument").is_none());
        let app = view.read(cx);
        let audio = app.audio.as_ref().unwrap();
        assert!(!audio.plugin_flush_pending());
        assert!(audio.plugin_editor_open(device));
        assert_eq!(app.session.revision(), revision);
        assert_eq!(
            app.session.channel(track).unwrap().instrument_device(),
            Some(device)
        );
        assert_eq!(
            app.session.plugin_state(device).unwrap().state().as_ref(),
            b"captured edit"
        );
    });
}

#[gpui_kit::test]
async fn save_is_blocked_when_editor_state_cannot_be_flushed(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Editor filter");
    editor_event(cx, h, &view, device, b"pending edit");
    act(cx, h, |w, cx| {
        w.press(SAVE, cx);
        assert_eq!(
            w.find("project-progress").label(),
            Some("Capturing plug-in edits…")
        );
    });
    assert!(!cx.did_prompt_for_new_path());
    // Leave the manual host unpumped so no acknowledgement reaches the window.
    cx.executor().advance_clock(Duration::from_secs(12));
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_new_path());
    act(cx, h, |w, _| {
        let failure = w.find("project-status");
        assert!(
            failure
                .label()
                .unwrap()
                .contains("Couldn’t capture the plug-in edits")
        );
    });
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty());
        assert_eq!(
            session.plugin_state(device).unwrap().state().as_ref(),
            b"pending edit"
        );
    });
}

fn found(name: &str, maker: &str, key: PluginKey) -> plugin::PluginInfo {
    plugin::PluginInfo {
        key,
        name: name.into(),
        maker: maker.into(),
        stereo: true,
    }
}

fn clap(id: &str, instrument: bool) -> PluginKey {
    PluginKey::Clap {
        id: id.into(),
        version: "2.1".into(),
        instrument,
    }
}

fn audio_unit(component_type: &[u8; 4]) -> PluginKey {
    PluginKey::AudioUnit {
        component: AuKey::new(
            u32::from_be_bytes(*component_type),
            u32::from_be_bytes(*b"echo"),
            u32::from_be_bytes(*b"acme"),
        ),
        version: 1,
    }
}

#[gpui_kit::test]
async fn effects_of_both_formats_share_one_list_and_name_unreadable_files(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let track = add_track(cx, h, &view);
    let problems = [
        ("Broken.clap", EffectFailureKind::Crash),
        ("Slow.clap", EffectFailureKind::Timeout),
    ]
    .map(|(name, kind)| plugin::BundleProblem {
        path: Path::new("/plug-ins").join(name),
        kind,
        reason: String::new(),
    });
    let unit = || found("Echo", "Acme", audio_unit(b"aufx"));
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        show_browser(w, cx);
        w.click("browser-tab-effects", cx);
        view.update(cx, |app, cx| {
            let mut plugins = vec![unit(), found("Echo", "ACME", clap("com.acme.echo", false))];
            plugins.push(found("Reverb", "Other", clap("org.other.reverb", false)));
            app.show_found_plugins(plugins, problems.to_vec(), cx);
        });
    });
    act(cx, h, |w, cx| {
        w.click("browser-sort-vendor", cx);
        w.click("browser-group-vendor-acme", cx);
        let unit = crate::browser::plugin_id(&audio_unit(b"aufx"));
        assert_eq!(w.find(unit).label(), Some("Echo · AU"));
        assert_eq!(
            w.find("clap-com.acme.echo-2.1").label(),
            Some("Echo · CLAP")
        );
        assert!(w.try_find("clap-org.other.reverb-2.1").is_none());
        w.click("effects-filters", cx);
        w.click(SharedString::from("effects-vendor-other"), cx);
        assert!(w.find("clap-org.other.reverb-2.1").visible());
        assert!(w.try_find("browser-group-vendor-acme").is_none());
        w.click("effects-clear-filters", cx);
        w.click("effects-filters", cx);

        w.click(format!("overview-add-insert-{track:?}"), cx);
        let menu = w.within("popup-menu");
        for name in ["Echo · Acme · AU", "Echo · ACME · CLAP"] {
            assert!(menu.try_find_by_label(name).is_some(), "{name}");
        }
        w.press("escape", cx);

        let button = w.find("effects-problems");
        assert_eq!(button.label(), Some("2 plug-in files couldn’t be checked"));
        w.click("effects-problems", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    // The searched folders are empty in tests, so nothing is left to complain about.
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, "Check again")
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("effects-problems").is_none())
        .await;
}

#[gpui_kit::test]
async fn a_single_format_is_not_named_and_clap_instruments_offer_no_factory_presets(
    cx: &mut TestAppContext,
) {
    let (h, view, _output) = open_manual(cx).await;
    let synth = || found("Synth", "Acme", clap("com.acme.synth", true));
    let problem = plugin::BundleProblem {
        path: "/plug-ins/Broken.clap".into(),
        kind: EffectFailureKind::Crash,
        reason: String::new(),
    };
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        view.update(cx, |app, cx| {
            app.show_found_plugins(vec![synth()], vec![problem], cx)
        });
    });
    act(cx, h, |w, cx| {
        assert!(w.find("browser-foil-piano").visible());
        assert_eq!(
            w.find("instruments-problems").label(),
            Some("1 plug-in file couldn’t be checked")
        );
        w.click("browser-sort-type", cx);
        assert!(w.find("browser-group-type-clap").visible());
        assert_eq!(w.find("clap-com.acme.synth-2.1").label(), Some("Synth"));
        view.update(cx, |app, cx| {
            let unit = found("Sampler", "Acme", audio_unit(b"aumu"));
            app.show_found_plugins(vec![synth(), unit], Vec::new(), cx);
        });
    });
    act(cx, h, |w, cx| {
        let found_clap = w.find("clap-com.acme.synth-2.1");
        assert_eq!(found_clap.label(), Some("Synth · CLAP"));
        assert!(w.try_find("instruments-problems").is_none());
        view.update(cx, |app, cx| {
            let key = PluginKey::Vst3 {
                class: "84E8DE5F92554F5396FAE4133C935A18".parse().unwrap(),
                version: "2.1".into(),
                instrument: true,
            };
            let list = vec![synth(), found("Synth", "Acme", key)];
            app.show_found_plugins(list, Vec::new(), cx);
        });
    });
    act(cx, h, |w, cx| {
        assert!(w.find("browser-group-type-vst3").visible());
        let found_vst3 = w.find("vst3-84E8DE5F92554F5396FAE4133C935A18-2.1");
        assert_eq!(found_vst3.label(), Some("Synth · VST3"));
        view.update(cx, |app, cx| {
            let clip = MidiClipInput::new("Part", 0, 7680, Vec::new(), Vec::new());
            let unit = PluginState::new(clap("com.acme.synth", true), "Synth", Arc::from([1]));
            let edit = MidiEdit::new_plugin_track(&app.session, unit, clip);
            app.execute(Command::Midi(edit), w, cx);
        });
    });
    act(cx, h, |w, cx| {
        if w.try_find("inspector-instrument").is_none() {
            w.press("f4", cx);
        }
        w.click("inspector-instrument", cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("Open editor…").is_some());
        assert!(menu.try_find_by_label("Replace instrument…").is_some());
        assert!(menu.try_find_by_label("Factory presets…").is_none());
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored"]
async fn real_au_routing_scan_add_drop_reorder_and_reopen(cx: &mut TestAppContext) {
    use crate::messages::{browser as copy, mixer as m};
    const HOST: &str =
        "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored";
    let executable = PathBuf::from(std::env::var_os("FOIL_AU_HOST_EXE").expect(HOST));
    assert!(executable.is_file(), "{HOST}");
    plugin::set_test_host_executable(&executable).unwrap();
    cx.executor().allow_parking();
    let components = cx
        .executor()
        .spawn(async { plugin::enumerate() })
        .await
        .unwrap();
    let au = |info: &plugin::PluginInfo| {
        let PluginKey::AudioUnit { component, .. } = info.key else {
            panic!("an Audio Unit")
        };
        component
    };
    let filter = [*b"lpas", *b"hpas", *b"hipa"]
        .into_iter()
        .find_map(|subtype| {
            components.iter().find(|component| {
                au(component).component_type.to_be_bytes() == *b"aufx"
                    && au(component).subtype.to_be_bytes() == subtype
                    && au(component).manufacturer.to_be_bytes() == *b"appl"
            })
        })
        .expect("No supported Apple AU filter was enumerated");
    let send_effect = components
        .iter()
        .find(|component| {
            au(component)
                == AuKey::new(
                    u32::from_be_bytes(*b"aufx"),
                    u32::from_be_bytes(*b"dely"),
                    u32::from_be_bytes(*b"appl"),
                )
        })
        .unwrap_or(filter);
    let row_id_for = |info: &plugin::PluginInfo| {
        let PluginKey::AudioUnit { version, .. } = &info.key else {
            panic!("an Audio Unit")
        };
        let key = au(info);
        format!(
            "au-{:08x}-{:08x}-{:08x}-{version}",
            key.component_type, key.subtype, key.manufacturer
        )
    };
    let row_id = row_id_for(filter);
    let effect_option = (SharedString::from(row_id.clone()), 0usize);
    let effect_row = (SharedString::from(row_id.clone()), 1usize);
    let choice = format!("{} · {}", filter.name, filter.maker);
    let (h, view, _) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        show_browser(w, cx);
        choose(w, cx, "browser-home-search", copy::EFFECTS.text(cx));
    });
    let timeout = Duration::from_secs(12);
    cx.wait_for(h, timeout, |w, _| {
        w.try_find("search")
            .is_some_and(|search| search.focused() == Some(true))
    })
    .await;
    act(cx, h, |w, cx| w.input(&filter.name, cx));
    cx.wait_for(h, timeout, |w, _| {
        w.try_find(row_id.clone()).is_some_and(|row| row.visible())
    })
    .await;
    let revision = cx.update(|cx| view.read(cx).session.revision());
    act(cx, h, |w, cx| {
        w.click("effects-filters", cx);
        let kind = ("effects-type", 0_u64);
        let vendor = SharedString::from("effects-vendor-apple");
        w.click(kind, cx);
        let vendor_bounds = w.find(vendor.clone()).bounds();
        let options_bounds = w.find("effects-filter-options").bounds();
        if vendor_bounds.bottom() > options_bounds.bottom() {
            w.scroll(
                "effects-filter-options",
                gpui_kit::ScrollDelta::Pixels(point(
                    px(0.),
                    options_bounds.bottom() - vendor_bounds.bottom() - px(4.),
                )),
                cx,
            );
        }
        w.click(vendor.clone(), cx);
        assert_eq!(w.find(kind).checked(), Some(true));
        assert_eq!(w.find(vendor).checked(), Some(true));
        w.click("effects-filters", cx);
        assert!(w.find(row_id.clone()).visible());

        w.click(effect_row.clone(), cx);
        w.click("search", cx);
        w.press("secondary-a", cx);
        w.input("No matching unit 192f1f3", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        assert!(w.try_find(row_id.clone()).is_none());
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("secondary-a", cx);
        w.input(&filter.name, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        choose(w, cx, effect_option.clone(), m::FAVORITE_EFFECT.text(cx));
    });
    act(cx, h, |w, cx| {
        choose(w, cx, "effects-collection", m::EFFECT_RECENT.text(cx));
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find(row_id.clone()).is_none());
        choose(w, cx, "effects-collection", m::EFFECT_FAVORITES.text(cx));
    });
    act(cx, h, |w, cx| {
        assert!(w.find(row_id.clone()).visible());
        w.click("effects-collection", cx);
        w.press("escape", cx);
        assert!(w.find(row_id.clone()).visible());
        w.click("effects-rescan", cx);
    });
    cx.wait_for(h, timeout, |w, _| {
        w.find("effects-rescan").disabled().is_none()
            && w.try_find(row_id.clone()).is_some_and(|row| row.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        w.click("effects-rescan", cx);
        w.press("f5", cx);
        assert!(w.try_find("effects-rescan").is_none());
        show_browser(w, cx);
        assert!(w.find(row_id.clone()).visible());
        assert_eq!(w.find("search").value(), Some(filter.name.as_str()));
        assert_eq!(view.read(cx).session.revision(), revision);
        choose(w, cx, format!("overview-add-insert-{track:?}"), &choice)
    });
    cx.wait_for(h, timeout, |_, cx| {
        view.read(cx)
            .session
            .channel(track)
            .unwrap()
            .inserts()
            .len()
            == 1
    })
    .await;
    let first = inserts(cx, &view, track)[0];
    act(cx, h, |w, cx| {
        choose(w, cx, "effects-collection", m::EFFECT_RECENT.text(cx));
    });
    act(cx, h, |w, cx| {
        assert!(w.find(row_id.clone()).visible());
        assert_eq!(w.find("browser-sort-vendor").disabled(), Some(true));
        choose(w, cx, "effects-collection", m::EFFECT_FAVORITES.text(cx));
    });
    act(cx, h, |w, cx| {
        w.click(effect_row, cx);
        assert_eq!(
            view.read(cx).session.channel(track).unwrap().inserts(),
            [first]
        );
        w.press("enter", cx);
    });
    cx.wait_for(h, timeout, |_, cx| {
        view.read(cx)
            .session
            .channel(track)
            .unwrap()
            .inserts()
            .len()
            == 2
    })
    .await;
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(inserts(cx, &view, track), [first]);
    act(cx, h, |w, cx| {
        w.drag_to(row_id.clone(), format!("header-name-{track:?}"), cx)
    });
    cx.wait_for(h, timeout, |_, cx| {
        view.read(cx)
            .session
            .channel(track)
            .unwrap()
            .inserts()
            .len()
            == 2
    })
    .await;
    let second = inserts(cx, &view, track)[1];
    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        w.click(format!("slots-bypass-{track:?}-{second:?}"), cx);
        choose(
            w,
            cx,
            format!("slots-insert-commands-{track:?}-{second:?}"),
            "Move earlier",
        );
    });
    assert_eq!(inserts(cx, &view, track), [second, first]);
    act(cx, h, |w, cx| {
        w.click("mixer-overlay-close", cx);
        w.press(UNDO, cx);
    });
    assert_eq!(inserts(cx, &view, track), [first, second]);
    let send_row = row_id_for(send_effect);
    act(cx, h, |w, cx| {
        choose(w, cx, effect_option, m::UNFAVORITE_EFFECT.text(cx));
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find(row_id.clone()).is_none());
        assert_eq!(w.find("effects-filters").focused(), Some(true));
        w.click("effects-reset-conditions", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| w.input(&send_effect.name, cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        w.drag_to(send_row, format!("overview-send-rack-{track:?}"), cx)
    });
    cx.wait_for(h, timeout, |_, cx| {
        view.read(cx).session.channel(track).unwrap().sends().len() == 1
    })
    .await;
    let (bus, delay) = cx.update(|cx| {
        let session = &view.read(cx).session;
        let bus = session.channel(track).unwrap().sends()[0].0;
        let delay = session.channel(bus).unwrap().inserts()[0];
        let state = session.plugin_state(delay).unwrap();
        assert_eq!(state.key(), &send_effect.key);
        (bus, delay)
    });
    act(cx, h, |w, cx| {
        w.click("search", cx);
        w.press("secondary-a", cx);
        w.press("backspace", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        choose(w, cx, "effects-collection", m::EFFECT_RECENT.text(cx));
    });
    act(cx, h, |w, cx| {
        if send_effect.key != filter.key {
            let newest = w.find(row_id_for(send_effect));
            let older = w.find(row_id.clone());
            assert!(newest.bounds().top() < older.bounds().top());
        }
        w.click(format!("mix-channel-{bus:?}"), cx);
        if w.try_find(format!("inspector-channel-{bus:?}")).is_none() {
            w.press("f4", cx);
        }
        assert!(w.find(format!("inspector-channel-{bus:?}")).visible());
        assert!(w.find(format!("mix-strip-{bus:?}")).visible());
        w.click("single-channel", cx);
        assert!(w.find("single-channel-panel").visible());
        assert!(
            w.find(format!("overview-insert-commands-{bus:?}-{delay:?}"))
                .visible()
        );
        w.click(format!("overview-remove-return-{bus:?}"), cx);
    });
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.channel(bus).is_none());
        assert!(session.channel(track).unwrap().sends().is_empty());
    });
    act(cx, h, |w, cx| w.click("undo", cx));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.channel(track).unwrap().sends()[0].0, bus);
        assert_eq!(session.channel(bus).unwrap().inserts(), [delay]);
        assert!(session.bypassed(track, second));
    });
    let dir = tempfile::tempdir().unwrap();
    let file = document::save_untitled(cx, h, dir.path()).await;
    let origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(document::OPEN, cx));
    document::choose_open_path(cx, &file);
    cx.wait_for(h, timeout, |_, cx| view.read(cx).session.origin() != origin)
        .await;
    assert_eq!(inserts(cx, &view, track), [first, second]);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.bypassed(track, second));
        assert_eq!(session.channel(track).unwrap().sends()[0].0, bus);
    });
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        assert_eq!(
            w.find("effects-collection").label(),
            Some(
                format!(
                    "{}: {}",
                    m::EFFECT_COLLECTION.text(cx),
                    m::EFFECT_RECENT.text(cx),
                )
                .as_str()
            ),
        );
        assert!(w.find(row_id_for(send_effect)).visible());
    });
    eprintln!(
        "Real Audio Units: insert {}, send {}",
        filter.name, send_effect.name
    );
}

const BUILT_IN_EQ: &str = "foil-equalizer";

fn built_in_row() -> (SharedString, usize) {
    (BUILT_IN_EQ.into(), 1)
}

fn show_built_in_eq(w: &mut Window, cx: &mut App) {
    show_browser(w, cx);
    w.click("browser-tab-effects", cx);
    assert!(w.find(BUILT_IN_EQ).visible());
}

fn assert_built_in_eq(cx: &mut TestAppContext, view: &Entity<FoilApp>, device: DeviceId) {
    cx.update(|cx| {
        let unit = view.read(cx).session.plugin_state(device).unwrap();
        assert_eq!(*unit.key(), PluginKey::BuiltIn(BuiltInEffect::Equalizer));
    });
}

fn history_len(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> usize {
    cx.update(|cx| view.read(cx).session.history().past().len())
}

fn fx_returns(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<ChannelId> {
    cx.update(|cx| {
        view.read(cx)
            .session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .filter(|id| matches!(id, ChannelId::Fx(_)))
            .collect()
    })
}

#[gpui_kit::test]
async fn built_in_eq_is_inserted_from_the_browser_without_an_audio_device(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let edits = history_len(cx, &view);
    for keyboard in [true, false] {
        act(cx, h, |w, cx| {
            show_built_in_eq(w, cx);
            if keyboard {
                w.click(built_in_row(), cx);
                assert!(
                    view.read(cx)
                        .session
                        .channel(track)
                        .unwrap()
                        .inserts()
                        .is_empty()
                );
                w.press("enter", cx);
            } else {
                w.double_click(built_in_row(), cx);
            }
        });
        let [device] = inserts(cx, &view, track)[..] else {
            panic!("one EQ on the track");
        };
        assert_built_in_eq(cx, &view, device);
        assert_eq!(history_len(cx, &view), edits + 1);
        act(cx, h, |w, cx| w.press(UNDO, cx));
        assert!(inserts(cx, &view, track).is_empty());
    }
}

#[gpui_kit::test]
async fn built_in_eq_is_added_by_drag_rack_and_fx_return_with_one_undo_each(
    cx: &mut TestAppContext,
) {
    use crate::messages::mixer as m;

    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let edits = history_len(cx, &view);

    act(cx, h, |w, cx| {
        show_built_in_eq(w, cx);
        // Leave the search field, which would keep Undo for its own text.
        w.click(built_in_row(), cx);
        w.drag_to(BUILT_IN_EQ, format!("header-name-{track:?}"), cx);
    });
    cx.run_until_parked();
    let [dragged] = inserts(cx, &view, track)[..] else {
        panic!("one dropped EQ on the track");
    };
    assert_built_in_eq(cx, &view, dragged);
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert!(inserts(cx, &view, track).is_empty());

    act(cx, h, |w, cx| {
        show_mix(w, cx);
        choose(w, cx, format!("overview-add-insert-{track:?}"), "EQ · Foil");
    });
    cx.run_until_parked();
    let [racked] = inserts(cx, &view, track)[..] else {
        panic!("one EQ from the rack");
    };
    assert_built_in_eq(cx, &view, racked);
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert!(inserts(cx, &view, track).is_empty());

    act(cx, h, |w, cx| {
        show_built_in_eq(w, cx);
        w.click(built_in_row(), cx);
        let options = (SharedString::from(BUILT_IN_EQ), 0usize);
        choose(w, cx, options, m::ADD_FX.text(cx));
    });
    cx.run_until_parked();
    let [bus] = fx_returns(cx, &view)[..] else {
        panic!("one FX return");
    };
    let [returned] = inserts(cx, &view, bus)[..] else {
        panic!("one EQ on the return");
    };
    assert_built_in_eq(cx, &view, returned);
    assert!(inserts(cx, &view, track).is_empty());
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert!(fx_returns(cx, &view).is_empty());
}

#[gpui_kit::test]
async fn built_in_eq_slots_are_ready_and_bypass_and_reorder_undo(cx: &mut TestAppContext) {
    use crate::messages::mixer as m;

    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| {
        show_built_in_eq(w, cx);
        w.click(built_in_row(), cx);
        w.press("enter", cx);
        w.press("enter", cx);
    });
    let [first, second] = inserts(cx, &view, track)[..] else {
        panic!("two EQs on the track");
    };
    let commands = format!("slots-insert-commands-{track:?}-{second:?}");

    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        // A built-in effect needs no host, so it is ready even without an audio device.
        let ready = m::panel_title("EQ", m::PREPARED.text(cx));
        assert_eq!(w.find(commands.clone()).label(), Some(ready.as_str()));
        w.click(commands.clone(), cx);
        assert!(
            w.within("popup-menu")
                .try_find_by_label(m::RETRY.text(cx))
                .is_none()
        );
        w.press("escape", cx);
    });
    // The menu leaves only after this update, so the next keys reach the rack.
    act(cx, h, |w, cx| {
        w.click(format!("slots-bypass-{track:?}-{second:?}"), cx);
        w.press("escape", cx);
    });
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, second)));
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.bypassed(track, second)));
    assert_eq!(inserts(cx, &view, track), [first, second]);

    act(cx, h, |w, cx| {
        open_inserts(w, cx, track);
        choose(w, cx, commands, m::MOVE_UP.text(cx));
    });
    assert_eq!(inserts(cx, &view, track), [second, first]);
    act(cx, h, |w, cx| {
        w.click("mixer-overlay-close", cx);
        w.press(UNDO, cx);
    });
    assert_eq!(inserts(cx, &view, track), [first, second]);
}

fn assert_on_screen(w: &Window, id: impl Into<ElementId>) {
    let element = w.find(id);
    let bounds = element.bounds();
    let window = w.viewport_size();
    assert!(element.visible());
    assert!(
        bounds.left() >= px(0.)
            && bounds.top() >= px(0.)
            && bounds.right() <= window.width
            && bounds.bottom() <= window.height,
        "clipped: {bounds:?} in {window:?}"
    );
}

async fn built_in_eq_in_the_smallest_window(cx: &mut TestAppContext, system_tag: &'static str) {
    use crate::messages::mixer as m;

    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    cx.simulate_window_resize(h, size(px(640.), px(480.)));

    act(cx, h, |w, cx| {
        show_built_in_eq(w, cx);
        assert_on_screen(w, BUILT_IN_EQ);
        w.click((SharedString::from(BUILT_IN_EQ), 0usize), cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label(m::ADD_FX.text(cx)).is_some());
        w.press("escape", cx);
        w.click(built_in_row(), cx);
        w.press("enter", cx);
    });
    let [device] = inserts(cx, &view, track)[..] else {
        panic!("one EQ on the track");
    };

    act(cx, h, |w, cx| {
        if w.try_find("return-timeline")
            .is_some_and(|button| button.visible())
        {
            w.click("return-timeline", cx);
        }
        show_mix(w, cx);
        w.click(format!("mix-inserts-{track:?}"), cx);
        let commands = format!("slots-insert-commands-{track:?}-{device:?}");
        assert_on_screen(w, commands.clone());
        assert_on_screen(w, format!("slots-bypass-{track:?}-{device:?}"));
        let ready = m::panel_title("EQ", m::PREPARED.text(cx));
        assert_eq!(w.find(commands).label(), Some(ready.as_str()));
    });
}

#[gpui_kit::test]
async fn built_in_eq_fits_the_smallest_window_in_english(cx: &mut TestAppContext) {
    built_in_eq_in_the_smallest_window(cx, "en-US").await;
}

#[gpui_kit::test]
async fn built_in_eq_fits_the_smallest_window_in_korean(cx: &mut TestAppContext) {
    built_in_eq_in_the_smallest_window(cx, "ko-KR").await;
}
