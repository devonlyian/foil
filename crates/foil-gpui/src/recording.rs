use anyhow::{Context as _, ensure};
use std::ops::Range;

use foil_audio::recording::{
    RecordedMidiPass, RecordingFile, RecordingRegistration, RecordingSummary,
};
use foil_project::session::{ChannelId, Session, SourceInfo, storage::ProjectFile};

use crate::{import::check_file, messages::display_path};

mod live;
pub(crate) mod passes;
mod setup;

pub(crate) use live::{
    AddAudioTrack, ApplyRecordingSetup, CancelRecordingSetup, RecordingSetup, RecordingState,
    StartRecording, ToggleClick,
};

fn midi_kept_range(passes: &[RecordedMidiPass]) -> Option<(Range<u64>, usize)> {
    let range = passes
        .iter()
        .map(|recorded| {
            let pass = &recorded.pass;
            pass.start_pulse()..pass.start_pulse() + pass.length_pulses()
        })
        .reduce(|left, right| left.start.min(right.start)..left.end.max(right.end))?;
    Some((range, passes.len()))
}

fn base_session(registration: &RecordingRegistration, probe: bool) -> anyhow::Result<Session> {
    let file = registration.read_base()?;
    let directory = Some(registration.directory());
    Ok(file.open(directory, |path| {
        probe.then(|| check_file(path).ok()).flatten()
    })?)
}

pub(crate) fn inspect(
    registration: &RecordingRegistration,
) -> (
    Vec<(foil_project::session::ChannelId, Option<String>)>,
    anyhow::Result<RecordingSummary>,
) {
    let base = base_session(registration, false);
    let tracks = registration
        .layout()
        .tracks()
        .iter()
        .map(|track| track.track())
        .chain(registration.layout().midi_track())
        .map(|id| {
            let name = base
                .as_ref()
                .ok()
                .and_then(|session| session.channel(id))
                .map(|channel| channel.name().to_owned());
            (id, name)
        })
        .collect();
    (tracks, base.and_then(|_| Ok(registration.summary()?)))
}

/// Read the original snapshot, never the active document or a previously recovered copy.
pub(crate) fn recover(
    registration: RecordingRegistration,
) -> anyhow::Result<(Session, ProjectFile, RecordingRegistration)> {
    let mut session = base_session(&registration, true)?;
    let summary = registration.summary()?;
    let registration = if summary.common_frames != 0
        && summary
            .files
            .iter()
            .any(|file| !file.finalized || file.frames != summary.common_frames)
    {
        let repaired = registration.recover()?;
        let registration = repaired
            .registration()
            .context("Missing recording registration")?;
        probe_and_apply(&mut session, registration, repaired.summary()).with_context(|| {
            format!(
                "Recovered files are in {}",
                display_path(repaired.directory())
            )
        })?;
        repaired
            .into_registration()
            .context("Missing recording registration")?
    } else {
        probe_and_apply(&mut session, &registration, &summary)?;
        registration
    };
    session.mark_unsaved();
    let file = session.to_project_file()?;
    Ok((session, file, registration))
}

fn probe_and_apply(
    session: &mut Session,
    registration: &RecordingRegistration,
    summary: &RecordingSummary,
) -> anyhow::Result<()> {
    if summary.common_frames == 0 && summary.midi_passes.is_empty() {
        return Ok(());
    }
    let sources = summary
        .files
        .iter()
        .map(probe)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let passes = passes::build(
        registration.layout(),
        summary.common_frames,
        &sources,
        summary.midi_passes.clone(),
    )?;
    passes::apply(session, passes)
}

fn probe(file: &RecordingFile) -> anyhow::Result<(ChannelId, SourceInfo)> {
    let source = check_file(&file.path)
        .with_context(|| format!("Could not verify {}", display_path(&file.path)))?;
    ensure!(
        source.path() == file.path && source.total_frames() == file.frames,
        "{} changed after the recording was inspected",
        display_path(&file.path)
    );
    Ok((file.track.track(), source))
}
