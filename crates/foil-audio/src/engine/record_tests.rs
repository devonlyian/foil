use std::{path::Path, time::SystemTime};

use super::*;
use crate::{
    BufferChoice, InputRoute, RecordSchedule, RecordingDestination, RecordingEnd, RecordingPhase,
    TrackInput,
};
use foil_dsp::wav::WavReader;
use foil_project::session::{
    ChannelId, Command, DeviceId, ImportBatch, PcmFormat, Placement, SourceInfo,
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
    effects::{BuiltInEffect, MASTERING_LIMITER},
    routing::{RoutingEdit, RoutingOp},
};

struct RecordingDriver {
    engine: AudioEngine,
    device: ManualOutput,
    session: Session,
    dir: tempfile::TempDir,
    rate_hz: u32,
    channels: usize,
    input_frame: u64,
    output_frame: u64,
    input_shift_ns: u64,
    drift_ppm: i32,
    jitter_ns: i64,
}

impl RecordingDriver {
    fn new(rate_hz: u32, channels: usize) -> Self {
        let (engine, device) = AudioEngine::with_manual_output(rate_hz).unwrap();
        let mut session = Session::empty();
        for _ in 0..if channels == 3 { 2 } else { 1 } {
            session.execute(Command::AddAudioTrack).unwrap();
        }
        Self {
            engine,
            device,
            session,
            dir: tempfile::tempdir().unwrap(),
            rate_hz,
            channels,
            input_frame: 0,
            output_frame: 0,
            input_shift_ns: 0,
            drift_ppm: 0,
            jitter_ns: 0,
        }
    }

    fn setup(&mut self, correction: i32, monitor: bool) -> InputSetup {
        let catalog = self.engine.poll().input_catalog;
        let id = catalog
            .devices
            .iter()
            .find(|device| {
                device
                    .configs
                    .iter()
                    .any(|config| usize::from(config.channels) == self.channels)
            })
            .unwrap()
            .id
            .clone();
        let choice = InputChoice::new(id, self.channels as u16, BufferChoice::Default);
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
            .enumerate()
            .map(|(index, channel)| {
                TrackInput::new(
                    channel.id(),
                    if index == 0 {
                        InputRoute::Mono(0)
                    } else {
                        InputRoute::Stereo(1, 2)
                    },
                    true,
                    monitor,
                )
            })
            .collect();
        InputSetup::new(choice, tracks, correction)
    }

    fn plan(&mut self, setup: InputSetup, schedule: RecordSchedule) -> RecordingPlan {
        self.engine.set_project(&self.session).unwrap();
        RecordingPlan::new(
            &self.session,
            setup,
            schedule,
            RecordingDestination::new(self.dir.path().join("recovery"), None),
        )
        .unwrap()
    }

    fn time(&self, frame: u64) -> Time {
        Time::from_frames(frame, self.rate_hz).unwrap()
    }

    fn start(
        &mut self,
        correction: i32,
        schedule: RecordSchedule,
        sample: impl Fn(u64, usize) -> f32,
    ) -> RecordingId {
        let setup = self.setup(correction, false);
        let plan = self.plan(setup, schedule);
        let id = self.engine.start_recording(plan).unwrap();
        assert_eq!(
            self.engine.poll().recording.phase,
            RecordingPhase::Preparing
        );
        assert!(self.device.pump_recording());
        let prime = (correction.min(0).unsigned_abs() as usize + 1).max(128);
        self.capture(prime, &sample);
        self.pump();
        id
    }

    fn capture(&mut self, frames: usize, sample: &impl Fn(u64, usize) -> f32) {
        let mut input = Vec::with_capacity(frames * self.channels);
        for frame in self.input_frame..self.input_frame + frames as u64 {
            input.extend((0..self.channels).map(|ch| sample(frame, ch)));
        }
        let capture_ns = self.input_shift_ns
            + (u128::from(self.input_frame) * 1_000_000_000 * 1_000_000
                / (u128::from(self.rate_hz) * (1_000_000 + self.drift_ppm) as u128))
                as u64;
        self.device.capture_at(
            &input,
            self.channels,
            capture_ns.saturating_add_signed(self.jitter(self.input_frame)),
        );
        self.input_frame += frames as u64;
    }

    fn pump(&mut self) {
        // Reading and recording workers are separately scheduled in production.
        while self.device.pump() {}
        while self.device.pump_recording() {}
        while self.device.pump() {}
    }

    fn render(&mut self, out: &mut [f32]) {
        let playback_ns =
            (u128::from(self.output_frame) * 1_000_000_000 / u128::from(self.rate_hz)) as u64;
        self.device.render_at(
            out,
            2,
            playback_ns.saturating_add_signed(-self.jitter(self.output_frame)),
        );
        self.output_frame += (out.len() / 2) as u64;
    }

    fn jitter(&self, frame: u64) -> i64 {
        if frame == 0 {
            return 0;
        }
        let noise = frame.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17) % 2001;
        (noise as i64 - 1000) * self.jitter_ns / 1000
    }

    fn drive(
        &mut self,
        frames: usize,
        sample: &impl Fn(u64, usize) -> f32,
        mut inspect: impl FnMut(u64, &[f32]),
    ) {
        let mut out = [0.; 1026];
        let sizes = [1, 63, 128, 257, 513];
        let mut left = frames;
        for size in sizes.into_iter().cycle() {
            if left == 0 {
                break;
            }
            let count = size.min(left);
            self.capture(count, sample);
            self.pump();
            self.render(&mut out[..count * 2]);
            inspect(self.output_frame - count as u64, &out[..count * 2]);
            self.pump();
            left -= count;
        }
    }

    fn finish(&mut self) -> RecordingResult {
        self.pump();
        let result = self
            .engine
            .take_recording_result()
            .expect("manual recording finalized");
        assert_eq!(self.engine.poll().recording.phase, RecordingPhase::Idle);
        assert!(self.engine.take_recording_result().is_none());
        result
    }
}

fn wav_samples(path: &Path) -> Vec<f32> {
    let mut wav = WavReader::open(path).unwrap();
    let info = *wav.info();
    let mut samples = vec![0.; info.frame_count as usize * usize::from(info.channels)];
    assert_eq!(
        wav.read_at(0, &mut samples).unwrap() as u64,
        info.frame_count
    );
    samples
}

fn free() -> RecordSchedule {
    RecordSchedule::new(Time::ZERO, None, None, 0, false)
}

#[test]
fn recording_aligns_dry_input_on_the_actual_output_clock() {
    for (rate_hz, correction, shift_ns, expected) in [
        (48_000, 48, 10_000_000, 432),
        (48_000, -48, 0, 48),
        (44_100, 48, 10_000_000, 393),
        (48_000, 48, 0, 0),
    ] {
        let mut driver = RecordingDriver::new(rate_hz, 1);
        driver.input_shift_ns = shift_ns;
        // For the negative aligned position, put a second marker exactly at frame zero.
        let sample = |frame, _| {
            if frame == 0 || shift_ns == 0 && correction == 48 && frame == 48 {
                0.75
            } else {
                0.
            }
        };
        let id = driver.start(correction, free(), sample);
        driver.drive(1_024, &sample, |_, output| {
            assert!(output.iter().all(|&sample| sample == 0.))
        });
        driver.engine.stop();
        driver.engine.stop_recording();
        let result = driver.finish();
        assert_eq!(result.id, id);
        assert_eq!(result.end, RecordingEnd::Stopped);
        assert_eq!(result.common_frames, 1_024);
        assert_eq!(result.passes[0].project_start_frame, 0);
        let samples = wav_samples(&result.files[0].path);
        for (index, sample) in samples.into_iter().enumerate() {
            assert_eq!(sample, if index == expected { 0.75 } else { 0. });
        }
    }
}

#[test]
fn recording_count_in_and_loop_punch_keep_only_full_and_positive_partial_passes() {
    let mut driver = RecordingDriver::new(48_000, 3);
    let schedule = RecordSchedule::new(
        driver.time(13),
        Some(driver.time(0)..driver.time(96_000)),
        Some(driver.time(24_000)..driver.time(72_000)),
        1,
        false,
    );
    let sample = |frame, ch| match ch {
        0 => {
            if [120_003, 216_005, 312_007].contains(&frame) {
                0.75
            } else {
                0.
            }
        }
        1 => 0.125,
        _ => -0.25,
    };
    driver.start(0, schedule, sample);
    let mut clicks = [false; 4];
    driver.drive(96_000, &sample, |start, out| {
        for (frame, [left, right]) in (start..).zip(out.as_chunks::<2>().0) {
            assert_eq!(left, right);
            if frame % 24_000 < 480 {
                clicks[(frame / 24_000) as usize] |= *left != 0.;
            } else {
                assert_eq!(*left, 0.);
            }
        }
    });
    assert_eq!(clicks, [true; 4]);
    let status = driver.engine.poll();
    assert_eq!(status.position(), Time::ZERO);
    assert_eq!(status.recording.recorded_frames, 0);
    driver.drive(228_000, &sample, |_, out| {
        assert!(out.iter().all(|&sample| sample == 0.))
    });
    assert_eq!(driver.engine.poll().position_frames, Some(36_000));
    driver.engine.stop_recording();
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Stopped);
    assert_eq!(result.common_frames, 108_000);
    let actual: Vec<_> = result
        .passes
        .iter()
        .map(|pass| {
            (
                pass.project_start_frame,
                pass.source_start_frame,
                pass.frames,
                result.activates(pass),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (24_000, 0, 48_000, true),
            (24_000, 48_000, 48_000, true),
            (24_000, 96_000, 12_000, false)
        ]
    );
    let mono = wav_samples(&result.files[0].path);
    for (frame, sample) in mono.into_iter().enumerate() {
        assert_eq!(
            sample,
            if [3, 48_005, 96_007].contains(&frame) {
                0.75
            } else {
                0.
            }
        );
    }
    assert!(
        wav_samples(&result.files[1].path)
            .as_chunks::<2>()
            .0
            .iter()
            .all(|&frame| frame == [0.125, -0.25])
    );
    assert_eq!(driver.engine.poll().position_frames, Some(36_000));
}

#[test]
fn recording_punch_boundaries_stop_empty_or_preserve_only_actual_frames() {
    for (stop_at, frames, end) in [
        (23, 0, RecordingEnd::Stopped),
        (24, 0, RecordingEnd::Stopped),
        (25, 1, RecordingEnd::Stopped),
        (155, 131, RecordingEnd::ScheduleEnded),
        (158, 131, RecordingEnd::ScheduleEnded),
    ] {
        let mut driver = RecordingDriver::new(48_000, 1);
        let schedule = RecordSchedule::new(
            driver.time(10_000),
            None,
            Some(driver.time(10_024)..driver.time(10_155)),
            0,
            false,
        );
        let sample = |_, _| -0.25;
        driver.start(0, schedule, sample);
        driver.drive(stop_at, &sample, |_, _| {});
        driver.engine.stop_recording();
        let result = driver.finish();
        assert_eq!(result.end, end);
        assert_eq!(result.common_frames, frames);
        assert_eq!(
            driver.engine.poll().position_frames,
            Some(10_000 + (stop_at as u64).min(155))
        );
        if frames == 0 {
            assert!(
                result.files.is_empty()
                    && result.passes.is_empty()
                    && result.registration.is_none()
            );
            assert!(!result.directory.exists());
        } else {
            assert_eq!(result.passes.len(), 1);
            assert!(result.activates(&result.passes[0]));
            assert_eq!(
                wav_samples(&result.files[0].path),
                vec![-0.25; frames as usize]
            );
        }
    }
}

#[test]
fn recording_stop_and_panic_before_control_does_not_open_a_late_stream() {
    for panic in [false, true] {
        let mut driver = RecordingDriver::new(48_000, 1);
        let setup = driver.setup(0, false);
        let plan = driver.plan(setup, free());
        driver.engine.start_recording(plan).unwrap();
        if panic {
            driver.engine.panic_output();
        } else {
            driver.engine.stop_recording();
        }
        let result = driver.finish();
        assert_eq!(
            result.end,
            if panic {
                RecordingEnd::Panic
            } else {
                RecordingEnd::Stopped
            }
        );
        assert!(!result.directory.exists());
        let status = driver.engine.poll();
        assert!(status.actual_input.is_none() && status.actual.is_none());
        assert_eq!(status.panic_latched, panic);
    }
}

#[test]
fn recording_monitor_uses_track_fader_and_master_without_advancing_stopped_song() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let track = driver.session.channels()[0].id();
    driver
        .session
        .execute(Command::Set(Param::Pan(track), -100.))
        .unwrap();
    driver
        .session
        .execute(Command::Set(Param::Gain(track), -6.))
        .unwrap();
    driver.engine.set_project(&driver.session).unwrap();
    let setup = driver.setup(0, true);
    driver.engine.set_input(Some(setup)).unwrap();
    driver.pump();
    let mut out = [0.; 32];
    driver.capture(128, &|_, _| 0.5);
    driver.capture(128, &|_, _| 0.5);
    driver.render(&mut out);
    let expected = 0.5 * 10_f32.powf(-6. / 20.);
    for frame in out.as_chunks::<2>().0 {
        assert!((frame[0] - expected).abs() < 1e-6);
        assert_eq!(frame[1], 0.);
    }
    let status = driver.engine.poll();
    assert!(status.monitoring);
    assert_eq!(status.position(), Time::ZERO);
    assert_eq!(status.state, PlaybackState::Stopped);
    driver.engine.panic_output();
    driver.render(&mut out);
    assert_eq!(out, [0.; 32]);
    driver.engine.resume_output();
    driver.pump();
    driver.capture(128, &|_, _| 0.5);
    driver.render(&mut out);
    assert_eq!(out, [0.; 32]);
    assert!(driver.engine.poll().actual_input.is_none());
}

fn automation_monitor_driver() -> RecordingDriver {
    let mut driver = RecordingDriver::new(48_000, 1);
    let track = driver.session.channels()[0].id();
    driver.session.execute(Command::SetTempo(120)).unwrap();
    for (param, values) in [
        (Param::Gain(track), [0., -6., 0.]),
        (Param::Pan(track), [100., -100., 100.]),
    ] {
        for (pulse, value) in [0, 960, 1920].into_iter().zip(values) {
            let op =
                AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Linear));
            let edit = AutomationEdit::new(&driver.session, param, op);
            driver.session.execute(Command::Automation(edit)).unwrap();
        }
    }
    driver
}

#[test]
fn stopped_monitor_reads_effect_only_automation_at_the_seek_position() {
    use foil_project::session::{
        effects::BuiltInEffect,
        routing::{RoutingEdit, RoutingOp},
    };

    let mut driver = RecordingDriver::new(48_000, 1);
    let session = &mut driver.session;
    session.execute(Command::SetTempo(120)).unwrap();
    let channel = session.channels()[0].id();
    let effect = BuiltInEffect::Equalizer;
    let op = RoutingOp::Insert {
        channel,
        index: 0,
        unit: effect.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(session, op)))
        .unwrap();
    let device = session.channels()[0].plugins().next().unwrap();
    let parameter = effect.parameter(0).unwrap();
    let param = Param::Effect { device, parameter }.curve();
    for (pulse, value) in [(0, 0.5), (960, 0.375)] {
        let edit = AutomationEdit::plugin(
            session,
            param,
            Arc::new(parameter.description().unwrap()),
            AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Linear)),
        );
        session.execute(Command::Automation(edit)).unwrap();
    }
    driver.engine.set_project(session).unwrap();
    let setup = driver.setup(0, true);
    driver.engine.set_input(Some(setup)).unwrap();
    let anchor = driver.time(24_000);
    driver.engine.seek(anchor);
    driver.pump();
    let sample = |_, _| 0.5;
    driver.capture(128, &sample);
    driver.capture(128, &sample);
    let expected = 0.5 * std::f32::consts::FRAC_1_SQRT_2 * 10_f32.powf(-6. / 20.);
    driver.drive(512, &sample, |_, out| {
        for &value in out {
            assert!((value - expected).abs() < 1e-5, "{value} != {expected}");
        }
    });
    assert_eq!(driver.engine.poll().position(), anchor);
}

#[test]
fn automation_monitor_holds_the_song_anchor_when_stopped_and_during_count_in() {
    for counting_in in [false, true] {
        let mut driver = automation_monitor_driver();
        let setup = driver.setup(0, true);
        let anchor = driver.time(24_000);
        let sample = |_, _| 0.5;
        driver.engine.set_project(&driver.session).unwrap();
        driver.engine.set_input(Some(setup.clone())).unwrap();
        if counting_in {
            let plan = driver.plan(setup, RecordSchedule::new(anchor, None, None, 1, false));
            driver.engine.start_recording(plan).unwrap();
            assert!(driver.device.pump_recording());
        } else {
            driver.engine.seek(anchor);
        }
        driver.pump();
        driver.capture(128, &sample);
        driver.capture(128, &sample);
        let expected = 0.5 * 10_f32.powf(-6. / 20.);
        driver.drive(512, &sample, |_, out| {
            for &[left, right] in out.as_chunks::<2>().0 {
                // Count-in adds the same click to both sides of the left-panned monitor.
                assert!((left - right - expected).abs() < 1e-6);
                if !counting_in {
                    assert_eq!(right, 0.);
                }
            }
        });
        let status = driver.engine.poll();
        assert_eq!(status.position(), anchor);
        if counting_in {
            assert_eq!(status.recording.phase, RecordingPhase::CountingIn(4));
        } else {
            assert!(status.monitoring);
            assert_eq!(status.state, PlaybackState::Stopped);
        }

        driver.engine.panic_output();
        let mut out = [f32::NAN; 32];
        driver.render(&mut out);
        assert_eq!(out, [0.; 32]);
        assert!(driver.engine.poll().panic_latched);
        if counting_in {
            let result = driver.finish();
            assert_eq!(result.end, RecordingEnd::Panic);
            assert!(result.files.is_empty() && result.registration.is_none());
        }
    }
}

#[test]
fn automation_recording_changes_the_monitor_but_not_the_dry_input_file() {
    let mut driver = automation_monitor_driver();
    let setup = driver.setup(0, true);
    let anchor = driver.time(24_000);
    driver.engine.set_project(&driver.session).unwrap();
    driver.engine.set_input(Some(setup.clone())).unwrap();
    let plan = driver.plan(setup, RecordSchedule::new(anchor, None, None, 0, false));
    driver.engine.start_recording(plan).unwrap();
    assert!(driver.device.pump_recording());
    let sample = |_, _| -0.125;
    driver.capture(128, &sample);
    driver.capture(128, &sample);
    driver.pump();
    driver.drive(1024, &sample, |start, out| {
        for (frame, &[left, right]) in (start..).zip(out.as_chunks::<2>().0) {
            let t = frame as f32 / 24_000.;
            let amplitude = -0.125 * 10_f32.powf((-6. + 6. * t) / 20.);
            let (r, l) = (t * std::f32::consts::FRAC_PI_2).sin_cos();
            assert!((left - amplitude * l).abs() < 1e-5, "left at {frame}");
            assert!((right - amplitude * r).abs() < 1e-5, "right at {frame}");
        }
    });
    driver.engine.stop_recording();
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Stopped);
    assert_eq!(result.common_frames, 1024);
    assert_eq!(wav_samples(&result.files[0].path), vec![-0.125; 1024]);
}

#[test]
fn recording_punch_replaces_only_armed_audio_and_keeps_a_dry_file_when_muted() {
    let root = tempfile::tempdir().unwrap();
    let mut driver = RecordingDriver::new(48_000, 1);
    let source_path = root.path().join("source.wav");
    driver.session.execute(Command::Undo).unwrap();
    driver
        .session
        .execute(Command::Import(ImportBatch::new(
            driver.session.origin(),
            driver.session.revision(),
            vec![SourceInfo::new(
                source_path.clone(),
                44 + 512 * 4,
                SystemTime::UNIX_EPOCH,
                48_000,
                2,
                512,
                PcmFormat::I16,
            )],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    let (engine, device) =
        AudioEngine::with_manual_source(48_000, Arc::new(Accompaniment)).unwrap();
    driver.engine = engine;
    driver.device = device;
    let range = driver.time(8)..driver.time(24);
    let schedule = RecordSchedule::new(Time::ZERO, None, Some(range), 0, false);
    let sample = |_, _| -0.125;
    driver.start(0, schedule, sample);
    driver.drive(24, &sample, |start, out| {
        for (frame, samples) in (start..).zip(out.as_chunks::<2>().0) {
            assert_eq!(*samples, if frame < 8 { [0.25; 2] } else { [0.; 2] });
        }
    });
    let result = driver.finish();
    assert_eq!(wav_samples(&result.files[0].path), vec![-0.125; 16]);

    let mut driver = RecordingDriver::new(48_000, 1);
    driver
        .session
        .execute(Command::Mute(ChannelId::Master))
        .unwrap();
    let setup = driver.setup(0, true);
    driver.engine.set_project(&driver.session).unwrap();
    driver.engine.set_input(Some(setup.clone())).unwrap();
    driver.pump();
    let plan = driver.plan(setup, RecordSchedule::new(Time::ZERO, None, None, 0, true));
    driver.engine.start_recording(plan).unwrap();
    driver.device.pump_recording();
    driver.capture(128, &sample);
    driver.pump();
    driver.drive(512, &sample, |_, out| {
        assert!(out.iter().all(|&sample| sample == 0.))
    });
    driver.engine.stop();
    let result = driver.finish();
    assert_eq!(wav_samples(&result.files[0].path), vec![-0.125; 512]);
    assert!(driver.engine.poll().monitoring);
}

#[test]
fn recording_loop_stops_before_on_and_after_the_boundary() {
    for (stop_at, expected) in [
        (23_999, &[23_999][..]),
        (24_000, &[24_000][..]),
        (24_001, &[24_000, 1][..]),
    ] {
        let mut driver = RecordingDriver::new(48_000, 1);
        let schedule = RecordSchedule::new(
            Time::ZERO,
            Some(driver.time(0)..driver.time(24_000)),
            None,
            0,
            false,
        );
        let sample = |_, _| 0.125;
        driver.start(0, schedule, sample);
        driver.drive(stop_at, &sample, |_, _| {});
        driver.engine.stop_recording();
        let result = driver.finish();
        assert_eq!(result.end, RecordingEnd::Stopped);
        let frames: Vec<_> = result.passes.iter().map(|pass| pass.frames).collect();
        assert_eq!(frames, expected);
        assert!(result.activates(&result.passes[0]));
        if let Some(pass) = result.passes.get(1) {
            assert!(!result.activates(pass));
        }
        assert_eq!(
            driver.engine.poll().position_frames,
            Some(stop_at as u64 % 24_000)
        );
    }
}

#[test]
fn recording_count_in_can_cancel_without_creating_a_take() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |_, _| 0.5;
    driver.start(
        0,
        RecordSchedule::new(driver.time(123), None, None, 2, false),
        sample,
    );
    driver.drive(255, &sample, |_, _| {});
    assert_eq!(
        driver.engine.poll().recording.phase,
        RecordingPhase::CountingIn(8)
    );
    driver.engine.stop_recording();
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Stopped);
    assert!(result.files.is_empty() && result.registration.is_none());
    assert!(!result.directory.exists());
    assert_eq!(driver.engine.poll().position_frames, Some(123));
}

#[test]
fn recording_stop_waits_for_corrected_input_only_through_last_committed_frame() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |frame, _| if frame == 755 { 0.75 } else { 0. };
    let id = driver.start(500, free(), sample);
    driver.drive(256, &sample, |_, _| {});
    driver.engine.stop_recording();
    driver.pump();
    assert_eq!(
        driver.engine.poll().recording.phase,
        RecordingPhase::Finalizing
    );
    assert!(driver.engine.take_recording_result().is_none());
    driver.capture(500, &sample);
    driver.pump();
    let setup = driver.setup(500, false);
    let plan = RecordingPlan::new(
        &driver.session,
        setup,
        free(),
        RecordingDestination::new(driver.dir.path().join("recovery"), None),
    )
    .unwrap();
    assert!(matches!(
        driver.engine.start_recording(plan),
        Err(AudioError::RecordingResultPending)
    ));
    let result = driver.finish();
    assert_eq!(result.id, id);
    assert_eq!(result.common_frames, 256);
    assert_eq!(wav_samples(&result.files[0].path)[255], 0.75);
}

#[test]
fn recording_fault_keeps_only_the_prefix_before_the_first_bad_input_frame() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |frame, _| if frame == 145 { f32::NAN } else { 0.25 };
    driver.start(0, free(), sample);
    driver.render(&mut [0.; 512]);
    driver.capture(128, &sample);
    driver.pump();
    let result = driver.finish();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("non-finite")));
    assert_eq!(result.common_frames, 145);
    assert!(!result.files[0].finalized);
    assert!(result.registration.is_some());
    assert!(driver.engine.poll().actual_input.is_none());
}

#[test]
fn recording_drift_keeps_channels_phase_aligned_and_tracks_the_output_clock() {
    const END: usize = 240_000;
    for ppm in [-100, 100] {
        let mut driver = RecordingDriver::new(48_000, 3);
        driver.drift_ppm = ppm;
        let output_pulse = END - 1_024;
        let input_pulse = (output_pulse as f64 * (1. + f64::from(ppm) / 1_000_000.)).round() as u64;
        let sample = |frame, _| {
            if frame == 35 || frame == input_pulse {
                0.75
            } else {
                0.
            }
        };
        driver.start(0, free(), sample);
        driver.drive(END, &sample, |_, _| {});
        driver.engine.stop();
        driver.capture(512, &sample);
        let result = driver.finish();
        assert_eq!(result.end, RecordingEnd::Stopped);
        assert_eq!(result.common_frames, END as u64);
        let stereo = wav_samples(&result.files[1].path);
        let frames = stereo.as_chunks::<2>().0;
        assert!(frames.iter().all(|frame| frame[0] == frame[1]));
        assert_eq!(frames[35], [0.75; 2]);
        let (at, peak) = frames[END - 2_048..]
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[0].abs().total_cmp(&b[0].abs()))
            .unwrap();
        assert!(peak[0] > 0.25);
        assert!(
            (at + END - 2_048).abs_diff(output_pulse) <= 4,
            "pulse {at} at {ppm} ppm"
        );
    }
}

#[test]
fn recording_rejects_clock_drift_outside_configured_limit() {
    let mut driver = RecordingDriver::new(48_000, 1);
    driver.drift_ppm = 8_000;
    let sample = |_, _| 0.25;
    driver.start(0, free(), sample);
    driver.drive(118_000, &sample, |_, _| {});
    let result = driver.finish();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("clocks")));
    assert!((90_000..110_000).contains(&result.common_frames));
    assert!(result.registration.is_some());
}

#[test]
fn recording_monitor_mute_solo_balance_and_disable_do_not_change_dry_routes() {
    let mut driver = RecordingDriver::new(48_000, 3);
    let mono = driver.session.channels()[0].id();
    let stereo = driver.session.channels()[1].id();
    driver.session.execute(Command::Mute(mono)).unwrap();
    driver.session.execute(Command::Solo(stereo)).unwrap();
    driver
        .session
        .execute(Command::Set(Param::Pan(stereo), 50.))
        .unwrap();
    let setup = driver.setup(0, true);
    driver.engine.set_project(&driver.session).unwrap();
    driver.engine.set_input(Some(setup.clone())).unwrap();
    driver.pump();
    let plan = driver.plan(setup, free());
    driver.engine.start_recording(plan).unwrap();
    driver.device.pump_recording();
    let sample = |_, ch| [0.25, -0.125, 0.375][ch];
    driver.capture(128, &sample);
    driver.pump();
    driver.drive(512, &sample, |_, out| {
        assert!(
            out.as_chunks::<2>()
                .0
                .iter()
                .all(|&frame| frame == [-0.0625, 0.375])
        );
    });
    driver.engine.disable_monitor(stereo);
    driver.engine.disable_monitor(mono);
    driver.drive(512, &sample, |_, out| {
        assert!(out.iter().all(|&sample| sample == 0.))
    });
    driver.engine.stop();
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Stopped);
    assert_eq!(result.common_frames, 1_024);
    assert_eq!(wav_samples(&result.files[0].path), vec![0.25; 1_024]);
    assert!(
        wav_samples(&result.files[1].path)
            .as_chunks::<2>()
            .0
            .iter()
            .all(|&frame| frame == [-0.125, 0.375])
    );
    assert!(driver.engine.poll().actual_input.is_none());
}

#[test]
fn recording_storage_preparation_failure_does_not_open_input_or_output() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let setup = driver.setup(0, false);
    driver.engine.set_project(&driver.session).unwrap();
    let recovery = driver.dir.path().join("not-a-directory");
    std::fs::write(&recovery, b"existing file").unwrap();
    let plan = RecordingPlan::new(
        &driver.session,
        setup,
        free(),
        RecordingDestination::new(recovery.clone(), None),
    )
    .unwrap();
    driver.engine.start_recording(plan).unwrap();
    let result = driver.finish();
    assert!(
        matches!(&result.end, RecordingEnd::Failed(message) if message.contains("not-a-directory"))
    );
    assert!(result.registration.is_none());
    assert_eq!(std::fs::read(recovery).unwrap(), b"existing file");
    let status = driver.engine.poll();
    assert!(status.actual.is_none() && status.actual_input.is_none());
}

#[test]
fn recording_plan_rounds_punch_at_the_chosen_output_rate_not_a_default_rate() {
    let mut driver = RecordingDriver::new(44_100, 1);
    let schedule = RecordSchedule::new(
        Time::ZERO,
        None,
        Some(Time::from_ticks(319)..Time::from_ticks(320)),
        0,
        false,
    );
    assert!(schedule.compile(driver.session.tempo(), 48_000).is_err());
    let sample = |_, _| 0.25;
    driver.start(0, schedule, sample);
    driver.drive(7, &sample, |_, _| {});
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::ScheduleEnded);
    assert_eq!(result.common_frames, 1);
    assert_eq!(wav_samples(&result.files[0].path), [0.25]);
}

#[test]
fn recording_starvation_preserves_only_the_committed_output_prefix() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |_, _| 0.125;
    driver.start(0, free(), sample);
    driver.capture(16_384, &sample);
    let mut out = [0.; 4_097 * 2];
    for _ in 0..4 {
        driver.render(&mut out);
    }
    driver.pump();
    let result = driver.finish();
    assert_eq!(result.common_frames, 16_384);
    assert!(
        matches!(&result.end, RecordingEnd::Failed(message) if message.contains("accompaniment"))
    );
    assert_eq!(driver.engine.poll().position_frames, Some(16_384));
    driver.render(&mut out);
    assert!(out.iter().all(|&sample| sample == 0.));
}

#[test]
fn recording_click_toggle_cuts_an_in_flight_tail_and_excludes_it_from_master_peaks() {
    let (mut engine, mut device) =
        AudioEngine::with_manual_source(48_000, Arc::new(Accompaniment)).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![SourceInfo::new(
                directory.path().join("accompaniment.wav"),
                44 + 8_192 * 4,
                SystemTime::UNIX_EPOCH,
                48_000,
                2,
                8_192,
                PcmFormat::I16,
            )],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    engine.set_project(&session).unwrap();
    engine.set_click(true);
    engine.play().unwrap();
    while device.pump() {}
    let mut click = [0.; 64 * 2];
    device.render(&mut click, 2);
    assert!(click.iter().any(|&sample| sample > 0.3));
    engine.set_click(false);
    let mut dry = [0.; 1_536 * 2];
    device.render(&mut dry, 2);
    assert!(dry.iter().all(|&sample| sample == 0.25));
    assert_eq!(engine.poll().meters.unwrap().master().peak, [0.25; 2]);
}

/// The frame of the only nonzero sample of an [`Impulse`] song.
const IMPULSE: u64 = 2_048;

struct Impulse;
impl SourceOpener for Impulse {
    fn validate(&self, _: MediaKey) -> Result<(), crate::SourceError> {
        Ok(())
    }
    fn open(
        &self,
        _: MediaKey,
        _: u32,
    ) -> Result<Box<dyn crate::SourceReader>, crate::SourceError> {
        Ok(Box::new(Self))
    }
}
impl crate::SourceReader for Impulse {
    fn read_at(&mut self, start: u64, out: &mut [[f32; 2]]) -> Result<usize, crate::SourceError> {
        for (frame, sample) in (start..).zip(out.iter_mut()) {
            *sample = if frame == IMPULSE { [0.25; 2] } else { [0.; 2] };
        }
        Ok(out.len())
    }
}

/// The start of an impulse song, with or without the metronome. Long enough for the impulse to
/// pass a linear-phase equalizer, and shorter than one beat.
fn accompanied(session: &Session, click: bool) -> Vec<f32> {
    let (mut engine, mut device) =
        AudioEngine::with_manual_source(48_000, Arc::new(Impulse)).unwrap();
    engine.set_project(session).unwrap();
    engine.set_click(click);
    engine.play().unwrap();
    let mut out = vec![0.; 16_384 * 2];
    for block in out.chunks_mut(256 * 2) {
        while device.pump() {}
        device.render(block, 2);
    }
    out
}

#[test]
fn mastering_delays_the_metronome_with_the_song_but_does_not_process_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![SourceInfo::new(
                directory.path().join("accompaniment.wav"),
                44 + 48_000 * 4,
                SystemTime::UNIX_EPOCH,
                48_000,
                2,
                48_000,
                PcmFormat::I16,
            )],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    // The click on its own, and how far behind its start the song's impulse comes out.
    let measure = |session: &Session| -> (Vec<f32>, usize, usize) {
        let song = accompanied(session, false);
        let impulse = (0..song.len())
            .max_by(|&a, &b| song[a].abs().total_cmp(&song[b].abs()))
            .unwrap();
        assert!(song[impulse].abs() > 0.01);
        let click: Vec<f32> = accompanied(session, true)
            .iter()
            .zip(song)
            .map(|(both, song)| both - song)
            .collect();
        let onset = click.iter().position(|sample| sample.abs() > 1e-4).unwrap();
        (click, onset, impulse / 2 - onset / 2)
    };
    let (dry, dry_onset, offset) = measure(&session);
    let check = |session: &Session, stage: &str| -> usize {
        let (click, onset, mastered_offset) = measure(session);
        assert_eq!(mastered_offset, offset, "{stage}: click against the song");
        let latency = onset - dry_onset;
        for (index, (&mastered, &dry)) in click[latency..].iter().zip(&dry).enumerate() {
            assert!(
                (mastered - dry).abs() < 1e-5,
                "{stage}, sample {index}: {mastered} {dry}"
            );
        }
        latency
    };

    session
        .execute(Command::Routing(RoutingEdit::new(
            &session,
            RoutingOp::Mastering(true),
        )))
        .unwrap();
    // A limiter that would flatten any click that went through it.
    let parameter = |address| BuiltInEffect::Limiter.parameter(address).unwrap();
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(MASTERING_LIMITER),
            values: vec![(parameter(0), 12.), (parameter(1), -12.)],
        })
        .unwrap();
    let limited = check(&session, "limiter");
    assert!(limited > 0);

    let insert = RoutingOp::Insert {
        channel: ChannelId::Mastering,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let equalizer = session.mastering().unwrap().inserts()[0];
    let phase = BuiltInEffect::Equalizer.parameter(1).unwrap();
    session
        .execute(Command::SetEffect {
            device: equalizer,
            values: vec![(phase, 1.)],
        })
        .unwrap();
    let linear = check(&session, "linear-phase equalizer and limiter");
    assert!(linear > limited);
}

#[test]
fn recording_monitor_starts_at_the_latest_contiguous_input() {
    for backlog in [3_840_u64, 7_680] {
        let mut driver = RecordingDriver::new(48_000, 1);
        driver.engine.set_project(&driver.session).unwrap();
        let setup = driver.setup(0, true);
        driver.engine.set_input(Some(setup)).unwrap();
        driver.pump();
        let sample = |frame, _| if frame >= backlog - 161 { 0.5 } else { 0. };
        for _ in 0..backlog / 128 {
            driver.capture(128, &sample);
        }
        let mut out = [0.; 64];
        driver.render(&mut out);
        let centered = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(out, [centered; 64]);
    }
}

#[test]
fn recording_monitor_does_not_underrun_when_output_blocks_are_larger() {
    let mut driver = RecordingDriver::new(48_000, 1);
    driver.engine.set_project(&driver.session).unwrap();
    let setup = driver.setup(0, true);
    driver.engine.set_input(Some(setup)).unwrap();
    driver.pump();
    let sample = |_, _| 0.5;
    let mut out = [0.; 1024];
    driver.capture(128, &sample);
    driver.render(&mut out);
    for ix in 0..7 {
        for _ in 0..4 {
            driver.capture(128, &sample);
        }
        driver.render(&mut out);
        if ix >= 2 {
            let centered = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
            assert_eq!(out, [centered; 1024]);
        }
    }
    assert_eq!(driver.engine.poll().monitor_underruns, 0);
}

#[test]
fn recording_stop_keeps_finalized_audio_despite_surplus_input_queue_loss() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |_, _| 0.25;
    driver.start(0, free(), sample);
    driver.capture(1_024, &sample);
    let mut out = [0.; 2048];
    driver.render(&mut out);
    driver.engine.stop_recording();
    // No worker turns: surpass the unconsumed recording input queue's two seconds.
    driver.capture(96_000, &sample);
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Stopped);
    assert_eq!(result.common_frames, 1_024);
    assert!(result.files[0].finalized);
    assert_eq!(wav_samples(&result.files[0].path), [0.25; 1024]);
}

#[test]
fn recording_stop_reports_an_input_fault_when_the_committed_tail_is_missing() {
    let mut driver = RecordingDriver::new(48_000, 1);
    driver.start(0, free(), |_, _| 0.25);
    driver.render(&mut [0.; 2048]);
    driver.engine.stop_recording();
    driver.capture(128, &|_, _| f32::NAN);
    let result = driver.finish();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("non-finite")));
    assert_eq!(result.common_frames, 128);
    assert!(!result.files[0].finalized);
}

#[test]
fn recording_panic_during_count_in_discards_the_empty_run() {
    let mut driver = RecordingDriver::new(48_000, 1);
    let sample = |_, _| 0.25;
    driver.start(
        0,
        RecordSchedule::new(Time::ZERO, None, None, 1, true),
        sample,
    );
    driver.render(&mut [0.; 64]);
    driver.engine.panic_output();
    let result = driver.finish();
    assert_eq!(result.end, RecordingEnd::Panic);
    assert!(result.registration.is_none() && !result.directory.exists());
    assert!(
        crate::recording::RecordingJournal::new(driver.dir.path().join("recovery"))
            .leftovers()
            .is_empty()
    );
}

#[test]
fn recording_clock_fits_distinguish_timestamp_jitter_from_drift() {
    const END: u64 = 196_608;
    for (ppm, jitter_ns) in [(0, 100_000), (0, 500_000), (-100, 200_000), (100, 200_000)] {
        let mut driver = RecordingDriver::new(48_000, 1);
        driver.drift_ppm = ppm;
        driver.jitter_ns = jitter_ns;
        let expected = END - 768;
        let pulse = (expected as f64 * (1. + f64::from(ppm) / 1_000_000.)).round() as u64;
        let sample = |frame, _| {
            if frame == 35 || frame == pulse {
                0.75
            } else {
                0.
            }
        };
        driver.start(0, free(), sample);
        let mut out = [0.; 512];
        while driver.output_frame < END {
            driver.capture(256, &sample);
            driver.render(&mut out);
            driver.pump();
        }
        driver.engine.stop_recording();
        driver.capture(512, &sample);
        let result = driver.finish();
        assert_eq!(
            result.end,
            RecordingEnd::Stopped,
            "ppm={ppm}, jitter={jitter_ns} ns"
        );
        let samples = wav_samples(&result.files[0].path);
        assert_eq!(samples.len(), END as usize);
        assert_eq!(samples[35], 0.75);
        let late = END as usize - 1536;
        let (frame, peak) = samples[late..]
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| left.abs().total_cmp(&right.abs()))
            .unwrap();
        assert!(peak.abs() > 0.25);
        let error = (late + frame).abs_diff(expected as usize);
        if ppm == 0 {
            assert!(
                error <= 1,
                "0 ppm with {jitter_ns} ns of jitter moved the impulse by {error} frames"
            );
        } else {
            assert!(error < 256, "±100 ppm moved the impulse by {error} frames");
        }
    }
}

struct Accompaniment;
impl SourceOpener for Accompaniment {
    fn validate(&self, _: MediaKey) -> Result<(), crate::SourceError> {
        Ok(())
    }
    fn open(
        &self,
        _: MediaKey,
        _: u32,
    ) -> Result<Box<dyn crate::SourceReader>, crate::SourceError> {
        Ok(Box::new(Self))
    }
}
impl crate::SourceReader for Accompaniment {
    fn read_at(&mut self, _: u64, out: &mut [[f32; 2]]) -> Result<usize, crate::SourceError> {
        out.fill([0.25; 2]);
        Ok(out.len())
    }
}
