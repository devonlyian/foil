use super::super::*;
use super::ruler_at_beat;
use crate::layout::{
    PANEL_HEADER_HEIGHT, PIANO_CONTROLLER_FRACTION, PIANO_CONTROLLER_HEIGHT,
    PIANO_CONTROLLER_TAB_HEIGHT, PIANO_KEY_ROW, PIANO_KEY_WIDTH,
};
use foil_project::{session::midi::MidiPhrase, time::MIDI_PPQ};
use gpui_kit::{Bounds, Modifiers, test::ClickOptions};

pub(in crate::tests::audio) fn phrase(app: &FoilApp) -> &MidiPhrase {
    let clip = app.selected_clip().expect("MIDI clip is selected");
    let Material::Midi(phrase) = clip.material() else {
        panic!("real MIDI clip required");
    };
    phrase
}

pub(in crate::tests::audio) fn add_from_browser(w: &mut Window, cx: &mut App) {
    show_browser(w, cx);
    w.click("browser-tab-instruments", cx);
    assert!(w.find("browser-foil-piano").visible());
    w.click("browser-foil-piano", cx);
    w.press("enter", cx);
}

pub(in crate::tests::audio) fn roll_position(
    w: &Window,
    pulse: u64,
    pitch: u8,
    span: f32,
) -> Point<Pixels> {
    let grid = w.find("piano-grid").bounds();
    let scale = w.rem_size() / px(16.);
    let gutter = px(PIANO_KEY_WIDTH * scale);
    let width = grid.size.width - gutter;
    let notes_top = grid.top() + px(PANEL_HEADER_HEIGHT * scale);
    let notes_bottom =
        grid.bottom() - controller_height(grid, scale) - px(PIANO_CONTROLLER_TAB_HEIGHT * scale);
    let grid_middle = (notes_top + notes_bottom) / 2.;
    point(
        grid.left() + gutter + width * (pulse as f32 / MIDI_PPQ as f32 / span),
        grid_middle - px((f32::from(pitch) - 60.) * PIANO_KEY_ROW * scale),
    )
}

fn controller_height(grid: Bounds<Pixels>, scale: f32) -> Pixels {
    px(PIANO_CONTROLLER_HEIGHT * scale).min(grid.size.height * PIANO_CONTROLLER_FRACTION)
}

pub(in crate::tests::audio) fn add_note(
    w: &mut Window,
    cx: &mut App,
    pulse: u64,
    pitch: u8,
    span: f32,
) {
    let offset = roll_position(w, pulse, pitch, span) - w.find("piano-grid").bounds().origin;
    w.click_with_options(
        "piano-grid",
        ClickOptions::new().with_offset(offset).with_count(2),
        cx,
    );
}

fn set_field(w: &mut Window, id: &'static str, number: &str, cx: &mut App) {
    w.click(id, cx);
    w.press("secondary-a", cx);
    w.input(number, cx);
}

#[gpui_kit::test]
async fn piano_browser_to_chord_cc_history_and_mix(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let (id, chord, cc) = act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        let app = view.read(cx);
        let clip = app.selected_clip().unwrap();
        assert!(app.session.channel(app.selected).unwrap().is_instrument());
        assert_eq!(clip.pulse_range(), Some(0..30_720));
        assert_eq!(app.session.history().past().len(), 1);
        assert!(phrase(app).notes().is_empty());
        let id = clip.id();
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        for pitch in [57, 60, 63] {
            add_note(w, cx, 960, pitch, 8.);
        }
        w.press("shift-right", cx);
        w.press("shift-up", cx);
        let chord = phrase(view.read(cx)).notes().to_vec();
        assert_eq!(
            chord
                .iter()
                .map(|note| (
                    note.start_pulse,
                    note.pitch,
                    note.duration_pulses,
                    note.velocity
                ))
                .collect::<Vec<_>>(),
            [(960, 57, 240, 96), (960, 60, 240, 96), (960, 63, 480, 97)]
        );
        let tab = w.find("piano-velocity-lane");
        assert_eq!(tab.selected(), Some(true));
        assert!(tab.bounds().center().y > w.find("piano-grid").bounds().center().y);
        w.click("piano-velocity-lane", cx);
        w.press("right", cx);
        assert_eq!(w.find("piano-velocity-lane").selected(), Some(true));
        w.press("enter", cx);
        assert_eq!(w.find("piano-cc-lane").selected(), Some(true));
        assert_eq!(w.find("piano-velocity-lane").selected(), Some(false));
        w.click("piano-add-cc", cx);
        assert!(w.find("midi-numeric-dialog").visible());
        set_field(w, "midi-number-2", "90", cx);
        w.click("midi-numeric-confirm", cx);
        let cc = phrase(view.read(cx)).cc()[0];
        assert_eq!((cc.controller, cc.pulse, cc.value), (64, 960, 90));
        w.click("piano-next-event", cx);
        w.press("end", cx);
        assert!(
            w.find("piano-event-list")
                .value()
                .unwrap()
                .contains("CC 64")
        );
        w.press("enter", cx);
        set_field(w, "midi-number-0", "11", cx);
        set_field(w, "midi-number-1", "1200", cx);
        set_field(w, "midi-number-2", "74", cx);
        w.press("enter", cx);
        (id, chord, cc)
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let edited = phrase(view.read(cx)).cc()[0];
        assert_eq!(
            (edited.id, edited.controller, edited.pulse, edited.value),
            (cc.id, 11, 1200, 74)
        );
        w.press(UNDO, cx);
        assert_eq!(phrase(view.read(cx)).cc(), &[cc]);
        w.press(REDO, cx);
        assert_eq!(phrase(view.read(cx)).cc(), &[edited]);
        w.press("f3", cx);
        assert!(w.try_find("piano-grid").is_none());
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        assert_eq!(view.read(cx).clip_id(), Some(id));
        assert_eq!(phrase(view.read(cx)).notes(), chord);
        assert_eq!(phrase(view.read(cx)).cc(), &[edited]);
    });
}

#[gpui_kit::test]
async fn piano_multidrag_cancel_and_free_snap_zoom(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        add_note(w, cx, 480, 60, 8.);
        add_note(w, cx, 960, 61, 8.);
        let original = phrase(view.read(cx)).notes().to_vec();
        let second = roll_position(w, 1080, 61, 8.);
        let first = roll_position(w, 600, 60, 8.);
        w.change_modifiers(Modifiers::shift(), cx);
        w.pointer_down(first, MouseButton::Left, cx);
        w.pointer_up(first, MouseButton::Left, cx);
        w.change_modifiers(Modifiers::default(), cx);
        let target = roll_position(w, 1560, 61, 8.);
        let revision = view.read(cx).session.revision();
        w.pointer_down(second, MouseButton::Left, cx);
        w.pointer_move(target, Some(MouseButton::Left), cx);
        let app = view.read(cx);
        let projected = app.piano_projection(app.selected_clip().unwrap());
        let Material::Midi(draft) = projected.material() else {
            unreachable!()
        };
        assert_eq!(
            draft
                .notes()
                .iter()
                .map(|note| note.start_pulse)
                .collect::<Vec<_>>(),
            [960, 1440]
        );
        assert_eq!(phrase(app).notes(), original);
        w.press("escape", cx);
        w.pointer_up(target, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(phrase(view.read(cx)).notes(), original);
        w.press("n", cx);
        w.press("=", cx);
        w.press("right", cx);
        assert_eq!(
            phrase(view.read(cx))
                .notes()
                .iter()
                .map(|note| note.start_pulse)
                .collect::<Vec<_>>(),
            [481, 961]
        );
        w.click("piano-quantize", cx);
        assert_eq!(phrase(view.read(cx)).notes(), original);
        w.press("n", cx);
        for _ in 0..2 {
            w.press("left", cx);
        }
        assert_eq!(
            phrase(view.read(cx))
                .notes()
                .iter()
                .map(|note| note.start_pulse)
                .collect::<Vec<_>>(),
            [0, 480]
        );
        let prior = view.read(cx).session.revision();
        w.press("left", cx);
        assert_eq!(
            view.read(cx).session.revision(),
            prior,
            "one out-of-bounds note rejects the whole multi-edit"
        );
        assert_eq!(
            phrase(view.read(cx))
                .notes()
                .iter()
                .map(|note| note.start_pulse)
                .collect::<Vec<_>>(),
            [0, 480]
        );
    });
}

#[gpui_kit::test]
async fn piano_box_copy_resize_and_velocity_drag(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        add_note(w, cx, 960, 60, 8.);
        add_note(w, cx, 1440, 61, 8.);

        let origin = roll_position(w, 720, 62, 8.);
        let corner = roll_position(w, 1800, 59, 8.);
        w.drag(origin, corner, cx);
        w.press("secondary-c", cx);
        let paste = roll_position(w, 2400, 62, 8.);
        w.pointer_down(paste, MouseButton::Left, cx);
        w.pointer_up(paste, MouseButton::Left, cx);
        w.press("secondary-v", cx);
        let notes = phrase(view.read(cx)).notes();
        assert_eq!(
            notes
                .iter()
                .map(|note| (note.start_pulse, note.pitch))
                .collect::<Vec<_>>(),
            [(960, 60), (1440, 61), (2400, 60), (2880, 61)]
        );
        assert_ne!(notes[0].id, notes[2].id);
        assert_ne!(notes[1].id, notes[3].id);

        let revision = view.read(cx).session.revision();
        let edge = roll_position(w, 1176, 60, 8.);
        let longer = roll_position(w, 1416, 60, 8.);
        w.drag(edge, longer, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_eq!(phrase(view.read(cx)).notes()[0].duration_pulses, 480);

        let grid = w.find("piano-grid").bounds();
        let lane_bottom = grid.bottom();
        let lane_height = controller_height(grid, w.rem_size() / px(16.));
        let stem = point(
            roll_position(w, 960, 60, 8.).x + px(1.),
            lane_bottom - lane_height * (96. / 127.),
        );
        w.drag(stem, stem - point(px(0.), lane_height * (16. / 127.)), cx);
        assert_eq!(phrase(view.read(cx)).notes()[0].velocity, 112);
        assert_eq!(phrase(view.read(cx)).notes()[1].velocity, 96);
    });
}

#[gpui_kit::test]
async fn piano_half_strength_quantize_rounds_ties_forward_without_shortening(
    cx: &mut TestAppContext,
) {
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    super::surface::choose_arrange_option(cx, h, "arrange-snap-mode", "Adaptive").await;
    act(cx, h, |w, cx| {
        super::surface::zoom_before_adaptive_eighth(w, cx, &view);
        super::seek_beat(w, cx, &view, 0.);
        w.press("w", cx);
        assert_eq!(
            view.read(cx).time.viewport().arrange_grid(),
            crate::timeline::Grid::Eighth,
        );
        add_from_browser(w, cx);
        w.press("f2", cx);
        w.press("n", cx);
        add_note(w, cx, 1080, 60, 8.);
        assert_eq!(phrase(view.read(cx)).notes()[0].start_pulse, 1080);

        w.click("piano-strength", cx);
        set_field(w, "midi-number-0", "50", cx);
        w.click("midi-numeric-confirm", cx);
        w.click("piano-quantize", cx);
        let note = phrase(view.read(cx)).notes()[0];
        assert_eq!((note.start_pulse, note.duration_pulses), (1140, 240));

        w.click("piano-strength", cx);
        set_field(w, "midi-number-0", "0", cx);
        w.click("midi-numeric-confirm", cx);
        let revision = view.read(cx).session.revision();
        w.click("piano-quantize", cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(phrase(view.read(cx)).notes(), &[note]);

        w.press("alt-q", cx);
        let note = phrase(view.read(cx)).notes()[0];
        assert_eq!((note.start_pulse, note.duration_pulses), (1170, 240));
    });
}

#[gpui_kit::test]
async fn eighth_grid_draws_and_quantizes_one_edit_at_a_time(cx: &mut TestAppContext) {
    use crate::timeline::Grid;
    use foil_project::session::{
        Command,
        midi::{CcInput, MidiChange, MidiEdit, MidiOp, NoteInput, PIANO_NAME},
    };

    let (h, view) = open(cx).await;
    let track = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::AddTrack {
                    name: PIANO_NAME.into(),
                    clips: vec![],
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
        });
        let track = view.read(cx).time.tracks()[0];
        seek_ruler(w, cx, 0.);
        w.click("arrange-grid", cx);
        track
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, "1/8")
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        let viewport = view.read(cx).time.viewport();
        assert_eq!(viewport.grid, Grid::Eighth);
        w.press("5", cx);
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let y = lane.center().y;
        let start = point(ruler_at(w, (4. / viewport.span) as f32).x, y);
        let end = point(ruler_at(w, (6. / viewport.span) as f32).x, y);
        w.pointer_down(end, MouseButton::Left, cx);
        w.pointer_move(start, Some(MouseButton::Left), cx);
        assert!(w.find("clip-edit-preview").visible());
        assert!(view.read(cx).session.clips().is_empty());
        w.pointer_up(start, MouseButton::Left, cx);
        let clip = view.read(cx).selected_clip().unwrap();
        assert_eq!(clip.pulse_range(), Some(3840..5760));
        let id = clip.id();
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::Patch {
                    clip: id,
                    changes: vec![
                        MidiChange::InsertNote(NoteInput::new(0, 60, 240, 120, 79)),
                        MidiChange::InsertNote(NoteInput::new(0, 62, 670, 180, 103)),
                        MidiChange::InsertNote(NoteInput::new(0, 61, 600, 90, 87)),
                        MidiChange::InsertNote(NoteInput::new(0, 59, 1820, 40, 110)),
                        MidiChange::InsertCc(CcInput::new(0, 64, 240, 81)),
                    ],
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
        });
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        w.click("piano-zoom-in", cx);
        w.click("piano-zoom-in", cx);
        let notes = phrase(view.read(cx)).notes().to_vec();
        let cc = phrase(view.read(cx)).cc().to_vec();
        let note_at = |w: &Window, pulse, pitch| roll_position(w, pulse, pitch, 2.);
        let pick = |w: &mut Window, cx: &mut App, pulse, pitch| {
            let at = note_at(w, pulse, pitch);
            w.pointer_down(at, MouseButton::Left, cx);
            w.pointer_up(at, MouseButton::Left, cx);
        };
        pick(w, cx, 280, 60);
        w.change_modifiers(Modifiers::shift(), cx);
        pick(w, cx, 730, 62);
        pick(w, cx, 1840, 59);
        w.change_modifiers(Modifiers::default(), cx);
        let revision = view.read(cx).session.revision();
        w.press("q", cx);
        assert_eq!(phrase(view.read(cx)).notes(), notes);
        assert_eq!(view.read(cx).session.revision(), revision);
        w.change_modifiers(Modifiers::shift(), cx);
        pick(w, cx, 1840, 59);
        w.change_modifiers(Modifiers::default(), cx);
        w.press("q", cx);
        let after = phrase(view.read(cx));
        assert_eq!(after.cc(), cc);
        for note in after.notes() {
            let mut expected = *notes
                .iter()
                .find(|previous| previous.id == note.id)
                .unwrap();
            if matches!(note.pitch, 60 | 62) {
                expected.start_pulse = 480;
            }
            assert_eq!(*note, expected);
        }
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        w.press(UNDO, cx);
        assert_eq!(phrase(view.read(cx)).notes(), notes);
    });
}

#[gpui_kit::test]
async fn piano_paint_and_eraser_only_commit_at_release(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        w.press("3", cx);
        assert_eq!(w.find("piano-tool-paint").checked(), Some(true));
        w.press("1", cx);
        assert_eq!(w.find("piano-tool").checked(), Some(true));
        w.click("piano-tool-paint", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        let at = roll_position(w, 480, 60, 8.);
        let end = roll_position(w, 960, 61, 8.);
        let rev = view.read(cx).session.revision();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        assert!(phrase(view.read(cx)).notes().is_empty());
        w.pointer_up(end, MouseButton::Left, cx);
        let note = phrase(view.read(cx)).notes()[0];
        assert_eq!(
            (
                note.start_pulse,
                note.duration_pulses,
                note.pitch,
                note.velocity
            ),
            (480, 480, 60, 104)
        );
        assert_eq!(view.read(cx).session.revision(), rev + 1);

        for pulse in [1440, 2160] {
            let at = roll_position(w, pulse, 60, 8.);
            w.pointer_down(at, MouseButton::Left, cx);
            w.pointer_up(at, MouseButton::Left, cx);
        }
        let original = phrase(view.read(cx)).notes().to_vec();
        assert_eq!(original[1].velocity, 96);
        let start = roll_position(w, 300, 60, 8.);
        let end = roll_position(w, 2500, 60, 8.);
        w.click("piano-tool-eraser", cx);
        assert_eq!(w.find("piano-tool-eraser").checked(), Some(true));
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        assert_eq!(phrase(view.read(cx)).notes(), original);
        w.press("escape", cx);
        w.pointer_up(end, MouseButton::Left, cx);
        assert_eq!(phrase(view.read(cx)).notes(), original);

        let before = view.read(cx).session.revision();
        w.drag(start, end, cx);
        assert!(phrase(view.read(cx)).notes().is_empty());
        assert_eq!(view.read(cx).session.revision(), before + 1);
        w.press(UNDO, cx);
        assert_eq!(phrase(view.read(cx)).notes(), original);
    });
}

#[gpui_kit::test]
async fn piano_browser_drop_cancel_and_new_clip(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        let from = w.find("browser-foil-piano").bounds().center();
        let add = w.find("add-lane").bounds();
        let to = point(ruler_at_beat(w, view.read(cx), 8.0625).x, add.center().y);
        let arm_drag = |w: &mut Window, cx: &mut App| {
            w.pointer_down(from, MouseButton::Left, cx);
            w.pointer_move(from + point(px(12.), px(0.)), Some(MouseButton::Left), cx);
            w.pointer_move(to, Some(MouseButton::Left), cx);
        };
        arm_drag(w, cx);
        assert!(w.find("instrument-drop-preview").visible());
        w.press("escape", cx);
        w.pointer_up(to, MouseButton::Left, cx);
        assert!(view.read(cx).session.clips().is_empty());
        arm_drag(w, cx);
        w.pointer_up(to, MouseButton::Left, cx);
        let clip = view.read(cx).selected_clip().unwrap();
        let track = clip.channel();
        assert_eq!(clip.pulse_range(), Some(7680..38_400));
        w.click("return-timeline", cx);
        let lane_id = format!("timeline-lane-{track:?}");
        let ruler = w.find("timeline-ruler").bounds();
        let left = point(
            ruler.left() + px(8.),
            w.find(lane_id.clone()).bounds().center().y,
        );
        let offset = left - w.find(lane_id.clone()).bounds().origin;
        w.click_with_options(
            lane_id,
            ClickOptions::new().with_offset(offset).with_count(2),
            cx,
        );
        assert!(w.find("midi-numeric-dialog").visible());
        set_field(w, "midi-number-0", "0", cx);
        set_field(w, "midi-number-1", "2", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(
            view.read(cx).selected_clip().unwrap().pulse_range(),
            Some(0..7680)
        );
        assert_eq!(view.read(cx).session.clips().len(), 2);
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).session.clips().len(), 1);
    });
}

#[gpui_kit::test]
async fn piano_draw_defaults_apply_to_new_notes_and_survive_dock_changes(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let revision = act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        let revision = view.read(cx).session.revision();
        w.click("piano-default-velocity", cx);
        for invalid in ["0", "128"] {
            set_field(w, "midi-number-0", invalid, cx);
            w.click("midi-numeric-confirm", cx);
            assert_eq!(w.find("midi-number-0").value(), Some(invalid));
        }
        set_field(w, "midi-number-0", "72", cx);
        w.click("midi-numeric-confirm", cx);
        w.click("piano-draw-length", cx);
        revision
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, "1/8")
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(
            view.read(cx).time.viewport().grid,
            crate::timeline::Grid::Sixteenth
        );
        w.press("f3", cx);
        w.press("f2", cx);
        add_note(w, cx, 480, 60, 8.);
        let cursor = roll_position(w, 1200, 60, 8.);
        w.pointer_down(cursor, MouseButton::Left, cx);
        w.pointer_up(cursor, MouseButton::Left, cx);
        w.press("enter", cx);

        w.press("3", cx);
        let paint = roll_position(w, 1920, 60, 8.);
        w.pointer_down(paint, MouseButton::Left, cx);
        w.pointer_up(paint, MouseButton::Left, cx);
        let start = roll_position(w, 2640, 60, 8.);
        let end = roll_position(w, 3360, 61, 8.);
        w.drag(start, end, cx);
        let notes = phrase(view.read(cx)).notes();
        assert_eq!(
            notes
                .iter()
                .map(|n| (n.start_pulse, n.duration_pulses, n.velocity))
                .collect::<Vec<_>>(),
            [
                (480, 480, 72),
                (1200, 480, 72),
                (1920, 480, 72),
                (2640, 720, 80)
            ]
        );
        w.click("piano-draw-length", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, "Follow grid");
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        let paint = roll_position(w, 3840, 60, 8.);
        w.pointer_down(paint, MouseButton::Left, cx);
        w.pointer_up(paint, MouseButton::Left, cx);
        let note = *phrase(view.read(cx)).notes().last().unwrap();
        assert_eq!(
            (note.start_pulse, note.duration_pulses, note.velocity),
            (3840, 240, 72)
        );

        w.click("piano-edit-event", cx);
        set_field(w, "midi-number-2", "30721", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(w.find("midi-number-2").value(), Some("30721"));
        assert_eq!(phrase(view.read(cx)).notes().last(), Some(&note));
        w.press("escape", cx);
    });
}

#[gpui_kit::test]
async fn piano_overlap_rejects_changed_notes_without_rewriting_existing_overlaps(
    cx: &mut TestAppContext,
) {
    use crate::messages::editor::NOTE_OVERLAP;

    let (h, view, _output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        add_note(w, cx, 240, 60, 8.);
        add_note(w, cx, 720, 60, 8.);
        w.click("piano-prevent-overlap", cx);
        assert_eq!(w.find("piano-prevent-overlap").checked(), Some(true));
        let original = phrase(view.read(cx)).notes().to_vec();
        let revision = view.read(cx).session.revision();
        w.click("piano-edit-event", cx);
        set_field(w, "midi-number-1", "479", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(w.find("midi-number-1").value(), Some("479"));
        assert_eq!(
            view.read(cx).error.as_ref().unwrap().render(cx).to_string(),
            NOTE_OVERLAP.text(cx)
        );
        assert_eq!(phrase(view.read(cx)).notes(), original);
        assert_eq!(view.read(cx).session.revision(), revision);
        set_field(w, "midi-number-1", "480", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(phrase(view.read(cx)).notes()[1].start_pulse, 480);
        assert_eq!(view.read(cx).session.revision(), revision + 1);

        let second = roll_position(w, 600, 60, 8.);
        let inside_first = roll_position(w, 360, 60, 8.);
        w.drag(second, inside_first, cx);
        assert_eq!(phrase(view.read(cx)).notes()[1].start_pulse, 480);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_eq!(
            view.read(cx).error.as_ref().unwrap().render(cx).to_string(),
            NOTE_OVERLAP.text(cx)
        );
        w.press("n", cx);
        w.press("left", cx);
        assert_eq!(phrase(view.read(cx)).notes()[1].start_pulse, 480);
        assert_eq!(view.read(cx).session.revision(), revision + 1);

        w.press("space", cx);
        assert!(view.read(cx).transport.playing);
        let outside = roll_position(w, 960, 60, 8.);
        w.pointer_down(second, MouseButton::Left, cx);
        w.pointer_move(outside, Some(MouseButton::Left), cx);
        let app = view.read(cx);
        let preview = app.piano_projection(app.selected_clip().unwrap());
        let Material::Midi(preview) = preview.material() else {
            unreachable!()
        };
        assert_eq!(preview.notes()[1].start_pulse, 840);
        assert_eq!(phrase(app).notes()[1].start_pulse, 480);
        w.press("escape", cx);
        w.pointer_up(outside, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_eq!(phrase(view.read(cx)).notes()[1].start_pulse, 480);
        w.press("space", cx);

        w.click("piano-prevent-overlap", cx);
        w.click("piano-edit-event", cx);
        set_field(w, "midi-number-1", "479", cx);
        w.click("midi-numeric-confirm", cx);
        w.click("piano-prevent-overlap", cx);
        w.click("piano-edit-event", cx);
        set_field(w, "midi-number-3", "70", cx);
        w.click("midi-numeric-confirm", cx);
        let second = phrase(view.read(cx)).notes()[1];
        assert_eq!((second.start_pulse, second.velocity), (479, 70));
    });
}

#[gpui_kit::test]
async fn piano_modulation_drag_and_keys_leave_other_selected_controllers_alone(
    cx: &mut TestAppContext,
) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        w.click("piano-modulation-lane", cx);
        w.click("piano-add-cc", cx);
        assert_eq!(w.find("midi-number-0").value(), Some("1"));
        set_field(w, "midi-number-1", "960", cx);
        set_field(w, "midi-number-2", "40", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(w.find("piano-modulation-lane").selected(), Some(true));
        w.click("piano-add-cc", cx);
        set_field(w, "midi-number-0", "64", cx);
        set_field(w, "midi-number-2", "100", cx);
        w.click("midi-numeric-confirm", cx);
        assert_eq!(w.find("piano-cc-lane").selected(), Some(true));

        let grid = w.find("piano-grid").bounds();
        let lane = controller_height(grid, w.rem_size() / px(16.));
        let x = roll_position(w, 960, 60, 8.).x;
        let stem = |value: u8| point(x, grid.bottom() - lane * (f32::from(value) / 127.));
        let pick = |w: &mut Window, cx: &mut App, at| {
            w.pointer_down(at, MouseButton::Left, cx);
            w.pointer_up(at, MouseButton::Left, cx);
        };
        pick(w, cx, stem(100));
        w.change_modifiers(Modifiers::shift(), cx);
        pick(w, cx, stem(40));
        w.change_modifiers(Modifiers::default(), cx);
        w.click("piano-modulation-lane", cx);

        let original = phrase(view.read(cx)).cc().to_vec();
        let revision = view.read(cx).session.revision();
        w.drag(stem(40), stem(70), cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        let edited = phrase(view.read(cx)).cc();
        assert_eq!((edited[0].controller, edited[0].value), (1, 70));
        assert_eq!(edited[1], original[1]);
        w.press(UNDO, cx);
        assert_eq!(phrase(view.read(cx)).cc(), original);
        w.press("shift-up", cx);
        assert_eq!(phrase(view.read(cx)).cc()[0].value, 41);
        assert_eq!(phrase(view.read(cx)).cc()[1], original[1]);

        w.click("piano-cc-lane", cx);
        pick(w, cx, stem(100));
        w.press("shift-down", cx);
        assert_eq!(phrase(view.read(cx)).cc()[1].value, 99);
    });
}

#[gpui_kit::test]
async fn piano_scroll_axes_and_clip_position_share_pointer_mapping(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let ruler = w.find("timeline-ruler").bounds();
        seek_ruler(w, cx, 0.25);
        let expected_start = (view.read(cx).transport.beat * MIDI_PPQ as f64) as u64;
        assert!(expected_start > 0 && ruler.size.width > px(0.));
        add_from_browser(w, cx);
        let clip = view.read(cx).selected_clip().unwrap();
        assert_eq!(clip.pulse_range().unwrap().start, expected_start);
        w.press("f2", cx);
        let grid = w.find("piano-grid").bounds();
        let scale = w.rem_size() / px(16.);
        let width = grid.size.width - px(PIANO_KEY_WIDTH * scale);
        w.scroll(
            "piano-grid",
            ScrollDelta::Pixels(point(-width / 2., px(-PIANO_KEY_ROW * scale * 10.))),
            cx,
        );
        // The screen coordinates of C4 at beat 1 now address D3 at clip beat 5.
        add_note(w, cx, 960, 60, 8.);
        let note = phrase(view.read(cx)).notes()[0];
        assert_eq!((note.start_pulse, note.pitch), (4800, 50));
        let zoom = w.find("piano-zoom-slider").bounds();
        w.click_at(
            "piano-zoom-slider",
            point(zoom.size.width / 2., zoom.size.height / 2.),
            cx,
        );
        w.press("end", cx);
        w.press("left", cx);
        let scroll = w.find("piano-scroll").bounds();
        w.click_at(
            "piano-scroll",
            point(scroll.size.width - px(5.), scroll.size.height / 2.),
            cx,
        );
        let range = view
            .read(cx)
            .selected_clip()
            .unwrap()
            .pulse_range()
            .unwrap();
        let length = range.end - range.start;
        let revision = view.read(cx).session.revision();
        add_note(w, cx, MIDI_PPQ / 4, 60, 0.5);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_eq!(
            phrase(view.read(cx)).notes()[1].start_pulse,
            length - MIDI_PPQ / 4
        );
        assert_eq!(
            view.read(cx)
                .selected_clip()
                .unwrap()
                .pulse_range()
                .unwrap()
                .start,
            expected_start
        );
    });
}

fn select_roll_note(
    w: &mut Window,
    cx: &mut App,
    pulse_inside_note: u64,
    pitch: u8,
) -> Point<Pixels> {
    let at = roll_position(w, pulse_inside_note, pitch, 8.);
    w.pointer_down(at, MouseButton::Left, cx);
    w.pointer_up(at, MouseButton::Left, cx);
    at
}

fn audition_attack(output: &mut ManualOutput) -> [f32; 512] {
    pump(output);
    let mut samples = [0.; 512];
    output.render(&mut samples, 2);
    assert!(samples.iter().any(|sample| sample.abs() > 1e-5));
    samples
}

fn assert_quiet(output: &mut ManualOutput) {
    pump(output);
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert_eq!(samples, [0.; 512]);
}

fn audition_generation(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) -> u64 {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.audio_update(w, cx);
            app.audio.as_ref().unwrap().status.preview_generation
        })
    })
}

#[gpui_kit::test]
async fn au_instrument_preview_selection_respects_opt_in_and_clip_velocity(
    cx: &mut TestAppContext,
) {
    use crate::tests::audio::document::save_untitled;
    use foil_project::session::ClipId;

    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        w.activate_window();
        add_from_browser(w, cx);
        w.press("f2", cx);
        add_note(w, cx, 960, 60, 8.);
        w.click("piano-default-velocity", cx);
        set_field(w, "midi-number-0", "48", cx);
        w.click("midi-numeric-confirm", cx);
        add_note(w, cx, 1920, 60, 8.);
        assert_eq!(
            phrase(view.read(cx))
                .notes()
                .iter()
                .map(|n| n.velocity)
                .collect::<Vec<_>>(),
            [96, 48]
        );
    });
    save_untitled(cx, h, dir.path()).await;

    let (revision, history, beat, track) = act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(!app.session.dirty());
        let before = (
            app.session.revision(),
            app.session.history().past().len(),
            app.transport.beat,
            app.selected,
        );
        assert_eq!(w.find("piano-preview-notes").checked(), Some(false));
        select_roll_note(w, cx, 1080, 60);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        before
    });
    assert_quiet(&mut output);
    assert_eq!(output.output_starts(), 0, "OFF must not open output");

    act(cx, h, |w, cx| {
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
        assert_eq!(w.find("piano-preview-notes").focused(), Some(true));
        assert!(!view.read(cx).transport.playing);
        select_roll_note(w, cx, 2040, 60);
    });
    let at_unity = audition_attack(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        let app = view.read(cx);
        let audio = app.audio.as_ref().unwrap();
        let preview = audio.status.preview.as_ref().unwrap();
        assert_eq!(preview.note_track, Some(track));
        assert_eq!(preview.total_frames, 14_400);
        assert_eq!(app.transport.beat, beat);
        assert!(!app.transport.playing);
        assert!(audio.status.meters.as_ref().is_none_or(|meters| {
            meters.master().peak == [0.; 2]
                && meters.tracks().iter().all(|track| track.peak == [0.; 2])
        }));
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.session.history().past().len(), history);
        assert!(!app.session.dirty());
        assert!(app.midi_route().is_none());
        assert!(app.recording.midi_arm().is_none());
    });
    assert_eq!(output.input_starts(), 0);

    // Equal pitch and effective velocity must produce the same piano attack even
    // when the stored velocities differ. This detects both ignored and double scaling.
    let _ = render(&mut output, 14_400);
    assert_quiet(&mut output);
    act(cx, h, |w, cx| {
        let ClipId::Project(id) = view.read(cx).clip_id().unwrap() else {
            panic!("expected a project MIDI clip");
        };
        let readout = format!("readout-editor-clip-{id}-velocity");
        if !w.find(readout.clone()).visible() {
            w.scroll(
                "piano-preview-notes",
                ScrollDelta::Pixels(point(px(0.), px(300.))),
                cx,
            );
        }
        w.click(readout, cx);
        set_field(w, "adjustment-input", "50", cx);
        w.click("adjustment-confirm", cx);
        assert_eq!(
            view.read(cx)
                .session
                .value(Param::Velocity(ClipId::Project(id))),
            Some(50.)
        );
        select_roll_note(w, cx, 1080, 60);
    });
    let at_half = audition_attack(&mut output);
    assert!(
        at_unity
            .iter()
            .zip(at_half)
            .all(|(a, b)| (a - b).abs() < 1e-6),
        "96 at 50% should sound like 48 at 100%"
    );
}

#[gpui_kit::test]
async fn au_instrument_preview_gestures_do_not_retrigger_or_add_history(cx: &mut TestAppContext) {
    let (h, view, mut output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        w.activate_window();
        add_from_browser(w, cx);
        w.press("f2", cx);
        if !w.find("piano-preview-notes").visible() {
            w.scroll(
                "edit-increase",
                ScrollDelta::Pixels(point(px(0.), px(-300.))),
                cx,
            );
        }
        w.click("piano-preview-notes", cx);
        w.click("piano-tool-paint", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
    });
    let (longer, revision) = act(cx, h, |w, cx| {
        let start = roll_position(w, 480, 60, 8.);
        let longer = roll_position(w, 1200, 60, 8.);
        w.pointer_down(start, MouseButton::Left, cx);
        assert!(phrase(view.read(cx)).notes().is_empty());
        (longer, view.read(cx).session.revision())
    });
    let draft = audition_generation(cx, h, &view);
    assert_ne!(draft, 0);
    act(cx, h, |w, cx| {
        w.pointer_move(longer, Some(MouseButton::Left), cx)
    });
    assert_eq!(audition_generation(cx, h, &view), draft);
    act(cx, h, |w, cx| w.pointer_up(longer, MouseButton::Left, cx));
    // Release invalidates the draft even if no callback was ready to play it yet.
    assert_ne!(audition_generation(cx, h, &view), draft);
    let c4 = audition_attack(&mut output);
    let _ = render(&mut output, 14_400);
    assert_quiet(&mut output);

    let (same_pitch, higher_pitch, history) = act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        let n = phrase(app).notes()[0];
        assert_eq!((n.start_pulse, n.pitch, n.duration_pulses), (480, 60, 720));
        let history = app.session.history().past().len();
        w.click("piano-tool", cx);
        let center = roll_position(w, 840, 60, 8.);
        w.pointer_down(center, MouseButton::Left, cx);
        (
            roll_position(w, 1320, 60, 8.),
            roll_position(w, 1320, 62, 8.),
            history,
        )
    });
    audition_attack(&mut output);
    let selection = audition_generation(cx, h, &view);
    act(cx, h, |w, cx| {
        w.pointer_move(same_pitch, Some(MouseButton::Left), cx)
    });
    assert_eq!(audition_generation(cx, h, &view), selection);
    let _ = render(&mut output, 14_400);
    act(cx, h, |w, cx| {
        w.pointer_move(higher_pitch, Some(MouseButton::Left), cx)
    });
    let d4 = audition_attack(&mut output);
    assert!(c4.iter().zip(d4).any(|(a, b)| (a - b).abs() > 1e-4));
    let transposed = audition_generation(cx, h, &view);
    assert_ne!(transposed, selection);
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.history().past().len(), history);
        w.pointer_move(
            higher_pitch + point(px(1.), px(0.)),
            Some(MouseButton::Left),
            cx,
        );
    });
    assert_eq!(audition_generation(cx, h, &view), transposed);
    act(cx, h, |w, cx| {
        w.pointer_up(higher_pitch, MouseButton::Left, cx)
    });
    assert_quiet(&mut output);
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let note = phrase(app).notes()[0];
        assert_eq!((note.start_pulse, note.pitch), (960, 62));
        assert_eq!(app.session.history().past().len(), history + 1);
        w.press("right", cx);
    });
    assert_quiet(&mut output);
    act(cx, h, |w, cx| w.press("up", cx));
    audition_attack(&mut output);
    act(cx, h, |w, cx| {
        assert_eq!(phrase(view.read(cx)).notes()[0].pitch, 63);
        w.press(UNDO, cx);
        w.press(UNDO, cx);
        w.press(UNDO, cx);
        assert_eq!(phrase(view.read(cx)).notes()[0].pitch, 60);
    });
    assert_quiet(&mut output);

    act(cx, h, |w, cx| {
        let empty = roll_position(w, 2400, 64, 8.);
        w.pointer_down(empty, MouseButton::Left, cx);
        w.pointer_up(empty, MouseButton::Left, cx);
    });
    assert_quiet(&mut output); // Merely placing the insertion cursor is silent.
    act(cx, h, |w, cx| w.press("enter", cx));
    audition_attack(&mut output);
    act(cx, h, |w, cx| {
        let note = phrase(view.read(cx)).notes()[1];
        assert_eq!((note.start_pulse, note.pitch), (2400, 64));
        w.press("shift-right", cx);
        assert!(phrase(view.read(cx)).notes()[1].duration_pulses > note.duration_pulses);
    });
    assert_quiet(&mut output);
}

#[gpui_kit::test]
async fn piano_input_composition_space_and_panic(cx: &mut TestAppContext) {
    let (h, view, mut output) = open_manual(cx).await;
    let (note, cc) = act(cx, h, |w, cx| {
        add_from_browser(w, cx);
        w.press("f2", cx);
        w.press("enter", cx);
        show_browser(w, cx);
        focus_browser_search(w, cx);
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        let preedit = |w: &mut Window, cx: &mut App| {
            TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
                None,
                "한",
                Some(1..1),
                cx,
            )
        };
        preedit(w, cx);
        w.press("space", cx);
        assert!(!view.read(cx).transport.playing);
        preedit(w, cx);
        w.press("ctrl-shift-.", cx);
        assert!(input.read(cx).is_composing());
        let app = view.read(cx);
        assert!(app.audio.as_ref().unwrap().status.panic_latched);
        let midi = phrase(app);
        (midi.notes()[0], midi.cc().first().copied())
    });
    assert_eq!((note.start_pulse, note.pitch), (0, 60));
    assert!(cc.is_none());
    let mut block = [f32::NAN; 128];
    output.render(&mut block, 2);
    assert!(block.into_iter().all(|sample| sample == 0.));
}
