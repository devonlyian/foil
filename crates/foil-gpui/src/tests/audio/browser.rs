use super::*;
use foil_audio::PreviewPhase;
use foil_project::{
    session::timing::{AudioTempo, TimingChange, TimingEdit},
    session::{
        DeviceId,
        midi::{MidiClipInput, MidiEdit},
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    },
    time::{TempoMap, TempoPoint, TempoRate, Time, Transition},
};
use std::{fs, sync::Arc};

const ADD: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
const MIDI: &[u8] = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x13\0\xff\x51\x03\x09\xeb\x10\0\x90\x3c\x60\x30\x80\x3c\0\0\xff\x2f\0";

fn label(path: &Path) -> String {
    crate::messages::display_path(&path.canonicalize().unwrap()).to_string()
}

pub(super) fn select_file(w: &mut Window, cx: &mut App, label: &str) {
    let at = w.find_by_label(label).bounds().center();
    w.pointer_down(at, MouseButton::Left, cx);
    w.pointer_up(at, MouseButton::Left, cx);
}

pub(super) async fn browse(cx: &mut TestAppContext, h: AnyWindowHandle, root: &Path, first: &str) {
    act(cx, h, |w, cx| {
        w.press("f9", cx);
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-search").focused(), Some(true));
        let choose = w.find("browser-choose-folder").bounds();
        let search = w.find("browser-search").bounds();
        assert_eq!(choose.center().y, search.center().y);
        assert!(choose.right() <= search.left());
        w.click("browser-choose-folder", cx);
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![root.to_path_buf()])
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(first).is_some())
        .await;
}

fn retime(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    change: impl FnOnce(&FoilApp) -> TimingChange,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let change = change(app);
            let edit = TimingEdit::new(&app.session, change).unwrap();
            app.execute(Command::Timing(Box::new(edit)), w, cx);
        });
    });
    cx.run_until_parked();
}

fn offer(w: &Window, ix: usize) -> String {
    let button = w.find(("import-tempo-use", ix));
    button.label().unwrap().to_owned()
}

#[gpui_kit::test]
async fn tempo_map_review_import_reads_tempo_guesses_where_files_land(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let files = ["One.wav", "Two.wav"].map(|name| wav(dir.path(), name, 48_000, 192_000));
    let (h, view) = open(cx).await;
    // 120 BPM for the first bar, 60 BPM from there: the second file of a sequence starts in it.
    retime(cx, h, &view, |app| {
        let points = [(0, 120.), (3840, 60.)].map(|(pulse, bpm)| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        });
        let meters = app.session.tempo().meters().to_vec();
        TimingChange::Map(TempoMap::new(points.into(), meters).unwrap())
    });
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.);
        drop_files(w, cx, at, files.into());
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(offer(w, 1), "Use 120 BPM · 2 bars");
        w.click("import-sequence", cx);
        assert_eq!(offer(w, 0), "Use 120 BPM · 2 bars");
        assert_eq!(offer(w, 1), "Use 60 BPM · 1 bar");
        w.click("import-separate", cx);
        assert_eq!(offer(w, 1), "Use 120 BPM · 2 bars");

        w.click(("import-tempo-use", 1_usize), cx);
        assert!(w.try_find(("import-tempo-unknown", 1_usize)).is_none());
        w.click(("import-tempo-double", 1_usize), cx);
        assert_eq!(offer(w, 1), "Use 240 BPM · adjusted");
        assert!(w.find(("import-tempo-unknown", 1_usize)).visible());
    });
}

#[gpui_kit::test]
async fn tempo_map_review_import_onto_a_fixed_track_does_not_promise_following(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let bed = wav(dir.path(), "Bed.wav", 48_000, 96_000);
    let files = ["One.wav", "Two.wav"].map(|name| wav(dir.path(), name, 48_000, 96_000));
    let (h, view) = open(cx).await;
    let track = import_at_start(cx, h, &view, bed).await;
    retime(cx, h, &view, |_| {
        TimingChange::TrackMode(track, AudioTempo::Fixed)
    });
    act(cx, h, |w, cx| {
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let x = lane.left() + lane.size.width * beat_fraction(&view, cx, 8.);
        drop_files(w, cx, point(x, lane.center().y), files.into());
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        let hint = |w: &Window| {
            let hint = w.find(("import-tempo-unknown", 0_usize));
            hint.label().unwrap().to_owned()
        };
        // Separate new tracks follow the song; the chosen fixed track does not.
        assert_eq!(hint(w), "No file tempo — only the start follows");
        w.click("import-sequence", cx);
        assert_eq!(
            hint(w),
            "No file tempo — this track does not follow the song tempo"
        );
    });
}

#[gpui_kit::test]
async fn tempo_map_review_import_offers_no_tempo_the_song_would_ignore(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let bed = wav(dir.path(), "Bed.wav", 48_000, 96_000);
    let fresh = wav(dir.path(), "Fresh.wav", 48_000, 96_000);
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, bed.clone()).await;
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.);
        drop_files(w, cx, at, vec![bed, fresh.clone(), fresh]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, _| {
        // Already in the song without a tempo, and repeated within this import.
        assert!(w.try_find(("import-tempo-use", 0_usize)).is_none());
        assert!(w.find(("import-tempo-use", 1_usize)).visible());
        assert!(w.try_find(("import-tempo-use", 2_usize)).is_none());
    });
}

#[gpui_kit::test]
async fn browser_home_keyboard_opens_instruments_and_inserts_once(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert!(w.find("browser-home-instruments").visible());
        assert!(w.try_find("browser-foil-piano").is_none());
        let before = &view.read(cx).session;
        let channel_count = before.channels().len();
        let revision = before.revision();

        w.press("f5", cx);
        w.press("f5", cx);
        assert_eq!(w.find("browser-home-instruments").focused(), Some(true));
        w.press("enter", cx);
        assert!(w.find("browser-foil-piano").visible());
        assert!(w.try_find("browser-import-wav").is_none());
        assert!(w.try_find("browser-add-to-track").is_none());
        assert_eq!(view.read(cx).session.revision(), revision);

        for _ in 0..8 {
            if w.find("browser-foil-piano").focused() == Some(true) {
                break;
            }
            w.press("tab", cx);
        }
        assert_eq!(w.find("browser-foil-piano").focused(), Some(true));
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("enter", cx);
        let app = view.read(cx);
        assert_eq!(app.session.channels().len(), channel_count + 1);
        assert_eq!(app.session.revision(), revision + 1);
        assert!(
            app.session
                .channel(app.selected)
                .unwrap()
                .instrument()
                .is_some()
        );
    });
}

async fn choose_slot_command(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    trigger: impl Into<gpui_kit::ElementId>,
    label: &str,
) {
    act(cx, h, |w, cx| w.click(trigger, cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, label)
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
}

fn show_instruments(w: &mut Window, cx: &mut App) {
    show_browser(w, cx);
    w.click("browser-tab-instruments", cx);
}

fn instrument_drag_start(w: &mut Window, cx: &mut App, from: Point<Pixels>, to: Point<Pixels>) {
    w.pointer_down(from, MouseButton::Left, cx);
    w.pointer_move(from - point(px(12.), px(0.)), Some(MouseButton::Left), cx);
    w.pointer_move(to, Some(MouseButton::Left), cx);
}

#[gpui_kit::test]
async fn au_instrument_browser_filter_does_not_add_a_hidden_selection(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    let revision = act(cx, h, |w, cx| {
        show_instruments(w, cx);
        w.click("browser-foil-piano", cx);
        assert_eq!(w.find("browser-foil-piano").focused(), Some(true));
        assert!(view.read(cx).session.clips().is_empty());
        focus_browser_search(w, cx);
        w.input("not an instrument", cx);
        view.read(cx).session.revision()
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-foil-piano").is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        if w.try_find("browser-add-instrument")
            .is_some_and(|s| s.visible())
        {
            w.click("browser-add-instrument", cx);
        }
        assert!(view.read(cx).session.clips().is_empty());
        assert_eq!(view.read(cx).session.revision(), revision);
        focus_browser_search(w, cx);
        w.press("secondary-a", cx);
        w.input("pIaNo", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-foil-piano")
            .is_some_and(|s| s.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        w.double_click("browser-foil-piano", cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        let clip = app.selected_clip().unwrap();
        assert_eq!(
            app.session.channel(clip.channel()).unwrap().instrument(),
            Some("Foil Piano")
        );
    });
}

#[gpui_kit::test]
async fn au_instrument_browser_drop_only_commits_on_an_empty_lane(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let track = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        let track = view.read(cx).selected;
        w.click("arrange-automation", cx);
        track
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        show_instruments(w, cx);
        let from = w.find("browser-foil-piano").bounds().center();
        let beat = ruler_at(w, beat_fraction(&view, cx, 8.0625));
        let empty = point(beat.x, w.find("add-lane").bounds().center().y);
        let outside = point(beat.x, w.find("position").bounds().center().y);
        let revision = view.read(cx).session.revision();

        for lane in [
            format!("timeline-lane-{track:?}"),
            format!("automation-lane-{track:?}"),
        ] {
            let target = w.find(lane);
            assert!(target.visible());
            let to = point(beat.x, target.bounds().center().y);
            instrument_drag_start(w, cx, from, to);
            assert!(
                w.find("instrument-drop-preview")
                    .label()
                    .is_some_and(|label| {
                        label.contains(crate::messages::editor::DROP_INSTRUMENT.text(cx))
                    })
            );
            w.pointer_up(to, MouseButton::Left, cx);
            assert_eq!(view.read(cx).session.revision(), revision);
        }

        instrument_drag_start(w, cx, from, empty);
        assert!(w.find("instrument-drop-preview").visible());
        w.pointer_move(outside, Some(MouseButton::Left), cx);
        assert!(w.try_find("instrument-drop-preview").is_none());
        w.pointer_up(outside, MouseButton::Left, cx);

        instrument_drag_start(w, cx, from, empty);
        assert!(w.find("instrument-drop-preview").visible());
        w.press("escape", cx);
        w.pointer_up(empty, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert!(view.read(cx).session.clips().is_empty());

        instrument_drag_start(w, cx, from, empty);
        assert!(w.find("instrument-drop-preview").visible());
        view.update(cx, |app, cx| app.execute(Command::AddAudioTrack, w, cx));
        w.render_frame(cx);
        let empty = point(beat.x, w.find("add-lane").bounds().center().y);
        w.pointer_move(empty, Some(MouseButton::Left), cx);
        w.pointer_up(empty, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert!(view.read(cx).session.clips().is_empty());

        let from = w.find("browser-foil-piano").bounds().center();
        let x = ruler_at(w, beat_fraction(&view, cx, 8.0625)).x;
        let empty = point(x, w.find("add-lane").bounds().center().y);
        instrument_drag_start(w, cx, from, empty);
        w.pointer_up(empty, MouseButton::Left, cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 2);
        let clip = app.selected_clip().unwrap();
        assert_ne!(clip.channel(), track);
        assert_eq!(clip.pulse_range(), Some(7680..38_400));
        assert_eq!(
            app.session.channel(clip.channel()).unwrap().instrument(),
            Some("Foil Piano")
        );
        w.press(UNDO, cx);
        let session = &view.read(cx).session;
        assert!(session.clips().is_empty());
        assert!(!session.channel(track).unwrap().is_instrument());
    });
}

const UNAVAILABLE: &str = "Unavailable Fixture Instrument";
const OPAQUE_STATE: &[u8] = b"saved instrument settings";

fn add_unavailable_instrument(
    w: &mut Window,
    cx: &mut App,
    view: &Entity<FoilApp>,
) -> (ChannelId, DeviceId) {
    view.update(cx, |app, cx| {
        // A saved unit with an unregistered component code is portable and needs no host fixture.
        let unit = PluginState::new(
            PluginKey::AudioUnit {
                component: AuKey::new(
                    u32::from_be_bytes(*b"aumu"),
                    u32::from_be_bytes(*b"ftst"),
                    u32::from_be_bytes(*b"foil"),
                ),
                version: 1,
            },
            UNAVAILABLE,
            Arc::from(OPAQUE_STATE),
        );
        let edit = MidiEdit::new_plugin_track(
            &app.session,
            unit,
            MidiClipInput::new("Preserved clip", 0, 7680, Vec::new(), Vec::new()),
        );
        app.execute(Command::Midi(edit), w, cx);
        let track = app.selected;
        let device = app
            .session
            .channel(track)
            .unwrap()
            .instrument_device()
            .unwrap();
        (track, device)
    })
}

async fn replace_unavailable_instrument(cx: &mut TestAppContext, narrow: bool) {
    let (system_tag, replace, cancel) = if narrow {
        ("ko-KR", "악기 교체…", "취소")
    } else {
        ("en-US", "Replace instrument…", "Cancel")
    };
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view) = open(cx).await;
    let (width, height) = if narrow { (640., 480.) } else { (1628., 1044.) };
    cx.simulate_window_resize(h, size(px(width), px(height)));
    let (track, device, clip, beat, revision, trigger, return_target) = act(cx, h, |w, cx| {
        crate::theme::change(!narrow, None, cx);
        w.render_frame(cx);
        if !w.try_find("timeline-ruler").is_some_and(|s| s.visible()) {
            w.click("return-timeline", cx);
        }
        let (track, device) = add_unavailable_instrument(w, cx, &view);
        w.render_frame(cx);
        let clip = view.read(cx).session.clips()[0].id();
        w.click(format!("timeline-clip-{clip:?}"), cx);
        seek_ruler_beat(w, cx, &view, 2.);
        assert_eq!(view.read(cx).selected_clip().unwrap().id(), clip);
        let beat = view.read(cx).transport.beat;
        let header = format!("header-name-{track:?}");
        let (trigger, return_target) = if narrow {
            (format!("header-actions-{track:?}"), header)
        } else {
            if w.try_find("inspector-instrument")
                .is_none_or(|s| !s.visible())
            {
                w.press("f4", cx);
            }
            (
                "inspector-instrument".to_owned(),
                "inspector-instrument".to_owned(),
            )
        };
        assert!(w.find(trigger.clone()).visible());
        assert_eq!(crate::theme::dark(cx), !narrow);
        let revision = view.read(cx).session.revision();
        (track, device, clip, beat, revision, trigger, return_target)
    });
    choose_slot_command(cx, h, trigger.clone(), replace).await;
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-cancel-instrument")
            .is_some_and(|s| s.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("browser-cancel-instrument").label(), Some(cancel));
        w.click("browser-foil-piano", cx);
        assert_eq!(w.find("browser-foil-piano").focused(), Some(true));
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("escape", cx);
    });
    // Cancel restores the previous workspace first, then focuses its rendered slot or header.
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-cancel-instrument").is_none()
            && [&trigger, &return_target].into_iter().any(|id| {
                w.try_find(id.clone())
                    .is_some_and(|s| s.visible() && s.focused() == Some(true))
            })
    })
    .await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(
            app.session.plugin_state(device).unwrap().state().as_ref(),
            OPAQUE_STATE
        );
    });
    choose_slot_command(cx, h, trigger, replace).await;
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-replace-instrument")
            .is_some_and(|s| s.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        if !narrow {
            let from = w.find("browser-foil-piano").bounds().center();
            let to = w.find("add-lane").bounds().center();
            instrument_drag_start(w, cx, from, to);
            assert!(w.try_find("instrument-drop-preview").is_none());
            w.pointer_up(to, MouseButton::Left, cx);
        }
        w.click("browser-foil-piano", cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        if narrow {
            w.press("enter", cx);
        } else {
            w.click("browser-replace-instrument", cx);
        }
    });
    cx.wait_for(h, TIMEOUT, |_, cx| {
        view.read(cx).session.channel(track).unwrap().instrument() == Some("Foil Piano")
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(app.selected_clip().unwrap().id(), clip);
        assert_eq!(app.transport.beat, beat);
        assert!(app.session.plugin_state(device).is_none());
        assert!(w.try_find("browser-cancel-instrument").is_none());

        w.press(UNDO, cx);
        let app = view.read(cx);
        let channel = app.session.channel(track).unwrap();
        assert_eq!(channel.instrument(), Some(UNAVAILABLE));
        assert_eq!(channel.instrument_device(), Some(device));
        assert_eq!(app.selected_clip().unwrap().id(), clip);
        assert_eq!(app.transport.beat, beat);
        assert_eq!(
            app.session.plugin_state(device).unwrap().state().as_ref(),
            OPAQUE_STATE
        );
    });
}

#[gpui_kit::test]
async fn au_instrument_browser_replaces_from_wide_dark_inspector(cx: &mut TestAppContext) {
    replace_unavailable_instrument(cx, false).await;
}

#[gpui_kit::test]
async fn au_instrument_browser_replaces_from_narrow_light_track_menu(cx: &mut TestAppContext) {
    replace_unavailable_instrument(cx, true).await;
}

#[gpui_kit::test]
async fn au_instrument_browser_mix_edits_close_stale_replacement(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let (track, device, other, other_device) = act(cx, h, |w, cx| {
        let (track, device) = add_unavailable_instrument(w, cx, &view);
        let (other, other_device) = add_unavailable_instrument(w, cx, &view);
        w.render_frame(cx);
        let clip = view
            .read(cx)
            .session
            .clips()
            .iter()
            .find(|clip| clip.channel() == track)
            .unwrap()
            .id();
        w.click(format!("timeline-clip-{clip:?}"), cx);
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
        (track, device, other, other_device)
    });
    let open_replacement = |w: &mut Window, _: &mut App| {
        w.try_find("browser-replace-instrument")
            .is_some_and(|button| button.visible())
    };
    for editor_state in [false, true] {
        choose_slot_command(cx, h, "inspector-instrument", "Replace instrument…").await;
        cx.wait_for(h, TIMEOUT, open_replacement).await;
        act(cx, h, |w, cx| {
            w.click("browser-foil-piano", cx);
            if editor_state {
                view.update(cx, |app, cx| {
                    let edit = RoutingEdit::new(
                        &app.session,
                        RoutingOp::State {
                            channel: other,
                            device: other_device,
                            state: Arc::from(b"new editor settings".as_slice()),
                            own: Arc::default(),
                            version: None,
                        },
                    );
                    assert!(app.apply_plugin_state(Command::Routing(edit), w, cx));
                });
            } else {
                w.click(format!("header-mute-{track:?}"), cx);
            }
        });
        cx.wait_for(h, TIMEOUT, |w, cx| {
            w.try_find("browser-replace-instrument").is_none()
                && w.try_find("inspector-instrument")
                    .is_some_and(|button| button.focused() == Some(true))
                && w.try_find("arrange-status").is_some_and(|status| {
                    status.label()
                        == Some(crate::messages::browser::INSTRUMENT_TARGET_CHANGED.text(cx))
                })
        })
        .await;
        cx.update(|cx| {
            let session = &view.read(cx).session;
            assert!(session.muted(track));
            assert_eq!(
                session.channel(track).unwrap().instrument_device(),
                Some(device)
            );
            assert_eq!(
                session.plugin_state(other_device).unwrap().state().as_ref(),
                if editor_state {
                    b"new editor settings".as_slice()
                } else {
                    OPAQUE_STATE
                }
            );
        });
    }

    choose_slot_command(cx, h, "inspector-instrument", "Replace instrument…").await;
    cx.wait_for(h, TIMEOUT, open_replacement).await;
    act(cx, h, |w, cx| {
        w.click("browser-foil-piano", cx);
        w.click("browser-replace-instrument", cx);
        assert_eq!(
            view.read(cx).session.channel(track).unwrap().instrument(),
            Some("Foil Piano")
        );
        assert!(w.try_find("browser-replace-instrument").is_none());
        assert!(w.try_find("arrange-status").is_none());
    });
}

#[gpui_kit::test]
async fn au_instrument_browser_failed_flush_does_not_open_replacement(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let (track, device, revision) = act(cx, h, |w, cx| {
        let (track, device) = add_unavailable_instrument(w, cx, &view);
        let revision = view.update(cx, |app, cx| {
            // Reuse the instrument editor event seam, but leave its manual host unpumped.
            app.audio
                .as_mut()
                .unwrap()
                .receive_test_plugin_event(foil_audio::PluginEditorState {
                    device,
                    origin: app.session.origin(),
                    revision: app.session.revision(),
                    state: Arc::from(b"latest editor settings".as_slice()),
                    own: Arc::default(),
                    version: None,
                });
            app.audio_update(w, cx);
            assert_eq!(
                app.session.plugin_state(device).unwrap().state().as_ref(),
                b"latest editor settings"
            );
            app.session.revision()
        });
        w.render_frame(cx);
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
        (track, device, revision)
    });
    choose_slot_command(cx, h, "inspector-instrument", "Replace instrument…").await;
    cx.wait_for(h, TIMEOUT, |_, cx| {
        view.read(cx).audio.as_ref().unwrap().plugin_flush_pending()
    })
    .await;
    // No render pump can acknowledge the flush; advance only GPUI's test clock.
    cx.executor().advance_clock(Duration::from_secs(12));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("arrange-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|text| text.contains("Couldn’t capture the plug-in edits"))
        })
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("browser-replace-instrument").is_none());
        let session = &view.read(cx).session;
        assert_eq!(session.revision(), revision);
        assert_eq!(
            session.channel(track).unwrap().instrument_device(),
            Some(device)
        );
        assert_eq!(
            session.plugin_state(device).unwrap().state().as_ref(),
            b"latest editor settings"
        );
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
#[ignore = "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored"]
async fn real_au_instrument_browser(cx: &mut TestAppContext) {
    use foil_audio::plugin::{self, Cancellation, ChainConfig, ChainWorker, UnitSpec};

    const HOST: &str =
        "real AU host: run with FOIL_AU_HOST_EXE=<path to target/debug/foil-app> -- --ignored";
    const TIME: Duration = Duration::from_secs(12);
    let executable = PathBuf::from(std::env::var_os("FOIL_AU_HOST_EXE").expect(HOST));
    assert!(executable.is_file(), "{HOST}");
    plugin::set_test_host_executable(&executable).unwrap();
    cx.executor().allow_parking();
    let components = cx
        .executor()
        .spawn(async { plugin::enumerate_instruments_cancellable(&Cancellation::default()) })
        .await
        .expect("enumerate installed instruments through the real app host");
    let row_id = |component: &plugin::PluginInfo| crate::browser::plugin_id(&component.key);
    let configured = std::env::var("FOIL_TEST_AU_ID").ok();
    let component = components
        .iter()
        .find(|component| {
            let PluginKey::AudioUnit {
                component: desc, ..
            } = &component.key
            else {
                return false;
            };
            desc.component_type.to_be_bytes() == *b"aumu"
                && match configured.as_deref() {
                    Some(id) => row_id(component).as_str() == id,
                    None => {
                        desc.manufacturer.to_be_bytes() == *b"appl"
                            && desc.subtype.to_be_bytes() == *b"samp"
                    }
                }
        })
        .expect("The compatible Apple AUSampler or the exact FOIL_TEST_AU_ID must be installed");
    let id = row_id(component);
    let (h, view, mut output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        show_instruments(w, cx);
        focus_browser_search(w, cx);
        w.input(&component.name, cx);
    });
    cx.wait_for(h, TIME, |w, _| {
        w.try_find(id.clone()).is_some_and(|s| s.visible())
    })
    .await;
    let revision = cx.update(|cx| view.read(cx).session.revision());
    act(cx, h, |w, cx| {
        w.click(id.clone(), cx);
        assert_eq!(w.find(id.clone()).focused(), Some(true));
        assert_eq!(view.read(cx).session.revision(), revision);
        w.click("search", cx);
        w.press("secondary-a", cx);
        w.input("No matching instrument 893fd83", cx);
    });
    cx.wait_for(h, TIME, |w, _| w.try_find(id.clone()).is_none())
        .await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        if w.try_find("browser-add-instrument")
            .is_some_and(|s| s.visible())
        {
            w.click("browser-add-instrument", cx);
        }
        assert_eq!(view.read(cx).session.revision(), revision);
        focus_browser_search(w, cx);
        w.press("secondary-a", cx);
        w.input(&component.maker, cx);
    });
    cx.wait_for(h, TIME, |w, _| {
        w.try_find(id.clone()).is_some_and(|s| s.visible())
    })
    .await;

    // Cancel while the preparation still holds only an intent, before a foreground completion.
    act(cx, h, |w, cx| {
        w.click(id.clone(), cx);
        w.press("enter", cx);
        assert!(w.find("browser-cancel-instrument").visible());
        w.press("f5", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.revision(), revision);
        show_browser(w, cx);
        let from = w.find(id.clone()).bounds().center();
        let add = w.find("add-lane").bounds();
        let to = point(
            ruler_at(w, beat_fraction(&view, cx, 8.0625)).x,
            add.center().y,
        );
        instrument_drag_start(w, cx, from, to);
        assert!(w.find("instrument-drop-preview").visible());
        w.pointer_up(to, MouseButton::Left, cx);
    });
    cx.wait_for(h, TIME, |_, cx| view.read(cx).session.clips().len() == 1)
        .await;
    let (track, clip, device) = cx.update(|cx| {
        let app = view.read(cx);
        let clip = app.selected_clip().unwrap();
        let track = app.session.channel(clip.channel()).unwrap();
        let device = track.instrument_device().expect("an AU, not Foil Piano");
        let state = app.session.plugin_state(device).unwrap();
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(clip.pulse_range(), Some(7680..38_400));
        assert!(track.inserts().is_empty());
        assert_eq!(state.key(), &component.key);
        (track.id(), clip.id(), device)
    });

    act(cx, h, |w, cx| {
        if w.try_find("return-timeline").is_some_and(|s| s.visible()) {
            w.click("return-timeline", cx);
        }
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
        tab_to(w, cx, "inspector-instrument");
        w.press("f11", cx);
    });
    cx.wait_for(h, TIME, |w, cx| {
        output.pump();
        view.update(cx, |app, cx| app.audio_update(w, cx));
        view.read(cx)
            .audio
            .as_ref()
            .unwrap()
            .plugin_slot(device)
            .is_some_and(|slot| slot.editor_open)
    })
    .await;
    choose_slot_command(cx, h, "inspector-instrument", "Close editor").await;
    cx.wait_for(h, TIME, |w, cx| {
        output.pump();
        view.update(cx, |app, cx| app.audio_update(w, cx));
        let audio = view.read(cx).audio.as_ref().unwrap();
        !audio.plugin_editor_open(device)
            && audio
                .plugin_slot(device)
                .is_some_and(|slot| !slot.editor_open)
    })
    .await;

    let (rate, frames, state) = cx.update(|cx| {
        let app = view.read(cx);
        let (rate, frames) = app.audio.as_ref().unwrap().plugin_probe_format();
        let state = app.session.plugin_state(device).unwrap().state().clone();
        (rate, frames, state)
    });
    let spec = UnitSpec::new(component.key.clone(), state);
    let presets = cx
        .executor()
        .spawn(async move {
            let mut worker = ChainWorker::prepare(&[spec], ChainConfig::new(rate, frames, false))?;
            let presets = worker.factory_presets()?;
            worker.close()?;
            Ok::<_, plugin::Error>(presets)
        })
        .await
        .expect("read the exact unit's real factory presets");
    choose_slot_command(cx, h, "inspector-instrument", "Factory presets…").await;
    if let Some(preset) = presets.first() {
        let preset_id = format!("browser-preset-{}", preset.number);
        cx.wait_for(h, TIME, |w, _| {
            w.try_find(preset_id.clone()).is_some_and(|s| s.visible())
        })
        .await;
        act(cx, h, |w, cx| {
            let revision = view.read(cx).session.revision();
            w.click(preset_id, cx);
            assert_eq!(view.read(cx).session.revision(), revision);
            w.click("browser-apply-preset", cx);
        });
    } else {
        cx.wait_for(h, TIME, |w, _| {
            w.try_find("browser-no-factory-presets")
                .is_some_and(|s| s.visible())
        })
        .await;
        act(cx, h, |w, cx| w.click("browser-cancel-instrument", cx));
    }
    cx.wait_for(h, TIME, |w, _| {
        w.try_find("browser-cancel-instrument").is_none()
    })
    .await;

    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();
    let (position, revision) = act(cx, h, |w, cx| {
        assert!(w.is_window_active());
        w.click(format!("timeline-clip-{clip:?}"), cx);
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        assert_eq!(w.find("piano-preview-notes").checked(), Some(false));
        if !w.find("piano-preview-notes").visible() {
            w.scroll(
                "edit-increase",
                ScrollDelta::Pixels(point(px(0.), px(-300.))),
                cx,
            );
        }
        tab_to(w, cx, "piano-preview-notes");
        w.press("space", cx);
        assert_eq!(w.find("piano-preview-notes").checked(), Some(true));
        // Reopen Edit to restore keyboard focus without clicking the keyboard gutter.
        w.press("f2", cx);
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        let app = view.read(cx);
        let before = (app.transport.beat, app.session.revision());
        w.press("enter", cx);
        before
    });
    let mut pcm = [0.; 512];
    cx.wait_for(h, TIME, |w, cx| {
        output.pump();
        output.render(&mut pcm, 2);
        view.update(cx, |app, cx| app.audio_update(w, cx));
        let status = &view.read(cx).audio.as_ref().unwrap().status;
        assert!(
            !status
                .preview
                .as_ref()
                .is_some_and(|note| note.phase == PreviewPhase::Fault),
            "note preview failed: {:?}",
            status.preview
        );
        pcm.iter().any(|sample| sample.abs() > 1e-5)
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let status = &app.audio.as_ref().unwrap().status;
        let preview = status.preview.as_ref().unwrap();
        assert_eq!(preview.note_track, Some(track));
        assert_eq!(preview.phase, PreviewPhase::Playing);
        assert_eq!(status.state, PlaybackState::Stopped);
        assert!(status.midi_input.is_none());
        assert_eq!(app.transport.beat, position);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(output.input_starts(), 0);
        assert!(pcm.iter().all(|sample| sample.is_finite()));

        w.press("f2", cx);
        output.render(&mut pcm, 2);
        assert_eq!(pcm, [0.; 512], "closing Edit must discard queued notes");
    });

    let saved = cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(
            session.channel(track).unwrap().instrument_device(),
            Some(device)
        );
        session.plugin_state(device).unwrap().clone()
    });
    let dir = tempfile::tempdir().unwrap();
    let file = document::save_untitled(cx, h, dir.path()).await;
    let origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(document::OPEN, cx));
    document::choose_open_path(cx, &file);
    cx.wait_for(h, TIME, |_, cx| view.read(cx).session.origin() != origin)
        .await;
    act(cx, h, |w, cx| {
        let session = &view.read(cx).session;
        assert_eq!(
            session.channel(track).unwrap().instrument_device(),
            Some(device)
        );
        assert_eq!(session.plugin_state(device), Some(&saved));
        w.click(format!("timeline-clip-{clip:?}"), cx);
        if w.try_find("inspector-instrument")
            .is_none_or(|s| !s.visible())
        {
            w.press("f4", cx);
        }
    });
    choose_slot_command(cx, h, "inspector-instrument", "Replace instrument…").await;
    cx.wait_for(h, TIME, |w, _| {
        w.try_find("browser-replace-instrument")
            .is_some_and(|s| s.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        // The picker preserves the user's search, so clear it to reveal the built-in choice.
        focus_browser_search(w, cx);
        w.press("secondary-a", cx);
        w.press("backspace", cx);
    });
    cx.wait_for(h, TIME, |w, _| w.try_find("browser-foil-piano").is_some())
        .await;
    act(cx, h, |w, cx| {
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIME, |_, cx| {
        view.read(cx).session.channel(track).unwrap().instrument() == Some("Foil Piano")
    })
    .await;
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        let app = view.read(cx);
        assert_eq!(app.session.plugin_state(device), Some(&saved));
        assert_eq!(app.selected_clip().unwrap().id(), clip);
    });
}

#[gpui_kit::test]
async fn browser_home_file_search_waits_for_a_folder_and_restores_search(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let wanted = label(&wav(dir.path(), "한글.wav", 48_000, 960));
    let other = label(&wav(dir.path(), "Other.wav", 48_000, 960));
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        w.click("browser-home-search", cx);
        let files = crate::messages::browser::FILES.text(cx);
        crate::tests::responsive::select_menu_item(w, cx, files);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-choose-folder")
            .is_some_and(|choose| choose.focused() == Some(true))
    })
    .await;
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert!(w.try_find("search").is_none());
        w.press("enter", cx);
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).browser_root().is_none());
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-choose-folder").focused(), Some(true));
        w.press("enter", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![dir.path().to_path_buf()]));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("search")
            .is_some_and(|search| search.focused() == Some(true))
            && w.try_find_by_label(&other).is_some()
    })
    .await;
    act(cx, h, |w, cx| w.input("한글", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find_by_label(&wanted).is_some() && w.try_find_by_label(&other).is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("f5", cx);
        w.press("f5", cx);
        assert_eq!(w.find("search").value(), Some("한글"));
        assert_eq!(w.find("search").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn browser_local_search_keeps_path_identity_and_preview_is_explicit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("소리");
    fs::create_dir(&nested).unwrap();
    let first = label(&signal_wav(dir.path(), "한글.WAV", 44_100, 882, Some(8192)));
    let second = label(&signal_wav(&nested, "한글.WAV", 48_000, 960, Some(-8192)));
    let bad = dir.path().join("Bad.wav");
    fs::write(&bad, b"not a wav file").unwrap();
    let bad = label(&bad);
    let deleted = signal_wav(dir.path(), "Deleted.wav", 48_000, 960, Some(8192));
    let deleted_label = label(&deleted);
    #[cfg(unix)]
    let link = {
        let outside = tempfile::tempdir().unwrap();
        let path = signal_wav(outside.path(), "한글.wav", 48_000, 960, Some(8192));
        std::os::unix::fs::symlink(path, dir.path().join("한글-link.wav")).unwrap();
        outside
    };
    let (h, view, mut output) = open_manual(cx).await;
    browse(cx, h, dir.path(), &first).await;
    act(cx, h, |w, cx| {
        assert!(w.try_find_by_label(&second).is_none());
        select_file(w, cx, &label(&nested));
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&second).is_some())
        .await;
    act(cx, h, |w, cx| {
        w.click(
            format!(
                "browser-crumb-{}",
                dir.path().canonicalize().unwrap().display()
            ),
            cx,
        );
        focus_browser_search(w, cx);
        w.input("한글.wav", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find_by_label(&second).is_some() && w.try_find_by_label(&bad).is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.find_by_label(&first).visible());
        assert!(w.find_by_label(&second).visible());
        select_file(w, cx, &first);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-play-preview").is_some()
    })
    .await;
    output.pump();
    let mut pcm = [0.; 256];
    output.render(&mut pcm, 2);
    assert_eq!(pcm, [0.; 256], "selection must not audition");
    act(cx, h, |w, cx| w.click("browser-play-preview", cx));
    output.pump();
    output.render(&mut pcm, 2);
    assert!(
        pcm[128..]
            .iter()
            .all(|&sample| (sample - 0.25).abs() < 0.004)
    );
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.audio_update(w, cx);
            let status = &app.audio.as_ref().unwrap().status;
            let preview = status.preview.as_ref().unwrap();
            assert_eq!(preview.phase, PreviewPhase::Playing);
            assert_eq!(preview.total_frames, 960);
            assert_eq!(status.position(), Time::ZERO);
        })
    });
    act(cx, h, |w, cx| w.press("f5", cx));
    output.render(&mut pcm, 2);
    assert_eq!(pcm, [0.; 256]);
    act(cx, h, |w, cx| w.press("f5", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&second).is_some())
        .await;
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).browser.input.read(cx).value().as_str(),
            "한글.wav"
        )
    });
    act(cx, h, |w, cx| w.click("browser-choose-folder", cx));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find_by_label(&first).visible());
        w.click("search", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            cx,
        );
        w.press("backspace", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&bad).is_some())
        .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-search").focused(), Some(true));
        select_file(w, cx, &bad);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-file-error").is_some()
    })
    .await;
    fs::remove_file(deleted).unwrap();
    act(cx, h, |w, cx| select_file(w, cx, &deleted_label));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-file-error")
            .and_then(|error| error.label().map(str::to_owned))
            .is_some_and(|error| error.contains("Deleted.wav"))
    })
    .await;
    #[cfg(unix)]
    {
        let root = dir.path().canonicalize().unwrap();
        let symlink = crate::messages::display_path(&root.join("한글-link.wav")).to_string();
        act(cx, h, |w, _| {
            assert!(w.try_find_by_label(&symlink).is_none())
        });
        drop(link);
    }
    cx.update(|cx| assert!(view.read(cx).session.history().past().is_empty()));
}

#[gpui_kit::test]
async fn browser_keyboard_and_drop_validate_one_project_edit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let original = wav(dir.path(), "First.wav", 48_000, 2_000);
    let second = wav(dir.path(), "Second.wav", 48_000, 2_000);
    let midi = dir.path().join("선율.mid");
    fs::write(&midi, MIDI).unwrap();
    let second_label = label(&second);
    let midi_label = label(&midi);
    let (h, view, _) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, original.clone()).await;
    super::editing::avoid_overlaps(cx, h).await;
    browse(cx, h, dir.path(), &second_label).await;
    act(cx, h, |w, cx| {
        select_file(w, cx, &second_label);
        w.press(ADD, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("import-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("Second.wav"))
        })
    })
    .await;
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.clips().len(), 1);
        assert_eq!(project.history().past().len(), 1);
    });
    act(cx, h, |w, cx| {
        let beat = ruler_at(w, 0.2);
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let from = w.find_by_label(&second_label).bounds().center();
        w.drag(from, point(beat.x, lane.center().y), cx);
    });
    wait_for_clips(cx, h, &view, 2).await;
    cx.update(|cx| assert_eq!(view.read(cx).session.clips()[1].channel(), track));
    act(cx, h, |w, cx| {
        select_file(w, cx, &midi_label);
        w.press(ADD, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.6);
        drop_files(w, cx, at, vec![original]);
        assert!(w.try_find("import-drop-preview").is_none());
        assert_eq!(w.find("midi-timing").checked(), Some(false));
        w.click("confirm-midi-import", cx);
    });
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.tempo().initial_rate().bpm(), 120.);
        assert_eq!(project.history().past().len(), 3);
        assert!(project.clips().iter().any(|clip| clip.channel() != track && matches!(clip.material(), Material::Midi(_))));
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.clips().len(), 2);
        assert!(project.clips().iter().all(|clip| clip.channel() == track));
    });
}
