//! Devices that go away and come back during Live, judged by the PCM played and the streams
//! opened. The backing and the microphone are constants of different levels.

use std::{fs::File, time::Duration};

use foil_project::session::live::{
    Analysis, LiveMedia, LiveSong, MediaDigest, MediaKind, TalkPreset, VocalPreset,
};

use super::*;
use crate::{
    BufferChoice, DeviceCatalog, InputChoice, InputRoute, ManualOutput, OutputChoice,
    live::{
        LiveCommand, LiveHandle, LivePlayback, LiveStatus, PreparedSong, PreparedTalk,
        prepare_backing,
    },
    plugin::Cancellation,
};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
const SONG_FRAMES: u64 = 4 * 48_000;
const BACKING: f32 = 0.25;
const MIC: f32 = 0.1;
/// Longer than the 10 ms ramps.
const SETTLE: usize = 16;

fn ns(frame: u64) -> u64 {
    frame * 1_000_000_000 / u64::from(RATE)
}

fn talk() -> PreparedTalk {
    let preset = VocalPreset::Talk(TalkPreset::new(Vec::new(), 0.0).unwrap());
    PreparedTalk::prepare(&preset, RATE, BLOCK, true, &Cancellation::default()).unwrap()
}

struct Rig {
    engine: AudioEngine,
    device: ManualOutput,
    handle: LiveHandle,
    /// The manual clock, in frames.
    at: u64,
    _directory: tempfile::TempDir,
}

impl Rig {
    /// Live entered with one prepared song; no device is open yet.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("backing.wav");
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
            .write_frames(&vec![[BACKING; 2]; SONG_FRAMES as usize])
            .unwrap();
        writer.finish().unwrap();
        let media = LiveMedia::new(
            MediaDigest([0xc3; 32]),
            MediaKind::Wav,
            RATE,
            SONG_FRAMES,
            Analysis::default(),
        )
        .unwrap();
        let song = LiveSong::new("Song", media).unwrap();

        let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
        let output = OutputChoice {
            id: engine.poll().catalog.devices[0].id.clone(),
            rate_hz: RATE,
            buffer: BufferChoice::Fixed(BLOCK as u32),
        };
        let mut handle = engine.enter_live(output, talk()).unwrap();
        device.pump();
        let mut prepared =
            PreparedSong::prepare(&song, 1, RATE, BLOCK, true, &[], &Cancellation::default())
                .unwrap();
        let backing = prepare_backing(File::open(&path).unwrap(), &song, RATE, &|| false).unwrap();
        prepared.set_backing(backing).unwrap();
        handle.submit(LiveCommand::Cue(Box::new(prepared))).unwrap();
        device.pump();
        Self {
            engine,
            device,
            handle,
            at: 1024,
            _directory: directory,
        }
    }

    fn submit(&mut self, command: LiveCommand) {
        self.handle.submit(command).unwrap();
        self.device.pump();
    }

    fn mic_on(&mut self) {
        let device = self.engine.poll().input_catalog.devices[0].id.clone();
        let choice = InputChoice::new(device, 1, BufferChoice::Fixed(BLOCK as u32));
        self.submit(LiveCommand::SetMic(Some((choice, InputRoute::Mono(0)))));
        // The monitor starts from two queued capture blocks.
        for behind in [2, 1] {
            self.device
                .capture_at(&[MIC; BLOCK], 1, ns(self.at - behind * BLOCK as u64));
        }
    }

    /// Runs callbacks while a connected microphone would deliver, returning the last block.
    fn run(&mut self, blocks: usize) -> [f32; BLOCK * 2] {
        let mut out = [0.0; BLOCK * 2];
        for _ in 0..blocks {
            self.device.capture_at(&[MIC; BLOCK], 1, ns(self.at));
            out = self.output_block();
        }
        out
    }

    /// One output callback; the input does not call back.
    fn output_block(&mut self) -> [f32; BLOCK * 2] {
        let mut out = [0.0; BLOCK * 2];
        self.device.render_at(&mut out, 2, ns(self.at));
        self.at += BLOCK as u64;
        self.device.pump();
        self.device.pump_effects();
        out
    }

    fn list(&mut self, outputs: Option<DeviceCatalog>, inputs: Option<DeviceCatalog>) {
        self.device.set_output_listing(outputs);
        self.device.set_input_listing(inputs);
        self.engine.refresh_outputs();
        self.engine.refresh_inputs();
        self.device.pump();
    }

    fn status(&mut self) -> LiveStatus {
        self.engine.poll().live.expect("Live owns the output")
    }

    fn starts(&self) -> (usize, usize) {
        (self.device.output_starts(), self.device.input_starts())
    }
}

#[track_caller]
fn assert_level(out: &[f32], level: f32) {
    assert!(
        out.iter().all(|sample| (sample - level).abs() < 2e-4),
        "expected {level}, got {:?}..",
        &out[..4],
    );
}

/// Device lists that no longer describe the open device: a driver that omits what it has in
/// use, a failed or empty enumeration and another configuration.
fn unhelpful(listed: &DeviceCatalog) -> [DeviceCatalog; 4] {
    let omitted = DeviceCatalog {
        devices: listed.devices[1..].to_vec(),
        default_id: None,
        enumeration_error: None,
    };
    let failed = DeviceCatalog {
        enumeration_error: Some("The device list is unavailable.".into()),
        ..DeviceCatalog::default()
    };
    let mut reconfigured = listed.clone();
    for config in &mut reconfigured.devices[0].configs {
        (config.min_rate_hz, config.max_rate_hz) = (44_100, 44_100);
    }
    [omitted, failed, DeviceCatalog::default(), reconfigured]
}

#[test]
fn live_running_streams_survive_device_lists_that_no_longer_describe_them() {
    for case in 0..4 {
        let mut rig = Rig::new();
        rig.mic_on();
        rig.submit(LiveCommand::Play);
        assert_level(&rig.run(SETTLE), BACKING + MIC);
        let starts = rig.starts();
        let listed = rig.engine.poll();

        rig.list(
            Some(unhelpful(&listed.catalog)[case].clone()),
            Some(unhelpful(&listed.input_catalog)[case].clone()),
        );
        assert_level(&rig.run(SETTLE), BACKING + MIC);
        rig.submit(LiveCommand::Pause);
        assert_level(&rig.run(SETTLE), MIC);
        rig.submit(LiveCommand::Play);
        assert_level(&rig.run(SETTLE), BACKING + MIC);

        let status = rig.status();
        assert!(rig.handle.is_alive(), "case {case}");
        assert!(status.mic_on, "case {case}");
        assert_eq!((status.error, status.input_error), (None, None));
        assert_eq!(rig.starts(), starts, "case {case}");
    }
}

#[test]
fn live_the_microphone_can_be_turned_on_again_on_an_unlisted_open_output() {
    let mut rig = Rig::new();
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let starts = rig.starts();
    let listed = rig.engine.poll().catalog;

    rig.list(Some(unhelpful(&listed)[0].clone()), None);
    rig.submit(LiveCommand::SetMic(None));
    assert_level(&rig.run(SETTLE), BACKING);
    rig.mic_on();
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    assert_eq!(rig.starts(), (starts.0, starts.1 + 1));
}

#[test]
fn live_an_output_stream_error_ends_the_session_and_its_return_restores_nothing() {
    let mut rig = Rig::new();
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    let starts = rig.starts();

    rig.device.set_output_plugged(false);
    rig.device.disconnect_output();
    rig.device.pump();
    assert_level(&rig.run(SETTLE), 0.0);
    assert!(!rig.handle.is_alive());
    assert!(rig.status().error.is_some());

    rig.device.set_output_plugged(true);
    rig.engine.refresh_outputs();
    rig.device.pump();
    assert_level(&rig.run(SETTLE), 0.0);
    assert!(!rig.handle.is_alive());
    assert!(rig.handle.submit(LiveCommand::Play).is_err());
    assert_eq!(rig.starts(), starts);
}

#[test]
fn live_input_and_output_failing_together_leave_a_dead_port_and_no_stream() {
    for stalled in [false, true] {
        let mut rig = Rig::new();
        rig.mic_on();
        rig.submit(LiveCommand::Play);
        assert_level(&rig.run(SETTLE), BACKING + MIC);
        let starts = rig.starts();

        if stalled {
            rig.device.advance_heartbeat_clock(Duration::ZERO);
            rig.run(1);
            rig.device.advance_heartbeat_clock(Duration::from_secs(2));
        } else {
            rig.device.disconnect_input();
            rig.device.disconnect_output();
        }
        rig.device.pump();
        assert_level(&rig.run(SETTLE), 0.0);
        let status = rig.status();
        assert!(
            !rig.handle.is_alive() && !status.mic_on,
            "stalled: {stalled}"
        );
        assert!(status.error.is_some_and(|error| error.contains("output")));

        for command in [
            LiveCommand::Play,
            LiveCommand::Stop,
            LiveCommand::SetMic(None),
        ] {
            assert!(rig.handle.submit(command).is_err());
        }
        rig.handle.set_talk(true);
        rig.list(None, None);
        assert_level(&rig.run(SETTLE), 0.0);
        assert!(rig.status().error.is_some());
        assert_eq!(rig.starts(), starts);
    }
}

#[test]
fn live_heartbeats_end_only_the_stream_that_stopped_calling_back() {
    let mut rig = Rig::new();
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    let listed = rig.engine.poll().input_catalog;
    rig.device.advance_heartbeat_clock(Duration::ZERO);
    rig.run(1);

    // Callbacks that keep coming outlast an empty list, however long they run.
    rig.list(
        Some(DeviceCatalog::default()),
        Some(DeviceCatalog::default()),
    );
    for _ in 0..4 {
        rig.device
            .advance_heartbeat_clock(Duration::from_millis(1500));
        assert_level(&rig.run(1), BACKING + MIC);
    }
    assert!(rig.handle.is_alive() && rig.status().mic_on);

    rig.device.advance_heartbeat_clock(Duration::from_secs(2));
    rig.output_block();
    let status = rig.status();
    assert!(rig.handle.is_alive() && !status.mic_on);
    assert!(status.input_error.is_some() && status.error.is_none());
    assert_eq!(status.state, LivePlayback::Playing);
    assert_level(&rig.run(SETTLE), BACKING);

    rig.list(None, Some(DeviceCatalog::clone(&listed)));
    rig.mic_on();
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    rig.device.advance_heartbeat_clock(Duration::from_secs(2));
    rig.device.capture_at(&[MIC; BLOCK], 1, ns(rig.at));
    rig.device.pump();
    assert!(!rig.handle.is_alive());
    assert!(rig.status().error.is_some());
    assert_level(&rig.run(SETTLE), 0.0);
}

#[test]
fn live_an_output_gone_before_the_first_play_opens_nothing_else() {
    for refreshed in [false, true] {
        let mut rig = Rig::new();
        let starts = rig.starts();
        rig.device.set_output_plugged(false);
        if refreshed {
            rig.engine.refresh_outputs();
        }
        rig.submit(LiveCommand::Play);
        assert_level(&rig.run(SETTLE), 0.0);
        assert!(!rig.handle.is_alive(), "refreshed: {refreshed}");
        assert!(rig.status().error.is_some());
        // The second synthetic output was listed all along.
        assert_eq!(rig.starts(), starts);
    }
}

#[test]
fn live_a_lost_microphone_leaves_the_backing_and_reopens_only_when_asked() {
    let mut rig = Rig::new();
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    let starts = rig.starts();
    let before = rig.status().position_frames;

    rig.device.set_inputs_plugged(false);
    rig.device.disconnect_input();
    rig.device.pump();
    assert_level(&rig.run(SETTLE), BACKING);
    let status = rig.status();
    assert!(!status.mic_on && status.input_error.is_some());
    assert_eq!(status.state, LivePlayback::Playing);
    assert!(status.position_frames > before);

    rig.device.set_inputs_plugged(true);
    rig.engine.refresh_inputs();
    rig.device.pump();
    // Talk does not arm a microphone that came back.
    rig.handle.set_talk(true);
    assert_level(&rig.run(SETTLE), BACKING);
    assert_eq!(rig.starts(), starts);
    rig.handle.set_talk(false);

    rig.mic_on();
    assert_level(&rig.run(SETTLE), BACKING + MIC);
    assert_eq!(rig.starts(), (starts.0, starts.1 + 1));
}

#[test]
fn live_panic_stays_latched_across_a_device_coming_back() {
    let mut rig = Rig::new();
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let starts = rig.starts();
    rig.engine.panic_output();
    rig.device.set_output_plugged(false);
    rig.engine.refresh_outputs();
    rig.device.pump();
    rig.device.set_output_plugged(true);
    rig.engine.refresh_outputs();
    rig.device.pump();
    assert!(rig.engine.poll().panic_latched);
    assert_level(&rig.run(SETTLE), 0.0);
    assert_eq!(rig.starts(), starts);
}
