use std::io::{Seek, SeekFrom};

use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
use foil_project::session::live::{Analysis, LiveMedia, LiveSet, MediaDigest, MediaKind};

use super::*;
use crate::live::prepare_backing;

const RATE: u32 = 48_000;
const BACKING: f32 = 0.25;
const MIC: f32 = 0.1;

struct Rig {
    render: LiveRender,
    port: RenderPort,
    switches: Arc<LiveSwitches>,
}

impl Rig {
    fn new() -> Self {
        let set = LiveSet::new("set").unwrap();
        let talk = PreparedTalk::prepare(set.talk(), RATE, 256, true, &Cancellation::default());
        let switches = Arc::new(LiveSwitches::default());
        let (render, port) = LiveRender::new(RATE, talk.unwrap(), Arc::clone(&switches));
        Self {
            render,
            port,
            switches,
        }
    }

    fn send(&mut self, command: RenderCommand) {
        assert!(self.port.send(command).is_ok());
    }

    /// Cues a constant backing of `frames`, told apart by `id`.
    fn cue(&mut self, id: u8, generation: u64, frames: u64) -> (LiveSong, SongId) {
        let mut file = tempfile::tempfile().unwrap();
        let spec = WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: frames,
        };
        let mut writer = WavWriter::new(&mut file, spec).unwrap();
        writer
            .write_frames(&vec![[BACKING; 2]; frames as usize])
            .unwrap();
        writer.finish().unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let media = LiveMedia::new(
            MediaDigest([id; 32]),
            MediaKind::Wav,
            RATE,
            frames,
            Analysis::default(),
        )
        .unwrap();
        let song = LiveSong::new("song", media).unwrap();
        let mut prepared = PreparedSong::prepare(
            &song,
            generation,
            RATE,
            256,
            true,
            &[],
            &Cancellation::default(),
        )
        .unwrap();
        prepared
            .set_backing(prepare_backing(file, &song, RATE, &|| false).unwrap())
            .unwrap();
        self.send(RenderCommand::Cue(Box::new(prepared)));
        let id = song.id();
        (song, id)
    }

    /// Renders whole blocks and returns the left channel of the last one.
    fn run(&mut self, blocks: usize) -> Vec<f32> {
        let mut out = [0.0_f32; 2 * BLOCK_FRAMES];
        for _ in 0..blocks {
            self.render.pump_effects();
            out.fill(0.0);
            self.render
                .render_into(&mut out, 2, |sample| sample, &|| false);
        }
        out.iter().step_by(2).copied().collect()
    }

    fn assert_level(&mut self, level: f32) {
        let out = self.run(20);
        assert!(
            out.iter().all(|sample| (sample - level).abs() < 1e-3),
            "expected {level}, got {:?}",
            &out[..4]
        );
    }
}

#[test]
fn talk_is_heard_without_a_song_and_releasing_it_is_silent() {
    let mut rig = Rig::new();
    rig.render.test_mic = Some(MIC);
    rig.assert_level(0.0);
    rig.switches.set_talk(true);
    rig.assert_level(MIC);
    assert!(rig.port.poll().talk);
    rig.switches.set_talk(false);
    rig.assert_level(0.0);
    assert!(!rig.port.poll().talk);
}

#[test]
fn backing_waits_for_play_and_stays_on_its_song_after_the_end() {
    let mut rig = Rig::new();
    let (_, id) = rig.cue(1, 1, 24_000);
    rig.assert_level(0.0);
    assert_eq!(rig.port.poll().state, LivePlayback::Ready);
    rig.send(RenderCommand::Play { generation: 1 });
    rig.assert_level(BACKING);
    rig.run(100);
    rig.assert_level(0.0);
    let status = rig.port.poll();
    assert_eq!(status.song, Some(id));
    assert_eq!(status.state, LivePlayback::Ready);
    assert_eq!(status.position_frames, 0);
}

#[test]
fn a_stop_discards_a_play_queued_before_it() {
    let mut rig = Rig::new();
    rig.cue(2, 1, 48_000);
    rig.run(4);
    rig.send(RenderCommand::Play { generation: 1 });
    rig.switches.stop();
    rig.assert_level(0.0);
    assert_eq!(rig.port.poll().state, LivePlayback::Ready);
}

#[test]
fn cueing_another_song_stops_the_backing_and_waits_for_its_own_play() {
    let mut rig = Rig::new();
    rig.cue(3, 1, 96_000);
    rig.run(4);
    rig.send(RenderCommand::Play { generation: 1 });
    rig.assert_level(BACKING);
    let (_, second) = rig.cue(4, 2, 96_000);
    rig.run(8);
    // A control for the replaced cue changes nothing.
    rig.send(RenderCommand::Play { generation: 1 });
    rig.assert_level(0.0);
    let status = rig.port.poll();
    assert_eq!((status.song, status.generation), (Some(second), 2));
    assert_eq!(status.state, LivePlayback::Ready);
    rig.send(RenderCommand::Play { generation: 2 });
    rig.assert_level(BACKING);
}

#[test]
fn releasing_talk_returns_to_the_cued_songs_voice() {
    let mut rig = Rig::new();
    rig.render.test_mic = Some(MIC);
    let (song, _) = rig.cue(5, 1, 48_000);
    let preset = song.preset();
    let mut scene = preset.scene(preset.initial_scene()).unwrap().clone();
    scene.mic_db = -20.0;
    rig.send(RenderCommand::Mix(LiveMix::scene(1, preset, &scene)));
    rig.assert_level(MIC / 10.0);
    rig.switches.set_talk(true);
    rig.assert_level(MIC);
    rig.switches.set_talk(false);
    rig.assert_level(MIC / 10.0);
}
