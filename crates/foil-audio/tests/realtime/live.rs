//! The Live callbacks, through the public API: selection, Talk, the end of a song, another
//! selection and Panic, without heap traffic on either callback.

use std::{fs::File, path::Path};

use foil_audio::{
    AudioEngine, BufferChoice, InputChoice, InputRoute, ManualOutput, OutputChoice,
    live::{LiveCommand, LivePlayback, PreparedSong, PreparedTalk, prepare_backing},
    plugin::Cancellation,
};
use foil_project::session::live::{
    Analysis, LiveMedia, LiveSong, MediaDigest, MediaKind, TalkPreset, VocalPreset,
};

use super::{RATE, measure, ns};

const BLOCK: usize = 128;
const SONG_FRAMES: u64 = 24_000;

/// A prepared song over a constant backing with the default preset.
fn cue(
    directory: &Path,
    level: f32,
    generation: u64,
) -> (Box<PreparedSong>, foil_project::session::live::SongId) {
    let path = directory.join(format!("{generation}.wav"));
    let mut writer = foil_dsp::wav::WavWriter::new(
        File::create(&path).unwrap(),
        foil_dsp::wav::WavSpec {
            sample_rate_hz: RATE,
            sample_format: foil_dsp::wav::SampleFormat::Float32,
            frame_count: SONG_FRAMES,
        },
    )
    .unwrap();
    writer
        .write_frames(&vec![[level; 2]; SONG_FRAMES as usize])
        .unwrap();
    writer.finish().unwrap();
    // Prepared audio is shared by digest, so each content has its own.
    let media = LiveMedia::new(
        MediaDigest([generation as u8 + 0x40; 32]),
        MediaKind::Wav,
        RATE,
        SONG_FRAMES,
        Analysis::default(),
    )
    .unwrap();
    let song = LiveSong::new("Song", media).unwrap();
    let cancel = Cancellation::default();
    let mut prepared =
        PreparedSong::prepare(&song, generation, RATE, BLOCK, true, &[], &cancel).unwrap();
    let backing = prepare_backing(File::open(&path).unwrap(), &song, RATE, &|| false).unwrap();
    prepared.set_backing(backing).unwrap();
    (Box::new(prepared), song.id())
}

/// Runs `blocks` measured callbacks and returns the last output, with the workers in between.
#[track_caller]
fn run(device: &mut ManualOutput, clock: &mut u64, blocks: usize) -> [f32; BLOCK * 2] {
    let input = [0.2; BLOCK];
    let mut out = [0.0; BLOCK * 2];
    for _ in 0..blocks {
        let at = ns(*clock);
        measure("live input", BLOCK, || device.capture_at(&input, 1, at));
        measure("live output", BLOCK, || device.render_at(&mut out, 2, at));
        *clock += BLOCK as u64;
        device.pump();
        device.pump_effects();
    }
    out
}

#[test]
fn live_callbacks_do_not_allocate_reallocate_or_free() {
    let directory = tempfile::tempdir().unwrap();
    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    let cancel = Cancellation::default();
    let preset = VocalPreset::Talk(TalkPreset::default());
    let talk = PreparedTalk::prepare(&preset, RATE, BLOCK, true, &cancel).unwrap();
    let output = OutputChoice {
        id: engine.poll().catalog.devices[0].id.clone(),
        rate_hz: RATE,
        buffer: BufferChoice::Fixed(BLOCK as u32),
    };
    let mut handle = engine.enter_live(output, talk).unwrap();
    let (first, first_id) = cue(directory.path(), 0.25, 1);
    handle.submit(LiveCommand::Cue(first)).unwrap();
    let input = engine.poll().input_catalog.devices[0].id.clone();
    let choice = InputChoice::new(input, 1, BufferChoice::Fixed(BLOCK as u32));
    handle
        .submit(LiveCommand::SetMic(Some((choice, InputRoute::Mono(0)))))
        .unwrap();
    device.pump();
    let mut clock = 1024;
    for behind in [256, 128] {
        device.capture_at(&[0.2; BLOCK], 1, ns(clock - behind));
    }

    // Install the rack and backing, then start.
    run(&mut device, &mut clock, 16);
    handle
        .submit(LiveCommand::Soundcheck(Some(
            foil_audio::live::CheckLength::Quick,
        )))
        .unwrap();
    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    let status = engine.poll().live.unwrap();
    assert_eq!(status.song, Some(first_id));
    assert!(status.health.check.unwrap().running());
    assert!(status.measured_latency.is_some());
    assert_eq!(status.state, LivePlayback::Playing);

    for on in [true, false] {
        handle.set_talk(on);
        run(&mut device, &mut clock, 16);
    }
    // The end of the song recycles every page.
    run(&mut device, &mut clock, SONG_FRAMES as usize / BLOCK + 16);
    assert_eq!(engine.poll().live.unwrap().state, LivePlayback::Ready);

    // A replacement while playing retires the old rack and deck.
    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    let (second, second_id) = cue(directory.path(), -0.25, 2);
    handle.submit(LiveCommand::Cue(second)).unwrap();
    device.pump();
    run(&mut device, &mut clock, 32);
    let status = engine.poll().live.unwrap();
    assert_eq!(status.song, Some(second_id));
    assert_eq!(status.state, LivePlayback::Ready);

    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    handle.submit(LiveCommand::Stop).unwrap();
    run(&mut device, &mut clock, 16);
    handle.submit(LiveCommand::SetMic(None)).unwrap();
    run(&mut device, &mut clock, 16);

    engine.panic_output();
    assert!(
        run(&mut device, &mut clock, 1)
            .iter()
            .all(|&sample| sample == 0.0)
    );
}
