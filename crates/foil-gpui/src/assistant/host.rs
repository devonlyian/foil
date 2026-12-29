mod mix;

use std::{collections::VecDeque, ops::Range, time::Instant};

use foil_ai::{
    CancellationToken,
    coordinator::{
        ClipSummary, Host, HostError, MidiReadout, MixAnalysis, MixerReadout, RangeMeasurement,
        RequestScope, SessionSummary,
    },
    tools::{
        self, AnalyzeMix, CcUpdate, MeasureRange, NoteUpdate, ReadMidi, ToolCall, ToolId, ToolReply,
    },
};
use foil_audio::{AuditionCache, AuditionJob};
use foil_project::{
    review::proposal::{EditProposal, EditProposalBase, EditProposalFollowUp, EditScope},
    session::{
        ChannelId, Clip, ClipId, Material,
        midi::{CcInput, EventId, MidiChange, MidiClipInput, MidiOp, NoteInput, PIANO_NAME},
        versions::{CheckpointId, SongSnapshot},
    },
    time::Time,
};
pub(super) use mix::MixContext;

#[derive(Clone)]
pub(super) enum Base {
    Original(EditProposalBase),
    FollowUp(EditProposalFollowUp),
}

impl Base {
    pub(super) fn song(&self) -> &SongSnapshot {
        match self {
            Self::Original(base) => base.song(),
            Self::FollowUp(base) => base.song(),
        }
    }

    pub(super) fn scope(&self) -> &EditScope {
        match self {
            Self::Original(base) => base.scope(),
            Self::FollowUp(base) => base.scope(),
        }
    }

    fn allows_clip(&self, clip: &Clip) -> bool {
        let request = self.scope().request();
        self.scope().provisional_clips().contains(&clip.id())
            || (request.tracks().contains(&clip.channel()) && request.clips().contains(&clip.id()))
    }

    fn clip(&self, id: ToolId) -> Result<&Clip, HostError> {
        let id = ClipId::Project(id.0);
        let clips = self.song().clips();
        let ix = clips
            .binary_search_by_key(&id, |clip| clip.id())
            .map_err(|_| HostError::OutsideScope)?;
        let clip = &clips[ix];
        if self.allows_clip(clip) {
            Ok(clip)
        } else {
            Err(HostError::OutsideScope)
        }
    }

    fn range(&self, start: u64, end: u64) -> Result<Range<u64>, HostError> {
        let approved = self.scope().request().pulses();
        if approved.start <= start && start < end && end <= approved.end {
            Ok(start..end)
        } else {
            Err(HostError::OutsideScope)
        }
    }

    fn summary(&self) -> SessionSummary {
        let scope = self.scope().request().pulses();
        SessionSummary {
            clips: self
                .song()
                .clips()
                .iter()
                .filter(|clip| self.allows_clip(clip))
                .filter_map(|clip| {
                    let (ChannelId::Track(track), ClipId::Project(id), Some(pulses)) =
                        (clip.channel(), clip.id(), clip.pulse_range())
                    else {
                        return None;
                    };
                    let start_pulse = scope.start.max(pulses.start);
                    let end_pulse = scope.end.min(pulses.end);
                    (start_pulse < end_pulse).then_some(ClipSummary {
                        track_id: ToolId(track),
                        clip_id: ToolId(id),
                        start_pulse,
                        end_pulse,
                    })
                })
                .collect(),
        }
    }

    pub(super) fn read(&self, query: &ReadMidi) -> Result<MidiReadout, HostError> {
        let clip = self.clip(query.clip_id)?;
        let range = self.range(query.start_pulse, query.end_pulse)?;
        let (Some(pulses), Material::Midi(phrase)) = (clip.pulse_range(), clip.material()) else {
            return Err(HostError::OutsideScope);
        };
        if range.start < pulses.start || range.end > pulses.end {
            return Err(HostError::OutsideScope);
        }
        let selected = self.scope().request().notes();
        let contains = |id| selected.is_empty() || selected.contains(&id);
        let notes = phrase
            .notes()
            .iter()
            .filter_map(|note| {
                let start_pulse = pulses.start + note.start_pulse;
                (contains(note.id)
                    && range.contains(&start_pulse)
                    && start_pulse + note.duration_pulses <= range.end)
                    .then_some(NoteUpdate {
                        id: ToolId(note.id.0),
                        channel: note.channel,
                        pitch: note.pitch,
                        start_pulse,
                        duration_pulses: note.duration_pulses,
                        velocity: note.velocity,
                    })
            })
            .collect();
        let cc = phrase
            .cc()
            .iter()
            .filter_map(|point| {
                let pulse = pulses.start + point.pulse;
                (contains(point.id) && range.contains(&pulse)).then_some(CcUpdate {
                    id: ToolId(point.id.0),
                    channel: point.channel,
                    controller: point.controller,
                    pulse,
                    value: point.value,
                })
            })
            .collect();
        Ok(MidiReadout { notes, cc })
    }

    pub(super) fn measure(
        &self,
        query: &MeasureRange,
        cancelled: &impl Fn() -> bool,
    ) -> Result<RangeMeasurement, HostError> {
        let pulses = self.range(query.start_pulse, query.end_pulse)?;
        let scope = self.scope();
        let mut targets = scope.request().tracks().iter().copied().chain(
            self.song()
                .clips()
                .iter()
                .filter(|clip| scope.provisional_clips().contains(&clip.id()))
                .map(|clip| clip.channel()),
        );
        let track = targets.next().ok_or(HostError::OutsideScope)?;
        if targets.any(|id| id != track) || !scope.request().notes().is_empty() {
            return Err(HostError::OutsideScope);
        }
        let tempo = self.song().tempo();
        let at = |pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_err(|_| HostError::OutsideScope)
        };
        let range: Range<Time> = at(pulses.start)?..at(pulses.end)?;
        // The comparison renderer reads whole overlapping clips. Never include an
        // unselected clip merely because it shares the selected track.
        if self.song().clips().iter().any(|clip| {
            clip.channel() == track
                && !self.allows_clip(clip)
                && clip
                    .time_range()
                    .is_some_and(|clip| clip.start < range.end && range.start < clip.end)
        }) {
            return Err(HostError::OutsideScope);
        }
        let session = self.song().open();
        let rate_hz = 48_000;
        let result = AuditionJob::prepare(&session, &session, range, rate_hz, Some(track))
            .and_then(|job| job.render(&mut AuditionCache::default(), cancelled, |_, _| {}))
            .map_err(|_| HostError::Unavailable)?;
        let measurement = result.report().original[0];
        let peak = measurement.true_peak_dbtp();
        Ok(RangeMeasurement {
            frames: result.frame_count(),
            rate_hz,
            integrated_lufs: measurement.integrated_lufs(),
            true_peak_dbtp: peak.is_finite().then_some(peak),
        })
    }

    pub(super) fn propose(
        &self,
        calls: &[ToolCall],
        tempo: Option<u16>,
    ) -> Result<EditProposal, HostError> {
        let mut operations = Vec::with_capacity(calls.len() + 1);
        if let Some(bpm) = tempo {
            operations.push(MidiOp::SetTempo(bpm));
        }
        for call in calls {
            let operation = match call {
                ToolCall::CreateInstrumentClip(args) => MidiOp::AddTrack {
                    name: PIANO_NAME.into(),
                    clips: vec![clip_input(
                        args.start_pulse,
                        args.length_pulses,
                        &args.notes,
                        &args.cc,
                    )?],
                },
                ToolCall::AddMidiClip(args) => MidiOp::AddClip {
                    track: ChannelId::Track(args.track_id.0),
                    clip: clip_input(args.start_pulse, args.length_pulses, &args.notes, &args.cc)?,
                },
                ToolCall::EditMidi(args) => {
                    let clip = self.clip(args.clip_id)?;
                    let start = clip.pulse_range().ok_or(HostError::OutsideScope)?.start;
                    let changes = args
                        .insert_notes
                        .iter()
                        .map(|&note| Ok(MidiChange::InsertNote(note_input(note, start)?)))
                        .chain(
                            args.insert_cc
                                .iter()
                                .map(|&cc| Ok(MidiChange::InsertCc(cc_input(cc, start)?))),
                        )
                        .chain(args.update_notes.iter().map(|&note| {
                            Ok(MidiChange::UpdateNote(
                                EventId(note.id.0),
                                note_input(note.note(), start)?,
                            ))
                        }))
                        .chain(args.update_cc.iter().map(|&cc| {
                            Ok(MidiChange::UpdateCc(
                                EventId(cc.id.0),
                                cc_input(cc.cc(), start)?,
                            ))
                        }))
                        .chain(
                            args.delete_ids
                                .iter()
                                .map(|id| Ok(MidiChange::Delete(EventId(id.0)))),
                        )
                        .collect::<Result<_, HostError>>()?;
                    MidiOp::Patch {
                        clip: clip.id(),
                        changes,
                    }
                }
                _ => return Err(HostError::InvalidProposal),
            };
            operations.push(operation);
        }
        match self {
            Self::Original(base) => base.propose_midi(operations),
            Self::FollowUp(base) => base.propose_midi(operations),
        }
        .map_err(|_| HostError::InvalidProposal)
    }
}

fn note_input(note: tools::Note, offset: u64) -> Result<NoteInput, HostError> {
    let start = note
        .start_pulse
        .checked_sub(offset)
        .ok_or(HostError::OutsideScope)?;
    Ok(NoteInput::new(
        note.channel,
        note.pitch,
        start,
        note.duration_pulses,
        note.velocity,
    ))
}

fn cc_input(cc: tools::Cc, offset: u64) -> Result<CcInput, HostError> {
    let pulse = cc
        .pulse
        .checked_sub(offset)
        .ok_or(HostError::OutsideScope)?;
    Ok(CcInput::new(cc.channel, cc.controller, pulse, cc.value))
}

fn clip_input(
    start: u64,
    length: u64,
    notes: &[tools::Note],
    cc: &[tools::Cc],
) -> Result<MidiClipInput, HostError> {
    Ok(MidiClipInput::new(
        PIANO_NAME,
        start,
        length,
        notes
            .iter()
            .map(|&note| note_input(note, start))
            .collect::<Result<_, _>>()?,
        cc.iter()
            .map(|&cc| cc_input(cc, start))
            .collect::<Result<_, _>>()?,
    ))
}

pub(super) enum ReadResult {
    Summary(SessionSummary),
    Midi(MidiReadout),
    Measurement(RangeMeasurement),
    Mixer(MixerReadout),
    Mix(MixAnalysis),
}

#[derive(Default)]
pub(super) struct Prepared {
    reads: VecDeque<Result<ReadResult, HostError>>,
    proposal: Option<Result<EditProposal, HostError>>,
}

impl Prepared {
    pub(super) fn verify(
        base: &Base,
        tempo: Option<u16>,
        mix: Option<&MixContext>,
        reply: ToolReply,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Self {
        let cancelled = || cancel.is_cancelled() || Instant::now() >= deadline;
        if reply.kind == tools::ReplyKind::Proposal {
            return Self {
                proposal: Some(match mix {
                    Some(_) => base.propose_mix(&reply.calls),
                    None => base.propose(&reply.calls, tempo),
                }),
                ..Self::default()
            };
        }
        let reads = reply
            .calls
            .iter()
            .map(|call| {
                if cancelled() {
                    return Err(HostError::Unavailable);
                }
                match (call, mix) {
                    (ToolCall::SessionSummary, _) => Ok(ReadResult::Summary(base.summary())),
                    (ToolCall::ReadMidi(query), _) => base.read(query).map(ReadResult::Midi),
                    (ToolCall::MeasureRange(query), _) => {
                        base.measure(query, &cancelled).map(ReadResult::Measurement)
                    }
                    (ToolCall::ReadMixer, Some(_)) => Ok(ReadResult::Mixer(base.mixer())),
                    (ToolCall::AnalyzeMix(query), Some(mix)) => {
                        base.analyze(mix, query, &cancelled).map(ReadResult::Mix)
                    }
                    _ => Err(HostError::OutsideScope),
                }
            })
            .collect();
        Self {
            reads,
            proposal: None,
        }
    }
}

pub(super) struct RequestHost<'a> {
    pub(super) base: &'a Base,
    pub(super) checkpoint: Option<CheckpointId>,
    pub(super) prepared: Prepared,
}

impl RequestHost<'_> {
    fn next(&mut self) -> Result<ReadResult, HostError> {
        self.prepared
            .reads
            .pop_front()
            .ok_or(HostError::Unavailable)?
    }
}

impl Host for RequestHost<'_> {
    type Proposal = EditProposal;

    fn before_agent_saved(&self, scope: &RequestScope) -> bool {
        self.checkpoint.is_some() && self.base.scope().request().request_id() == scope.id()
    }

    fn session_summary(&mut self, _: &RequestScope) -> Result<SessionSummary, HostError> {
        match self.next()? {
            ReadResult::Summary(result) => Ok(result),
            _ => Err(HostError::Unavailable),
        }
    }

    fn read_midi(&mut self, _: &RequestScope, _: &ReadMidi) -> Result<MidiReadout, HostError> {
        match self.next()? {
            ReadResult::Midi(result) => Ok(result),
            _ => Err(HostError::Unavailable),
        }
    }

    fn measure_range(
        &mut self,
        _: &RequestScope,
        _: &MeasureRange,
    ) -> Result<RangeMeasurement, HostError> {
        match self.next()? {
            ReadResult::Measurement(result) => Ok(result),
            _ => Err(HostError::Unavailable),
        }
    }

    fn read_mixer(&mut self, _: &RequestScope) -> Result<MixerReadout, HostError> {
        match self.next()? {
            ReadResult::Mixer(result) => Ok(result),
            _ => Err(HostError::Unavailable),
        }
    }

    fn analyze_mix(&mut self, _: &RequestScope, _: &AnalyzeMix) -> Result<MixAnalysis, HostError> {
        match self.next()? {
            ReadResult::Mix(result) => Ok(result),
            _ => Err(HostError::Unavailable),
        }
    }

    fn propose(&mut self, _: &RequestScope, _: &[ToolCall]) -> Result<EditProposal, HostError> {
        self.prepared
            .proposal
            .take()
            .ok_or(HostError::InvalidProposal)?
    }
}
