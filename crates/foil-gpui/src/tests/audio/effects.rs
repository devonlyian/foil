use super::*;
use foil_audio::{AuEditorState, AudioError};
use foil_project::session::{
    DeviceId,
    routing::{AuKey, AuState, RoutingOp, SEND_SILENCE_DB},
};
use gpui_kit::ElementId;
use std::sync::Arc;

const SAVE: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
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

fn add_track(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) -> ChannelId {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::AddAudioTrack, w, cx);
            app.selected
        })
    })
}

fn unit(name: &str) -> AuState {
    AuState::new(
        AuKey::new(
            u32::from_be_bytes(*b"aufx"),
            u32::from_be_bytes(*b"lpas"),
            u32::from_be_bytes(*b"appl"),
        ),
        name,
        1,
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

fn add_insert(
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

fn editor_event(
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
                .receive_test_au_event(AuEditorState {
                    device,
                    origin: app.session.origin(),
                    revision: app.session.revision(),
                    state: Arc::from(bytes),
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
                .au_state(device)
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
        assert!(session.au_state(device).is_none());
        assert_eq!(session.revision(), revision);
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
            Some("Capturing Audio Unit edits…")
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
                .contains("Couldn’t capture the Audio Unit edits")
        );
    });
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty());
        assert_eq!(
            session.au_state(device).unwrap().state().as_ref(),
            b"pending edit"
        );
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored"]
async fn real_au_routing_scan_add_drop_reorder_and_reopen(cx: &mut TestAppContext) {
    use foil_audio::au;
    const HOST: &str =
        "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored";
    let executable = PathBuf::from(std::env::var_os("FOIL_AU_HOST_EXE").expect(HOST));
    assert!(executable.is_file(), "{HOST}");
    au::set_test_host_executable(&executable).unwrap();
    cx.executor().allow_parking();
    let components = cx
        .executor()
        .spawn(async { au::enumerate() })
        .await
        .unwrap();
    let filter = [*b"lpas", *b"hpas", *b"hipa"]
        .into_iter()
        .find_map(|subtype| {
            components.iter().find(|component| {
                component.description.component_type.to_be_bytes() == *b"aufx"
                    && component.description.subtype.to_be_bytes() == subtype
                    && component.description.manufacturer.to_be_bytes() == *b"appl"
            })
        })
        .expect("No supported Apple AU filter was enumerated");
    let key = filter.description;
    let row_id = format!(
        "au-{:08x}-{:08x}-{:08x}-{}",
        key.component_type, key.subtype, key.manufacturer, filter.version
    );
    let choice = format!("{} · {}", filter.name, filter.manufacturer_name);
    let (h, view, _) = open_manual(cx).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        show_browser(w, cx);
        w.click("browser-tab-effects", cx);
        w.click("search", cx);
        w.input(&filter.name, cx);
    });
    let timeout = Duration::from_secs(12);
    cx.wait_for(h, timeout, |w, _| {
        w.try_find(row_id.clone()).is_some_and(|row| row.visible())
    })
    .await;
    act(cx, h, |w, cx| {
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
        w.click((SharedString::from(row_id.clone()), 1usize), cx);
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
    act(cx, h, |w, cx| {
        w.drag_to(row_id, format!("overview-send-rack-{track:?}"), cx)
    });
    cx.wait_for(h, timeout, |_, cx| {
        view.read(cx).session.channel(track).unwrap().sends().len() == 1
    })
    .await;
    let bus = cx.update(|cx| view.read(cx).session.channel(track).unwrap().sends()[0].0);
    act(cx, h, |w, cx| {
        w.click(format!("mix-channel-{track:?}"), cx);
        w.press(UNDO, cx);
    });
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.channel(bus).is_none());
        assert!(session.channel(track).unwrap().sends().is_empty());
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
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, second)));
}
