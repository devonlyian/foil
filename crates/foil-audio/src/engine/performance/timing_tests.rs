//! Measured microphone-to-output latency, checked against the PCM really played and against
//! every source of timing that must not count.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use cpal::{InputStreamTimestamp, StreamInstant};
use foil_project::session::{
    ChannelId,
    live::{
        Analysis, LiveMedia, LiveSong, MediaDigest, MediaKind, PitchEngine, TalkPreset, VocalPreset,
    },
};

use super::*;
use crate::{
    BufferChoice, InputChoice, InputRoute, InputSetup, OutputChoice, TrackInput,
    live::{LiveCommand, LiveMix, LiveRender, LiveStatus, PreparedSong, PreparedTalk},
    plugin::Cancellation,
    recording::{Capture, DenseRoute, Monitor, MonitorMask},
};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
/// From a callback's start to its first frame leaving the converter.
const OUTPUT_DELAY_NS: u64 = 3_000_000;
/// The rise of the microphone signal per captured frame, so a played sample tells its age.
const STEP: f32 = 1e-5;

fn ns(frame: u64, rate: u32) -> u64 {
    frame * 1_000_000_000 / u64::from(rate)
}

fn talk(rate: u32, block: usize) -> PreparedTalk {
    let preset = VocalPreset::Talk(TalkPreset::new(Vec::new(), 0.0).unwrap());
    PreparedTalk::prepare(&preset, rate, block, true, &Cancellation::default()).unwrap()
}

/// A dry song at unity, without a backing.
fn song(rate: u32, block: usize, pitch: PitchEngine) -> Box<PreparedSong> {
    let media = LiveMedia::new(
        MediaDigest([0x7a; 32]),
        MediaKind::Wav,
        rate,
        u64::from(rate),
        Analysis::default(),
    )
    .unwrap();
    let song = LiveSong::new("Song", media).unwrap();
    let preset = song.preset().clone().with_pitch(pitch).unwrap();
    let song = song.with_preset(preset);
    let cancel = Cancellation::default();
    Box::new(PreparedSong::prepare(&song, 1, rate, block, true, &[], &cancel).unwrap())
}

/// Plays a quarter second and compares every reading with the age of the input sample that the
/// PCM shows was played. Input blocks arrive only once complete, as from a converter, and the
/// output timestamps jitter, so only the block that played a sample can time it.
fn readings_match_the_pcm(rate: u32, input: usize, output: usize, sung: Option<PitchEngine>) {
    let (mut engine, mut device) = AudioEngine::with_manual_output(rate).unwrap();
    let status = engine.poll();
    let choice = OutputChoice {
        id: status.catalog.devices[0].id.clone(),
        rate_hz: rate,
        buffer: BufferChoice::Fixed(output as u32),
    };
    let microphone = InputChoice::new(
        status.input_catalog.devices[0].id.clone(),
        1,
        BufferChoice::Fixed(input as u32),
    );
    let mut live = engine.enter_live(choice, talk(rate, output)).unwrap();
    if let Some(pitch) = sung.clone() {
        live.submit(LiveCommand::Cue(song(rate, output, pitch)))
            .unwrap();
    } else {
        live.set_talk(true);
    }
    live.submit(LiveCommand::SetMic(Some((microphone, InputRoute::Mono(0)))))
        .unwrap();
    device.pump();

    let mut captured = 0;
    let mut samples = vec![0.0; input];
    let mut out = vec![0.0; output * 2];
    let mut played = Vec::new();
    let mut readings = Vec::new();
    while played.len() < rate as usize / 4 {
        let start = played.len() as u64;
        while captured + input as u64 <= start {
            for (frame, sample) in (captured..).zip(&mut samples) {
                *sample = frame as f32 * STEP;
            }
            device.capture_at(&samples, 1, ns(captured, rate));
            captured += input as u64;
        }
        let jitter = start / output as u64 % 3 * 400_000;
        device.render_at(&mut out, 2, ns(start, rate) + OUTPUT_DELAY_NS + jitter);
        device.pump();
        played.extend(out.iter().step_by(2).copied());
        let status = engine.poll().live.expect("Live owns the output");
        if let Some(measured) = status.measured_latency {
            readings.push((start, status.latency_frames as u64, jitter, measured));
        }
    }

    let mut checked = 0;
    for &(start, delay, jitter, measured) in &readings {
        // The rack and limiter delay the first input sample of each block by `delay` frames,
        // so this block plays that of the block `delay / output` earlier.
        let at = start + delay % output as u64;
        let sample = played[at as usize];
        let captured_ns = f64::from(sample) / f64::from(STEP) * 1e9 / f64::from(rate);
        let expected = (ns(at, rate) + OUTPUT_DELAY_NS + jitter) as f64 - captured_ns;
        assert!(
            (measured.as_nanos() as f64 - expected).abs() < 500.0,
            "{rate} Hz, {input}/{output}, sung {sung:?}, frame {start}: {measured:?} != {expected} ns",
        );
        checked += 1;
    }
    assert!(checked > 20, "only {checked} readings");
}

#[test]
fn live_measured_latency_is_the_age_of_the_input_the_output_played() {
    for rate in [44_100, 48_000] {
        for (input, output, sung) in [
            (32, 32, None),
            (32, 256, Some(PitchEngine::None)),
            (256, 32, None),
            (64, 128, Some(PitchEngine::None)),
            (256, 256, None),
            // The corrector's delay counts, also while its scene leaves it off.
            (64, 128, Some(PitchEngine::BuiltIn)),
        ] {
            readings_match_the_pcm(rate, input, output, sung);
        }
    }
}

/// The callback half alone, where each side's timing can be spoiled.
struct Callback {
    render: LiveRender,
    port: RenderPort,
    switches: Arc<LiveSwitches>,
    capture: Capture,
    mask: Arc<MonitorMask>,
    origin: Instant,
    at: u64,
    /// Frames each callback carries.
    frames: usize,
    /// How far each device's timestamps have jumped ahead of the frame count.
    input_slip_ns: u64,
    output_slip_ns: u64,
}

#[derive(Clone, Copy)]
enum Input {
    Timed,
    Estimated,
    Missing,
}

impl Callback {
    fn new() -> Self {
        let (mut engine, _device) = AudioEngine::with_manual_output(RATE).unwrap();
        let catalog = engine.poll().input_catalog.clone();
        let choice = InputChoice::new(
            catalog.devices[0].id.clone(),
            1,
            BufferChoice::Fixed(BLOCK as u32),
        );
        let config = crate::resolve_input(&catalog, &choice, RATE).unwrap();
        let route = InputRoute::Mono(0);
        let setup = InputSetup::new(
            choice,
            vec![TrackInput::new(ChannelId::Vocal, route, false, true)],
            0,
        );
        let origin = Instant::now();
        let (capture, mut pipes) = Capture::new(&config, &setup, false, origin).unwrap();
        let mut routes = [None; MAX_TRACKS];
        routes[0] = DenseRoute::resolve(route, &pipes);
        let mask: Arc<MonitorMask> = Arc::default();
        mask.set([1, 0]);
        let monitor = Monitor::new(
            pipes.monitor.take().unwrap(),
            Arc::clone(capture.telemetry()),
            Arc::default(),
            Arc::clone(&mask),
            routes,
            (1, RATE),
        );
        let switches: Arc<LiveSwitches> = Arc::default();
        switches.set_talk(true);
        let (render, mut port) = LiveRender::new(RATE, talk(RATE, BLOCK), Arc::clone(&switches));
        assert!(
            port.send(RenderCommand::Mic(Some(Box::new(monitor))))
                .is_ok()
        );
        Self {
            render,
            port,
            switches,
            capture,
            mask,
            origin,
            at: 0,
            frames: BLOCK,
            input_slip_ns: 0,
            output_slip_ns: 0,
        }
    }

    fn playback_ns(&self) -> i64 {
        (ns(self.at, RATE) + OUTPUT_DELAY_NS + self.output_slip_ns) as i64
    }

    /// One input callback of the given kind, then one output callback.
    fn step(&mut self, input: Input, timestamp: Option<(i64, bool)>) -> LiveStatus {
        let samples = vec![0.1_f32; self.frames];
        match input {
            Input::Timed => {
                let captured = ns(self.at, RATE) + self.input_slip_ns;
                self.capture.capture_manual(&samples, 1, captured);
            }
            Input::Estimated => self.capture.capture_device(
                &samples,
                InputStreamTimestamp {
                    callback: StreamInstant::ZERO,
                    capture: StreamInstant::ZERO,
                },
                self.origin + Duration::from_nanos(ns(self.at, RATE)),
            ),
            Input::Missing => {}
        }
        let mut out = vec![0.0_f32; self.frames * 2];
        self.render
            .render_into(&mut out, 2, |sample| sample, &|| false, timestamp);
        self.at += self.frames as u64;
        self.port.poll()
    }

    /// Long enough for the monitor to drain or refill and for every ramp to end.
    fn run(&mut self, input: Input) -> LiveStatus {
        for _ in 0..15 {
            self.timed(input);
        }
        self.timed(input)
    }

    /// One pair of callbacks with both timestamps reported.
    fn timed(&mut self, input: Input) -> LiveStatus {
        self.step(input, Some((self.playback_ns(), false)))
    }

    #[track_caller]
    fn expect_measured(&mut self) -> Duration {
        let measured = self.run(Input::Timed).measured_latency;
        match measured {
            Some(latency) if latency > Duration::from_nanos(OUTPUT_DELAY_NS) => latency,
            _ => panic!("{measured:?}"),
        }
    }
}

/// The monitor trims its resampling ratio by parts in a hundred thousand.
#[track_caller]
fn assert_latency(measured: Duration, expected: Duration) {
    assert!(
        measured.abs_diff(expected) < Duration::from_micros(50),
        "{measured:?} != {expected:?}",
    );
}

#[test]
fn live_measured_latency_starts_over_after_a_gap_in_the_output_timestamps() {
    const GAP: Duration = Duration::from_millis(10);
    let mut callback = Callback::new();
    let before = callback.expect_measured();
    callback.output_slip_ns += GAP.as_nanos() as u64;
    assert_eq!(callback.timed(Input::Timed).measured_latency, None);
    assert_latency(callback.expect_measured(), before + GAP);
    // Timestamps running backwards are a gap as well.
    callback.output_slip_ns -= GAP.as_nanos() as u64;
    assert_eq!(callback.timed(Input::Timed).measured_latency, None);
    assert_latency(callback.expect_measured(), before);
}

#[test]
fn live_measured_latency_starts_over_after_a_gap_in_the_capture_timestamps() {
    const GAP: Duration = Duration::from_millis(6);
    let mut callback = Callback::new();
    callback.output_slip_ns = GAP.as_nanos() as u64;
    let before = callback.expect_measured();
    callback.input_slip_ns = GAP.as_nanos() as u64;
    // The jump reaches the output once the monitor has queued its way to it.
    let discarded = (0..8)
        .filter(|_| callback.timed(Input::Timed).measured_latency.is_none())
        .count();
    assert!(discarded > 0, "the jump was measured across");
    assert_latency(callback.expect_measured(), before - GAP);
}

#[test]
fn live_measured_latency_is_held_over_blocks_that_play_no_timed_frame() {
    let mut callback = Callback::new();
    // A callback this long renders as a whole block and a short one, shorter than the delay.
    callback.frames = 300;
    callback.expect_measured();
    for _ in 0..8 {
        assert!(callback.timed(Input::Timed).measured_latency.is_some());
    }
}

#[test]
fn live_measured_latency_rejects_timing_the_devices_did_not_report() {
    let mut callback = Callback::new();
    callback.expect_measured();
    let now = callback.playback_ns();
    for timestamp in [
        // Estimated by the output, not reported at all, before the capture, and absurdly late.
        Some((now, true)),
        None,
        Some((0, false)),
        Some((now + 5_000_000_000, false)),
    ] {
        assert_eq!(
            callback.step(Input::Timed, timestamp).measured_latency,
            None,
            "{timestamp:?}",
        );
    }
    callback.expect_measured();
    assert_eq!(callback.run(Input::Estimated).measured_latency, None);
    callback.expect_measured();
}

#[test]
fn live_measured_latency_needs_a_microphone_that_is_heard() {
    let mut callback = Callback::new();
    callback.expect_measured();
    // The input stops arriving: nothing already measured may be repeated.
    assert_eq!(callback.run(Input::Missing).measured_latency, None);
    callback.expect_measured();
    // Talk released with no song: the microphone reaches no output.
    callback.switches.set_talk(false);
    assert_eq!(callback.run(Input::Timed).measured_latency, None);
    callback.switches.set_talk(true);
    callback.expect_measured();
    callback.mask.set([0; 2]);
    assert_eq!(callback.run(Input::Timed).measured_latency, None);
    callback.mask.set([1, 0]);
    callback.expect_measured();
    assert!(callback.port.send(RenderCommand::Mic(None)).is_ok());
    assert_eq!(callback.run(Input::Timed).measured_latency, None);
}

#[test]
fn live_status_reports_the_bypass_of_the_song_in_use() {
    let mut callback = Callback::new();
    let prepared = song(RATE, BLOCK, PitchEngine::None);
    let mix = LiveMix {
        bypass: 0b10,
        ..prepared.mix()
    };
    assert_eq!(callback.run(Input::Timed).bypass, 0);
    assert!(callback.port.send(RenderCommand::Cue(prepared)).is_ok());
    assert!(callback.port.send(RenderCommand::Mix(mix)).is_ok());
    assert_eq!(callback.run(Input::Timed).bypass, 0b10);
}
