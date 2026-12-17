use std::{path::Path, time::SystemTime};

use crate::time::{TICKS_PER_SECOND, Time};

use super::{
    Clip, Command, ImportBatch, Material, MediaId, PcmFormat, Placement, Session, SourceInfo,
};

pub(super) const NEW_TRACK: Placement = Placement::Sequence { target: None };

pub(super) fn at(seconds: u64) -> Time {
    Time::from_ticks(seconds * TICKS_PER_SECOND)
}

pub(super) fn source(path: &str, rate_hz: u32, frames: u64) -> SourceInfo {
    let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
    SourceInfo::new(
        root.join(path),
        44 + frames * 4,
        SystemTime::UNIX_EPOCH,
        rate_hz,
        2,
        frames,
        PcmFormat::I16,
    )
}

pub(super) fn recording_source(path: &str, frames: u64) -> SourceInfo {
    let mut info = source(path, 48_000, frames);
    info.channels = 1;
    info.format = PcmFormat::F32;
    info.byte_len = 58 + frames * 4;
    info
}

pub(super) fn batch(
    session: &Session,
    sources: Vec<SourceInfo>,
    at: Time,
    placement: Placement,
) -> Command {
    Command::Import(ImportBatch::new(
        session.origin(),
        session.revision(),
        sources,
        at,
        placement,
    ))
}

pub(super) fn add(session: &mut Session, sources: Vec<SourceInfo>, at: Time, placement: Placement) {
    session
        .execute(batch(session, sources, at, placement))
        .unwrap();
}

pub(super) fn media(clip: &Clip) -> MediaId {
    let Material::Wav(id) = clip.material() else {
        panic!("expected imported WAV")
    };
    *id
}
