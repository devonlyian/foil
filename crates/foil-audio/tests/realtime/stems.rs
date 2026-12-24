//! What an export writes beyond the length of the song.

use std::{f32::consts::TAU, path::Path};

use foil_audio::{ExportDepth, ExportJob, ExportRange, ExportSettings};
use foil_dsp::wav::WavReader;
use foil_project::{
    session::{Session, effects::BuiltInEffect},
    time::Time,
};

use super::effects::{FREQUENCY, GAIN, Q, STATE, set};
use super::groups::{insert, tracks};
use super::{RATE, time};

const FRAMES: usize = 48_000;
/// -90 dBFS.
const TAIL_FLOOR: f32 = 3.162_277_7e-5;

fn settings(range: ExportRange) -> ExportSettings {
    ExportSettings {
        range,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    }
}

fn read(path: &Path) -> Vec<[f32; 2]> {
    let mut reader = WavReader::open(path).unwrap();
    let mut frames = vec![[0.; 2]; reader.info().frame_count as usize];
    let read = reader.read_at(0, frames.as_flattened_mut()).unwrap();
    assert_eq!(read, frames.len());
    frames
}

/// The WAV export of `range`.
fn mix(session: &Session, directory: &Path, range: ExportRange) -> Vec<[f32; 2]> {
    let path = directory.join("mix.wav");
    ExportJob::prepare(session, &settings(range))
        .unwrap()
        .start(&path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    read(&path)
}

/// One second of `signal` through a narrow EQ bell that keeps ringing.
fn ringing(directory: &Path, signal: fn(usize) -> f32, hz: f32, gain_db: f32) -> Session {
    let (mut session, [track]) = tracks(directory, [signal]);
    let eq = insert(&mut session, track, BuiltInEffect::Equalizer);
    set(
        &mut session,
        eq,
        &[(STATE, 1.), (FREQUENCY, hz), (GAIN, gain_db), (Q, 40.)],
    );
    session
}

#[test]
fn a_tail_lasts_until_the_sound_has_gone() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let tone = |frame: usize| 0.1 * (TAU * (frame % 48) as f32 / 48.).sin();
    let session = ringing(directory, tone, 1_000., 24.);

    let song = mix(&session, directory, ExportRange::SONG);
    assert_eq!(song.len(), FRAMES);
    let tailed = mix(&session, directory, ExportRange::Song { tail_seconds: 5 });
    let span = mix(
        &session,
        directory,
        ExportRange::Span(Time::ZERO..time(6 * FRAMES as u64)),
    );
    assert!(
        (FRAMES + 1..6 * FRAMES).contains(&tailed.len()),
        "{} frames",
        tailed.len()
    );
    let (kept, cut) = span.split_at(tailed.len());
    assert!(
        tailed == kept,
        "the tail differs from the same project time"
    );
    let heard = |frame: &[f32; 2]| frame.iter().any(|sample| sample.abs() > TAIL_FLOOR);
    assert!(heard(kept.last().unwrap()));
    assert!(!cut.iter().any(heard));
}

#[test]
fn a_tail_stops_at_its_limit() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let tone = |frame: usize| 0.1 * (TAU * (frame % 2_400) as f32 / 2_400.).sin();
    let session = ringing(directory, tone, 20., 30.);
    let tailed = mix(&session, directory, ExportRange::Song { tail_seconds: 2 });
    assert_eq!(tailed.len(), 3 * FRAMES);
}
