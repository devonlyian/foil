use foil_project::session::{
    ClipId, Session,
    editing::{ClipEdit, Operation, Selection},
    midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
    print::Tail,
};
use foil_project::time::{TICKS_PER_SECOND, Time};
use gpui_kit::Modifiers;

use super::{
    editing::next_frame,
    effects::{add_insert, add_track, editor_event},
    mastering::matching::{add_editor, answer_flush},
    recording::{apply_setup, arm, dispatch, open_recording, select_input_and_route},
    *,
};
use crate::{
    document::RecoveryDir,
    messages::{Locale, print as m},
    recording::RecordingSetup,
};

const FREEZE: &str = "Freeze…";
const UNFREEZE: &str = "Unfreeze…";
const BOUNCE: &str = if cfg!(target_os = "macos") {
    "cmd-alt-b"
} else {
    "ctrl-alt-b"
};

/// Acts on the selected track.
const OPTIONS: &str = "arrange-track-options";

fn checkbox(track: ChannelId) -> SharedString {
    format!("print-track-{track:?}").into()
}

fn frozen(cx: &mut TestAppContext, view: &Entity<FoilApp>, track: ChannelId) -> bool {
    cx.update(|cx| view.read(cx).session.is_frozen(track))
}

fn revision(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> u64 {
    cx.update(|cx| view.read(cx).session.revision())
}

const SELECTION: &str = if cfg!(target_os = "macos") {
    "cmd-b"
} else {
    "ctrl-b"
};

fn clip(id: ClipId) -> String {
    format!("timeline-clip-{id:?}")
}

/// The files that renders left behind, in any folder.
fn rendered(dir: &Path) -> usize {
    let Ok(folders) = std::fs::read_dir(dir.join("renders")) else {
        return 0;
    };
    folders
        .map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap().count())
        .sum()
}

/// A second of sound on a track with a silent insert.
async fn open_song(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput, ChannelId) {
    let (h, view, output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.into()))));
    let track = import_at_start(cx, h, &view, wav(dir, "Lead.wav", 48_000, 48_000)).await;
    (h, view, output, track)
}

async fn wait_until_closed(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("print-dialog").is_none())
        .await;
}

async fn freeze(cx: &mut TestAppContext, h: AnyWindowHandle) {
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_until_closed(cx, h).await;
}

#[gpui_kit::test]
async fn print_freeze_from_the_keyboard_undoes_and_unfreezes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_song(cx, dir.path()).await;
    let original = cx.update(|cx| view.read(cx).clip_id().unwrap());
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| {
        assert_eq!(w.find("print-dialog").label(), Some("Freeze tracks"));
        assert_eq!(w.find(checkbox(track)).checked(), Some(true));
        tab_to(w, cx, &checkbox(track));
        w.press("space", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find(checkbox(track)).checked(), Some(false));
        w.press("enter", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "print-error"), "Choose at least one track.");
        w.press("escape", cx);
    });
    act(cx, h, |w, _| {
        assert!(w.try_find("print-dialog").is_none());
        assert_eq!(w.find(OPTIONS).focused(), Some(true));
    });

    let before = revision(cx, &view);
    freeze(cx, h).await;
    let print = act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        assert!(app.session.is_frozen(track));
        assert_eq!(app.session.revision(), before + 1);
        let print = app.clip_id().unwrap();
        assert_ne!(print, original);
        assert_eq!(
            w.find(format!("timeline-clip-{print:?}")).focused(),
            Some(true),
            "the result has the focus"
        );
        assert_eq!(label(w, &format!("header-name-{track:?}")), "Lead · Frozen");
        assert_eq!(
            label(w, &format!("header-type-{track:?}")),
            "Frozen · Audio track"
        );
        for id in ["header-arm", "header-monitor"] {
            let toggle = w.find(format!("{id}-{track:?}"));
            assert_eq!(toggle.disabled(), Some(true), "{id}");
        }
        print
    });
    assert_eq!(rendered(dir.path()), 1);

    act(cx, h, |w, cx| w.press(UNDO, cx));
    act(cx, h, |_, cx| {
        let app = view.read(cx);
        assert!(!app.session.is_frozen(track));
        assert_eq!(app.clip_id(), Some(original));
    });
    act(cx, h, |w, cx| w.press(REDO, cx));
    act(cx, h, |_, cx| {
        assert_eq!(view.read(cx).clip_id(), Some(print));
    });

    choose(cx, h, OPTIONS, UNFREEZE);
    act(cx, h, |w, cx| {
        assert_eq!(w.find("print-dialog").label(), Some("Unfreeze tracks"));
        assert!(w.try_find("print-tail").is_none());
        w.press("enter", cx);
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find("print-dialog").is_none());
        let app = view.read(cx);
        assert!(!app.session.is_frozen(track));
        assert_eq!(app.clip_id(), Some(original));
        let header = w.find(format!("header-name-{track:?}"));
        assert_eq!(header.focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn print_cancel_and_stale_songs_leave_no_file_and_no_edit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_song(cx, dir.path()).await;
    let before = revision(cx, &view);
    // The worker only starts once the test parks.
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "print-status"), m::rendering(Locale::En, 0));
        w.press("escape", cx);
    });
    act(cx, h, |w, _| {
        assert_eq!(label(w, "print-status"), "Canceling…");
        assert_eq!(w.find("print-cancel").disabled(), Some(true));
    });
    wait_until_closed(cx, h).await;
    assert_eq!(revision(cx, &view), before);
    assert_eq!(rendered(dir.path()), 0);

    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Mute(track), w, cx));
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("print-error").is_some())
        .await;
    cx.run_until_parked();
    act(cx, h, |w, _| {
        let error = label(w, "print-error");
        assert!(error.starts_with("The song changed"), "{error}");
    });
    assert!(!frozen(cx, &view, track));
    assert_eq!(revision(cx, &view), before + 1);
    assert_eq!(rendered(dir.path()), 0);
}

#[gpui_kit::test]
async fn print_files_go_when_the_song_is_replaced_or_panic_stops_the_render(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_song(cx, dir.path()).await;
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "print-status"), "Canceling…");
    });
    wait_until_closed(cx, h).await;
    assert!(!frozen(cx, &view, track));

    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.replace_session(Session::empty(), None, w, cx);
        });
        assert!(w.try_find("print-dialog").is_some());
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("print-dialog").is_none());
        assert!(view.read(cx).session.clips().is_empty());
        assert!(view.read(cx).error.is_none());
    });
    assert_eq!(rendered(dir.path()), 0);
}

#[gpui_kit::test]
async fn print_waits_for_playback_and_offers_unfreezing_where_devices_are_edited(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_song(cx, dir.path()).await;
    let empty = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Filter");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Bypass(track, device), w, cx);
            app.select_channel(track, w, cx);
        });
        w.click("play", cx);
    });
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| {
        assert!(w.try_find("print-dialog").is_none());
        let error = view.read(cx).error.as_ref().unwrap();
        assert!(error.is(m::STOP_PLAYBACK));
        w.click("play", cx);
    });
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| {
        assert_eq!(w.find(checkbox(empty)).disabled(), Some(true));
        w.press("enter", cx);
    });
    wait_until_closed(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(
            view.read(cx)
                .session
                .channel(track)
                .unwrap()
                .inserts()
                .is_empty()
        );
        show_mix(w, cx);
    });
    let add = format!("mix-add-insert-{track:?}");
    act(cx, h, |w, cx| {
        assert_eq!(label(w, &add), "Unfreeze to edit devices");
        w.click(SharedString::from(add.clone()), cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find("print-dialog").label(), Some("Unfreeze tracks"));
        w.click("print-start", cx);
    });
    cx.update(|cx| {
        let channel = view.read(cx).session.channel(track).unwrap();
        assert_eq!(channel.inserts(), [device]);
    });
}

async fn the_print_dialog_fits_the_smallest_window(
    cx: &mut TestAppContext,
    system_tag: &'static str,
) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(crate::initialize).unwrap();
    set_locale(cx, system_tag);
    let (engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(cx, 640., 480., SessionMode::ManualAudio(Box::new(engine))).await;
    let files = (0..12).map(|ix| wav(dir.path(), &format!("Take {ix}.wav"), 48_000, 480));
    act(cx, h, |w, cx| {
        let position = ruler_at(w, 0.);
        drop_files(w, cx, position, files.collect());
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 12).await;
    let locale = act(cx, h, |_, cx| Locale::get(cx));
    let tracks: Vec<_> = cx.update(|cx| {
        let channels = view.read(cx).session.channels().iter();
        channels
            .map(|channel| channel.id())
            .filter(|id| id.is_source())
            .collect()
    });
    let (first, last) = (tracks[0], *tracks.last().unwrap());
    choose(cx, h, OPTIONS, m::FREEZE_MENU.in_locale(locale));
    act(cx, h, |w, cx| {
        assert_inside(w, checkbox(first));
        assert!(!w.find(checkbox(last)).visible());
        tab_to(w, cx, &checkbox(last));
    });
    act(cx, h, |w, cx| {
        assert_inside(w, checkbox(last));
        // Without a recovery folder nothing can be rendered.
        w.click("print-start", cx);
    });
    act(cx, h, |w, cx| {
        for id in [
            "print-tail",
            "print-tail-length",
            "print-error",
            "print-cancel",
            "print-start",
        ] {
            assert_inside(w, id);
        }
        w.press("escape", cx);
    });
}

#[gpui_kit::test]
async fn print_dialog_fits_the_smallest_window_in_english(cx: &mut TestAppContext) {
    the_print_dialog_fits_the_smallest_window(cx, "en-US").await;
}

#[gpui_kit::test]
async fn print_dialog_fits_the_smallest_window_in_korean(cx: &mut TestAppContext) {
    the_print_dialog_fits_the_smallest_window(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn print_tail_choices_reach_the_render(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_song(cx, dir.path()).await;
    choose(cx, h, OPTIONS, FREEZE);
    choose(cx, h, "print-tail", "Fixed");
    choose(cx, h, "print-tail-length", "2 s");
    act(cx, h, |w, cx| {
        assert_eq!(
            label(w, "print-tail-length"),
            format!(
                "Tail length: {}",
                m::tail_length(Locale::En, Tail::Fixed(2))
            )
        );
        w.click("print-start", cx);
    });
    wait_until_closed(cx, h).await;
    cx.update(|cx| {
        let app = view.read(cx);
        let clip = app.session.clip(app.clip_id().unwrap()).unwrap();
        let time = clip.time_range().unwrap();
        assert_eq!(time.end.seconds() - time.start.seconds(), 3.);
    });
}

async fn freeze_behind_an_open_editor(cx: &mut TestAppContext, cancel: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, lead) = open_song(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.select_channel(lead, w, cx));
    });
    editor_event(cx, h, &view, device, b"state");
    choose(cx, h, OPTIONS, FREEZE);
    // The same state again only marks the editor as open.
    editor_event(cx, h, &view, device, b"state");
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "print-status"), "Preparing…");
        if cancel {
            w.press("escape", cx);
        }
    });
    answer_flush(cx, h, &view, &mut output).await;
    wait_until_closed(cx, h).await;
    cx.run_until_parked();
    assert_eq!(frozen(cx, &view, lead), !cancel);
    assert_eq!(rendered(dir.path()), usize::from(!cancel));
}

#[gpui_kit::test]
async fn print_waits_for_open_editors(cx: &mut TestAppContext) {
    freeze_behind_an_open_editor(cx, false).await;
}

#[gpui_kit::test]
async fn print_can_be_canceled_while_editors_answer(cx: &mut TestAppContext) {
    freeze_behind_an_open_editor(cx, true).await;
}

#[gpui_kit::test]
async fn print_asks_to_disarm_the_track_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_recording(cx, dir.path()).await;
    let file = wav(dir.path(), "Lead.wav", 48_000, 48_000);
    let track = import_at_start(cx, h, &view, file).await;
    dispatch(cx, h, RecordingSetup);
    select_input_and_route(cx, h);
    apply_setup(cx, h);
    let toggle = format!("header-arm-{track:?}");
    let armed = act(cx, h, |w, _| label(w, &toggle).ends_with(" · On"));
    if !armed {
        arm(cx, h, track);
    }
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| w.click("print-start", cx));
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "print-error"), "Disarm “Lead” first.");
        w.press("escape", cx);
        w.click(SharedString::from(toggle), cx);
    });
    freeze(cx, h).await;
    assert!(frozen(cx, &view, track));
}

#[gpui_kit::test]
async fn print_bounce_adds_a_track_below_and_mutes_the_original(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, lead) = open_song(cx, dir.path()).await;
    let empty = add_track(cx, h, &view);
    let original = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| {
        w.click(format!("timeline-clip-{original:?}"), cx);
        w.press(BOUNCE, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find("print-dialog").label(), Some("Bounce to new tracks"));
        assert_eq!(w.find(checkbox(lead)).checked(), Some(true));
        assert_eq!(w.find(checkbox(empty)).disabled(), Some(true));
        w.press("enter", cx);
    });
    wait_until_closed(cx, h).await;
    let bounced = act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        let ids: Vec<_> = app.time.tracks().to_vec();
        assert_eq!((ids[0], ids[2]), (lead, empty));
        assert!(app.session.silenced(lead));
        assert!(!app.session.silenced(ids[1]));
        assert_eq!(app.selected, ids[1]);
        let clip = app.clip_id().unwrap();
        let clip = w.find(format!("timeline-clip-{clip:?}"));
        assert_eq!(clip.focused(), Some(true));
        ids[1]
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    act(cx, h, |_, cx| {
        let app = view.read(cx);
        assert!(app.session.channel(bounced).is_none());
        assert!(!app.session.silenced(lead));
        assert_eq!(app.clip_id(), Some(original));
    });

    // A frozen track bounces the audio it plays.
    freeze(cx, h).await;
    act(cx, h, |w, cx| {
        next_frame(w, cx);
        w.press(BOUNCE, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find(checkbox(lead)).checked(), Some(true));
        w.press("enter", cx);
    });
    wait_until_closed(cx, h).await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.session.is_frozen(lead));
        assert_eq!(app.time.tracks().len(), 3);
    });
}

#[gpui_kit::test]
async fn print_shortcuts_leave_text_and_automation_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _view, _output, track) = open_song(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        focus_browser_search(w, cx);
        w.press(BOUNCE, cx);
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find("print-dialog").is_none());
        w.click("arrange-automation", cx);
    });
    act(cx, h, |w, cx| {
        tab_to(w, cx, &format!("automation-param-{track:?}"));
        w.press(BOUNCE, cx);
    });
    act(cx, h, |w, _| {
        assert!(w.try_find("print-dialog").is_none());
    });
}

#[gpui_kit::test]
async fn print_sources_mute_part_by_part_from_the_keyboard(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let part = |start| {
        let note = NoteInput::new(0, 60, 0, 960, 100);
        MidiClipInput::new("Part", start, 1_920, vec![note], vec![])
    };
    let [first, second] = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::AddTrack {
                    name: "Piano".into(),
                    clips: vec![part(0), part(1_920)],
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
            [0, 1].map(|ix| app.session.clips()[ix].id())
        })
    });
    act(cx, h, |w, cx| {
        w.click(clip(first), cx);
        w.press("shift-m", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(label(w, &clip(first)), "Part · Muted");
        assert_eq!(label(w, &clip(second)), "Part");
        assert_eq!(w.find(clip(first)).focused(), Some(true));
        w.click_with_modifiers(clip(second), Modifiers::shift(), cx);
        // One part still plays, so this mutes both.
        w.press("shift-m", cx);
    });
    choose(cx, h, OPTIONS, FREEZE);
    act(cx, h, |w, cx| {
        let track = view.read(cx).selected;
        assert_eq!(
            w.find(checkbox(track)).label(),
            Some("Piano · All parts muted")
        );
        w.press("escape", cx);
    });
    choose(cx, h, "clip-actions", "Unmute parts");
    act(cx, h, |w, cx| {
        assert_eq!(label(w, &clip(first)), "Part");
        assert_eq!(label(w, &clip(second)), "Part");
        w.press(UNDO, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(label(w, &clip(first)), "Part · Muted");
        assert_eq!(label(w, &clip(second)), "Part · Muted");
        assert_eq!(view.read(cx).session.history().past().len(), 3);
    });
}

#[gpui_kit::test]
async fn print_bounces_the_selected_clips_without_asking(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_song(cx, dir.path()).await;
    let ids = act(cx, h, |w, cx| {
        zoom_out_from_start(w, cx, &view, 12.);
        view.update(cx, |app, cx| {
            // Two more copies, each after the last.
            for _ in 0..2 {
                let clips = Selection::Clips(vec![app.clip_id().unwrap()]);
                let edit = ClipEdit::new(&app.session, Operation::Duplicate(clips));
                app.execute(Command::EditClips(edit), w, cx);
            }
            let clips = app.session.clips().iter();
            clips.map(|clip| clip.id()).collect::<Vec<_>>()
        })
    });
    assert_eq!(ids.len(), 3);
    act(cx, h, |w, cx| {
        w.click(clip(ids[0]), cx);
        w.click_with_modifiers(clip(ids[2]), Modifiers::shift(), cx);
        w.press(SELECTION, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find("print-dialog").label(), Some("Bounce selection"));
        assert!(w.try_find("print-tracks").is_none());
        let error = label(w, "print-error");
        assert!(
            error.starts_with("Lead: Select the intervening clips"),
            "{error}"
        );
        assert_inside(w, "print-start");
        w.press("escape", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "clip-selection-summary"), "2 clips selected");
        w.click(clip(ids[0]), cx);
        w.click_with_modifiers(clip(ids[1]), Modifiers::shift(), cx);
    });
    choose(cx, h, "clip-actions", "Bounce selection");
    wait_until_closed(cx, h).await;
    act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        let clips: Vec<_> = app.session.clips().iter().map(|clip| clip.id()).collect();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0], ids[2]);
        assert_eq!(app.clip_id(), Some(clips[1]));
        assert_eq!(app.session.clip(clips[1]).unwrap().channel(), track);
        assert_eq!(w.find(clip(clips[1])).focused(), Some(true));
        w.press(UNDO, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.clips().len(), 3);
        assert_eq!(label(w, "clip-selection-summary"), "2 clips selected");
        let range = Selection::Range {
            tracks: vec![track],
            time: Time::ZERO..Time::from_ticks(TICKS_PER_SECOND / 2),
        };
        view.update(cx, |app, cx| {
            app.set_clip_selection(Some(range), None, w, cx);
            app.focus_clip_selection(w, cx);
        });
    });
    act(cx, h, |w, cx| w.press(SELECTION, cx));
    act(cx, h, |w, cx| {
        assert!(w.try_find("print-dialog").is_none());
        let error = view.read(cx).error.as_ref().unwrap();
        assert!(error.is(m::SELECT_CLIPS));
    });
}
