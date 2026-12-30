use super::{
    midi::{CcInput, MidiCc, MidiClipInput, NoteInput},
    *,
};

/// A checked candidate for follow-up reads, with the original scope for cumulative validation.
#[derive(Debug, Clone)]
pub struct EditProposalFollowUp {
    base: SongSnapshot,
    candidate: SongSnapshot,
    scope: EditScope,
}

impl EditProposal {
    /// Freeze the checked pending proposal for a new host request. No working data is changed.
    pub fn freeze_follow_up(
        &self,
        checked: &BTreeSet<GroupId>,
        request_id: Uuid,
    ) -> Result<EditProposalFollowUp, EditError> {
        if checked.is_empty() || self.is_mix() {
            return Err(EditError::Unavailable);
        }
        if request_id.is_nil() || request_id == self.scope().request.request_id {
            return Err(EditError::Invalid);
        }
        let base = self.base().clone();
        let candidate = self.candidate_with(checked)?.song_snapshot();
        let mut scope = self.scope().clone();
        scope.request.request_id = request_id;
        scope.provisional_clips = candidate
            .clips()
            .iter()
            .map(|clip| clip.id())
            .filter(|id| {
                base.clips()
                    .binary_search_by_key(id, |clip| clip.id())
                    .is_err()
            })
            .collect();
        Ok(EditProposalFollowUp {
            base,
            candidate,
            scope,
        })
    }
}

impl EditProposalFollowUp {
    pub const fn song(&self) -> &SongSnapshot {
        &self.candidate
    }
    pub const fn scope(&self) -> &EditScope {
        &self.scope
    }

    pub fn propose_midi(&self, operations: Vec<MidiOp>) -> Result<EditProposal, EditError> {
        // Check against the exact B the assistant read before translating back to the original A.
        let mut candidate = self.candidate.open();
        let drafts = validate::group(&candidate, &self.scope, operations)?;
        let selected: Vec<_> = drafts
            .iter()
            .zip(1..)
            .map(|(draft, id)| (GroupId(id), draft))
            .collect();
        let Delta::Midi(delta) = validate::build(&candidate, &self.scope, &selected)?.delta else {
            return Err(EditError::Unavailable);
        };
        if delta.is_empty() {
            return Err(EditError::Unavailable);
        }
        candidate.write_midi(&delta, true);
        let original = self.base.open();
        let mut scope = self.scope.clone();
        scope.provisional_clips.clear();
        let cumulative = compose(&original, &candidate, scope.request.pulses.end)?;
        let drafts = validate::group(&original, &scope, cumulative)?;
        prepare_proposal(&original, &scope, drafts)
    }
}

fn compose(
    original: &Session,
    candidate: &Session,
    boundary: u64,
) -> Result<Vec<MidiOp>, EditError> {
    let mut operations = Vec::new();
    if original.tempo() != candidate.tempo() {
        operations.push(MidiOp::SetTempo(
            candidate.tempo().initial_rate().bpm().round() as u16,
        ));
    }
    let mut instrument_clips = BTreeMap::<_, Vec<_>>::new();
    for after in candidate.clips() {
        let before = original.clip(after.id());
        if before.is_some_and(|before| Arc::ptr_eq(before, after)) {
            continue;
        }
        let (Some(range), Material::Midi(after_phrase)) = (after.pulse_range(), after.material())
        else {
            return Err(EditError::ProposalBounds);
        };
        if let Some(before) = before {
            let Material::Midi(before_phrase) = before.material() else {
                return Err(EditError::ProposalBounds);
            };
            let mut changes = Vec::new();
            diff_events(
                before_phrase.notes(),
                after_phrase.notes(),
                |n| n.id,
                |before, after| {
                    changes.push(match (before, after) {
                        (Some(_), Some(note)) => MidiChange::UpdateNote(note.id, note_input(note)),
                        (None, Some(note)) => MidiChange::InsertNote(note_input(note)),
                        (Some(note), None) => MidiChange::Delete(note.id),
                        (None, None) => unreachable!("event diff has a side"),
                    });
                },
            );
            diff_events(
                before_phrase.cc(),
                after_phrase.cc(),
                |p| p.id,
                |before, after| {
                    // Only the host could have inserted a point at the right edge. The cumulative
                    // validator will synthesize it again from the original A, if it is still needed.
                    if before.is_none()
                        && after.is_some_and(|point| range.start + point.pulse == boundary)
                    {
                        return;
                    }
                    changes.push(match (before, after) {
                        (Some(_), Some(point)) => MidiChange::UpdateCc(point.id, cc_input(point)),
                        (None, Some(point)) => MidiChange::InsertCc(cc_input(point)),
                        (Some(point), None) => MidiChange::Delete(point.id),
                        (None, None) => unreachable!("event diff has a side"),
                    });
                },
            );
            if !changes.is_empty() {
                operations.push(MidiOp::Patch {
                    clip: after.id(),
                    changes,
                });
            }
        } else {
            let clip = MidiClipInput::new(
                after.shared_name(),
                range.start,
                range.end - range.start,
                after_phrase.notes().iter().map(note_input).collect(),
                after_phrase.cc().iter().map(cc_input).collect(),
            );
            let track = after.channel();
            if original.channel(track).is_some() {
                operations.push(MidiOp::AddClip { track, clip });
            } else {
                instrument_clips.entry(track).or_default().push(clip);
            }
        }
    }
    for (track, clips) in instrument_clips {
        let channel = candidate.channel(track).ok_or(EditError::InvalidMidi)?;
        operations.push(MidiOp::AddTrack {
            name: channel.shared_name(),
            clips,
        });
    }
    Ok(operations)
}

fn diff_events<T: PartialEq>(
    before: &[T],
    after: &[T],
    id: impl Fn(&T) -> EventId,
    mut changed: impl FnMut(Option<&T>, Option<&T>),
) {
    let mut before: BTreeMap<_, _> = before.iter().map(|event| (id(event), event)).collect();
    for event in after {
        let old = before.remove(&id(event));
        if old != Some(event) {
            changed(old, Some(event));
        }
    }
    for old in before.into_values() {
        changed(Some(old), None);
    }
}

fn note_input(note: &MidiNote) -> NoteInput {
    NoteInput::new(
        note.channel,
        note.pitch,
        note.start_pulse,
        note.duration_pulses,
        note.velocity,
    )
}

fn cc_input(point: &MidiCc) -> CcInput {
    CcInput::new(point.channel, point.controller, point.pulse, point.value)
}
