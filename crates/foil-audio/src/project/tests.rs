use std::{fs, path::Path, time::Duration};

use foil_project::session::{Command, ImportBatch, Placement, SourceInfo};

use super::*;
use crate::{AudioEngine, BufferChoice, ManualOutput, OutputSelectionError, PlaybackState};

const RATE_HZ: u32 = 48_000;

fn time(frames: u64) -> Time {
    Time::from_frames(frames, RATE_HZ).unwrap()
}

fn write_wav(
    path: &Path,
    rate_hz: u32,
    frames: u32,
    sample: impl Fn(u32) -> [i16; 2],
) -> SourceInfo {
    let data_bytes = frames * 4;
    let mut bytes = Vec::with_capacity((44 + data_bytes) as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(rate_hz.to_le_bytes());
    bytes.extend((rate_hz * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_bytes.to_le_bytes());
    for frame in 0..frames {
        bytes.extend(sample(frame).into_iter().flat_map(i16::to_le_bytes));
    }
    fs::write(path, bytes).unwrap();
    let path = path.canonicalize().unwrap();
    let meta = fs::metadata(&path).unwrap();
    SourceInfo::new(
        path,
        meta.len(),
        meta.modified().unwrap(),
        rate_hz,
        2,
        u64::from(frames),
        PcmFormat::I16,
    )
}

fn import(session: &mut Session, sources: Vec<SourceInfo>, at: Time, placement: Placement) {
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            sources,
            at,
            placement,
        )))
        .unwrap();
}

fn pump(output: &mut ManualOutput) {
    while output.pump() {}
}

#[test]
fn a_changed_or_deleted_wav_closes_the_whole_mix_and_retry_revalidates_it() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("원본 kick.wav");
    let backup = dir.path().join("Original preserved.wav");
    let first = write_wav(&primary, RATE_HZ, 48_000, |_| [8192, 0]);
    let second = write_wav(&dir.path().join("other.wav"), RATE_HZ, 48_000, |_| {
        [4096, 0]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![first.clone(), second],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [0.; crate::streaming::PAGE_FRAMES * 2];
    output.render(&mut out, 2);
    assert_eq!(&out[..2], &[0.375, 0.]);
    let stopped_at = engine.poll().position();

    fs::rename(&primary, &backup).unwrap();
    // Keep path, length and mtime identical; the header's different rate is still a mismatch.
    write_wav(&primary, 44_100, 48_000, |_| [16384, 0]);
    File::options()
        .write(true)
        .open(&primary)
        .unwrap()
        .set_modified(first.modified())
        .unwrap();
    assert!(!output.pump());
    output.render(&mut out, 2);
    assert!(out.iter().all(|&value| value == 0.));
    let fault = engine.poll();
    assert_eq!(fault.state, PlaybackState::Fault);
    assert_eq!(fault.position(), stopped_at);
    let message = fault.last_error.unwrap();
    assert!(
        message.contains("원본 kick.wav")
            && message.contains("retry")
            && message.contains("import")
    );
    engine.retry().unwrap();
    pump(&mut output);
    assert_eq!(engine.poll().state, PlaybackState::Fault);

    fs::rename(&backup, &primary).unwrap();
    engine.retry().unwrap();
    // The callback returns stale pages from the failed epoch, but cannot consume the new ones yet.
    output.render(&mut out, 2);
    pump(&mut output);
    output.render(&mut out, 2);
    assert_eq!(&out[..2], &[0.375, 0.]);
    let restored = engine.poll();
    assert_eq!(restored.position(), time(4096));
    assert!(restored.last_error.is_none());

    fs::remove_file(&primary).unwrap();
    assert!(!output.pump());
    output.render(&mut out, 2);
    assert!(out.iter().all(|&value| value == 0.));
    let fault = engine.poll();
    assert_eq!(fault.state, PlaybackState::Fault);
    assert!(fault.last_error.unwrap().contains("원본 kick.wav"));
    assert_eq!(fault.dropouts, 0);
}

#[test]
fn stop_after_a_rounded_down_eof_restarts_the_song_on_play() {
    let dir = tempfile::tempdir().unwrap();
    for (source_hz, output_hz, frames, beat) in
        [(44_100, 48_000, 4_411, 0.0), (48_000, 44_100, 4_802, 0.25)]
    {
        let mut session = Session::empty();
        let at = session.tempo().time_at(beat).unwrap();
        let wav = write_wav(&dir.path().join("original.wav"), source_hz, frames, |_| {
            [8_192, -4_096]
        });
        import(&mut session, vec![wav], at, Placement::SeparateTracks);
        let end_ticks = at.ticks()
            + Time::from_frames(u64::from(frames), source_hz)
                .unwrap()
                .ticks();
        let end_frame = crate::frame_at(end_ticks, output_hz);
        assert!(crate::ticks_at(end_frame, output_hz) < end_ticks);

        let (mut engine, mut output) = AudioEngine::with_manual_output(output_hz).unwrap();
        engine.set_project(&session).unwrap();
        let mut first = vec![0.0; end_frame as usize * 2];
        let mut replay = vec![f32::NAN; first.len()];
        for out in [&mut first, &mut replay] {
            engine.play().unwrap();
            assert_eq!(engine.poll().position(), Time::ZERO);
            pump(&mut output);
            output.render(out, 2);
            assert_eq!(engine.poll().state, PlaybackState::Ended);
            engine.stop();
        }
        let first_sound = at.frame_at(output_hz).unwrap() as usize * 2;
        assert!(first[..first_sound].iter().all(|&sample| sample == 0.0));
        assert!(first[first_sound..].iter().any(|sample| sample.abs() > 0.2));
        assert_eq!(replay, first);
    }
}

#[test]
fn mixed_native_rates_align_at_the_session_time_and_end_together() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_wav(&dir.path().join("44.1k.wav"), 44_100, 4_410, |frame| {
        [if frame == 2_205 { 16_384 } else { 0 }, 0]
    });
    let right = write_wav(&dir.path().join("48k.wav"), RATE_HZ, 4_800, |frame| {
        [0, if frame == 2_400 { -16_384 } else { 0 }]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![left, right],
        time(12),
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 5000];
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[..12], [[0.; 2]; 12]);
    for channel in 0..2 {
        let (peak_frame, peak) = samples
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[channel].abs().total_cmp(&b[channel].abs()))
            .unwrap();
        // The FFT conversion may place an impulse one output frame from its exact tick.
        assert!(peak_frame.abs_diff(2412) <= usize::from(channel == 0));
        if channel == 0 {
            assert!(peak[channel] > 0.15);
        } else {
            assert_eq!(peak[channel], -0.5);
        }
    }
    assert!(samples[4812..].iter().all(|frame| *frame == [0.; 2]));
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Ended);
    assert_eq!(status.position(), time(4812));
}

#[test]
fn earlier_insertions_sort_by_time_without_reassigning_clip_gain_slots() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("two clips.wav"), RATE_HZ, 64, |_| {
        [8192, -8192]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source.clone()],
        time(64),
        Placement::SeparateTracks,
    );
    let later = session.clips()[0].id();
    let channel = session.channels()[0].id();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::Sequence {
            target: Some(channel),
        },
    );
    session
        .execute(Command::Set(Param::ClipGain(later), -6.))
        .unwrap();

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 129];
    output.render(samples.as_flattened_mut(), 2);
    assert!(samples[..64].iter().all(|frame| *frame == [0.25, -0.25]));
    assert!(
        samples[64..128]
            .iter()
            .all(|frame| (frame[0] - 0.25 * 0.501187).abs() < 1e-6 && frame[1] == -frame[0])
    );
    assert_eq!(samples[128], [0.; 2]);
    assert_eq!(engine.poll().position(), time(128));
}

#[test]
fn solo_union_mute_precedence_and_live_gain_use_the_actual_session_slots() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("mix.wav"), RATE_HZ, 48_000, |_| {
        [8192, -4096]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source.clone()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    session.execute(Command::Undo).unwrap();
    import(
        &mut session,
        vec![source; 3],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let a = session.channels()[0].id();
    let b = session.channels()[1].id();
    let clip = session.clips()[0].id();
    session.execute(Command::Solo(a)).unwrap();
    session.execute(Command::Solo(b)).unwrap();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [[0.; 2]; 1600];
    output.render(out.as_flattened_mut(), 2);
    assert_eq!(out[0], [0.5, -0.25]);
    let first = engine.poll();
    assert_eq!(first.track_ids.as_ref(), &[1, 2, 3]);
    assert_eq!(first.meters.unwrap().tracks()[2].peak, [0.; 2]);

    session.execute(Command::Mute(b)).unwrap();
    engine
        .sync_mix(&session, Some((Param::ClipGain(clip), -6.)))
        .unwrap();
    output.render(out.as_flattened_mut(), 2);
    assert!((out[1599][0] - 0.25 * 0.501187).abs() < 1e-6);
    assert!((out[1599][1] + 0.125 * 0.501187).abs() < 1e-6);
    engine.sync_mix(&session, None).unwrap();
    output.render(out.as_flattened_mut(), 2);
    assert_eq!(out[1599], [0.25, -0.125]);
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    engine.sync_mix(&session, None).unwrap();
    output.render(out.as_flattened_mut(), 2);
    output.render(out.as_flattened_mut(), 2);
    assert!(out.iter().all(|frame| *frame == [0.; 2]));
    let meters = engine.poll().meters.unwrap();
    assert_eq!(meters.tracks()[0].peak, [0.25, 0.125]);
    assert_eq!(meters.tracks()[2].peak, [0., 0.]);
    assert_eq!(engine.poll().epoch, first.epoch);
}

#[test]
fn manual_time_advances_only_with_output_and_a_rejected_or_cancelled_device_edit_leaves_it_running()
{
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("slow-ui.wav"), RATE_HZ, 48_000, |_| {
        [8192, 0]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let before = engine.poll();
    assert_eq!(before.position(), Time::ZERO);
    assert_eq!(before.state, PlaybackState::Buffering);
    let selected = before.selected.unwrap();
    let mut draft = selected.clone();
    draft.buffer = BufferChoice::Fixed(100);
    assert!(matches!(
        engine.select_output(draft),
        Err(AudioError::Output(OutputSelectionError::Buffer(_)))
    ));
    let mut draft = selected.clone();
    draft.rate_hz = 44_100;
    assert!(crate::resolve_output(&engine.poll().catalog, &draft).is_ok());
    // Cancelling a validated draft means it was never submitted to the engine.
    assert_eq!(engine.poll().selected.as_ref(), Some(&selected));
    let mut samples = [0.; 4000 * 2];
    for _ in 0..6 {
        output.render(&mut samples, 2);
        assert!(
            samples
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| *frame == [0.25, 0.])
        );
        pump(&mut output);
    }
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Playing);
    assert_eq!(status.position().seconds(), 0.5);
    assert_eq!(status.position_frames, Some(24_000));
    assert_eq!(status.epoch, before.epoch);
    assert_eq!(status.selected, Some(selected));
    assert_eq!(status.dropouts, 0);
    assert_eq!(status.estimated_latency, None::<Duration>);
}
