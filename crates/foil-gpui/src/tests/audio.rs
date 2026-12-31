use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use foil_audio::{AudioEngine, BufferChoice, ManualOutput, PlaybackState};
use foil_project::session::{ChannelId, Command, Material, Param};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, ElementId, ElementInputHandler, Entity, ExternalPaths,
    FileDropEvent, MouseButton, Pixels, PlatformInput, Point, ScrollDelta, SharedString,
    TestAppContext, VisualTestContext, Window, point, px, size,
    test::{TestAppContextExt, TestEventExt, TestInput, TestQueryExt, TestWindowExt},
};

use super::{FoilApp, SessionMode, open_mode, responsive::choose_view};

pub(crate) mod analysis;
mod browser;
mod comparison;
mod document;
mod editing;
mod effects;
mod extensions;
mod history;
mod live;
mod mastering;
mod music_workflow;
mod print;
mod recording;
mod reference;
mod surfaces;
mod tempo_map;

const TIMEOUT: Duration = Duration::from_secs(1);
const SUPPORTED_SIZES: &[(f32, f32)] = &[
    (640., 480.),
    (683., 768.),
    (767., 800.),
    (768., 800.),
    (960., 1080.),
    (999., 732.),
    (1000., 731.),
    (1000., 732.),
    (1001., 733.),
    (1119., 800.),
    (1120., 800.),
    (1121., 800.),
    (1279., 800.),
    (1280., 800.),
    (1281., 800.),
    (1366., 768.),
    (1439., 900.),
    (1440., 900.),
    (1441., 900.),
    (1628., 1044.),
    (1920., 1080.),
    (2560., 1440.),
    (1080., 1920.),
];
const UNDO: &str = if cfg!(target_os = "macos") {
    "cmd-z"
} else {
    "ctrl-z"
};
const REDO: &str = if cfg!(target_os = "macos") {
    "cmd-shift-z"
} else {
    "ctrl-shift-z"
};
const WHOLE_LOOP: &str = if cfg!(target_os = "macos") {
    "}"
} else {
    "shift-]"
};

fn wav(dir: &Path, name: &str, rate: u32, frames: u32) -> PathBuf {
    signal_wav(dir, name, rate, frames, Some(8192))
}

fn signal_wav(dir: &Path, name: &str, rate: u32, frames: u32, amplitude: Option<i16>) -> PathBuf {
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).unwrap();
    let bytes = frames * 2;
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(36 + bytes).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0").unwrap();
    file.write_all(&rate.to_le_bytes()).unwrap();
    file.write_all(&(rate * 2).to_le_bytes()).unwrap();
    file.write_all(b"\x02\0\x10\0data").unwrap();
    file.write_all(&bytes.to_le_bytes()).unwrap();
    if let Some(amplitude) = amplitude {
        let signal = amplitude.to_le_bytes().repeat(frames as usize);
        file.write_all(&signal).unwrap();
    } else {
        file.set_len(u64::from(bytes) + 44).unwrap();
    }
    path
}

async fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FoilApp>) {
    let (handle, view, _) = open_manual(cx).await;
    (handle, view)
}

async fn open_manual(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    cx.update(crate::initialize).unwrap();
    let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (handle, view) =
        open_mode(cx, 1280., 800., SessionMode::ManualAudio(Box::new(engine))).await;
    (handle, view, output)
}

async fn import_at_start(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    file: PathBuf,
) -> ChannelId {
    act(cx, h, |window, cx| {
        let position = ruler_at(window, 0.);
        drop_files(window, cx, position, vec![file]);
    });
    wait_for_clips(cx, h, view, 1).await;
    cx.update(|cx| view.read(cx).selected)
}

fn pump(output: &mut ManualOutput) {
    for _ in 0..8 {
        if !output.pump() {
            break;
        }
    }
}

fn render(output: &mut ManualOutput, frames: usize) -> f32 {
    let mut buffer = [0.; 2048];
    let mut last = 0.;
    for start in (0..frames).step_by(1024) {
        pump(output);
        let block = &mut buffer[..(frames - start).min(1024) * 2];
        output.render(block, 2);
        last = block[block.len() - 2];
    }
    last
}

fn advance_meter(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
}

fn act<T>(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    action: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        action(window, cx)
    })
    .unwrap()
}

fn set_locale(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
}

fn label(w: &Window, id: &str) -> String {
    w.find(SharedString::from(id.to_owned()))
        .label()
        .unwrap()
        .to_owned()
}

fn choose(cx: &mut TestAppContext, h: AnyWindowHandle, id: &str, item: &str) {
    act(cx, h, |w, cx| {
        w.click(SharedString::from(id.to_owned()), cx);
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label(item);
        menu.click(item.path().last().unwrap().clone(), cx);
    });
}

fn assert_inside(w: &Window, id: impl Into<ElementId>) {
    let id = id.into();
    let size = w.viewport_size();
    let control = w.find(id.clone());
    let bounds = control.bounds();
    assert!(control.visible(), "{id} is not visible");
    assert!(
        bounds.left() >= px(0.)
            && bounds.right() <= size.width
            && bounds.top() >= px(0.)
            && bounds.bottom() <= size.height,
        "{id} is outside the window: {bounds:?}"
    );
}

fn show_browser(window: &mut Window, cx: &mut App) {
    if window
        .try_find("browser-tab-instruments")
        .is_none_or(|tab| !tab.visible())
    {
        window.press("f5", cx);
    }
    assert!(window.find("browser-tab-instruments").visible());
}

fn focus_browser_search(window: &mut Window, cx: &mut App) {
    if window.try_find("search").is_some() {
        window.click("search", cx);
    } else {
        window.click("browser-search", cx);
    }
    assert_eq!(window.find("search").focused(), Some(true));
}

fn show_mix(window: &mut Window, cx: &mut App) {
    if window
        .try_find("mix-channel-Master")
        .is_none_or(|master| !master.visible())
    {
        window.press("f3", cx);
    }
    assert!(window.find("mix-channel-Master").visible());
}

fn mute_master(window: &mut Window, cx: &mut App) {
    show_mix(window, cx);
    window.click("mix-mute-Master", cx);
}

fn drop_event(window: &mut Window, cx: &mut App, event: FileDropEvent) {
    window.dispatch_event(PlatformInput::FileDrop(event), cx);
}

fn enter_drop(window: &mut Window, cx: &mut App, position: Point<Pixels>, paths: Vec<PathBuf>) {
    let paths = ExternalPaths(paths.into_iter().collect());
    drop_event(window, cx, FileDropEvent::Entered { position, paths });
    drop_event(window, cx, FileDropEvent::Pending { position });
    window.render_frame(cx);
}

fn drop_files(window: &mut Window, cx: &mut App, position: Point<Pixels>, paths: Vec<PathBuf>) {
    enter_drop(window, cx, position, paths);
    drop_event(window, cx, FileDropEvent::Submit { position });
    drop_event(window, cx, FileDropEvent::Ended);
}

fn ruler_at(window: &Window, fraction: f32) -> Point<Pixels> {
    let bounds = window.find("timeline-ruler").bounds();
    point(
        bounds.left() + bounds.size.width * fraction,
        bounds.center().y,
    )
}

fn seek_ruler(w: &mut Window, cx: &mut App, fraction: f32) {
    let start = w.find("timeline-ruler").bounds().origin;
    w.click_at("timeline-ruler", ruler_at(w, fraction) - start, cx);
}

fn beat_fraction(view: &Entity<FoilApp>, cx: &App, beat: f64) -> f32 {
    let viewport = view.read(cx).time.viewport();
    let fraction = (beat - viewport.first) / viewport.span;
    assert!(
        (0. ..1.).contains(&fraction),
        "beat {beat} must be visible in {viewport:?}"
    );
    fraction as f32
}

fn seek_ruler_beat(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>, beat: f64) {
    seek_ruler(w, cx, beat_fraction(view, cx, beat));
}

fn zoom_out_from_start(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>, last_beat: f64) {
    if view.read(cx).time.viewport().span > last_beat {
        return;
    }
    seek_ruler(w, cx, 0.);
    while view.read(cx).time.viewport().span <= last_beat {
        let span = view.read(cx).time.viewport().span;
        w.press("w", cx);
        assert!(view.read(cx).time.viewport().span > span);
    }
}

pub(crate) fn tab_to(w: &mut Window, cx: &mut App, id: &str) {
    let id = SharedString::from(id.to_owned());
    for _ in 0..80 {
        if w.find(id.clone()).focused() == Some(true) {
            return;
        }
        w.press("tab", cx);
    }
    panic!("Tab did not reach {id}");
}

async fn wait_for_clips(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    count: usize,
) {
    cx.wait_for(h, TIMEOUT, |_, cx| {
        view.read(cx).session.clips().len() == count
    })
    .await;
}

async fn wait_for_placement(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-import").is_some_and(|b| b.visible())
    })
    .await;
}

#[gpui_kit::test]
async fn picker_cancellation_and_invalid_batch_leave_the_empty_project_unchanged(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let good = wav(dir.path(), "녹음 A.wav", 48_000, 48_000);
    let invalid = dir.path().join("damaged.wav");
    std::fs::write(&invalid, b"RIFF invalid").unwrap();
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.selected, ChannelId::Master);
        assert_eq!(app.transport.beat, 0.);
        assert_eq!(app.session.tempo().initial_rate().bpm(), 120.);
        assert!(!app.transport.looping && !app.transport.playing);
        assert!(w.find("browser-home-instruments").visible());
        assert_eq!(w.find("play").disabled(), Some(true));
        assert_eq!(w.find("loop").disabled(), Some(true));
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-i"
            } else {
                "ctrl-i"
            },
            cx,
        );
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.multiple && options.files && !options.directories);
        None
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.channels().len(), 1);
        assert_eq!(project.channels()[0].id(), ChannelId::Master);
        assert!(project.clips().is_empty() && project.history().past().is_empty());
        assert!(!project.dirty());
        assert!(w.try_find("import-status").is_none());
        w.click("empty-import-wav", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![good, invalid]));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("import-status").is_some())
        .await;
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.channels().len(), 1);
        assert_eq!(project.channels()[0].id(), ChannelId::Master);
        assert!(project.clips().is_empty() && project.history().past().is_empty());
    });
}

#[gpui_kit::test]
async fn external_drop_uses_ruler_add_and_existing_lane_coordinates(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let first = wav(dir.path(), "한글 녹음.wav", 44_100, 44_100);
    let second = wav(dir.path(), "Stem B.wav", 48_000, 96_000);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        zoom_out_from_start(w, cx, &view, 24.);
        let p = ruler_at(w, beat_fraction(&view, cx, 16.));
        drop_files(w, cx, p, vec![first.clone(), second.clone()]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 2).await;
    let (track, first_clip) = cx.update(|cx| {
        let app = view.read(cx);
        let clips = app.session.clips();
        assert_eq!(clips[0].name(), "한글 녹음");
        assert_eq!(clips[1].name(), "Stem B");
        assert_ne!(clips[0].channel(), clips[1].channel());
        assert_eq!(clips[0].time_range().unwrap().start.seconds(), 8.);
        assert_eq!(clips[1].time_range().unwrap().start.seconds(), 8.);
        assert_eq!(app.clip_id(), Some(clips[0].id()));
        assert_eq!(app.transport.beat, 16.);
        assert!(!app.transport.playing);
        (clips[0].channel(), clips[0].id())
    });
    act(cx, h, |w, cx| {
        let bounds = w.find("add-lane").bounds();
        let p = point(bounds.left() + px(36.), bounds.center().y);
        drop_files(w, cx, p, vec![first.clone()]);
    });
    wait_for_clips(cx, h, &view, 3).await;
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).session.clips()[2]
                .time_range()
                .unwrap()
                .start
                .seconds(),
            0.
        )
    });
    act(cx, h, |w, cx| {
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let p = point(
            lane.left() + lane.size.width * beat_fraction(&view, cx, 20.),
            lane.center().y,
        );
        drop_files(w, cx, p, vec![second.clone()]);
    });
    wait_for_clips(cx, h, &view, 4).await;
    cx.update(|cx| {
        let app = view.read(cx);
        let placed = &app.session.clips()[3];
        assert_eq!(placed.channel(), track);
        assert_eq!(placed.time_range().unwrap().start.seconds(), 10.);
        assert!(app.session.clip(first_clip).is_some());
    });
    editing::avoid_overlaps(cx, h).await;
    act(cx, h, |w, cx| {
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let p = point(
            lane.left() + lane.size.width * beat_fraction(&view, cx, 16.),
            lane.center().y,
        );
        drop_files(w, cx, p, vec![second]);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("import-status").is_some())
        .await;
    act(cx, h, |w, cx| {
        let status = w.find("import-status");
        let guidance = status.label().unwrap();
        assert!(
            guidance.contains("Stem B.wav") && guidance.contains("new track"),
            "{guidance}"
        );
        assert_eq!(view.read(cx).session.clips().len(), 4);
        let p = w.find(format!("header-name-{track:?}")).bounds().center();
        drop_files(w, cx, p, vec![first.clone()]);
    });
    wait_for_clips(cx, h, &view, 5).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[4];
        assert_ne!(clip.channel(), track);
        assert_eq!(clip.time_range().unwrap().start.seconds(), 0.);
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        drop_files(
            w,
            cx,
            point(
                ruler_at(w, beat_fraction(&view, cx, 24.)).x,
                lane.center().y,
            ),
            vec![first.clone(), first],
        );
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("import-placement-summary").label(),
            Some("Separate tracks · 7.1.1 · 2 new, 6 source tracks after import"),
        );
        w.click("import-sequence", cx);
        assert_eq!(
            w.find("import-placement-summary").label(),
            Some("한글 녹음 · 7.1.1 · 0 new, 4 source tracks after import"),
        );
        assert_eq!(
            w.find(("import-file-placement", 0_usize)).label(),
            Some("1. 한글 녹음.wav · 12.000–13.000 s")
        );
        assert_eq!(
            w.find(("import-file-placement", 1_usize)).label(),
            Some("2. 한글 녹음.wav · 13.000–14.000 s")
        );
        w.click("confirm-import", cx);
    });
    wait_for_clips(cx, h, &view, 7).await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.channels().len(), 5);
        for (clip, start) in app.session.clips()[5..].iter().zip([12., 13.]) {
            assert_eq!(clip.channel(), track);
            assert_eq!(clip.time_range().unwrap().start.seconds(), start);
        }
    });
}

#[gpui_kit::test]
async fn sequence_and_browser_add_preserve_order_and_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let first = wav(&a, "하나.wav", 44_100, 44_100);
    let second = wav(&b, "둘.wav", 48_000, 96_000);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let p = ruler_at(w, beat_fraction(&view, cx, 4.));
        enter_drop(w, cx, p, vec![first.clone(), second.clone()]);
        assert!(w.find("import-drop-preview").visible());
        drop_event(w, cx, FileDropEvent::Exited);
        drop_event(w, cx, FileDropEvent::Ended);
        w.render_frame(cx);
        assert!(w.try_find("import-drop-preview").is_none());
        assert!(!view.read(cx).import.busy());
        drop_files(w, cx, p, vec![first.clone(), second.clone()]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        w.click("import-sequence", cx);
        w.click("confirm-import", cx);
    });
    wait_for_clips(cx, h, &view, 2).await;
    let (track, first_row, second_row) = cx.update(|cx| {
        let app = view.read(cx);
        let clips = app.session.clips();
        assert_eq!(app.session.channels().len(), 2);
        assert_eq!(clips[0].time_range().unwrap().start.seconds(), 2.);
        assert_eq!(
            clips[0].time_range().unwrap().end,
            clips[1].time_range().unwrap().start
        );
        assert_eq!(clips[1].time_range().unwrap().end.seconds(), 5.);
        (
            clips[0].channel(),
            format!("media-clip-{:?}", clips[0].id()),
            format!("media-clip-{:?}", clips[1].id()),
        )
    });
    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 12.);
        show_browser(w, cx);
        w.click("browser-tab-pool", cx);
        assert!(
            w.find(second_row.clone()).bounds().top() < w.find(first_row.clone()).bounds().top()
        );
        w.click("browser-sort-location", cx);
        assert!(
            w.find(first_row.clone()).bounds().top() < w.find(second_row.clone()).bounds().top()
        );
        assert!(w.try_find("search").is_none());
        focus_browser_search(w, cx);
        w.input("둘", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(first_row.clone()).is_none()
            && w.try_find(second_row.clone())
                .is_some_and(|item| item.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        w.click("browser-add-to-track", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![first, second]));
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("import-separate").is_none());
        w.press("enter", cx);
    });
    wait_for_clips(cx, h, &view, 4).await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.clips()[2].channel(), track);
        assert_eq!(
            app.session.clips()[2].time_range().unwrap().start.seconds(),
            6.
        );
        assert_eq!(app.browser.input.read(cx).value().as_str(), "둘");
    });
}

#[gpui_kit::test]
async fn edits_and_window_close_discard_unfinished_imports(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let first = wav(dir.path(), "A.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let p = ruler_at(w, 0.5);
        drop_files(w, cx, p, vec![first.clone()]);
        w.render_frame(cx);
        assert!(w.find("import-checking").visible());
        assert!(view.read(cx).import.busy());
        // A real edit while the background task is pending invalidates the probe.
        mute_master(w, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(app.session.muted(ChannelId::Master));
        assert!(app.session.clips().is_empty());
        assert!(w.find("import-status").visible());
        w.click("undo", cx);
        let p = ruler_at(w, 0.5);
        drop_files(w, cx, p, vec![first]);
        assert!(view.read(cx).import.busy());
    });
    let mut visual = VisualTestContext::from_window(h, cx);
    assert!(visual.simulate_close());
    visual.update(|w, _| w.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!view.read(cx).import.busy());
        assert!(view.read(cx).session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn undo_last_import_reconciles_views_and_redo_reports_missing_source(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let first = wav(dir.path(), "original.wav", 48_000, 96_000);
    let (h, view, mut output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        let p = ruler_at(w, 0.);
        drop_files(w, cx, p, vec![first.clone()]);
    });
    wait_for_clips(cx, h, &view, 1).await;
    let (track, clip, media) = cx.update(|cx| {
        let clip = &view.read(cx).session.clips()[0];
        let Material::Wav(media) = clip.material() else {
            panic!("expected a WAV clip");
        };
        (clip.channel(), clip.id(), *media)
    });
    act(cx, h, |w, cx| {
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert_eq!(
            w.find(format!("header-name-{track:?}")).focused(),
            Some(true)
        );
        w.double_click(format!("timeline-clip-{clip:?}"), cx);
        assert_eq!(view.read(cx).panels.dock, Some(crate::layout::Dock::Edit));
        w.click("undo", cx);
        assert!(w.try_find(format!("header-name-{track:?}")).is_none());
        assert_eq!(w.find("timeline-ruler").focused(), Some(true));
        assert!(w.try_find("edit-material").is_none());
        w.click("mix", cx);
        assert!(w.find("mix-strip-Master").visible());
        assert!(w.try_find(format!("mix-strip-{track:?}")).is_none());
        assert!(w.find("readout-strip-master-gain").visible());
    });
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.selected, ChannelId::Master);
        assert!(app.clip_id().is_none() && !app.session.dirty());
    });
    let hidden = dir.path().join("moved.wav");
    std::fs::rename(&first, &hidden).unwrap();
    act(cx, h, |w, cx| w.click("redo", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find_all("waveform-state")
            .iter()
            .any(|b| b.label() == Some("Media unavailable"))
    })
    .await;
    cx.update(|cx| {
        let restored = &view.read(cx).session.clips()[0];
        assert_eq!(restored.id(), clip);
        assert_eq!(restored.channel(), track);
        assert_eq!(restored.time_range().unwrap().start.seconds(), 0.);
    });
    act(cx, h, |w, cx| w.click("play", cx));
    assert_eq!(render(&mut output, 1024), 0.);
    cx.wait_for(h, TIMEOUT, |_, cx| {
        view.read(cx).audio.as_ref().unwrap().status.state == PlaybackState::Fault
    })
    .await;
    cx.update(|cx| {
        let app = view.read(cx);
        let status = &app.audio.as_ref().unwrap().status;
        assert!(!app.transport.playing);
        assert_eq!(app.transport.beat, 0.);
        assert!(
            status
                .last_error
                .as_deref()
                .unwrap()
                .contains("original.wav")
        );
    });
    std::fs::rename(hidden, first).unwrap();
    act(cx, h, |w, cx| w.click("toolbar-audio-output", cx));
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-retry").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| w.click("output-retry", cx));
    assert!((render(&mut output, 1024) - 0.25 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    cx.wait_for(h, TIMEOUT, |w, cx| {
        let status = &view.read(cx).audio.as_ref().unwrap().status;
        w.try_find("output-retry").is_none()
            && status.state == PlaybackState::Playing
            && status.last_error.is_none()
    })
    .await;
    act(cx, h, |w, cx| w.press("escape", cx));
    act(cx, h, |w, cx| {
        w.click(format!("waveform-retry-{media:?}"), cx)
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
        .await;
}

#[gpui_kit::test]
async fn dirty_close_keeps_the_project_until_explicitly_confirmed(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("Untitled"));
    act(cx, h, mute_master);
    assert_eq!(visual.window_title().as_deref(), Some("Untitled · Unsaved"));
    assert!(!visual.simulate_close());
    assert!(!visual.simulate_close());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).session.dirty()));
    assert!(!visual.simulate_close());
    act(cx, h, |w, cx| {
        w.click("slider-strip-master-gain", cx);
        w.press("end", cx);
    });
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(cx.update(|cx| view.read(cx).session.dirty()));
    assert!(
        !visual.simulate_close(),
        "the revised project must be confirmed again"
    );
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    assert!(cx.update_window(h, |_, _, _| ()).is_err());
}

#[gpui_kit::test]
async fn dirty_close_does_not_commit_when_the_prompt_is_replaced_without_an_answer(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{PromptButton, PromptLevel, fallback_prompt_renderer};

    let (h, view) = open(cx).await;
    act(cx, h, mute_master);
    cx.update(|cx| cx.set_prompt_builder(fallback_prompt_renderer));
    let mut visual = VisualTestContext::from_window(h, cx);
    assert!(!visual.simulate_close());
    act(cx, h, |w, cx| {
        assert!(w.has_active_prompt());
        // Replacing a GPUI-rendered prompt releases its unanswered response sender.
        let _replacement = w.prompt(
            PromptLevel::Info,
            "Another prompt",
            None,
            &[PromptButton::new("OK")],
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).session.dirty()));
    cx.update(App::reset_prompt_builder);
    assert!(!visual.simulate_close());
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    assert!(cx.update_window(h, |_, _, _| ()).is_err());
}

async fn awaiting_playback(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    beat: f64,
) {
    cx.wait_for(h, TIMEOUT, |_, cx| {
        (view.read(cx).transport.beat - beat).abs() < 1e-8
    })
    .await;
}

#[gpui_kit::test]
async fn footer_locators_follow_the_loop_range_even_when_loop_is_off(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Locators.wav", 48_000, 96_000),
    )
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("loop-start-position").value(),
            Some("00001.01.01.00")
        );
        assert_eq!(w.find("loop-end-position").value(), Some("00002.01.01.00"));
        w.click("play", cx);
    });
    assert!(render(&mut output, 24_000) > 0.);
    awaiting_playback(cx, h, &view, 1.).await;
    act(cx, h, |w, cx| w.click("stop", cx));
    choose_view(cx, h, "Set loop start").await;
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).transport.looping);
        assert_eq!(
            w.find("loop-start-position").value(),
            Some("00001.02.01.00")
        );
        assert_eq!(w.find("loop-end-position").value(), Some("00002.01.01.00"));
    });
}

#[gpui_kit::test]
async fn audio_cursor_follows_consumed_frames_and_stop_keeps_position(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Clock.wav", 48_000, 96_000)).await;
    act(cx, h, |w, cx| w.click("play", cx));
    pump(&mut output);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).transport.beat), 0.);
    assert!(render(&mut output, 24_000) > 0.);
    awaiting_playback(cx, h, &view, 1.).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("elapsed-time").label(), Some("00:00.500"));
        assert_eq!(w.find("position").value(), Some("00001.02.01.00"));
        assert_eq!(w.find("timeline-ruler").value(), Some("00001.02.01.00"));
        w.click("stop", cx);
    });
    assert_eq!(render(&mut output, 1024), 0.);
    advance_meter(cx);
    assert_eq!(cx.update(|cx| view.read(cx).transport.beat), 1.);
    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 3.75);
        assert_eq!(view.read(cx).transport.beat, 3.75);
        w.click("play", cx);
    });
    render(&mut output, 6000);
    cx.wait_for(h, TIMEOUT, |_, cx| {
        let transport = &view.read(cx).transport;
        transport.beat == 4. && !transport.playing
    })
    .await;
    act(cx, h, |w, cx| {
        zoom_out_from_start(w, cx, &view, 16.);
        seek_ruler_beat(w, cx, &view, 16.);
        assert_eq!(view.read(cx).transport.beat, 16.);
        w.click("play", cx);
    });
    assert!(render(&mut output, 1024) > 0.);
    awaiting_playback(cx, h, &view, 1024. / 24_000.).await;
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        w.click("return", cx);
        assert_eq!(view.read(cx).transport.beat, 0.);
    });
}

#[gpui_kit::test]
async fn audio_fader_preview_escape_commit_and_history_match_the_output(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let id = import_at_start(cx, h, &view, wav(dir.path(), "Fader.wav", 48_000, 240_000)).await;
    let ChannelId::Track(channel) = id else {
        panic!("WAV has a source track")
    };
    let param = Param::Gain(id);
    let slider = format!("slider-strip-audio-{channel}-gain");
    let inspector = format!("readout-inspector-audio-{channel}-gain");
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.press("f4", cx);
        w.click("play", cx);
    });
    let unity = 0.25 * std::f32::consts::FRAC_1_SQRT_2;
    assert!((render(&mut output, 1024) - unity).abs() < 1e-6);
    let drag = |w: &mut Window, cx: &mut App| {
        let bounds = w.find(slider.clone()).bounds();
        let to = point(bounds.center().x, bounds.bottom() - px(16.));
        w.pointer_down(bounds.center(), MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        to
    };
    let release = act(cx, h, drag);
    cx.run_until_parked();
    let gain = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let gain = app.value(param).unwrap();
        assert!(gain < -6.);
        assert_eq!(app.session.value(param), Some(0.));
        assert!(
            w.find(inspector.clone())
                .label()
                .unwrap()
                .contains(&format!("{:.1}", gain.abs()))
        );
        gain
    });
    assert!((render(&mut output, 1024) - unity * 10_f32.powf(gain / 20.)).abs() < 1e-6);
    act(cx, h, |w, cx| w.press("escape", cx));
    act(cx, h, |w, cx| w.pointer_up(release, MouseButton::Left, cx));
    cx.run_until_parked();
    assert!((render(&mut output, 1024) - unity).abs() < 1e-6);
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.value(param), Some(0.));
        assert_eq!(app.session.history().past().len(), 1);
    });

    let release = act(cx, h, drag);
    cx.run_until_parked();
    act(cx, h, |w, cx| w.pointer_up(release, MouseButton::Left, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).session.history().past().len()),
        2
    );
    for (action, expected) in [(None, gain), (Some("undo"), 0.), (Some("redo"), gain)] {
        if let Some(action) = action {
            act(cx, h, |w, cx| w.click(action, cx));
        }
        assert_eq!(
            cx.update(|cx| view.read(cx).session.value(param)),
            Some(expected)
        );
        assert!((render(&mut output, 1024) - unity * 10_f32.powf(expected / 20.)).abs() < 1e-6);
    }
}

#[gpui_kit::test]
async fn audio_loop_after_bar_sixteen_survives_panel_and_theme_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(
        cx,
        h,
        &view,
        signal_wav(dir.path(), "Long.wav", 48_000, 48_000 * 42, None),
    )
    .await;
    let moved_loop = act(cx, h, |w, cx| {
        w.click_at("timeline-ruler", point(px(1.), px(8.)), cx);
        // The default zoom follows the window width; zoom out and page until bars 19–20 are visible.
        while view.read(cx).time.viewport().span < 32. {
            w.press("w", cx);
        }
        while {
            let viewport = view.read(cx).time.viewport();
            viewport.first + viewport.span < 77.
        } {
            w.press("pagedown", cx);
        }
        let viewport = view.read(cx).time.viewport();
        assert!(viewport.first <= 72.);
        let bounds = w.find("loop-marker").bounds();
        let marker = |fraction| {
            point(
                bounds.left() + bounds.size.width * fraction,
                bounds.center().y,
            )
        };
        let fraction = |beat: f64| ((beat - viewport.first) / viewport.span) as f32;
        w.drag(marker(fraction(72.)), marker(fraction(76.)), cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 72. ..76.);
        assert!(!view.read(cx).transport.looping);
        let step = view.read(cx).time.viewport().grid.beats();
        let moved = (72. + step)..76.;
        w.drag(marker(fraction(72.)), marker(fraction(moved.start)), cx);
        w.click("loop-marker", cx);
        assert_eq!(view.read(cx).audio_loop_beats(), moved);
        seek_ruler(w, cx, fraction(75.75));
        assert_eq!(view.read(cx).transport.beat, 75.75);
        w.click("loop", cx);
        w.click("play", cx);
        moved
    });
    render(&mut output, 12_000);
    awaiting_playback(cx, h, &view, moved_loop.start + 0.25).await;
    let selected = cx.update(|cx| {
        view.read(cx)
            .audio
            .as_ref()
            .unwrap()
            .status
            .selected
            .clone()
    });
    act(cx, h, |w, cx| {
        w.press("f2", cx);
        assert!(w.find("edit-value").visible());
        w.press("f5", cx);
        assert!(w.try_find("browser-tab-instruments").is_none());
        assert!(view.read(cx).transport.playing);
        w.click("browser-toggle", cx);
        w.press("f3", cx);
        assert!(w.find("mixer-bank").visible());
    });
    choose_view(cx, h, "Light theme").await;
    assert!(!cx.update(|cx| crate::theme::dark(cx)));
    render(&mut output, 6000);
    awaiting_playback(cx, h, &view, moved_loop.start + 0.5).await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.transport.playing && app.transport.looping);
        assert_eq!(app.audio_loop_beats(), moved_loop);
        assert_eq!(app.audio.as_ref().unwrap().status.selected, selected);
    });
    act(cx, h, |w, cx| {
        w.press("space", cx);
        assert!(!view.read(cx).transport.playing);
        assert!(view.read(cx).transport.looping);
        assert_eq!(view.read(cx).audio_loop_beats(), moved_loop);
        assert_eq!(
            view.read(cx).audio.as_ref().unwrap().status.selected,
            selected
        );
    });
}

#[gpui_kit::test]
async fn panic_beats_ime_and_requires_resume_then_play(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Safety.wav", 48_000, 96_000)).await;
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click("play", cx);
    });
    assert!(render(&mut output, 4096) > 0.);
    act(cx, h, |w, cx| {
        w.click("readout-strip-master-gain", cx);
        w.input("-12", cx);
        w.press("ctrl-shift-.", cx);
        assert_eq!(w.find("adjustment-input").value(), Some("-12"));
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert_eq!(
            view.read(cx).session.value(Param::Gain(ChannelId::Master)),
            Some(0.)
        );
        w.press("escape", cx);
        w.click("resume-output", cx);
    });
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 4096) > 0.);
    act(cx, h, |w, cx| {
        w.click("readout-strip-master-gain", cx);
        let input = view.read(cx).adjustments.numeric_input();
        let bounds = w.find("adjustment-input").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        w.press("r", cx);
        assert!(!view.read(cx).recording_modal());
        assert!(!view.read(cx).recording_busy());
        // Headless character input can commit the preedit. Restore it so
        // Panic is exercised with an active composition.
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert!(input.read(cx).is_composing());
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
    });
    // No pump: the already-prepared callback must be silent immediately.
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("adjustment-input").visible());
        w.press("escape", cx);
        assert!(w.try_find("adjustment-input").is_none());
        assert_eq!(w.find("play").disabled(), Some(true));
        w.click("resume-output", cx);
    });
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);
}

#[gpui_kit::test]
async fn closing_the_audio_window_releases_its_engine_and_panic_works_from_demo(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Source.wav", 48_000, 96_000)).await;
    assert!(
        cx.update(|cx| crate::open_app(crate::arrange_options(cx), SessionMode::Audio, cx))
            .await
            .is_err()
    );
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);

    choose_view(cx, h, "Open demo").await;
    cx.wait_for(h, TIMEOUT, |_, cx| cx.windows().len() == 2)
        .await;
    let demo = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .find(|w| w.window_id() != h.window_id())
            .unwrap()
    });
    act(cx, demo, |w, cx| {
        assert!(w.try_find("panic").is_none());
        let pos = ruler_at(w, 0.25);
        drop_files(
            w,
            cx,
            pos,
            vec![wav(dir.path(), "Ignored.wav", 48_000, 48_000)],
        );
        assert!(w.try_find("import-checking").is_none());
        w.press("ctrl->", cx);
    });
    cx.run_until_parked();
    act(cx, demo, |w, _| {
        assert!(w.try_find("import-status").is_none());
        assert!(w.try_find("confirm-import").is_none());
    });
    assert_eq!(cx.update(|cx| view.read(cx).session.clips().len()), 1);
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));
    assert!(cx.update(|cx| view.read(cx).audio.as_ref().unwrap().status.panic_latched));

    act(cx, h, |w, cx| w.click("resume-output", cx));
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);
    let mut visual = VisualTestContext::from_window(h, cx);
    assert!(!visual.simulate_close());
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));
    let (replacement, _) = AudioEngine::with_manual_output(48_000).unwrap();
    open_mode(
        cx,
        1280.,
        800.,
        SessionMode::ManualAudio(Box::new(replacement)),
    )
    .await;
}

#[gpui_kit::test]
async fn audio_mix_displays_measured_peaks_and_keyboard_resets_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let path = signal_wav(dir.path(), "Loud.wav", 48_000, 144_000, Some(24_576));
    let id = import_at_start(cx, h, &view, path).await;
    let ChannelId::Track(number) = id else {
        panic!("WAV has a source track")
    };
    act(cx, h, |w, cx| {
        w.press("f3", cx);
        assert!(
            w.find("mix-peak-Master")
                .label()
                .unwrap()
                .contains("unconnected")
        );
        assert!(w.try_find("mix-inserts-Master").is_none());
        assert!(w.try_find("mix-sends-Master").is_none());
        for slider in [
            format!("slider-strip-audio-{number}-gain"),
            "slider-strip-master-gain".to_owned(),
        ] {
            w.click(slider, cx);
            w.press("end", cx);
        }
        w.click("play", cx);
    });
    assert_eq!(render(&mut output, 4096), 1.);
    advance_meter(cx);
    let master = act(cx, h, |w, cx| {
        let clip = w.find("mix-clip-latch-Master");
        assert!(clip.bounds().size.width >= px(24.));
        assert!(clip.label().unwrap().ends_with("(clipped)"));
        assert!(
            w.find("mix-peak-Master")
                .label()
                .unwrap()
                .contains("6.5 dBFS")
        );
        let mut samples = [0.; 4096];
        output.render(&mut samples, 2);
        assert_eq!(samples[0], 1.);
        w.click("mix-clip-latch-Master", cx);
        assert!(
            w.find("mix-clip-latch-Master")
                .label()
                .unwrap()
                .ends_with("(not clipped)")
        );
        w.find("mix-strip-Master").bounds().right()
    });
    advance_meter(cx);
    assert!(!cx.update(|cx| {
        view.read(cx)
            .audio
            .as_ref()
            .unwrap()
            .meter(ChannelId::Master)
            .clipped
    }));
    render(&mut output, 4096);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(
            w.find("mix-clip-latch-Master")
                .label()
                .unwrap()
                .ends_with("(clipped)")
        );
        w.press("enter", cx);
        assert!(
            w.find("mix-clip-latch-Master")
                .label()
                .unwrap()
                .ends_with("(not clipped)")
        );
        assert_eq!(master, w.find("mix-strip-Master").bounds().right());
        w.click("stop", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    assert!(cx.update(|cx| {
        view.read(cx)
            .audio
            .as_ref()
            .unwrap()
            .meter(ChannelId::Master)
            .number_db()
            .is_infinite()
    }));
}

#[gpui_kit::test]
async fn output_panel_applies_only_after_confirmation_and_does_not_resume_playback(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Device.wav", 48_000, 96_000)).await;
    act(cx, h, |w, cx| w.click("play", cx));
    render(&mut output, 12_000);
    awaiting_playback(cx, h, &view, 0.5).await;
    cx.update(|cx| crate::theme::change(false, None, cx));

    for apply in [false, true] {
        act(cx, h, |w, cx| w.click("toolbar-audio-output", cx));
        pump(&mut output);
        cx.wait_for(h, TIMEOUT, |w, _| {
            w.find("output-buffer").disabled().is_none()
        })
        .await;
        act(cx, h, |w, cx| w.click("output-buffer", cx));
        cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
            .await;
        act(cx, h, |w, cx| w.press("escape", cx));
        cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
            .await;
        act(cx, h, |w, cx| {
            assert!(w.find("output-buffer").visible());
            w.click("output-buffer", cx);
        });
        cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
            .await;
        act(cx, h, |w, cx| {
            let mut menu = w.within("popup-menu");
            let item = menu.find_by_label("128 frames");
            menu.click(item.path().last().unwrap().clone(), cx);
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            assert!(
                w.find("output-buffer")
                    .label()
                    .unwrap()
                    .ends_with("128 frames")
            );
            assert!(view.read(cx).transport.playing);
            w.click(
                if apply {
                    "settings-confirm"
                } else {
                    "settings-cancel"
                },
                cx,
            );
        });
        pump(&mut output);
        cx.wait_for(h, TIMEOUT, |w, _| w.try_find("output-buffer").is_none())
            .await;
        act(cx, h, |w, cx| {
            let app = view.read(cx);
            let choice = app
                .audio
                .as_ref()
                .unwrap()
                .status
                .selected
                .as_ref()
                .unwrap();
            assert_eq!(
                choice.buffer,
                if apply {
                    BufferChoice::Fixed(128)
                } else {
                    BufferChoice::Default
                }
            );
            assert_eq!(app.transport.playing, !apply);
            assert_eq!(app.transport.beat, 0.5);
            assert_eq!(w.find("toolbar-audio-output").focused(), Some(true));
            assert!(!crate::theme::dark(cx));
        });
    }
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);

    act(cx, h, |w, cx| {
        w.press("ctrl->", cx);
        w.click("toolbar-audio-output", cx);
    });
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-buffer").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| w.click("output-buffer", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label("64 frames");
        menu.click(item.path().last().unwrap().clone(), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        for (id, label) in [
            ("settings-audio-device", "Audio device"),
            ("settings-audio-processing", "Processing"),
        ] {
            assert_eq!(w.find(id).label(), Some(label));
            let caption = w.within(id).find("caption");
            assert_eq!(caption.value(), Some(label));
            assert!(caption.visible());
        }
        tab_to(w, cx, "settings-audio-device");
        w.press("right", cx);
        w.press("space", cx);
        assert!(w.find("output-process-block").visible());
        assert!(w.try_find("output-buffer").is_none());
        w.click("settings-general", cx);
        assert!(w.find("settings-language").visible());
        w.click("settings-audio", cx);
        w.click("settings-audio-device", cx);
        assert!(w.try_find("output-process-block").is_none());
        assert!(
            w.find("output-buffer")
                .label()
                .unwrap()
                .ends_with("64 frames")
        );
        w.click("settings-apply", cx);
        assert_eq!(w.find("settings-confirm").disabled(), Some(true));
        assert_eq!(w.find("settings-cancel").disabled(), Some(true));
        w.press("enter", cx);
        assert!(w.find("settings-confirm").visible());
    });
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("settings-cancel").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.find("output-buffer").visible());
        w.click("settings-confirm", cx);
        assert!(w.try_find("settings-dialog").is_none());
        let app = view.read(cx);
        let audio = app.audio.as_ref().unwrap();
        assert_eq!(
            audio.status.selected.as_ref().unwrap().buffer,
            BufferChoice::Fixed(64)
        );
        assert!(audio.status.panic_latched && !app.transport.playing);
        assert!(w.find("resume-output").visible());
    });
    assert_eq!(render(&mut output, 1024), 0.);
}

#[gpui_kit::test]
async fn korean_arrange_keeps_track_and_ruler_edges_aligned_across_docks(cx: &mut TestAppContext) {
    use gpui_kit::component::Theme;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"version":2,"language":"ko","theme":"dark","light":"light","dark":"dark"}"#,
    )
    .unwrap();
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            Some(path),
            Some("ko"),
        ))
    });
    let (h, view, _) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let (track, revision) = act(cx, h, |w, cx| {
        assert_eq!(w.find("project-title").label(), Some("제목 없음"));
        assert!(w.find("browser-home-instruments").visible());
        for _ in 0..3 {
            w.click("add-audio-track", cx);
        }
        let app = view.read(cx);
        let third = app
            .session
            .channels()
            .iter()
            .filter(|c| c.id().is_source())
            .nth(2)
            .unwrap()
            .id();
        assert_eq!(app.selected, third);
        (third, app.session.revision())
    });
    act(cx, h, |w, cx| {
        w.click("track-height", cx);
        super::responsive::select_menu_item(w, cx, "극소");
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        assert!(w.find(format!("inspector-channel-{track:?}")).visible());
        w.press("f3", cx);
        assert!(w.find("mixer-bank").visible());
        w.press("f2", cx);
        assert!(w.find("edit-track-select").visible());
        assert!(w.try_find("audio-edit-zoom").is_none());
        w.press("f2", cx);
    });
    for (scale, rem, dark) in [
        (1., 16., true),
        (2., 18., false),
        (2., 16., true),
        (1., 18., false),
    ] {
        cx.simulate_window_scale_factor_change(h, scale);
        cx.update(|cx| {
            crate::theme::change(dark, None, cx);
            Theme::update(cx, |theme| theme.font_size = px(rem));
        });
        for (width, height) in [(640., 480.), (1280., 800.), (1628., 1044.)] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            act(cx, h, |w, cx| {
                let app = view.read(cx);
                assert_eq!(app.selected, track);
                assert_eq!(app.session.revision(), revision);
                let ruler = w.find("timeline-ruler").bounds();
                let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
                let header = w.find(format!("timeline-header-{track:?}")).bounds();
                assert_eq!(ruler.left(), lane.left());
                assert_eq!(ruler.right(), lane.right());
                assert_eq!(header.right(), lane.left());
                let options = w.find("arrange-track-options").bounds();
                let list = w.find("arrange-track-list").bounds();
                let add = w.find("add-audio-track").bounds();
                assert!(options.right() <= list.left() && list.right() <= add.left());
                assert!(add.right() <= ruler.left());
                assert!(w.try_find("panic").is_none());
                assert!(w.try_find("resume-output").is_none());
                for id in ["view", "project-menu", "import-wav"] {
                    let command = w.find(id);
                    assert!(
                        command.visible() && command.bounds().right() <= px(width),
                        "{id}"
                    );
                }
                if app.layout(w).inline_snap() {
                    assert!(w.find("arrange-follow").visible());
                }
            });
        }
    }
}

#[gpui_kit::test]
async fn audio_transport_output_and_import_remain_reachable_at_supported_sizes(
    cx: &mut TestAppContext,
) {
    use foil_ai::provider::{AuthMethod, ConnectionProfile, ProviderId};

    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let mut connection =
        ConnectionProfile::new(ProviderId::Ollama, "Local".into(), AuthMethod::Local);
    connection.model = Some("fixture-model".into());
    std::fs::write(
        &settings,
        serde_json::json!({
            "version": 2, "language": "en", "theme": "dark", "light": "light", "dark": "dark",
            "connections": { "profiles": [&connection], "selected": connection.id },
        })
        .to_string(),
    )
    .unwrap();
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            Some(settings),
            Some("en"),
        ))
    });
    let (h, view) = open(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        wav(
            dir.path(),
            "tone440_44k_mono extra long name.wav",
            44_100,
            44_100,
        ),
    )
    .await;
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        w.press("f3", cx);
    });
    choose_view(cx, h, "Arrange").await;
    for dark in [true, false] {
        cx.update(|cx| crate::theme::change(dark, None, cx));
        for &(width, height) in SUPPORTED_SIZES.iter().chain(SUPPORTED_SIZES.iter().rev()) {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            act(cx, h, |w, cx| {
                assert_eq!(crate::theme::dark(cx), dark);
                assert!(w.find(format!("header-name-{track:?}")).visible());
                seek_ruler(w, cx, 1. / 32.);
                assert!(view.read(cx).transport.beat > 0.);
                w.click("return", cx);
                assert_eq!(view.read(cx).transport.beat, 0.);
                w.click("loop", cx);
                assert!(view.read(cx).transport.looping);
                w.click("play", cx);
                assert!(view.read(cx).transport.playing);
                w.click("stop", cx);
                assert!(!view.read(cx).transport.playing);
                w.click("loop", cx);
                assert!(!view.read(cx).transport.looping);
                w.click("play", cx);
                w.press("ctrl-shift-.", cx);
                assert!(w.try_find("panic").is_none());
                assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
                assert!(!view.read(cx).transport.playing);
                for id in [
                    "import-wav",
                    "position",
                    "return",
                    "stop",
                    "play",
                    "record",
                    "loop",
                    "tempo",
                    "resume-output",
                ] {
                    let button = w.find(id);
                    assert!(button.visible(), "{id} at {width}×{height}");
                    assert!(
                        button.bounds().right() <= px(width),
                        "{id} clipped at {width}"
                    );
                }
                assert_eq!(w.find("play").disabled(), Some(true));
                assert_eq!(w.find("loop").disabled(), None);
                let transport = w.find("position").bounds();
                for id in [
                    "footer-audio-output",
                    "output-summary",
                    "click",
                    "browser-toggle",
                ] {
                    if let Some(control) = w.try_find(id) {
                        assert!(
                            control.visible() && control.bounds().right() <= px(width),
                            "{id} at {width}×{height}: {:?}",
                            control.bounds()
                        );
                        assert!(control.bounds().top() >= transport.top(), "{id}");
                    }
                }
                assert_eq!(w.find("tempo").label(), Some("Edit tempo · 120 BPM"));
                assert!(w.try_find("tools").is_none());
                assert_eq!(
                    w.try_find("inspector-heading").is_some(),
                    view.read(cx).layout(w).show_inspector
                );
                assert!(
                    w.try_find_by_label(crate::messages::VISUAL.text(cx))
                        .is_none()
                );
                assert!(
                    w.try_find_by_label(crate::messages::CAPTURE.text(cx))
                        .is_none()
                );
                if width == 1280. {
                    let header = w.find("inspector-heading");
                    let name = w.find(format!("inspector-channel-{track:?}"));
                    assert!(header.visible() && name.visible());
                    assert_eq!(name.label(), Some("tone440_44k_mono extra long name"));
                    // Studio Pro shows the track identity row below the Inspector header.
                    assert!(name.bounds().top() >= header.bounds().bottom());
                    assert!(name.bounds().right() < w.find("timeline").bounds().left());
                }
                if view.read(cx).layout(w).show_dock {
                    for id in [track, ChannelId::Master] {
                        assert!(w.find(format!("mix-strip-{id:?}")).visible());
                        assert!(w.try_find(format!("mix-inserts-{id:?}")).is_none());
                        assert!(w.try_find(format!("mix-sends-{id:?}")).is_none());
                        assert!(
                            w.find(format!("mix-peak-{id:?}"))
                                .label()
                                .unwrap()
                                .contains("output unconnected")
                        );
                    }
                }
                assert!(w.elements().iter().all(|element| {
                    element.path().iter().all(|id| {
                        let id = id.to_string();
                        !id.starts_with("timeline-review-")
                            && !id.starts_with("header-review-")
                            && !id.starts_with("inspector-eq-")
                    })
                }));
                w.click("resume-output", cx);
                assert!(!view.read(cx).transport.playing);
                assert!(w.try_find("resume-output").is_none());
                w.click("import-wav", cx);
            });
            assert!(cx.did_prompt_for_paths());
            cx.simulate_path_prompt_response(|_| None);
            cx.run_until_parked();
            act(cx, h, |w, cx| {
                w.click("record", cx);
                let app = view.read(cx);
                assert!(
                    app.recording_modal(),
                    "Record at {width}×{height}: {:?}",
                    app.error.as_ref().map(|error| error.render(cx))
                );
            });
            cx.wait_for(h, TIMEOUT, |w, _| {
                w.try_find("input-device")
                    .is_some_and(|device| device.visible())
            })
            .await;
            act(cx, h, |w, _| {
                assert!(
                    w.find("apply-recording-setup").visible(),
                    "Apply clipped at {width}×{height}"
                );
                assert!(w.find("recording-cancel").visible());
            });
            if width == 640. {
                for _ in 0..18 {
                    if act(cx, h, |w, _| {
                        w.try_find("recording-click")
                            .is_some_and(|click| click.focused() == Some(true))
                    }) {
                        break;
                    }
                    act(cx, h, |w, cx| w.press("tab", cx));
                    cx.run_until_parked();
                }
                act(cx, h, |w, _| {
                    let click = w.find("recording-click");
                    assert_eq!(click.focused(), Some(true));
                    assert!(
                        click.visible(),
                        "Tab did not scroll the focused field into view"
                    );
                });
            }
            act(cx, h, |w, cx| w.press("escape", cx));
            cx.wait_for(h, TIMEOUT, |w, _| w.try_find("input-device").is_none())
                .await;
            if width >= 1120. {
                act(cx, h, |w, cx| w.click("toolbar-audio-output", cx));
            } else {
                choose_view(cx, h, "Audio output…").await;
            }
            act(cx, h, |w, cx| {
                assert!(w.find("output-device").visible());
                assert!(w.find("settings-cancel").visible());
                w.press("escape", cx);
                assert!(w.try_find("output-device").is_none());
            });

            act(cx, h, |w, cx| {
                w.click("view", cx);
                let mut menu = w.within("popup-menu");
                let item = menu.find_by_label("Assistant");
                if item.visible() {
                    menu.click(item.path().last().unwrap().clone(), cx);
                } else {
                    for _ in 0..menu.find_all_by_role(gpui_kit::Role::MenuItem).len() {
                        if menu.find_by_label("Assistant").selected() == Some(true) {
                            break;
                        }
                        menu.press("down", cx);
                    }
                    assert_eq!(menu.find_by_label("Assistant").selected(), Some(true));
                    menu.press("enter", cx);
                }
            });
            cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
                .await;
            act(cx, h, |w, cx| {
                let visible = |w: &Window, id: &str| {
                    let control = w.find(id.to_owned());
                    assert!(control.visible(), "{id} at {width}×{height}");
                    assert!(
                        control.bounds().right() <= px(width),
                        "{id} clipped at {width}"
                    );
                };
                assert!(
                    w.find_by_label("Your request").visible(),
                    "Draft at {width}×{height}"
                );
                visible(w, "assistant-confirm-scope");
                let reveal = |w: &mut Window, cx: &mut App, id: &'static str| {
                    let viewport = w.find("assistant-scroll").bounds();
                    let target = w.find(id).bounds().center();
                    if target.y <= viewport.top() || target.y >= viewport.bottom() {
                        w.scroll(
                            "assistant-scroll",
                            ScrollDelta::Pixels(point(px(0.), viewport.center().y - target.y)),
                            cx,
                        );
                    }
                    visible(w, id);
                };
                reveal(w, cx, "assistant-use-selection");
                w.click("assistant-use-selection", cx);
                reveal(w, cx, "assistant-range-start");
                reveal(w, cx, "assistant-range-end");
                let draft = w.find_by_label("Your request").bounds().center();
                w.pointer_down(draft, MouseButton::Left, cx);
                w.pointer_up(draft, MouseButton::Left, cx);
                assert_eq!(w.find_by_label("Your request").focused(), Some(true));
                if w.find_by_label("Your request").value() == Some("") {
                    w.input("Describe the selected clip", cx);
                }
                assert_eq!(
                    w.find_by_label("Your request").value(),
                    Some("Describe the selected clip"),
                );
                w.click("assistant-confirm-scope", cx);
                visible(w, "assistant-send");
                assert_eq!(w.find("assistant-send").disabled(), None);
                assert!(view.read(cx).session.review(0.).is_none());
                w.click("assistant-edit-request", cx);
                w.click("close-side", cx);
            });
        }
    }
}

#[gpui_kit::test]
async fn scrolled_and_resized_drop_preserves_lane_and_bar_coordinates(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = wav(dir.path(), "Stem.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let p = ruler_at(w, 0.);
        drop_files(w, cx, p, vec![source.clone(); 18]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.click("confirm-import", cx));
    wait_for_clips(cx, h, &view, 18).await;
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        let pinned = w.find("mix-strip-Master").bounds();
        let first = w.find("mix-next").bounds();
        w.click("mix-next", cx);
        assert_eq!(pinned, w.find("mix-strip-Master").bounds());
        assert_eq!(first, w.find("mix-next").bounds());
        w.click("mix-previous", cx);
    });
    let target_row = 12;
    let (first, target, last) = cx.update(|cx| {
        let clips = view.read(cx).session.clips();
        (
            clips[0].channel(),
            clips[target_row].channel(),
            clips[17].channel(),
        )
    });
    act(cx, h, |w, cx| {
        w.click(format!("header-name-{first:?}"), cx);
        assert_eq!(
            w.find(format!("header-name-{first:?}")).focused(),
            Some(true)
        );
        w.press("end", cx);
        assert_eq!(view.read(cx).selected, last);
        assert!(view.read(cx).lanes.offset().y < px(-500.));
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert_eq!(
            w.find(format!("header-name-{last:?}")).focused(),
            Some(true)
        );
        w.press("home", cx);
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert_eq!(
            w.find(format!("header-name-{first:?}")).focused(),
            Some(true)
        );
        let scroll = w.find("timeline-scroll").bounds();
        let lane = w.find(format!("timeline-lane-{first:?}")).bounds();
        let distance = lane.center().y + lane.size.height * target_row as f32 - scroll.center().y;
        w.scroll(
            "timeline-scroll",
            ScrollDelta::Pixels(point(px(0.), -distance)),
            cx,
        );
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert!(w.find(format!("timeline-lane-{target:?}")).visible());
        assert!(w.try_find(format!("timeline-lane-{first:?}")).is_none());
        w.press("space", cx);
        assert!(view.read(cx).transport.playing);
        w.press("space", cx);
        assert!(!view.read(cx).transport.playing);
    });
    cx.simulate_window_resize(h, size(px(1320.), px(800.)));
    act(cx, h, |w, cx| {
        zoom_out_from_start(w, cx, &view, 16.);
        let height = w
            .find(format!("timeline-lane-{target:?}"))
            .bounds()
            .size
            .height;
        w.scroll(
            "timeline-scroll",
            ScrollDelta::Pixels(point(px(0.), -height)),
            cx,
        );
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        let lane = w.find(format!("timeline-lane-{target:?}")).bounds();
        let p = point(
            ruler_at(w, beat_fraction(&view, cx, 16.)).x,
            lane.center().y,
        );
        drop_files(w, cx, p, vec![source]);
    });
    wait_for_clips(cx, h, &view, 19).await;
    cx.update(|cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[18];
        assert_eq!(clip.channel(), target);
        assert_eq!(clip.time_range().unwrap().start.seconds(), 8.);
    });
}

#[gpui_kit::test]
async fn cancel_wav_check_and_keep_the_new_requests_original_cursor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let stale = wav(dir.path(), "Cancelled.wav", 48_000, 48_000);
    let current = wav(dir.path(), "Current.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| zoom_out_from_start(w, cx, &view, 24.));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![stale]);
        w.render_frame(cx);
        assert!(w.find("import-checking").visible());
    });
    // Finish the disk probe without delivering its result to the foreground yet.
    assert!(cx.executor().dispatcher().as_test().unwrap().tick(true));
    act(cx, h, |w, cx| {
        w.click("cancel-import-check", cx);
        assert!(w.try_find("import-checking").is_none());
        seek_ruler_beat(w, cx, &view, 16.);
        let cursor = ruler_at(w, beat_fraction(&view, cx, 16.));
        drop_files(w, cx, cursor, vec![current]);
        w.render_frame(cx);
        assert!(w.find("import-checking").visible());
        seek_ruler_beat(w, cx, &view, 24.);
        assert_eq!(view.read(cx).transport.beat, 24.);
    });
    wait_for_clips(cx, h, &view, 1).await;
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.clips().len(), 1);
        let clip = &app.session.clips()[0];
        assert_eq!(clip.name(), "Current");
        assert_eq!(clip.time_range().unwrap().start.seconds(), 8.);
    });
}

#[gpui_kit::test]
async fn placement_cancel_and_panic_obey_the_focused_dialog(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "Placement.wav", 48_000, 48_000);
    let (h, view, mut output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![path; 2])
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        w.press("ctrl-.", cx);
        w.press("ctrl-shift->", cx);
        w.press("ctrl-alt->", cx);
        assert!(!view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        w.press("ctrl->", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert!(w.find("confirm-import").visible());
        tab_to(w, cx, "cancel-import");
        w.press("enter", cx);
        assert!(w.try_find("confirm-import").is_none());
        assert!(view.read(cx).session.clips().is_empty());
        w.click("resume-output", cx);
        w.click("toolbar-audio-output", cx);
    });
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-refresh").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("ctrl->", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        tab_to(w, cx, "output-device");
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        tab_to(w, cx, "output-refresh");
        w.press("enter", cx);
        assert_eq!(w.find("settings-confirm").disabled(), Some(true));
        assert_eq!(w.find("output-refresh").disabled(), Some(true));
        assert_eq!(w.find("settings-cancel").disabled(), None);
    });
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-refresh").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        tab_to(w, cx, "settings-cancel");
        w.press("enter", cx);
        assert!(w.try_find("output-device").is_none());
    });
}

#[gpui_kit::test]
async fn undo_focused_unselected_import_and_resume_keep_history_shortcuts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let first = import_at_start(cx, h, &view, wav(dir.path(), "First.wav", 48_000, 48_000)).await;
    act(cx, h, |w, cx| {
        let pos = w.find(format!("header-name-{first:?}")).bounds().center();
        drop_files(
            w,
            cx,
            pos,
            vec![wav(dir.path(), "Second.wav", 48_000, 48_000)],
        );
    });
    wait_for_clips(cx, h, &view, 2).await;
    let second = cx.update(|cx| view.read(cx).selected);
    act(cx, h, |w, cx| {
        w.click(format!("header-name-{first:?}"), cx);
        tab_to(w, cx, &format!("header-name-{second:?}"));
        assert_eq!(view.read(cx).selected, first);
        w.press(UNDO, cx);
        assert!(w.try_find(format!("header-name-{second:?}")).is_none());
        w.press(REDO, cx);
        assert!(w.find(format!("header-name-{second:?}")).visible());
        w.press("ctrl->", cx);
        w.press(UNDO, cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert_eq!(view.read(cx).session.clips().len(), 1);
        w.click("resume-output", cx);
        w.press(UNDO, cx);
        assert!(view.read(cx).session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn import_reveals_the_clip_beyond_the_current_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "First.wav", 48_000, 48_000)).await;
    let target = act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        let viewport = view.read(cx).time.viewport();
        let step = viewport.grid.beats();
        let target = (((viewport.first + viewport.span) / step).ceil() + 1.) * step;
        w.press("pagedown", cx);
        seek_ruler_beat(w, cx, &view, target);
        assert_eq!(view.read(cx).transport.beat, target);
        w.press("pageup", cx);
        let viewport = view.read(cx).time.viewport();
        assert!(target > viewport.first + viewport.span);
        w.click("import-wav", cx);
        target
    });
    cx.simulate_path_prompt_response(|_| {
        Some(vec![wav(dir.path(), "After screen.wav", 48_000, 48_000)])
    });
    wait_for_clips(cx, h, &view, 2).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[1];
        assert_eq!(app.clip_id(), Some(clip.id()));
        assert_eq!(app.transport.beat, target);
        assert!(w.find(format!("timeline-clip-{:?}", clip.id())).visible());
    });
}

#[gpui_kit::test]
async fn too_many_tracks_reports_the_required_and_allowed_count_without_an_edit(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "Stem.wav", 48_000, 128);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![path; 129])
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    act(cx, h, |w, cx| {
        let status = w.find("import-status");
        let message = status.label().unwrap();
        assert!(
            message.contains("129") && message.contains("128"),
            "{message}"
        );
        assert!(view.read(cx).session.clips().is_empty());
        assert!(view.read(cx).session.history().past().is_empty());
    });
}

#[gpui_kit::test]
async fn loop_keys_and_structure_preserve_or_restore_the_range(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let path = wav(dir.path(), "Loop base.wav", 48_000, 96_000);
    import_at_start(cx, h, &view, path.clone()).await;
    act(cx, h, |w, cx| {
        zoom_out_from_start(w, cx, &view, 16.);
        seek_ruler_beat(w, cx, &view, 1.);
        w.press("[", cx);
        seek_ruler_beat(w, cx, &view, 3.);
        w.press("]", cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 1. ..3.);
        w.click("loop", cx);
        let at = ruler_at(w, beat_fraction(&view, cx, 16.));
        drop_files(w, cx, at, vec![path]);
    });
    wait_for_clips(cx, h, &view, 2).await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).audio_loop_beats(), 1. ..3.);
        assert!(view.read(cx).transport.looping);
        seek_ruler(w, cx, 0.);
        w.press(WHOLE_LOOP, cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 0. ..20.);
        seek_ruler_beat(w, cx, &view, 16.);
        w.press("[", cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 16. ..20.);
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 0. ..4.);
        assert!(view.read(cx).transport.looping);
    });
}

#[gpui_kit::test]
async fn loop_menu_sets_edges_without_seeking_and_rejects_a_short_range(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Loop.wav", 48_000, 96_000)).await;
    act(cx, h, |w, cx| seek_ruler_beat(w, cx, &view, 1.25));
    choose_view(cx, h, "Set loop start").await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).audio_loop_beats(), 1.25..4.);
        assert_eq!(view.read(cx).transport.beat, 1.25);
        seek_ruler_beat(w, cx, &view, 2.);
    });
    choose_view(cx, h, "Set loop end").await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).audio_loop_beats(), 1.25..4.);
        assert_eq!(
            w.find("arrange-status").label(),
            Some(crate::messages::transport::LOOP_MINIMUM.text(cx))
        );
        seek_ruler_beat(w, cx, &view, 2.25);
    });
    choose_view(cx, h, "Set loop end").await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.audio_loop_beats(), 1.25..2.25);
        assert_eq!(app.transport.beat, 2.25);
        assert!(!app.transport.looping && !app.transport.playing);
        assert!(w.try_find("arrange-status").is_none());
        seek_ruler_beat(w, cx, &view, 2.);
        w.click("loop", cx);
        w.click("play", cx);
    });
    assert!(render(&mut output, 12_000) > 0.);
    awaiting_playback(cx, h, &view, 1.5).await;
}

#[gpui_kit::test]
async fn whole_loop_repeats_a_song_shorter_than_one_beat(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Short.wav", 48_000, 4_800)).await;
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.25 / 32.);
        w.press("]", cx);
        assert_eq!(view.read(cx).audio_loop_beats(), 0. ..0.2);
        w.press(WHOLE_LOOP, cx);
        w.click("loop", cx);
        w.click("play", cx);
    });
    assert!(render(&mut output, 10_800) > 0.);
    awaiting_playback(cx, h, &view, 0.05).await;
}

#[gpui_kit::test]
async fn paging_past_a_focused_clip_keeps_shortcuts_and_manual_pan_suspends_follow(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let source = import_at_start(cx, h, &view, wav(dir.path(), "Short.wav", 48_000, 48_000)).await;
    let clip = cx.update(|cx| format!("timeline-clip-{:?}", view.read(cx).clip_id().unwrap()));
    act(cx, h, |w, cx| {
        let pos = w.find(format!("header-name-{source:?}")).bounds().center();
        drop_files(
            w,
            cx,
            pos,
            vec![signal_wav(
                dir.path(),
                "Long.wav",
                48_000,
                48_000 * 22,
                None,
            )],
        );
    });
    wait_for_clips(cx, h, &view, 2).await;
    choose_view(cx, h, "Overview").await;
    let (start, first_page, next_page) = act(cx, h, |w, cx| {
        let viewport = view.read(cx).time.viewport();
        let step = viewport.grid.beats();
        let right = viewport.first + viewport.span;
        let start = ((right / step).ceil() - 1.) * step;
        let bars = |first: f64, end: f64| {
            format!(
                "{}–{}",
                (first / 4.).floor() as u32 + 1,
                (end / 4.).ceil() as u32
            )
        };
        seek_ruler_beat(w, cx, &view, start);
        w.click(clip.clone(), cx);
        assert_eq!(w.find(clip.clone()).focused(), Some(true));
        assert_eq!(view.read(cx).transport.beat, start);
        w.press("space", cx);
        assert!(view.read(cx).transport.playing);
        (
            start,
            bars(viewport.first, right),
            bars(right, right + viewport.span),
        )
    });
    render(&mut output, 12_000);
    advance_meter(cx);
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(
            app.transport.beat,
            start + 0.5,
            "{:?}",
            app.audio.as_ref().unwrap().status
        );
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find(clip.clone()).is_none());
        assert_eq!(
            w.find("timeline-overview").value(),
            Some(next_page.as_str())
        );
        w.press("f3", cx);
        assert!(w.find("mixer-bank").visible());
        assert!(w.find("timeline-ruler").visible());
        tab_to(w, cx, "timeline-ruler");
        w.press("pageup", cx);
        assert!(w.find(clip.clone()).visible());
    });
    render(&mut output, 6_000);
    awaiting_playback(cx, h, &view, start + 0.75).await;
    act(cx, h, |w, cx| {
        assert!(w.find(clip.clone()).visible());
        assert_eq!(
            w.find("timeline-overview").value(),
            Some(first_page.as_str())
        );
        let state = |cx: &App| {
            let app = view.read(cx);
            (
                app.transport.beat,
                app.loop_region(),
                app.session.history().past().len(),
            )
        };
        let before = state(cx);
        assert!(!view.read(cx).follow_active());
        w.click("arrange-follow", cx);
        assert!(view.read(cx).follow_active());
        assert_eq!(
            w.find("timeline-overview").value(),
            Some(next_page.as_str())
        );
        w.click("arrange-follow", cx);
        assert!(!view.read(cx).follow_active());
        assert_eq!(state(cx), before);
        w.click("stop", cx);
        assert!(!view.read(cx).transport.playing);
        assert!(!view.read(cx).follow_active());
        w.click("play", cx);
        assert!(!view.read(cx).follow_active());
        w.click("stop", cx);
        w.click("arrange-follow", cx);
        assert!(view.read(cx).follow_active());
        assert_eq!(state(cx), before);
        tab_to(w, cx, "timeline-ruler");
        w.press("pageup", cx);
    });
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.press("space", cx));
    render(&mut output, 6_000);
    awaiting_playback(cx, h, &view, start + 1.).await;
    act(cx, h, |w, _| {
        assert!(w.try_find(clip).is_none());
        assert_eq!(
            w.find("timeline-overview").value(),
            Some(next_page.as_str())
        );
    });
}

#[gpui_kit::test]
async fn seeking_a_sparse_long_wav_shows_hours_without_consuming_frames(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = signal_wav(dir.path(), "Long.wav", 8_000, 8_000 * 3604, None);
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, path).await;
    choose_view(cx, h, "Overview").await;
    act(cx, h, |w, cx| {
        // The overview pans by full-song coordinates. The ruler still owns seeking.
        let overview = w.find("timeline-overview").bounds();
        w.click_at(
            "timeline-overview",
            point(overview.size.width - px(1.), overview.size.height / 2.),
            cx,
        );
        assert_eq!(view.read(cx).transport.beat, 0.);
        // Page back from the end so the ruler shows the hour boundary at beat 7200.
        w.press("pageup", cx);
        for (beat, elapsed) in [
            (7199.75, "59:59.875"),
            (7200., "01:00:00.000"),
            (7200.25, "01:00:00.125"),
        ] {
            seek_ruler_beat(w, cx, &view, beat);
            assert_eq!(w.find("elapsed-time").label(), Some(elapsed));
            assert!(!view.read(cx).transport.playing);
        }
    });
}

#[gpui_kit::test]
async fn undo_removes_a_numeric_editor_and_discards_a_late_drag_release(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let id = import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Editable.wav", 48_000, 48_000),
    )
    .await;
    let ChannelId::Track(number) = id else {
        panic!("expected a source")
    };
    let readout = format!("readout-strip-audio-{number}-gain");
    let slider = format!("slider-strip-audio-{number}-gain");
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click(readout.clone(), cx);
        w.input("-12", cx);
        assert!(w.find("adjustment-input").visible());
        // Text input owns the keystroke. Exercise the project command boundary
        // separately to remove the target while the numeric overlay still exists.
        w.press(UNDO, cx);
        assert!(w.find("adjustment-input").visible());
        assert_eq!(view.read(cx).session.clips().len(), 1);
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        w.render_frame(cx);
        assert!(w.try_find("adjustment-input").is_none());
        assert!(w.try_find(readout.clone()).is_none());
        w.press(REDO, cx);
        assert!(w.find(readout).visible());
    });

    let end = act(cx, h, |w, cx| {
        let bounds = w.find(slider.clone()).bounds();
        let to = point(bounds.center().x, bounds.bottom() - px(16.));
        w.pointer_down(bounds.center(), MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        to
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).value(Param::Gain(id)).unwrap() < -6.);
        w.press(UNDO, cx);
        assert!(w.try_find(slider).is_none());
        w.pointer_up(end, MouseButton::Left, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.clips().is_empty());
        w.press(REDO, cx);
        assert_eq!(view.read(cx).session.value(Param::Gain(id)), Some(0.));
        assert_eq!(view.read(cx).session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn undo_clamps_the_mixer_bank_to_the_last_surviving_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "Stem.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    for count in [18, 36] {
        act(cx, h, |w, cx| {
            drop_files(w, cx, ruler_at(w, 0.), vec![path.clone(); 18])
        });
        wait_for_placement(cx, h).await;
        act(cx, h, |w, cx| w.press("enter", cx));
        wait_for_clips(cx, h, &view, count).await;
    }
    act(cx, h, |w, cx| {
        let id = view.read(cx).session.clips()[17].channel();
        let strip = format!("mix-strip-{id:?}");
        show_mix(w, cx);
        let master = w.find("mix-strip-Master").bounds();
        for _ in 0..36 {
            if w.find("mix-next").disabled() == Some(true) {
                break;
            }
            w.click("mix-next", cx);
        }
        assert!(w.try_find(strip.clone()).is_none());
        w.click("undo", cx);
        assert!(w.find(strip).visible());
        assert_eq!(w.find("mix-strip-Master").bounds(), master);
        assert_eq!(w.find("mix-next").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn waveform_work_yields_to_preroll_and_resumes_after_a_fast_stop(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let files =
        ["A.wav", "B.wav"].map(|name| signal_wav(dir.path(), name, 48_000, 48_000 * 36, None));
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), files.into())
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        w.click("play", cx);
    });
    for prepared in 0..4 {
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            assert_eq!(view.read(cx).waveforms.as_ref().unwrap().build_steps(), 0);
            let loading = w.find_all("waveform-state");
            assert_eq!(loading.len(), 2, "{prepared} pre-read pages");
            assert!(
                loading
                    .iter()
                    .all(|s| s.label() == Some("Building waveform…"))
            );
        });
        assert!(output.pump());
    }
    let mut samples = [0.; 256];
    output.render(&mut samples, 2);
    awaiting_playback(cx, h, &view, 128. / 24_000.).await;
    cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
        .await;

    assert!(cx.update(|cx| view.read(cx).waveforms.as_ref().unwrap().build_steps()) >= 2);

    // The new viewport requests different tiles. Stop before the next engine
    // notification: a coalesced Playing → Stopped must still wake the worker.
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.25);
        w.press("pagedown", cx);
        assert_eq!(w.find_all("waveform-state").len(), 2);
        w.click("stop", cx);
        assert!(!view.read(cx).transport.playing);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
        .await;
}

#[gpui_kit::test]
async fn waveform_waiting_clears_when_peaks_arrive_and_silence_is_not_disconnected(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let tone = wav(dir.path(), "Tone.wav", 48_000, 48_000);
    let silent = signal_wav(dir.path(), "Silence.wav", 48_000, 48_000, None);
    let (h, view, mut output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![tone, silent])
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        assert!(
            w.find_all("waveform-state")
                .iter()
                .any(|item| { item.label() == Some("Building waveform…") })
        );
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
        .await;
    let silent = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[0];
        let clip_width = w
            .find(format!("timeline-clip-{:?}", clip.id()))
            .bounds()
            .size
            .width;
        let beats = clip.beat_range(app.session.tempo());
        let axis = crate::timeline::TimeAxis::new(
            beats.start,
            beats.end - beats.start,
            clip_width.into(),
            app.session.tempo(),
            app.time.viewport().scale,
        );
        let span = crate::waveforms::WaveSpan::new(
            clip,
            &axis,
            beats,
            f64::from(clip_width * w.scale_factor()),
        )
        .unwrap();
        let peak = span.peak(0, 1, app.waveforms.as_ref().unwrap()).unwrap();
        assert_eq!((peak.min, peak.max), (0.25, 0.25));
        app.session.clips()[1].channel()
    });
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        assert!(
            w.find(format!("mix-peak-{silent:?}"))
                .label()
                .unwrap()
                .contains("output unconnected")
        );
        w.click("play", cx);
    });
    assert!(render(&mut output, 4096) > 0.);
    advance_meter(cx);
    act(cx, h, |w, _| {
        assert!(
            w.find(format!("mix-peak-{silent:?}"))
                .label()
                .unwrap()
                .contains("no signal")
        );
    });
}

#[gpui_kit::test]
async fn startup_engine_failure_keeps_the_session_and_retry_installs_output(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(crate::initialize).unwrap();
    let (engine, mut output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(
        cx,
        1280.,
        800.,
        SessionMode::ManualAudioRecovery {
            initial: foil_audio::AudioError::Thread(std::io::Error::other(
                "audio worker unavailable",
            )),
            retry: Box::new(engine),
        },
    )
    .await;
    let id = import_at_start(cx, h, &view, wav(dir.path(), "Startup.wav", 48_000, 48_000)).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("play").disabled(), Some(true));
        seek_ruler_beat(w, cx, &view, 1.);
        w.click("loop", cx);
        mute_master(w, cx);
        w.click("output-summary", cx);
        assert!(w.find("output-retry").visible());
        assert_eq!(w.find("output-refresh").disabled(), Some(true));
        w.click("output-retry", cx);
    });
    pump(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-refresh").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("escape", cx);
        let app = view.read(cx);
        assert_eq!(app.selected, id);
        assert_eq!(app.session.history().past().len(), 2);
        assert!(app.transport.looping && !app.transport.playing);
        assert_eq!(app.transport.beat, 1.);
        w.click("play", cx);
    });
    assert_eq!(render(&mut output, 25_024), 0.);
    awaiting_playback(cx, h, &view, 1024. / 24_000.).await;
    act(cx, h, |w, cx| w.click("undo", cx));
    assert!(render(&mut output, 4096) > 0.);
}
