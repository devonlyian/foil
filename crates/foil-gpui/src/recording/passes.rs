use anyhow::{Context as _, ensure};
use foil_audio::recording::{RecordingLayout, RecordingPass};
use foil_project::{
    session::{
        ChannelId, Command, EditError, PcmFormat, RecordedPass, RecordedTrack, Session, SourceInfo,
    },
    time::Time,
};

/// `sources` contains the published, probed WAVs in layout order.
pub(crate) fn build(
    session: &Session,
    origin: u64,
    base_revision: u64,
    layout: &RecordingLayout,
    common_frames: u64,
    sources: &[(ChannelId, SourceInfo)],
) -> anyhow::Result<Vec<RecordedPass>> {
    if session.origin() != origin || session.revision() != base_revision {
        return Err(EditError::StaleRecording.into());
    }
    let rate_hz = layout.rate_hz();
    ensure!(
        sources.len() == layout.tracks().len()
            && sources
                .iter()
                .zip(layout.tracks())
                .all(|((id, source), track)| {
                    *id == track.track()
                        && source.channels() == track.channels()
                        && source.rate_hz() == rate_hz
                        && source.format() == PcmFormat::F32
                }),
        "Published WAVs do not match the recording tracks and format"
    );
    layout
        .passes(common_frames)?
        .enumerate()
        .map(|(ix, pass)| {
            let revision = base_revision
                .checked_add(ix as u64)
                .ok_or(EditError::Exhausted)?;
            command(origin, revision, rate_hz, pass, sources)
        })
        .collect()
}

pub(super) fn command(
    origin: u64,
    revision: u64,
    rate_hz: u32,
    pass: RecordingPass,
    sources: &[(ChannelId, SourceInfo)],
) -> anyhow::Result<RecordedPass> {
    let start = Time::from_frames(pass.project_start_frame, rate_hz)?;
    let end = Time::from_frames(
        pass.project_start_frame
            .checked_add(pass.frames)
            .ok_or(EditError::Exhausted)?,
        rate_hz,
    )?;
    let source_start = Time::from_frames(pass.source_start_frame, rate_hz)?;
    Ok(RecordedPass::new(
        origin,
        revision,
        start..end,
        sources
            .iter()
            .map(|(track, source)| RecordedTrack::new(*track, source.clone(), source_start))
            .collect(),
    )
    .with_activation(pass.activates()))
}

pub(crate) fn apply(session: &mut Session, passes: Vec<RecordedPass>) -> anyhow::Result<()> {
    let total = passes.len();
    for (applied, pass) in passes.into_iter().enumerate() {
        session
            .execute(Command::RecordPass(pass))
            .with_context(|| {
                crate::messages::recording::pass_failure(
                    crate::messages::Locale::En,
                    applied,
                    total,
                )
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::SystemTime};

    use foil_audio::recording::RecordingTrack;

    use super::*;

    const RATE: u32 = 48_000;
    const PASS: u64 = 12_000;

    fn fixture(frames: u64) -> (Session, RecordingLayout, [(ChannelId, SourceInfo); 1]) {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let layout = RecordingLayout::new(
            RATE,
            vec![RecordingTrack::new(&session.channels()[0], 1).unwrap()],
            240,
            Some(PASS),
            true,
        )
        .unwrap();
        let path = std::env::temp_dir().join(PathBuf::from("recorded.wav"));
        let source = SourceInfo::new(
            path,
            58 + frames * 4,
            SystemTime::UNIX_EPOCH,
            RATE,
            1,
            frames,
            PcmFormat::F32,
        );
        (session, layout, [(track, source)])
    }

    #[test]
    fn boundary_stop_and_partial_passes_leave_the_last_full_take_active() {
        for (frames, expected_offsets, active) in [
            (0, vec![], None),
            (PASS / 2, vec![0], Some(0)),
            (2 * PASS, vec![0, PASS], Some(1)),
            (2 * PASS + 1, vec![0, PASS, 2 * PASS], Some(1)),
        ] {
            let (mut session, layout, sources) = fixture(frames);
            let passes = build(
                &session,
                session.origin(),
                session.revision(),
                &layout,
                frames,
                &sources,
            )
            .unwrap();
            apply(&mut session, passes).unwrap();
            let takes = session.takes();
            assert_eq!(
                takes
                    .iter()
                    .map(|take| take.source_start().frame_at(RATE).unwrap())
                    .collect::<Vec<_>>(),
                expected_offsets
            );
            assert_eq!(
                session.clips().first().and_then(|clip| clip.take_id()),
                active.map(|ix| takes[ix].id())
            );
            for take in takes {
                let offset = take.source_start().frame_at(RATE).unwrap();
                assert_eq!(
                    take.time_range(),
                    Time::from_frames(240, RATE).unwrap()
                        ..Time::from_frames(240 + PASS.min(frames - offset), RATE).unwrap()
                );
            }
        }
    }

    #[test]
    fn later_failure_leaves_preceding_pass_undoable() {
        let (mut session, layout, sources) = fixture(PASS);
        let passes = build(
            &session,
            session.origin(),
            session.revision(),
            &layout,
            3 * PASS,
            &sources,
        )
        .unwrap();
        let error = apply(&mut session, passes).unwrap_err();
        assert!(error.to_string().contains("1 applied, 2 remaining"));
        assert_eq!(session.clips()[0].take_id(), Some(session.takes()[0].id()));
        session.execute(Command::Undo).unwrap();
        assert!(session.clips().is_empty() && session.takes().is_empty());
    }
}
