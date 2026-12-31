//! Calls from external tools: bounded reads of one song revision, and proposals that enter the
//! same review as the Assistant's own.

use std::collections::BTreeSet;

use foil_ai::{
    coordinator::{HostError, TimingSummary},
    mcp::{
        McpCall, McpRefusal, McpRequest, ReviewState, SongClip, SongClipKind, SongReview,
        SongSummary, SongTrack, SongTrackKind,
    },
    tools::{MeasureRange, ReadMidi, ToolCall, ToolId, ToolReply},
};
use foil_project::{
    review::proposal::{ApprovalAuthor, EditProposal, EditScope, ProposalOperation, RequestScope},
    session::{
        ChannelId, Clip, ClipId, Session,
        editing::Selection,
        versions::{VersionOp, VersionReason},
    },
    time::{MIDI_PPQ, Time},
};
use gpui_kit::{AppContext as _, Context, Task, Window};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Authority, Base, PendingReview, Publishing, Route, scope::music_at, view::markdown_lines,
};
use crate::{
    arrange::FoilApp,
    layout::Side,
    messages::{assistant as m, history::EXTERNAL_PROVIDER},
};

type Answer = Result<Value, McpRefusal>;

/// The limit on what a proposal may contain, applied to reads as well.
const MAX_EVENTS: usize = 4096;

fn refusal(error: HostError) -> McpRefusal {
    match error {
        HostError::OutsideScope => McpRefusal::OutsideSong,
        HostError::Unavailable => McpRefusal::Unavailable,
        HostError::InvalidProposal => McpRefusal::Invalid,
    }
}

fn json(value: impl Serialize) -> Answer {
    serde_json::to_value(value).map_err(|_| McpRefusal::Unavailable)
}

/// A revision number alone repeats between projects and branches, so tools get one that also
/// identifies the open edit history. It stays exact in JavaScript numbers.
fn revision(session: &Session) -> u64 {
    (session.origin() & 0xF_FFFF) << 32 | session.revision() & 0xFFFF_FFFF
}

fn track_id(id: ChannelId) -> Option<ToolId> {
    match id {
        ChannelId::Track(id) => Some(ToolId(id)),
        _ => None,
    }
}

fn clip_id(id: ClipId) -> Option<ToolId> {
    match id {
        ClipId::Project(id) => Some(ToolId(id)),
        _ => None,
    }
}

fn song_clip(session: &Session, clip: &Clip) -> Option<SongClip> {
    let (kind, pulses) = match clip.pulse_range() {
        Some(pulses) => (SongClipKind::Midi, pulses),
        None => {
            let time = clip.time_range()?;
            let at = |time| session.tempo().pulse_at(time).ok();
            (SongClipKind::Audio, at(time.start)?..at(time.end)?)
        }
    };
    Some(SongClip {
        clip_id: clip_id(clip.id())?,
        name: clip.name().to_owned(),
        kind,
        start_pulse: pulses.start,
        end_pulse: pulses.end,
    })
}

/// The tracks, clips and pulses that the edits touch, which is also what the user hears.
#[derive(Default)]
struct Touched {
    tracks: BTreeSet<ChannelId>,
    clips: BTreeSet<ClipId>,
    pulses: Option<std::ops::Range<u64>>,
}

impl Touched {
    fn read(session: &Session, calls: &[ToolCall]) -> Result<Self, McpRefusal> {
        let mut touched = Self::default();
        for call in calls {
            match call {
                ToolCall::CreateInstrumentClip(new) => {
                    touched.include(new.start_pulse, new.length_pulses)?;
                }
                ToolCall::AddMidiClip(new) => {
                    let track = ChannelId::Track(new.track_id.0);
                    session.channel(track).ok_or(McpRefusal::OutsideSong)?;
                    touched.tracks.insert(track);
                    touched.include(new.start_pulse, new.length_pulses)?;
                }
                ToolCall::EditMidi(edit) => {
                    let clip = session
                        .clip(ClipId::Project(edit.clip_id.0))
                        .ok_or(McpRefusal::OutsideSong)?;
                    let pulses = clip.pulse_range().ok_or(McpRefusal::OutsideSong)?;
                    touched.tracks.insert(clip.channel());
                    touched.clips.insert(clip.id());
                    touched.include(pulses.start, pulses.end - pulses.start)?;
                }
                _ => return Err(McpRefusal::Invalid),
            }
        }
        Ok(touched)
    }

    fn include(&mut self, start: u64, length: u64) -> Result<(), McpRefusal> {
        let end = start.checked_add(length).ok_or(McpRefusal::Invalid)?;
        self.pulses = Some(match self.pulses.take() {
            Some(pulses) => pulses.start.min(start)..pulses.end.max(end),
            None => start..end,
        });
        Ok(())
    }
}

/// A proposal on its way into review.
struct Incoming {
    id: Uuid,
    client: String,
    protocol: String,
    summary: String,
    epoch: u64,
    authority: Authority,
}

impl FoilApp {
    pub(crate) fn external_answer(
        &mut self,
        call: &McpCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Answer> {
        if self.session.is_demo() {
            return Task::ready(Err(McpRefusal::NoProject));
        }
        if self.live.visible {
            return Task::ready(Err(McpRefusal::Busy));
        }
        let answer = match &call.request {
            McpRequest::Summary => {
                json(self.external_summary(cx)).map(|value| Task::ready(Ok(value)))
            }
            McpRequest::ReadMidi(query) => self.external_read(call.id, query.clone(), cx),
            McpRequest::Measure { track, range } => {
                self.external_measure(call, *track, range.clone(), cx)
            }
            McpRequest::Propose {
                base_revision,
                reply,
            } => self.external_propose(call, *base_revision, reply.clone(), window, cx),
        };
        answer.unwrap_or_else(|refusal| Task::ready(Err(refusal)))
    }

    fn external_summary(&self, cx: &Context<Self>) -> SongSummary {
        let session = &self.session;
        let book = session.versions();
        let project = book.project_id();
        let review =
            self.external
                .last
                .filter(|(owner, _)| *owner == project)
                .map(|(_, id)| {
                    let waiting = self.assistant.review.as_ref().is_some_and(|review| {
                        review.proposal().scope().request().request_id() == id
                    });
                    let applied = || {
                        session
                            .approvals()
                            .iter()
                            .any(|record| record.request_id() == id)
                    };
                    SongReview {
                        proposal_id: id,
                        state: if waiting {
                            ReviewState::WaitingForReview
                        } else if applied() {
                            ReviewState::Applied
                        } else {
                            ReviewState::NotApplied
                        },
                    }
                });
        let selected_clips = match self.clip_selection() {
            Some(Selection::Clips(ids)) => ids.iter().copied().filter_map(clip_id).collect(),
            _ => Vec::new(),
        };
        let tracks = session
            .channels()
            .iter()
            .filter_map(|channel| {
                let kind = if channel.is_instrument() {
                    SongTrackKind::Instrument
                } else if channel.is_audio_track() {
                    SongTrackKind::Audio
                } else {
                    return None;
                };
                Some(SongTrack {
                    track_id: track_id(channel.id())?,
                    name: channel.name().to_owned(),
                    kind,
                    clips: session
                        .clips()
                        .iter()
                        .filter(|clip| clip.channel() == channel.id())
                        .filter_map(|clip| song_clip(session, clip))
                        .collect(),
                })
            })
            .collect();
        let map = session.tempo();
        let (playhead_pulse, tempo_bpm, [numerator, denominator]) =
            music_at(map, self.external_cursor().unwrap_or(Time::ZERO));
        let end_pulse = map.pulse_at(session.end_time()).unwrap_or_default();
        SongSummary {
            project: self.project_label(cx),
            branch: book.current().name().to_owned(),
            revision: revision(session),
            tempo_bpm,
            meter: format!("{numerator}/{denominator}"),
            timing: TimingSummary::new(map, 0, end_pulse.max(playhead_pulse.saturating_add(1))),
            pulses_per_quarter: MIDI_PPQ,
            playhead_pulse,
            selected_clips,
            edits_allowed: self.external.allows(project),
            review,
            tracks,
        }
    }

    fn external_cursor(&self) -> Option<Time> {
        self.session.tempo().time_at(self.transport.beat).ok()
    }

    /// Freezes the revision that a call reads. Nothing outside the tracks and clips is reachable.
    fn external_base(
        &self,
        id: Uuid,
        touched: &Touched,
        operations: &[ProposalOperation],
    ) -> Result<Base, McpRefusal> {
        let pulses = touched.pulses.clone().ok_or(McpRefusal::Invalid)?;
        let cursor = self.external_cursor().unwrap_or(Time::ZERO);
        let request = RequestScope::new(&self.session, id, cursor, pulses)
            .with_window_generation(self.assistant.generation)
            .with_selection(
                touched.tracks.iter().copied(),
                touched.clips.iter().copied(),
                [],
            );
        self.session
            .freeze_proposal_base(&EditScope::new(request, operations.iter().copied()))
            .map(Base::Original)
            .map_err(|_| McpRefusal::OutsideSong)
    }

    fn external_read(
        &self,
        id: Uuid,
        query: ReadMidi,
        cx: &Context<Self>,
    ) -> Result<Task<Answer>, McpRefusal> {
        let clip = self
            .session
            .clip(ClipId::Project(query.clip_id.0))
            .ok_or(McpRefusal::OutsideSong)?;
        let base = self.external_base(
            id,
            &Touched {
                tracks: [clip.channel()].into(),
                clips: [clip.id()].into(),
                pulses: Some(query.start_pulse..query.end_pulse),
            },
            &[],
        )?;
        Ok(cx.background_spawn(async move {
            let read = base.read(&query).map_err(refusal)?;
            if read.notes.len() + read.cc.len() > MAX_EVENTS {
                return Err(McpRefusal::TooLarge);
            }
            json(read)
        }))
    }

    fn external_measure(
        &self,
        call: &McpCall,
        track: ToolId,
        range: MeasureRange,
        cx: &Context<Self>,
    ) -> Result<Task<Answer>, McpRefusal> {
        let track = ChannelId::Track(track.0);
        self.session.channel(track).ok_or(McpRefusal::OutsideSong)?;
        let clips = self.session.clips().iter();
        let base = self.external_base(
            call.id,
            &Touched {
                tracks: [track].into(),
                clips: clips
                    .filter(|clip| clip.channel() == track)
                    .map(|clip| clip.id())
                    .collect(),
                pulses: Some(range.start_pulse..range.end_pulse),
            },
            &[],
        )?;
        let cancel = call.cancel.clone();
        Ok(cx.background_spawn(async move {
            let measured = base
                .measure(&range, &|| cancel.is_cancelled())
                .map_err(refusal)?;
            json(measured)
        }))
    }

    fn external_propose(
        &mut self,
        call: &McpCall,
        base_revision: u64,
        reply: ToolReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Task<Answer>, McpRefusal> {
        if !self.external.allows(self.session.versions().project_id()) {
            return Err(McpRefusal::ReadOnly);
        }
        if base_revision != revision(&self.session) {
            return Err(McpRefusal::Stale);
        }
        if self.assistant.busy() || self.assistant.disclose {
            return Err(McpRefusal::Busy);
        }
        if self.assistant.review.is_some() || self.extensions.review.is_some() {
            return Err(McpRefusal::ReviewPending);
        }
        if self.assistant_recording_busy() || self.version_blocked(cx).is_some() {
            return Err(McpRefusal::Busy);
        }
        let touched = Touched::read(&self.session, &reply.calls)?;
        let base = self.external_base(
            call.id,
            &touched,
            &[
                ProposalOperation::CreateInstrument,
                ProposalOperation::AddClip,
                ProposalOperation::EditEvents,
            ],
        )?;
        self.assistant.epoch += 1;
        self.assistant.notice = None;
        self.assistant.publishing = Some(Publishing::Checkpoint);
        cx.notify();
        let incoming = Incoming {
            id: call.id,
            client: call.client.clone(),
            protocol: call.protocol.clone(),
            summary: reply.text,
            epoch: self.assistant.epoch,
            authority: Authority::External(self.external.lease().clone()),
        };
        let cancel = call.cancel.clone();
        let prepared = cx.background_spawn(async move { base.propose(&reply.calls, None) });
        let epoch = incoming.epoch;
        Ok(cx.spawn_in(window, async move |view, cx| {
            let proposal = prepared.await.map_err(refusal);
            let (send, receive) = async_channel::bounded(1);
            let published = view.update_in(cx, |app, window, cx| {
                let cancelled = cancel.clone();
                let done = move |answer: Answer| {
                    // One answer fits the channel; a closed one means nobody is waiting.
                    send.try_send(answer).ok();
                };
                let result = proposal.and_then(|proposal| {
                    app.publish_external(incoming, proposal, cancelled, done, window, cx)
                });
                if result.is_err() {
                    app.finish_external(epoch, cx);
                }
                result
            });
            match published {
                Ok(Ok(())) => receive.recv().await.unwrap_or(Err(McpRefusal::Unavailable)),
                Ok(Err(refusal)) => Err(refusal),
                Err(_) => Err(McpRefusal::Unavailable), // The window closed.
            }
        }))
    }

    fn finish_external(&mut self, epoch: u64, cx: &mut Context<Self>) {
        if self.assistant.epoch == epoch {
            self.assistant.publishing = None;
        }
        cx.notify();
    }

    fn external_current(&self, incoming: &Incoming) -> Result<(), McpRefusal> {
        if self.assistant.epoch != incoming.epoch {
            return Err(McpRefusal::Stopped);
        }
        if !incoming.authority.current(&self.assistant.service) {
            return Err(McpRefusal::ReadOnly);
        }
        Ok(())
    }

    /// Saves a checkpoint before the proposal can be reviewed, like the Assistant's own requests.
    fn publish_external(
        &mut self,
        incoming: Incoming,
        proposal: EditProposal,
        cancel: foil_ai::CancellationToken,
        done: impl FnOnce(Answer) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), McpRefusal> {
        self.external_current(&incoming)?;
        if cancel.is_cancelled() {
            return Err(McpRefusal::Stopped);
        }
        if proposal.scope().request().revision() != self.session.revision()
            || proposal.scope().request().origin() != self.session.origin()
        {
            return Err(McpRefusal::Stale);
        }
        if self.version_blocked(cx).is_some() {
            return Err(McpRefusal::Busy);
        }
        let transition = self
            .session
            .prepare_version(VersionOp::Checkpoint {
                label: m::CHECKPOINT_LABEL.text(cx).into(),
                reason: VersionReason::BeforeAgent,
            })
            .map_err(|_| McpRefusal::Unavailable)?;
        let published = self.publish_version_transition(
            transition,
            Some(Box::new(move |app, result, _, cx| {
                let epoch = incoming.epoch;
                let answer = match result {
                    Ok(()) if cancel.is_cancelled() => Err(McpRefusal::Stopped),
                    Ok(()) => app.review_external(incoming, proposal, cx),
                    Err(notice) => {
                        if app.assistant.epoch == epoch {
                            app.assistant.fail(notice, cx);
                        }
                        Err(McpRefusal::Unavailable)
                    }
                };
                app.finish_external(epoch, cx);
                done(answer);
            })),
            window,
            cx,
        );
        published.map_err(|notice| {
            self.assistant.fail(notice, cx);
            McpRefusal::Unavailable
        })
    }

    fn review_external(
        &mut self,
        incoming: Incoming,
        proposal: EditProposal,
        cx: &mut Context<Self>,
    ) -> Answer {
        self.external_current(&incoming)?;
        let checkpoint = self
            .session
            .versions()
            .checkpoints()
            .rev()
            .find(|checkpoint| proposal.matches_checkpoint(checkpoint))
            .map(|checkpoint| checkpoint.id())
            .ok_or(McpRefusal::Stale)?;
        let Incoming {
            id,
            client,
            protocol,
            summary,
            authority,
            ..
        } = incoming;
        let review = PendingReview::new(
            proposal,
            Route {
                authority,
                author: ApprovalAuthor::new(client.clone(), EXTERNAL_PROVIDER, protocol),
            },
            checkpoint,
            markdown_lines(&summary),
            None,
        );
        let changes = review.count();
        self.assistant.review = Some(review);
        self.external.last = Some((self.session.versions().project_id(), id));
        if self.panels.side == Some(Side::Assistant) {
            self.assistant_opened(cx);
        } else {
            // Never move focus or switch panels for a result the user didn't ask for just now.
            self.announce_external(client);
        }
        Ok(json!({
            "proposal_id": id,
            "state": ReviewState::WaitingForReview,
            "changes": changes,
        }))
    }
}
