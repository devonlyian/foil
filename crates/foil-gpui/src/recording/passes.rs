use anyhow::{Context as _, ensure};
use foil_audio::recording::{RecordedMidiPass, RecordingLayout, RecordingPass};
use foil_project::{
    session::{
        ChannelId, Command, EditError, PcmFormat, RecordedPass, RecordedTrack, Session, SourceInfo,
        midi::{MidiEdit, MidiOp},
    },
    time::Time,
};

/// `sources` contains the published, probed WAVs in layout order.
pub(crate) fn build<'a>(
    layout: &RecordingLayout,
    common_frames: u64,
    sources: &'a [(ChannelId, SourceInfo)],
    midi: Vec<RecordedMidiPass>,
) -> anyhow::Result<Vec<Pass<'a>>> {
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
    let wav = if sources.is_empty() {
        None
    } else {
        Some(layout.passes(common_frames)?)
    };
    ordered(wav.into_iter().flatten(), midi, rate_hz, sources)
}

pub(crate) struct Pass<'a> {
    wav: Option<RecordingPass>,
    midi: Option<RecordedMidiPass>,
    rate_hz: u32,
    sources: &'a [(ChannelId, SourceInfo)],
}

pub(super) fn ordered(
    wav: impl IntoIterator<Item = RecordingPass>,
    midi: Vec<RecordedMidiPass>,
    rate_hz: u32,
    sources: &[(ChannelId, SourceInfo)],
) -> anyhow::Result<Vec<Pass<'_>>> {
    ensure!(
        midi.windows(2).all(|pair| pair[0].index < pair[1].index),
        "MIDI recording passes are not in recording order"
    );
    let mut midi = midi.into_iter().peekable();
    let mut passes = Vec::new();
    for (ix, wav) in wav.into_iter().enumerate() {
        let midi = midi.next_if(|pass| pass.index == ix as u64);
        passes.push(Pass {
            wav: Some(wav),
            midi,
            rate_hz,
            sources,
        });
    }
    if !sources.is_empty() {
        ensure!(
            midi.peek().is_none(),
            "MIDI pass exceeds the common recording range"
        );
    }
    passes.extend(midi.map(|midi| Pass {
        wav: None,
        midi: Some(midi),
        rate_hz,
        sources,
    }));
    Ok(passes)
}

impl Pass<'_> {
    pub(crate) fn execute(self, session: &mut Session) -> anyhow::Result<()> {
        let wav = self
            .wav
            .map(|pass| {
                wav_pass(
                    session.origin(),
                    session.revision(),
                    self.rate_hz,
                    pass,
                    self.sources,
                )
            })
            .transpose()?;
        let midi = self.midi.map(|recorded| {
            MidiEdit::new(
                session,
                vec![MidiOp::Record {
                    track: recorded.track,
                    pass: recorded.pass,
                    mode: recorded.mode,
                }],
            )
        });
        let command = match (wav, midi) {
            (Some(wav), Some(midi)) => Command::RecordCombined(wav, midi),
            (Some(wav), None) => Command::RecordPass(wav),
            (None, Some(midi)) => Command::Midi(midi),
            (None, None) => unreachable!("empty recording passes are not queued"),
        };
        Ok(session.execute(command)?)
    }
}

fn wav_pass(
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

pub(crate) fn apply(session: &mut Session, passes: Vec<Pass<'_>>) -> anyhow::Result<()> {
    let total = passes.len();
    for (applied, pass) in passes.into_iter().enumerate() {
        pass.execute(session).with_context(|| {
            crate::messages::recording::pass_failure(crate::messages::Locale::En, applied, total)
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
            let passes = build(&layout, frames, &sources, Vec::new()).unwrap();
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
    fn midi_record_mixed_pass_failure_preserves_the_previous_combined_edit() {
        use foil_project::session::midi::{MidiRecordMode, MidiRecordedPass, NoteInput};

        let (mut session, layout, sources) = fixture(2 * PASS);
        session
            .execute(Command::Midi(MidiEdit::new(
                &session,
                vec![MidiOp::AddTrack {
                    name: "Piano".into(),
                    clips: Vec::new(),
                }],
            )))
            .unwrap();
        let piano = session.channels()[1].id();
        let wav = session.channels()[0].id();
        let midi_pass = |index, track| {
            RecordedMidiPass::new(
                index,
                track,
                MidiRecordMode::Merge,
                MidiRecordedPass::new(10, 480, vec![NoteInput::new(0, 64, 0, 480, 96)], Vec::new()),
            )
        };
        let passes = build(
            &layout,
            2 * PASS,
            &sources,
            vec![midi_pass(0, piano), midi_pass(1, wav)],
        )
        .unwrap();
        let revision = session.revision();
        let error = apply(&mut session, passes).unwrap_err();
        assert!(error.to_string().contains("1 applied, 1 remaining"));
        assert_eq!(session.revision(), revision + 1);
        assert_eq!(session.takes()[0].track(), wav);
        assert!(session.clips().iter().any(|clip| clip.channel() == piano));
        assert!(session.clips().iter().any(|clip| clip.channel() == wav));
        session.execute(Command::Undo).unwrap();
        assert!(session.takes().is_empty() && session.clips().is_empty());
    }

    #[test]
    fn later_failure_leaves_preceding_pass_undoable() {
        let (mut session, layout, sources) = fixture(PASS);
        let passes = build(&layout, 3 * PASS, &sources, Vec::new()).unwrap();
        let error = apply(&mut session, passes).unwrap_err();
        assert!(error.to_string().contains("1 applied, 2 remaining"));
        assert_eq!(session.clips()[0].take_id(), Some(session.takes()[0].id()));
        session.execute(Command::Undo).unwrap();
        assert!(session.clips().is_empty() && session.takes().is_empty());
    }
}
