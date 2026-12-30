use std::{
    fs,
    io::{Seek, SeekFrom},
    ops::Range,
};

use foil_dsp::peaks::{Peak, level_for_frames_per_pixel};
use foil_project::{
    session::{ClipId, MediaId, editing::ClipAction},
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Time, Transition},
};

use super::super::*;
use super::{COPY, PASTE, clip_target, latest_edit, next_frame, seek_beat};
use crate::{
    editor::gutter,
    theme::unit,
    timeline::{AxisScale, TimeAxis},
    waveforms::WaveSpan,
};

const SILENCE: Peak = Peak { min: 0., max: 0. };
const IMPULSES: Peak = Peak {
    min: -0.5,
    max: 0.5,
};

fn impulse_wav(dir: &Path, rate: u32, frames: u32, positive: u64, negative: u64) -> PathBuf {
    let path = signal_wav(dir, "Impulses.wav", rate, frames, None);
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    for (frame, value) in [(positive, 16_384_i16), (negative, -16_384)] {
        file.seek(SeekFrom::Start(44 + frame * 2)).unwrap();
        file.write_all(&value.to_le_bytes()).unwrap();
    }
    path
}

fn media_id(app: &FoilApp, id: ClipId) -> MediaId {
    match app.session.clip(id).unwrap().material() {
        Material::Wav(media) => *media,
        _ => panic!("expected WAV clip"),
    }
}

fn source_frames(app: &FoilApp, id: ClipId) -> Range<u64> {
    app.session.clip(id).unwrap().source_frames().unwrap()
}

fn source_steps(app: &FoilApp, id: ClipId) -> usize {
    app.waveforms
        .as_ref()
        .unwrap()
        .source_steps(media_id(app, id))
}

fn zoom_out_to_coarse_arrange(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>, id: ClipId) {
    seek_beat(w, cx, view, 0.);
    let app = view.read(cx);
    let clip = app.session.clip(id).unwrap();
    let beats = clip.beat_range(app.session.tempo());
    let frames = clip.source_frame_bounds().unwrap();
    let frames_per_beat = (frames.end - frames.start) / (beats.end - beats.start);
    let ruler_pixels = f64::from(f32::from(w.find("timeline-ruler").bounds().size.width))
        * f64::from(w.scale_factor());
    while level_for_frames_per_pixel(
        frames_per_beat * view.read(cx).time.viewport().span / ruler_pixels,
    ) == 0
    {
        assert!(view.read(cx).time.viewport().zoom_available(-1));
        w.press("-", cx);
    }
}

fn open_edit_at_frame_zoom(w: &mut Window, cx: &mut App, app: &Entity<FoilApp>, id: ClipId) {
    seek_ruler(w, cx, 0.);
    w.press("n", cx);
    for _ in 0..6 {
        w.press("=", cx);
    }
    let vp = app.read(cx).time.viewport();
    assert_eq!((vp.first, vp.span, vp.snap_enabled), (0., 1., false));
    w.double_click(clip_target(id), cx);
    assert!(w.find("edit-value").visible());
}

async fn trim_at_frame(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    label: &str,
    rate: u32,
    frame: u64,
) {
    act(cx, h, |w, cx| {
        let frame_ticks = Time::from_frames(1, rate).unwrap().ticks();
        // Aim halfway into the frame so pointer rounding cannot change which frame intersects.
        let time = Time::from_ticks(frame_ticks * frame + frame_ticks / 2);
        let beat = view.read(cx).session.tempo().beat_at(time);
        seek_beat(w, cx, view, beat);
        w.click("clip-actions", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let entry = menu.find_by_label(label);
        menu.click(entry.path().last().unwrap().clone(), cx);
    });
}

async fn wait_for_waveforms(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
        .await;
    cx.run_until_parked();
}

#[derive(Clone, Copy, Debug)]
enum Surface {
    Arrange,
    Edit,
}

fn assert_waveform(w: &Window, app: &FoilApp, id: ClipId, surface: Surface, expected: Peak) -> u8 {
    let clip = app.session.clip(id).unwrap();
    let beats = clip.beat_range(app.session.tempo());
    let l = app.layout(w);
    let vp = app.time.viewport();
    // Project at the dimensions used by the registered surface, not an arbitrary
    // sampling width: a different level need not be in the window's demand.
    let (visible, pixels) = match surface {
        Surface::Arrange => {
            assert!(w.find(clip_target(id)).visible());
            let axis = TimeAxis::new(vp.first, vp.span, l.timeline, app.session.tempo(), vp.scale);
            let visible = beats.start.max(vp.first)..beats.end.min(vp.first + vp.span);
            let units = axis.x(visible.end) - axis.x(visible.start);
            (
                visible,
                units * f32::from((w.rem_size() / 16.) * w.scale_factor()),
            )
        }
        Surface::Edit => {
            assert!(w.find("edit-value").visible());
            assert_eq!(app.clip_id(), Some(id));
            (
                app.audio_view.visible(id, beats.clone()),
                f32::from(unit(l.dock_width - gutter(l.dock_width)).to_pixels(w.rem_size()))
                    * w.scale_factor(),
            )
        }
    };
    let pixels = f64::from(pixels);
    let frames = clip.source_frame_bounds().unwrap();
    let level = level_for_frames_per_pixel(
        (frames.end - frames.start) * (visible.end - visible.start)
            / (beats.end - beats.start)
            / pixels.max(1.),
    );
    let axis = TimeAxis::new(
        visible.start,
        visible.end - visible.start,
        1.,
        app.session.tempo(),
        vp.scale,
    );
    let span = WaveSpan::new(clip, &axis, visible, pixels).unwrap();
    let waves = app.waveforms.as_ref().unwrap();
    assert_eq!(
        waves.status(&span),
        None,
        "{surface:?} waveform at level {level}"
    );
    assert_eq!(
        span.peak(0, 1, waves),
        Some(expected),
        "{surface:?} waveform at level {level}"
    );
    if expected == SILENCE {
        let columns = pixels.ceil() as usize;
        for column in 0..columns {
            assert_eq!(
                span.peak(column, columns, waves),
                Some(SILENCE),
                "{surface:?} waveform column {column}"
            );
        }
    }
    level
}

#[gpui_kit::test]
async fn tempo_map_waveform_columns_follow_the_song_time_under_them(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = impulse_wav(dir.path(), 48_000, 192_000, 24_000, 144_000);
    let (h, view, _) = open_manual(cx).await;
    import_at_start(cx, h, &view, source).await;
    cx.update(|cx| {
        let clip = &view.read(cx).session.clips()[0];
        let point = |pulse, bpm| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        };
        // One second at 120 BPM is two quarters; three seconds at 60 are three more.
        let map = TempoMap::new(
            vec![point(0, 120.), point(1_920, 60.)],
            vec![MeterChange::new(1, 4, 4).unwrap()],
        )
        .unwrap();
        let columns = |scale, visible: Range<f64>, count| {
            let axis = TimeAxis::new(
                visible.start,
                visible.end - visible.start,
                500.,
                &map,
                scale,
            );
            let span = WaveSpan::new(clip, &axis, visible, 500.).unwrap();
            (0..count)
                .map(|column| span.column_frames(column, count))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            columns(AxisScale::Beats, 0.0..5.0, 5),
            [
                0..24_000,
                24_000..48_000,
                48_000..96_000,
                96_000..144_000,
                144_000..192_000
            ]
        );
        assert_eq!(
            columns(AxisScale::Time, 0.0..5.0, 4),
            [0..48_000, 48_000..96_000, 96_000..144_000, 144_000..192_000]
        );
        // A scrolled surface across the change keeps the same source positions.
        assert_eq!(
            columns(AxisScale::Beats, 1.0..3.0, 2),
            [24_000..48_000, 48_000..96_000]
        );
    });
}

#[gpui_kit::test]
async fn wav_navigation_keeps_peaks_fades_and_ruler_on_the_visible_range(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = impulse_wav(dir.path(), 48_000, 192_000, 24_000, 144_000);
    let (h, view, _) = open_manual(cx).await;
    import_at_start(cx, h, &view, source).await;
    let (id, full) = cx.update(|cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[0];
        (clip.id(), clip.beat_range(app.session.tempo()))
    });
    let length = full.end - full.start;
    let left_fade = format!("fade-handle-In({id:?})");
    let right_fade = format!("fade-handle-Out({id:?})");
    act(cx, h, |w, cx| {
        w.double_click(clip_target(id), cx);
        w.click_at("edit-ruler", point(px(1.), px(8.)), cx);
    });
    wait_for_waveforms(cx, h).await;
    let unchanged = |app: &FoilApp| {
        (
            app.session.revision(),
            app.session.history().past().len(),
            app.transport.beat,
            app.audio_loop(),
        )
    };
    let before = cx.update(|cx| unchanged(view.read(cx)));
    act(cx, h, |w, cx| {
        assert_waveform(w, view.read(cx), id, Surface::Edit, IMPULSES);
        assert!(w.within("edit-lane").find(left_fade.clone()).visible());
        w.click("audio-edit-zoom-in", cx);
        w.click("audio-edit-scroll", cx);
        w.press("home", cx);
        let rail = w.find("audio-edit-scroll").bounds();
        w.drag(
            point(rail.left() + rail.size.width / 4., rail.center().y),
            point(rail.right() - px(1.), rail.center().y),
            cx,
        );
        w.press("left", cx);
        assert_eq!(
            view.read(cx).audio_view.visible(id, full.clone()),
            (full.start + length * 0.375)..(full.start + length * 0.875),
        );
        w.press("end", cx);
        w.press("f2", cx);
        assert!(w.try_find("audio-edit-scroll").is_none());
        w.press("f2", cx);
        assert_eq!(unchanged(view.read(cx)), before);
        assert!(w.within("edit-lane").try_find(left_fade.clone()).is_none());
        assert!(w.within("edit-lane").find(right_fade.clone()).visible());
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).layout(w).show_arrange);
        assert_waveform(
            w,
            view.read(cx),
            id,
            Surface::Edit,
            Peak { min: -0.5, max: 0. },
        );

        let vertical = w.find("edit-waveform-zoom");
        let position = vertical.bounds().center();
        let vertical_before = view.read(cx).time.waveform_zoom_db();
        w.drag(position, position - point(px(0.), px(24.)), cx);
        assert!(view.read(cx).time.waveform_zoom_db() > vertical_before);
        let after_drag = view.read(cx).time.waveform_zoom_db();
        w.press("down", cx);
        assert!(view.read(cx).time.waveform_zoom_db() < after_drag);
        assert_eq!(unchanged(view.read(cx)), before);

        w.click("edit-ruler", cx);
        assert!((view.read(cx).transport.beat - (full.start + length * 0.75)).abs() < 0.125);
        w.click("audio-edit-fit", cx);
        assert!(w.within("edit-lane").find(left_fade.clone()).visible());
        assert_eq!(view.read(cx).audio_view.visible(id, full.clone()), full);
    });
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        assert_waveform(w, view.read(cx), id, Surface::Edit, IMPULSES);
    });
}

#[gpui_kit::test]
async fn short_waveform_does_not_starve_other_tracks_at_maximum_zoom_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let impulses = impulse_wav(dir.path(), 48_000, 2_048, 16, 2_000);
    let tone = wav(dir.path(), "Tone.wav", 48_000, 12_000);
    let (h, view, _) = open_manual(cx).await;
    cx.simulate_window_scale_factor_change(h, 2.);
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        while view.read(cx).time.viewport().zoom_available(-1) {
            w.press("-", cx);
        }
        assert_eq!(view.read(cx).time.viewport().span, 512.);
        drop_files(w, cx, ruler_at(w, 0.), vec![impulses, tone]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.click("confirm-import", cx));

    // Both cold sources fit in one base tile each. Bound executor work rather
    // than waiting for it to park: an impossible tile request can spin forever.
    for _ in 0..64 {
        if !cx.executor().tick() {
            break;
        }
    }
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let [short, tone] = app.session.clips() else {
            panic!("expected both imported clips");
        };
        let viewport = app.time.viewport();
        let beats = short.beat_range(app.session.tempo());
        let timeline = unit(app.layout(w).timeline).to_pixels(w.rem_size()) * w.scale_factor();
        let width = timeline * ((beats.end - beats.start) / viewport.span) as f32;
        assert!(
            width < px(0.5),
            "an unbounded ratio would request level 4 or higher"
        );
        assert!(w.find(clip_target(short.id())).bounds().size.width * w.scale_factor() >= px(1.));
        assert_waveform(w, app, short.id(), Surface::Arrange, IMPULSES);
        assert_waveform(
            w,
            app,
            tone.id(),
            Surface::Arrange,
            Peak {
                min: 0.25,
                max: 0.25,
            },
        );
    });
}

#[gpui_kit::test]
async fn trimming_inside_one_bucket_hides_both_impulses_after_missing_source_retry(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let rate = 8_000;
    // Both removed impulses and both retained endpoints are in source bucket 0.
    let path = impulse_wav(dir.path(), rate, 2_048, 16, 240);
    let (h, view, _) = open_manual(cx).await;
    import_at_start(cx, h, &view, path.clone()).await;
    let id = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| open_edit_at_frame_zoom(w, cx, &view, id));
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        for surface in [Surface::Arrange, Surface::Edit] {
            assert_eq!(assert_waveform(w, view.read(cx), id, surface, IMPULSES), 0);
        }
    });

    trim_at_frame(cx, h, &view, "Trim end to cursor", rate, 191).await;
    wait_for_waveforms(cx, h).await;
    let retry = act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(source_frames(app, id), 0..192);
        assert_waveform(w, app, id, Surface::Edit, Peak { min: 0., max: 0.5 });
        format!("waveform-retry-{:?}", media_id(app, id))
    });

    // The tiles are warm; only the newly trimmed edge requires a source read.
    let hidden = dir.path().join("Temporarily moved.wav");
    fs::rename(&path, &hidden).unwrap();
    trim_at_frame(cx, h, &view, "Trim start to cursor", rate, 64).await;
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find_all("waveform-state")
            .iter()
            .any(|state| state.label() == Some("Media unavailable"))
    })
    .await;
    let revision = act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(source_frames(app, id), 64..192);
        assert_eq!(
            w.within("clip-editor").find("waveform-state").label(),
            Some("Media unavailable")
        );
        app.session.structure_revision()
    });

    fs::rename(hidden, path).unwrap();
    act(cx, h, |w, cx| w.within("clip-editor").click(retry, cx));
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.session.structure_revision(), revision);
        assert_eq!(app.clip_id(), Some(id));
        for surface in [Surface::Arrange, Surface::Edit] {
            assert_eq!(assert_waveform(w, app, id, surface, SILENCE), 0);
        }
        w.press(UNDO, cx);
        w.press(UNDO, cx);
    });
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(source_frames(app, id), 0..2_048);
        for surface in [Surface::Arrange, Surface::Edit] {
            assert_waveform(w, app, id, surface, IMPULSES);
        }
    });
}

#[gpui_kit::test]
async fn coarse_arrange_edges_are_shared_by_pasted_clips_without_rescanning_other_sources(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let rate = 48_000;
    // The retained range spans interior buckets, with a removed impulse just outside each end.
    let impulses = impulse_wav(dir.path(), rate, 12_000, 1_100, 10_100);
    let guide = wav(dir.path(), "Guide.wav", rate, 96_000);
    let (h, view, _) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![impulses, guide])
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 2).await;
    let (id, guide) = cx.update(|cx| {
        let clips = view.read(cx).session.clips();
        (clips[0].id(), clips[1].id())
    });
    act(cx, h, |w, cx| zoom_out_to_coarse_arrange(w, cx, &view, id));
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(assert_waveform(w, view.read(cx), id, Surface::Arrange, IMPULSES) > 0);
        open_edit_at_frame_zoom(w, cx, &view, id);
    });
    wait_for_waveforms(cx, h).await;
    let guide_steps = cx.update(|cx| source_steps(view.read(cx), guide));
    trim_at_frame(cx, h, &view, "Trim end to cursor", rate, 9_999).await;
    trim_at_frame(cx, h, &view, "Trim start to cursor", rate, 1_200).await;
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(source_frames(app, id), 1_200..10_000);
        assert_eq!(source_steps(app, guide), guide_steps);
        assert_waveform(
            w,
            app,
            guide,
            Surface::Arrange,
            Peak {
                min: 0.25,
                max: 0.25,
            },
        );
        w.press("0", cx);
        zoom_out_to_coarse_arrange(w, cx, &view, id);
        w.press("n", cx);
    });
    wait_for_waveforms(cx, h).await;
    let steps = act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(assert_waveform(w, app, id, Surface::Arrange, SILENCE) > 0);
        assert_eq!(assert_waveform(w, app, id, Surface::Edit, SILENCE), 0);
        let steps = [source_steps(app, id), source_steps(app, guide)];
        w.press(COPY, cx);
        seek_beat(w, cx, &view, 2.);
        w.press(PASTE, cx);
        steps
    });
    wait_for_clips(cx, h, &view, 3).await;
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let pasted = latest_edit(app, 4, ClipAction::Paste).result_ids()[0];
        assert_eq!(source_frames(app, pasted), 1_200..10_000);
        assert_eq!(media_id(app, pasted), media_id(app, id));
        assert_eq!(
            app.session
                .clip(pasted)
                .unwrap()
                .time_range()
                .unwrap()
                .start
                .seconds(),
            1.
        );
        for clip in [id, pasted] {
            assert!(assert_waveform(w, app, clip, Surface::Arrange, SILENCE) > 0);
        }
        assert_eq!(assert_waveform(w, app, pasted, Surface::Edit, SILENCE), 0);
        assert_eq!([source_steps(app, id), source_steps(app, guide)], steps);

        w.click(clip_target(guide), cx);
        seek_beat(w, cx, &view, 1.);
        w.press("alt-x", cx);
        next_frame(w, cx);
        let app = view.read(cx);
        let right = latest_edit(app, 5, ClipAction::Split).result_ids()[0];
        assert_eq!(
            app.session
                .clip(right)
                .unwrap()
                .time_range()
                .unwrap()
                .start
                .seconds(),
            0.5
        );
        w.press("alt-right", cx);
        let app = view.read(cx);
        latest_edit(app, 6, ClipAction::Move);
        assert_eq!(
            app.session
                .clip(right)
                .unwrap()
                .time_range()
                .unwrap()
                .start
                .seconds(),
            0.625
        );
        // The unaffected waveform remains drawable in the commit frame.
        assert_waveform(w, app, id, Surface::Arrange, SILENCE);
    });
    wait_for_waveforms(cx, h).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(source_steps(app, id), steps[0]);
        assert_waveform(w, app, id, Surface::Arrange, SILENCE);
    });
}
