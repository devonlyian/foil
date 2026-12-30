use foil_audio::{ExportDepth, ExportJob, ExportJournal, ExportRange, ExportSettings};
use foil_dsp::{
    loudness::LoudnessMeter,
    wav::{SampleFormat, WavInfo, WavReader},
};
use foil_project::{
    session::{ImportBatch, Placement, routing::RoutingOp},
    time::Time,
};

use super::{
    super::analysis::{ANALYSIS, sine, steady, write_frames},
    *,
};
use crate::{
    analysis::decimal,
    document::ExportStems,
    messages::{Locale, mastering, sentence, transport},
};

const EXPORT: &str = if cfg!(target_os = "macos") {
    "cmd-e"
} else {
    "ctrl-e"
};

fn read_wav(path: &Path) -> (WavInfo, Vec<f32>) {
    let mut reader = WavReader::open(path).unwrap();
    let info = *reader.info();
    let mut samples = vec![0.; info.frame_count as usize * usize::from(info.channels)];
    reader.read_at(0, &mut samples).unwrap();
    (info, samples)
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Two seconds on tracks named Lead and Pad, with Pad muted.
async fn lead_and_muted_pad(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    media: &Path,
) -> [ChannelId; 2] {
    let lead = import_at_start(cx, h, view, wav(media, "Lead.wav", 48_000, 96_000)).await;
    let pad = wav(media, "Pad.wav", 48_000, 96_000);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let batch = ImportBatch::new(
                app.session.origin(),
                app.session.revision(),
                vec![foil_audio::probe_wav(&pad).unwrap()],
                Time::ZERO,
                Placement::SeparateTracks,
            );
            app.execute(Command::Import(batch), w, cx);
            let pad = app.session.clips()[1].channel();
            app.execute(Command::Mute(pad), w, cx);
            [lead, pad]
        })
    })
}

fn turn_mastering_on(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(RoutingOp::Mastering(true), w, cx)
        });
    });
}

fn open_stems(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.dispatch_action(Box::new(ExportStems), cx));
    cx.run_until_parked();
}

fn choose_folder(cx: &mut TestAppContext, path: &Path) {
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![path.to_path_buf()])
    });
}

fn checkbox(id: ChannelId) -> SharedString {
    format!("export-stem-{id:?}").into()
}

/// Which of `channels` are chosen.
fn chosen<const N: usize>(w: &Window, channels: [ChannelId; N]) -> [bool; N] {
    channels.map(|id| w.find(checkbox(id)).checked() == Some(true))
}

fn whole_job(cx: &mut TestAppContext, view: &Entity<FoilApp>, depth: ExportDepth) -> ExportJob {
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::SONG,
        rate_hz: 48_000,
        depth,
    };
    cx.update(|cx| ExportJob::prepare(&view.read(cx).session, &settings).unwrap())
}

async fn wait_for_status(cx: &mut TestAppContext, h: AnyWindowHandle, expected: &str) {
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("export-status")
            .is_some_and(|status| status.label() == Some(expected))
    })
    .await;
}

/// The integrated loudness and true peak of a written file.
fn measure(path: &Path) -> (f64, f64) {
    let (info, samples) = read_wav(path);
    let mut meter = LoudnessMeter::new(info.sample_rate_hz).unwrap();
    meter.add_frames(&samples).unwrap();
    let loudness = meter.finish().unwrap();
    (
        loudness.integrated_lufs().unwrap(),
        loudness.true_peak_dbtp(),
    )
}

/// The measured values that follow the sentence about a mix file.
fn figures(path: &Path) -> String {
    let (lufs, peak) = measure(path);
    format!(
        " · {} LUFS · {} dBTP",
        decimal(lufs).unwrap(),
        decimal(peak).unwrap()
    )
}

async fn wait_for_report(cx: &mut TestAppContext, h: AnyWindowHandle, sentence: &str) -> String {
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("export-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.starts_with(sentence))
        })
    })
    .await;
    act(cx, h, |w, _| label(w, "export-status").to_owned())
}

/// Waits for the report of the mix at `path`, which gives what the file measures.
async fn wait_for_export(cx: &mut TestAppContext, h: AnyWindowHandle, path: &Path) {
    let name = path.file_name().unwrap().to_str().unwrap();
    let sentence = m::exported(Locale::En, name);
    let status = wait_for_report(cx, h, &sentence).await;
    assert_eq!(status, format!("{sentence}{}", figures(path)));
}

/// A narrow window may shorten the filename, but the controls stay inside the window in order.
fn assert_progress_fits(w: &Window) {
    let progress = w.find("export-progress").bounds();
    let percent = w.find("export-percent").bounds();
    let cancel = w.find("export-cancel").bounds();
    assert_inside(w, "export-progress");
    assert_inside(w, "export-percent");
    assert_inside(w, "export-cancel");
    assert!(
        progress.right() <= percent.left() && percent.right() <= cancel.left(),
        "export controls overlap: {progress:?} {percent:?} {cancel:?}"
    );
}

#[gpui_kit::test]
async fn export_dialog_writes_the_chosen_format_like_playback(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    let expected = play_from_start(cx, h, &mut output);
    act(cx, h, |w, cx| w.click("stop", cx));

    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert!(w.try_find("export-dialog").is_some());
        assert_eq!(label(w, "export-range"), "Range: Whole song");
        assert_eq!(label(w, "export-rate"), "Sample rate: 48 kHz");
        assert_eq!(label(w, "export-depth"), "Bit depth: 24-bit");
    });
    choose(cx, h, "export-depth", "16-bit");
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "export-depth"), "Bit depth: 16-bit");
        w.click("export-start", cx);
    });
    choose_save_path(cx, &dir.path().join("mix"));
    wait_for_export(cx, h, &dir.path().join("mix.wav")).await;

    let (info, exported) = read_wav(&dir.path().join("mix.wav"));
    assert_eq!(info.sample_rate_hz, 48_000);
    assert_eq!(info.channels, 2);
    assert_eq!(info.sample_format, SampleFormat::PcmI16);
    assert_eq!(info.frame_count, 96_000);
    assert!(exported.iter().any(|sample| sample.abs() > 0.1));
    for (index, (actual, played)) in exported.iter().zip(&expected).enumerate() {
        assert!(
            (actual - played).abs() <= 1. / 32_768.,
            "sample {index}: exported {actual}, played {played}"
        );
    }
    assert_eq!(entries(dir.path()), ["Lead.wav", "mix.wav"]);

    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| {
        assert!(w.try_find("export-dialog").is_some());
        w.press("escape", cx);
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find("export-dialog").is_none());
        w.press(EXPORT, cx);
    });
    act(cx, h, |w, _| assert!(w.try_find("export-dialog").is_some()));
}

#[gpui_kit::test]
async fn launch_sweep_removes_killed_exports_and_reports_what_remains(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let killed = dir.path().join(".mix.wav.tmp-4242-1");
    fs::write(&killed, b"partial").unwrap();
    journal.record_killed_export(&killed).unwrap();
    // A non-empty directory under that name cannot be removed as a file.
    let stuck = dir.path().join(".stuck.wav.tmp-4242-2");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("inside"), b"x").unwrap();
    let canonical_stuck = stuck.canonicalize().unwrap();
    journal.record_killed_export(&canonical_stuck).unwrap();

    let (h, view) = open(cx).await;
    cx.update(|cx| cx.set_global(crate::document::ExportRecords(Some(journal))));
    view.update(cx, |app, cx| app.sweep_exports(cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("export-status").is_some())
        .await;
    act(cx, h, |w, _| {
        let status = w.find("export-status");
        let label = status.label().unwrap();
        let path = label
            .strip_prefix("Could not remove the unfinished export “")
            .and_then(|detail| detail.split_once("”:"))
            .map(|(path, _)| path)
            .expect("the export report names the unfinished file");
        assert!(
            !path.starts_with(r"\\?\") && label.ends_with("Delete it manually."),
            "{label}"
        );
        assert_eq!(Path::new(path).canonicalize().unwrap(), canonical_stuck);
    });
    assert!(!killed.exists());
    assert!(stuck.is_dir());
    // The record stays, so the next launch tries again.
    assert_eq!(entries(records.path()).len(), 1);

    // An export from this launch leaves no record once it finishes.
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 48_000)).await;
    let job = whole_job(cx, &view, ExportDepth::Pcm16);
    let path = dir.path().join("mix.wav");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.render_export(job, path.clone(), w, cx));
    });
    wait_for_export(cx, h, &path).await;
    assert_eq!(entries(records.path()).len(), 1);
}

#[gpui_kit::test]
async fn background_export_pins_the_revision_while_editing_continues(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    let job = whole_job(cx, &view, ExportDepth::Pcm24);
    let path = dir.path().join("mix.wav");
    act(cx, h, |w, cx| {
        // GPUI cannot apply a background step before this foreground update ends.
        view.update(cx, |app, cx| app.render_export(job, path.clone(), w, cx));
        mute_master(w, cx);
    });
    act(cx, h, |w, _| {
        assert!(w.try_find("export-dialog").is_none());
        assert!(w.try_find("export-progress").is_some());
    });
    wait_for_export(cx, h, &path).await;
    cx.update(|cx| assert!(view.read(cx).session.muted(ChannelId::Master)));
    let (_, exported) = read_wav(&path);
    assert!(exported[0].abs() > 0.1, "{}", exported[0]);
}

#[gpui_kit::test]
async fn canceling_removes_the_unfinished_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    let job = whole_job(cx, &view, ExportDepth::Float32);
    let path = dir.path().join("mix.wav");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.render_export(job, path.clone(), w, cx));
        w.click("export-cancel", cx);
    });
    wait_for_status(
        cx,
        h,
        m::EXPORT_CANCELED.in_locale(crate::messages::Locale::En),
    )
    .await;
    assert_eq!(entries(dir.path()), ["Lead.wav"]);
}

#[gpui_kit::test]
async fn export_failures_keep_existing_files(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;

    let taken = dir.path().join("taken.wav");
    fs::create_dir(&taken).unwrap();
    let job = whole_job(cx, &view, ExportDepth::Pcm24);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.render_export(job, taken.clone(), w, cx));
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("export-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.starts_with("Could not export “taken.wav”:"))
        })
    })
    .await;
    assert!(taken.is_dir());
    assert_eq!(entries(dir.path()), ["Lead.wav", "taken.wav"]);

    let existing = dir.path().join("mix.wav");
    fs::write(&existing, b"keep me").unwrap();
    let job = whole_job(cx, &view, ExportDepth::Pcm24);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.render_export(job, dir.path().join("mix"), w, cx);
        });
    });
    wait_for_status(
        cx,
        h,
        &m::export_exists(crate::messages::Locale::En, "mix.wav"),
    )
    .await;
    assert_eq!(fs::read(&existing).unwrap(), b"keep me");

    act(cx, h, mute_master);
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| w.click("export-start", cx));
    act(cx, h, |w, _| {
        assert!(label(w, "export-error").starts_with("Could not export: Master is muted"));
        assert!(w.try_find("export-dialog").is_some());
    });
    assert!(!cx.did_prompt_for_new_path());
}

#[gpui_kit::test]
async fn loop_range_export_and_blocked_project_commands(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;

    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| {
        w.click("export-range", cx);
        let menu = w.within("popup-menu");
        assert!(
            menu.find_by_label(m::EXPORT_NO_LOOP.in_locale(crate::messages::Locale::En))
                .disabled()
                .is_some()
        );
    });
    act(cx, h, |w, cx| w.press("escape", cx));
    act(cx, h, |w, cx| w.click("export-close", cx));
    act(cx, h, |w, cx| {
        assert!(w.try_find("export-dialog").is_none());
        view.update(cx, |app, cx| app.set_audio_loop_beats(0., 2., cx));
    });
    let (loop_label, frames) = cx.update(|cx| {
        let app = view.read(cx);
        let tempo = app.session.tempo().clone();
        let region = app.loop_region().unwrap();
        let end = tempo.time_at(2.).unwrap();
        assert_eq!(region, Time::ZERO..end);
        (
            transport::loop_bounds(crate::messages::Locale::En, &tempo, 0., 2.),
            end.frame_at(48_000).unwrap(),
        )
    });
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    choose(cx, h, "export-range", &loop_label);
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "export-range"), format!("Range: {loop_label}"));
        w.click("export-start", cx);
    });
    choose_save_path(cx, &dir.path().join("loop.wav"));
    wait_for_export(cx, h, &dir.path().join("loop.wav")).await;
    let (info, _) = read_wav(&dir.path().join("loop.wav"));
    assert_eq!(info.frame_count, frames);

    let job = whole_job(cx, &view, ExportDepth::Pcm16);
    let path = dir.path().join("mix.wav");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.render_export(job, path.clone(), w, cx));
        w.press(NEW, cx);
    });
    assert!(!cx.has_pending_prompt());
    act(cx, h, |w, _| {
        // The refusal replaces the file name beside Cancel instead of competing for space.
        assert!(w.try_find("project-status").is_none());
        assert_eq!(
            label(w, "export-progress"),
            format!(
                "{} {}",
                m::exporting(crate::messages::Locale::En, "mix.wav", 0, 1),
                m::EXPORT_BLOCKS.in_locale(crate::messages::Locale::En)
            )
        );
        for id in ["export-progress", "export-percent", "export-cancel"] {
            assert_inside(w, id);
        }
    });
    wait_for_export(cx, h, &path).await;
}

#[gpui_kit::test]
async fn the_tail_applies_only_to_the_whole_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| app.set_audio_loop_beats(0., 2., cx));
    });
    let loop_label = cx.update(|cx| {
        let tempo = view.read(cx).session.tempo();
        transport::loop_bounds(crate::messages::Locale::En, tempo, 0., 2.)
    });
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "export-tail"), "Auto tail: Off");
    });
    choose(cx, h, "export-tail", "Up to 5 s");
    act(cx, h, |w, _| {
        assert_eq!(label(w, "export-tail"), "Auto tail: Up to 5 s");
    });
    choose(cx, h, "export-range", &loop_label);
    act(cx, h, |w, _| {
        assert_eq!(label(w, "export-tail"), "Auto tail: Off");
        assert!(w.find("export-tail").disabled().is_some());
    });
    choose(cx, h, "export-range", "Whole song");
    act(cx, h, |w, _| {
        assert_eq!(label(w, "export-tail"), "Auto tail: Up to 5 s");
        assert!(w.find("export-tail").disabled().is_none());
    });
}

#[gpui_kit::test]
async fn stems_go_to_a_new_folder(cx: &mut TestAppContext) {
    let media = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let [lead, pad] = lead_and_muted_pad(cx, h, &view, media.path()).await;
    open_stems(cx, h);
    act(cx, h, |w, _| {
        assert_eq!(w.find("export-dialog").label(), Some("Export stems"));
        let channels = [ChannelId::Master, lead, pad];
        assert_eq!(chosen(w, channels), [false, true, false]);
        let rows = channels.map(|id| w.find(checkbox(id)));
        assert_eq!(
            rows.each_ref().map(|row| row.label().unwrap()),
            ["Master", "Lead", "Pad (Muted)"]
        );
        assert!(rows.is_sorted_by_key(|row| row.bounds().top()));
    });
    for (folder, folders) in [
        ("Untitled Stems", &["Untitled Stems"][..]),
        ("Untitled Stems 2", &["Untitled Stems", "Untitled Stems 2"]),
    ] {
        act(cx, h, |w, cx| {
            if w.try_find("export-dialog").is_none() {
                w.dispatch_action(Box::new(ExportStems), cx);
            }
        });
        act(cx, h, |w, cx| w.click("export-start", cx));
        assert!(!cx.did_prompt_for_new_path());
        choose_folder(cx, dir.path());
        wait_for_status(cx, h, &m::exported_stems(Locale::En, folder, 1)).await;
        assert_eq!(entries(dir.path()), folders);
        let folder = dir.path().join(folder);
        assert_eq!(entries(&folder), ["Untitled - Lead.wav"]);
        let (info, samples) = read_wav(&folder.join("Untitled - Lead.wav"));
        assert_eq!(info.sample_format, SampleFormat::PcmI24);
        assert_eq!(info.frame_count, 96_000);
        assert!(samples[0].abs() > 0.1);
    }
}

#[gpui_kit::test]
async fn the_select_buttons_follow_studio_pro(cx: &mut TestAppContext) {
    let media = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let [lead, pad] = lead_and_muted_pad(cx, h, &view, media.path()).await;
    let channels = [ChannelId::Master, lead, pad];
    open_stems(cx, h);
    act(cx, h, |w, cx| w.click("export-select-all", cx));
    act(cx, h, |w, cx| {
        assert_eq!(chosen(w, channels), [true; 3]);
        w.click("export-select-none", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(chosen(w, channels), [false; 3]);
        w.click("export-start", cx);
    });
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "export-error"), "Choose at least one channel.");
        w.click("export-select-active", cx);
    });
    act(cx, h, |w, _| {
        assert_eq!(chosen(w, channels), [false, true, false]);
        assert!(w.try_find("export-error").is_none());
    });
}

#[gpui_kit::test]
async fn solo_leaves_silenced_channels_out_of_the_stems(cx: &mut TestAppContext) {
    let media = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let [lead, pad] = lead_and_muted_pad(cx, h, &view, media.path()).await;
    let bus = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Mute(pad), w, cx);
            let operation = RoutingOp::AddGroup {
                name: "Pads".into(),
                members: vec![pad],
            };
            app.routing_edit(operation, w, cx);
            app.execute(Command::Solo(lead), w, cx);
            let mut ids = app.session.channels().iter().map(|channel| channel.id());
            ids.find(|id| id.is_group()).unwrap()
        })
    });
    open_stems(cx, h);
    act(cx, h, |w, cx| {
        assert_eq!(chosen(w, [lead, pad, bus]), [true, false, false]);
        for (id, name) in [(lead, "Lead"), (pad, "Pad (Muted)"), (bus, "Pads (Muted)")] {
            assert_eq!(w.find(checkbox(id)).label(), Some(name));
        }
        w.click(checkbox(lead), cx);
    });
    act(cx, h, |w, cx| w.click(checkbox(bus), cx));
    act(cx, h, |w, cx| w.click("export-start", cx));
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert_eq!(
            label(w, "export-error"),
            "Solo silences the chosen channels. Choose one that is heard."
        );
        w.click("export-select-all", cx);
    });
    act(cx, h, |w, cx| w.click("export-start", cx));
    choose_folder(cx, dir.path());
    wait_for_status(cx, h, &m::exported_stems(Locale::En, "Untitled Stems", 2)).await;
    assert_eq!(
        entries(&dir.path().join("Untitled Stems")),
        ["Untitled - Lead.wav", "Untitled - Master.wav"]
    );
}

#[gpui_kit::test]
async fn stems_can_be_exported_with_the_keyboard(cx: &mut TestAppContext) {
    let media = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let [lead, pad] = lead_and_muted_pad(cx, h, &view, media.path()).await;
    act(cx, h, |w, cx| tab_to(w, cx, "project-menu"));
    open_stems(cx, h);
    act(cx, h, |w, cx| {
        tab_to(w, cx, &checkbox(lead));
        w.press("space", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(chosen(w, [lead, pad]), [false, false]);
        tab_to(w, cx, &checkbox(pad));
        w.press("space", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(chosen(w, [lead, pad]), [false, true]);
        w.press("escape", cx);
    });
    act(cx, h, |w, _| {
        assert!(w.try_find("export-dialog").is_none());
        assert_eq!(w.find("project-menu").focused(), Some(true));
    });
    open_stems(cx, h);
    act(cx, h, |w, cx| {
        tab_to(w, cx, &checkbox(lead));
        w.press("enter", cx);
    });
    act(cx, h, |w, _| assert_eq!(chosen(w, [lead]), [true]));
    choose_folder(cx, dir.path());
    wait_for_status(cx, h, "Exported 1 stem to “Untitled Stems”.").await;
}

/// Both export dialogs with mastering on, which adds a line to each.
async fn the_export_dialogs_fit_the_smallest_window(
    cx: &mut TestAppContext,
    system_tag: &'static str,
) {
    let media = tempfile::tempdir().unwrap();
    cx.update(crate::initialize).unwrap();
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(cx, 640., 480., SessionMode::ManualAudio(Box::new(engine))).await;
    import_at_start(cx, h, &view, wav(media.path(), "Lead.wav", 48_000, 48_000)).await;
    let last = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            for _ in 0..19 {
                app.execute(Command::AddAudioTrack, w, cx);
            }
            app.selected
        })
    });
    turn_mastering_on(cx, h, &view);
    open_stems(cx, h);
    // The keyboard scrolls the list to the channel it reaches.
    act(cx, h, |w, cx| {
        assert_inside(w, checkbox(ChannelId::Master));
        assert!(!w.find(checkbox(last)).visible());
        tab_to(w, cx, &checkbox(last));
    });
    act(cx, h, |w, _| assert_inside(w, checkbox(last)));
    act(cx, h, |w, cx| w.click("export-select-none", cx));
    act(cx, h, |w, cx| w.click("export-start", cx));
    act(cx, h, |w, cx| {
        for id in [
            "export-select-none",
            "export-range",
            "export-tail",
            "export-stems-unmastered",
            "export-error",
            "export-close",
            "export-start",
        ] {
            assert_inside(w, id);
        }
        w.press("escape", cx);
    });
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find("export-mastering").checked(), Some(true));
        for id in [
            "export-range",
            "export-depth",
            "export-mastering",
            "export-close",
            "export-start",
        ] {
            assert_inside(w, id);
        }
    });
}

#[gpui_kit::test]
async fn the_export_dialogs_fit_the_smallest_window_in_english(cx: &mut TestAppContext) {
    the_export_dialogs_fit_the_smallest_window(cx, "en-US").await;
}

#[gpui_kit::test]
async fn the_export_dialogs_fit_the_smallest_window_in_korean(cx: &mut TestAppContext) {
    the_export_dialogs_fit_the_smallest_window(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn canceling_stems_leaves_no_folder(cx: &mut TestAppContext) {
    let media = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    lead_and_muted_pad(cx, h, &view, media.path()).await;
    open_stems(cx, h);
    act(cx, h, |w, cx| w.click("export-start", cx));
    choose_folder(cx, dir.path());
    // One task at a time, because waiting for the window would let the export finish first.
    while act(cx, h, |w, _| w.try_find("export-progress").is_none()) {
        assert!(cx.executor().tick(), "the export never started");
    }
    act(cx, h, |w, cx| {
        assert!(label(w, "export-progress").contains("“Untitled Stems”"));
        w.click("export-cancel", cx);
    });
    wait_for_status(cx, h, m::EXPORT_CANCELED.in_locale(Locale::En)).await;
    assert_eq!(entries(dir.path()), Vec::<String>::new());
}

#[gpui_kit::test]
async fn export_controls_stay_inside_supported_window_widths(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(crate::initialize).unwrap();
    let (engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(cx, 640., 480., SessionMode::ManualAudio(Box::new(engine))).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 48_000)).await;
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| {
        assert_inside(w, "export-start");
        w.press("escape", cx);
    });
    let name = "여름밤의 기타와 피아노 녹음 세션 - 마지막 후렴과 긴 아웃트로 편집본";
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "project-title"), view.read(cx).project_title(cx));
        w.press(SAVE, cx);
    });
    choose_save_path(cx, &dir.path().join(name));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("project-title").label() == Some(name)
    })
    .await;
    // Compare against the refusal's natural width with ample space in the title bar.
    let mut whole_refusal = None;
    // Each width starts its own export: window resizes may run it to completion.
    for width in [1920., 1280., 1120., 1119., 768., 767., 640.] {
        cx.simulate_window_resize(h, size(px(width), px(800.)));
        let job = whole_job(cx, &view, ExportDepth::Pcm24);
        let path = dir
            .path()
            .join(format!("{width} – a long mixdown name for the toolbar.wav"));
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| app.render_export(job, path, w, cx));
        });
        act(cx, h, |w, cx| {
            assert_progress_fits(w);
            assert_eq!(label(w, "project-title"), name);
            let title = w.find("project-title").bounds();
            assert!(title.size.width > px(0.) && title.size.height > px(0.));
            assert!(title.right() <= w.find("export-progress").bounds().left());
            w.press(NEW, cx);
        });
        act(cx, h, |w, _| {
            assert!(
                label(w, "export-progress")
                    .ends_with(m::EXPORT_BLOCKS.in_locale(crate::messages::Locale::En))
            );
            assert_progress_fits(w);
            let refusal = w.find("export-progress").bounds().size.width;
            if let Some(whole) = whole_refusal {
                assert_eq!(refusal, whole, "the refusal is cut at {width} px");
            } else {
                whole_refusal = Some(refusal);
            }
        });
        cx.wait_for(h, TIMEOUT, |w, _| w.try_find("export-status").is_some())
            .await;
    }
}

/// Eight seconds at −43 LUFS with mastering turned on in its panel.
async fn open_mastered(cx: &mut TestAppContext, dir: &Path) -> (AnyWindowHandle, Entity<FoilApp>) {
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, steady(dir, "Song.wav")).await;
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click("mastering-on", cx);
    });
    cx.run_until_parked();
    (h, view)
}

/// Types `target` in the panel, when given, and matches it.
async fn match_target(cx: &mut TestAppContext, h: AnyWindowHandle, target: Option<&str>) {
    if let Some(target) = target {
        type_target(cx, h, target);
    }
    act(cx, h, |w, cx| w.click("mastering-match", cx));
    cx.wait_for(h, ANALYSIS, |w, _| w.try_find("mastering-cancel").is_none())
        .await;
}

fn type_target(cx: &mut TestAppContext, h: AnyWindowHandle, target: &str) {
    act(cx, h, |w, cx| {
        w.click("readout-mastering-mastering-target", cx)
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        w.input(target, cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
}

/// Exports from the open dialog and returns the report.
async fn export_to(cx: &mut TestAppContext, h: AnyWindowHandle, path: &Path) -> String {
    act(cx, h, |w, cx| w.click("export-start", cx));
    choose_save_path(cx, path);
    let name = path.file_name().unwrap().to_str().unwrap();
    wait_for_report(cx, h, &m::exported(Locale::En, name)).await
}

#[gpui_kit::test]
async fn a_matched_export_reports_what_the_file_measures(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _view) = open_mastered(cx, dir.path()).await;
    match_target(cx, h, Some("-24")).await;

    let mastered = dir.path().join("mastered.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "export-depth"), "Bit depth: 24-bit");
        assert_eq!(w.find("export-mastering").checked(), Some(true));
        assert!(w.try_find("export-stems-unmastered").is_none());
    });
    let status = export_to(cx, h, &mastered).await;
    let (info, _) = read_wav(&mastered);
    assert_eq!(info.sample_format, SampleFormat::PcmI24);
    let (lufs, peak) = measure(&mastered);
    assert!((lufs + 24.).abs() <= 0.1, "{lufs}");
    assert!(peak <= -1., "{peak}");
    let sentence = m::exported(Locale::En, "mastered.wav");
    assert_eq!(status, format!("{sentence}{}", figures(&mastered)));

    let dry = dir.path().join("dry.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| w.click("export-mastering", cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find("export-mastering").checked(), Some(false));
    });
    let status = export_to(cx, h, &dry).await;
    let (lufs, _) = measure(&dry);
    assert!((lufs + 43.).abs() <= 0.1, "{lufs}");
    let sentence = m::exported(Locale::En, "dry.wav");
    assert_eq!(status, format!("{sentence}{}", figures(&dry)));

    // The target moved without a new match, so the file is louder than asked.
    type_target(cx, h, "-30");
    let loud = dir.path().join("above.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find("export-mastering").checked(), Some(true));
    });
    let status = export_to(cx, h, &loud).await;
    let sentence = m::exported(Locale::En, "above.wav");
    assert!(
        status.starts_with(&format!("{sentence}{}", figures(&loud))),
        "{status}"
    );
    let distance = decimal(measure(&loud).0 + 30.).unwrap();
    assert!(
        status.ends_with(&format!("{distance} LU above the target")),
        "{status}"
    );
}

#[gpui_kit::test]
async fn only_a_whole_mastered_song_is_compared_with_the_target(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open_mastered(cx, dir.path()).await;
    // −14 LUFS is beyond the limiter's gain for this song.
    match_target(cx, h, None).await;

    let whole = dir.path().join("whole.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    let status = export_to(cx, h, &whole).await;
    let distance = decimal(-14. - measure(&whole).0).unwrap();
    assert!(
        status.ends_with(&format!("{distance} LU below the target")),
        "{status}"
    );

    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| app.set_audio_loop_beats(0., 8., cx));
    });
    let loop_label = cx.update(|cx| {
        let tempo = view.read(cx).session.tempo();
        transport::loop_bounds(Locale::En, tempo, 0., 8.)
    });
    let looped = dir.path().join("loop.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    choose(cx, h, "export-range", &loop_label);
    let status = export_to(cx, h, &looped).await;
    // Still mastered, but a part of the song has no target to miss.
    assert!(measure(&looped).0 > -20.);
    let sentence = m::exported(Locale::En, "loop.wav");
    assert_eq!(status, format!("{sentence}{}", figures(&looped)));
}

#[gpui_kit::test]
async fn stems_are_written_without_mastering_and_say_so(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let (h, _view) = open_mastered(cx, dir.path()).await;
    match_target(cx, h, Some("-24")).await;

    open_stems(cx, h);
    act(cx, h, |w, cx| {
        assert_eq!(
            label(w, "export-stems-unmastered"),
            mastering::STEMS_DRY.in_locale(Locale::En)
        );
        assert!(w.try_find("export-mastering").is_none());
        w.click("export-start", cx);
    });
    choose_folder(cx, out.path());
    wait_for_status(cx, h, &m::exported_stems(Locale::En, "Untitled Stems", 1)).await;
    let (lufs, _) = measure(
        &out.path()
            .join("Untitled Stems")
            .join("Untitled - Song.wav"),
    );
    assert!((lufs + 43.).abs() <= 0.1, "{lufs}");

    act(cx, h, |w, cx| w.click("mastering-on", cx));
    open_stems(cx, h);
    act(cx, h, |w, cx| {
        assert!(w.try_find("export-stems-unmastered").is_none());
        w.press("escape", cx);
    });
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, _| {
        assert!(w.try_find("export-dialog").is_some());
        assert!(w.try_find("export-mastering").is_none());
    });
}

#[gpui_kit::test]
async fn a_silent_mix_reports_only_the_peak(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let silent = write_frames(dir.path(), "Silent.wav", &vec![[0.; 2]; 48_000]);
    import_at_start(cx, h, &view, silent).await;
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    let path = dir.path().join("mix.wav");
    let status = export_to(cx, h, &path).await;
    assert_eq!(status, "Exported “mix.wav”. · −∞ dBTP");
    assert!(read_wav(&path).1.iter().all(|&sample| sample == 0.));

    // Silence has no loudness, so mastering has no target to report it against.
    turn_mastering_on(cx, h, &view);
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    let path = dir.path().join("mastered.wav");
    let status = export_to(cx, h, &path).await;
    assert_eq!(status, "Exported “mastered.wav”. · −∞ dBTP");
    assert!(read_wav(&path).1.iter().all(|&sample| sample == 0.));
}

#[gpui_kit::test]
async fn a_clipped_mix_still_reports_its_measurement(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let over = write_frames(dir.path(), "Over.wav", &sine(3.));
    import_at_start(cx, h, &view, over).await;

    let path = dir.path().join("mix.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| w.click("export-start", cx));
    choose_save_path(cx, &path);
    let sentence = m::exported_clipped(Locale::En, "mix.wav", 3.);
    let status = wait_for_report(cx, h, &sentence).await;
    assert_eq!(status, format!("{sentence}{}", figures(&path)));

    // The limiter holds the mastered file under full scale: it misses the target, unclipped.
    turn_mastering_on(cx, h, &view);
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    let mastered = dir.path().join("mastered.wav");
    let status = export_to(cx, h, &mastered).await;
    let distance = decimal(measure(&mastered).0 + 14.).unwrap();
    let off_target = sentence!(Locale::En, mastering::OFF_TARGET_HIGH, distance);
    let sentence = m::exported(Locale::En, "mastered.wav");
    assert_eq!(
        status,
        format!("{sentence}{} · {off_target}", figures(&mastered))
    );

    // Left out of the file, mastering has no target to compare the clipped mix with.
    let dry = dir.path().join("dry.wav");
    act(cx, h, |w, cx| w.press(EXPORT, cx));
    act(cx, h, |w, cx| w.click("export-mastering", cx));
    act(cx, h, |w, cx| w.click("export-start", cx));
    choose_save_path(cx, &dry);
    let sentence = m::exported_clipped(Locale::En, "dry.wav", 3.);
    let status = wait_for_report(cx, h, &sentence).await;
    assert_eq!(status, format!("{sentence}{}", figures(&dry)));
}
