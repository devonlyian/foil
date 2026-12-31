//! Running one command: the preflight, the exchange with its child and the checks between them.
//!
//! Nothing the child sends is used before the rules file has been read again and the call has
//! been checked against the window, the song and the selection it started with. Nothing here
//! approves an edit; a finished proposal is handed to the review.

use std::collections::BTreeSet;

use foil_extensions::{
    Answer, HostError, HostEvent, Job, Run,
    policy::{Capability, Origin, Song},
    protocol::{FailureCode, Operation, ProposalInput},
};
use foil_project::{
    review::proposal::EditProposal,
    session::{EditError, midi::EventId},
};
use foil_registry::packs::tools::{CommandKey, ToolId};
use gpui_kit::*;
use uuid::Uuid;

use super::{CallPhase, Invocation, Running};
use crate::{
    arrange::FoilApp,
    layout::Side,
    messages::{
        Notice, clip_edit::edit_error, extensions::invoke as m, extensions::rules as rules_m,
    },
};

/// Stands in for a child in tests. Its events and answers take the same path as a child's.
#[cfg(test)]
pub(crate) struct TestHost {
    pub(crate) events: async_channel::Receiver<Result<HostEvent, HostError>>,
    pub(crate) answers: async_channel::Sender<Answer>,
}

enum Host {
    Child(Run),
    #[cfg(test)]
    Test(TestHost),
}

impl Host {
    async fn next(&mut self) -> Result<HostEvent, HostError> {
        match self {
            Self::Child(run) => run.next().await,
            #[cfg(test)]
            Self::Test(host) => host
                .events
                .recv()
                .await
                .map_err(|_| HostError::Disconnected)?,
        }
    }

    async fn respond(&mut self, answer: Answer) -> Result<(), HostError> {
        match self {
            Self::Child(run) => run.respond(answer).await,
            #[cfg(test)]
            Self::Test(host) => host
                .answers
                .send(answer)
                .await
                .map_err(|_| HostError::Disconnected),
        }
    }
}

/// Why a run ended early. `None` means it was cancelled, or its window closed, and there is
/// nothing to say.
type Stopped = Option<Notice>;

impl FoilApp {
    /// The one way to run a command, from any surface.
    pub(crate) fn invoke_extension(
        &mut self,
        key: CommandKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(notice) = self.begin_extension_call(&key, window, cx) {
            self.extension_failure(key, notice, cx);
        }
    }

    fn begin_extension_call(
        &mut self,
        key: &CommandKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        if self.extension_modal() || self.typing(window, cx) || self.composing(cx) {
            return Err(m::NOT_NOW.into());
        }
        if let Some(notice) = self.extension_blocked(key, cx) {
            return Err(notice);
        }
        let id: ToolId = key.tool_id().parse().map_err(|_| m::NOT_REGISTERED)?;
        let lease = self
            .extensions
            .catalog
            .lease(&id)
            .map_err(|_| m::NOT_REGISTERED)?;
        let permissions = lease.package().permissions().clone();
        let read = permissions.contains(&Capability::ReadNotes);
        let base = self.extension_base(
            Uuid::new_v4(),
            lease.activation(),
            read,
            read && permissions.contains(&Capability::ProposeEdits),
        )?;
        let call = Invocation {
            request_id: base.scope().request().request_id(),
            window: window.window_handle().window_id(),
            key: key.clone(),
            lease,
            policy_revision: self.extensions.policy_revision,
            base,
            prevent_overlap: self.extension_prevent_overlap(),
            once: BTreeSet::new(),
            source_name: self.extensions.source_name(&id),
        };
        self.extensions.retry = None;
        self.extensions.status = None;
        // Progress and the review appear where the user started the command; a later result
        // moves neither the panel nor the focus.
        self.side(Some(Side::Tools), window, cx);
        let pending = self
            .extensions
            .grants
            .pending(
                &self.extensions.policy,
                call.lease.source(),
                &call.key,
                &permissions,
                call.song(),
                &call.once,
            )
            .map_err(|(capability, decision)| denied(capability, decision.origin))?;
        if pending.is_empty() {
            self.start_extension_call(call, window, cx);
        } else {
            self.ask_extension(call, pending, window, cx);
        }
        Ok(())
    }

    /// Why `key` can't run now, apart from text input and modals, which only matter at the
    /// moment it is chosen.
    pub(crate) fn extension_blocked(&self, key: &CommandKey, cx: &App) -> Option<Notice> {
        self.extension_preflight(key, cx).err()
    }

    fn extension_preflight(&self, key: &CommandKey, cx: &App) -> Result<(), Notice> {
        let extensions = &self.extensions;
        if extensions.safe_mode {
            return Err(m::SAFE_MODE.into());
        }
        if let Some(notice) = &extensions.policy_error {
            return Err(notice.clone());
        }
        if !extensions.available() {
            return Err(m::UNAVAILABLE.into());
        }
        if self.session.is_demo() {
            return Err(m::DEMO.into());
        }
        let (id, entry) = extensions
            .catalog
            .iter()
            .find(|(id, _)| id.as_str() == key.tool_id())
            .filter(|(_, entry)| entry.enabled())
            .ok_or(m::NOT_REGISTERED)?;
        let package = &entry
            .active()
            .filter(|snapshot| {
                snapshot
                    .package
                    .commands()
                    .iter()
                    .any(|command| command.key() == key)
            })
            .ok_or(m::NOT_REGISTERED)?
            .package;
        if extensions.running.contains_key(id) {
            return Err(m::ALREADY_RUNNING.into());
        }
        // One question at a time, including an answer that is still being saved.
        if extensions.consent.is_some() || extensions.saving.is_some() {
            return Err(m::NOT_NOW.into());
        }
        let permissions = package.permissions();
        let song = Song {
            project_id: self.session.versions().project_id(),
            origin: self.session.origin(),
        };
        extensions
            .grants
            .pending(
                &extensions.policy,
                entry.source_id(),
                key,
                permissions,
                song,
                &BTreeSet::new(),
            )
            .map_err(|(capability, decision)| denied(capability, decision.origin))?;
        self.extension_output_ready()?;
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.plugin_flush_pending())
        {
            return Err(m::ENGINE_BUSY.into());
        }
        if let Some(message) = self.version_blocked(cx) {
            return Err(message.into());
        }
        if !self.music_pointer_allowed(cx) || self.time.gesturing() {
            return Err(m::NOT_NOW.into());
        }
        if permissions.contains(&Capability::ProposeEdits) && self.extension_review_busy() {
            return Err(m::REVIEW_BUSY.into());
        }
        if permissions.contains(&Capability::ReadNotes) {
            self.extension_selection()?;
        }
        Ok(())
    }

    /// Panic and recording end a run at every stage. Live owns the output, so nothing runs there.
    fn extension_output_ready(&self) -> Result<(), Notice> {
        if self.live.visible {
            return Err(m::NOT_NOW.into());
        }
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
        {
            return Err(m::PANIC.into());
        }
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            return Err(m::RECORDING.into());
        }
        Ok(())
    }

    fn extension_review_busy(&self) -> bool {
        self.extensions.review.is_some()
            || self.assistant_review_busy()
            || self.has_music_comparison()
    }

    /// Whether `call` may still go on to `phase`. [`CallPhase::Start`] leaves unanswered
    /// permissions and the rules revision to [`Self::start_extension_call`].
    pub(crate) fn check_extension_call(
        &self,
        call: &Invocation,
        phase: CallPhase,
        window: &Window,
        cx: &App,
    ) -> Result<(), Notice> {
        let extensions = &self.extensions;
        if window.window_handle().window_id() != call.window {
            return Err(m::SONG_CHANGED.into());
        }
        if let Some(notice) = &extensions.policy_error {
            return Err(notice.clone());
        }
        if !extensions.available() {
            return Err(if extensions.rules.current() {
                m::UNAVAILABLE.into()
            } else {
                m::RULES_CHANGED.into()
            });
        }
        let pending = extensions
            .grants
            .pending(
                &extensions.policy,
                call.lease.source(),
                &call.key,
                call.lease.package().permissions(),
                call.song(),
                &call.once,
            )
            .map_err(|(capability, decision)| denied(capability, decision.origin))?;
        if phase != CallPhase::Start {
            if !pending.is_empty() {
                return Err(m::REVOKED.into());
            }
            if call.policy_revision != extensions.policy_revision {
                return Err(m::RULES_CHANGED.into());
            }
        }
        if !extensions.catalog.is_current(&call.lease) {
            return Err(m::TOOL_CHANGED.into());
        }
        let request = call.request();
        if self.session.is_demo()
            || self.replacing()
            || request.document_id() != self.session.versions().project_id()
            || request.origin() != self.session.origin()
            || request.branch() != self.session.versions().active_branch()
            || request.revision() != self.session.revision()
            || request.permission_generation() != self.session.approval_generation()
        {
            return Err(m::SONG_CHANGED.into());
        }
        self.extension_output_ready()?;
        // Starting and applying are the user's own acts; a run in between carries on while
        // the user works elsewhere.
        if matches!(phase, CallPhase::Start | CallPhase::Apply) {
            if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_flush_pending())
            {
                return Err(m::ENGINE_BUSY.into());
            }
            if let Some(message) = self.version_blocked(cx) {
                return Err(message.into());
            }
            if self.extension_modal()
                || !self.music_pointer_allowed(cx)
                || self.time.gesturing()
                || self.composing(cx)
            {
                return Err(m::NOT_NOW.into());
            }
        }
        // Once a proposal is under review its target stays, wherever the selection goes. Until
        // then, including when the finished run is offered for review, it must still match.
        let check_selection = !request.notes().is_empty() && phase != CallPhase::Apply;
        if !self.extension_selection_current(call, check_selection) {
            return Err(m::SELECTION_CHANGED.into());
        }
        if !self.extension_overlap_current(call) {
            return Err(m::OVERLAP_CHANGED.into());
        }
        Ok(())
    }

    /// Reads the rules file again, so that no stage relies on the watch having noticed a change.
    pub(crate) fn extension_policy_check(
        &self,
        call: &Invocation,
        cx: &App,
    ) -> Task<Result<(), Notice>> {
        let Some(store) = self.extensions.policy_store.clone() else {
            return Task::ready(Err(m::UNAVAILABLE.into()));
        };
        let expected = call.policy_revision;
        cx.background_spawn(async move {
            match store.load() {
                Ok((_, revision)) if revision == expected => Ok(()),
                Ok(_) => Err(m::RULES_CHANGED.into()),
                Err(error) => Err(Notice::detail(m::RULES_INVALID, error)),
            }
        })
    }

    /// Runs a call whose permissions have all been answered.
    pub(crate) fn start_extension_call(
        &mut self,
        mut call: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The rules in effect now, including an answer just saved, are those the call runs by.
        call.policy_revision = self.extensions.policy_revision;
        let id = call.lease.tool().clone();
        if self.extensions.running.contains_key(&id) {
            self.extension_failure(call.key, m::ALREADY_RUNNING.into(), cx);
            return;
        }
        if let Err(notice) = self.extension_submittable(&call, window, cx) {
            self.extension_failure(call.key, notice, cx);
            return;
        }
        let checked = self.extension_policy_check(&call, cx);
        let running = call.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = drive(&view, &running, checked, cx).await;
            view.update_in(cx, |app, window, cx| {
                app.finish_extension_call(running, outcome, window, cx)
            })
            .ok(); // The window closed.
        });
        self.extensions
            .running
            .insert(id, Running { call, _task: task });
        cx.notify();
    }

    fn extension_submittable(
        &self,
        call: &Invocation,
        window: &Window,
        cx: &App,
    ) -> Result<(), Notice> {
        self.check_extension_call(call, CallPhase::Start, window, cx)?;
        let pending = self
            .extensions
            .grants
            .pending(
                &self.extensions.policy,
                call.lease.source(),
                &call.key,
                call.lease.package().permissions(),
                call.song(),
                &call.once,
            )
            .map_err(|(capability, decision)| denied(capability, decision.origin))?;
        if pending.is_empty() {
            Ok(())
        } else {
            Err(m::REVOKED.into())
        }
    }

    fn submit_extension_call(
        &mut self,
        call: &Invocation,
        window: &Window,
        cx: &App,
    ) -> Result<Host, Notice> {
        self.extension_submittable(call, window, cx)?;
        #[cfg(test)]
        if let Some(host) = self.extensions.test_host.take() {
            return Ok(Host::Test(host));
        }
        let supervisor = self.extensions.supervisor.as_ref().ok_or(m::UNAVAILABLE)?;
        supervisor
            .submit(Job::Invoke {
                package: call.lease.package().clone(),
                request_id: call.request_id,
                command: call.key.clone(),
            })
            .map(Host::Child)
            .map_err(|error| host_notice(error).unwrap_or_else(|| m::UNAVAILABLE.into()))
    }

    fn finish_extension_call(
        &mut self,
        call: Invocation,
        outcome: Result<Option<EditProposal>, Stopped>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = call.lease.tool();
        if self
            .extensions
            .running
            .get(id)
            .is_none_or(|running| running.call.request_id != call.request_id)
        {
            return;
        }
        self.extensions.running.remove(id);
        let outcome = outcome.and_then(|proposal| {
            self.check_extension_call(&call, CallPhase::Review, window, cx)?;
            if proposal.is_some() && self.extension_review_busy() {
                return Err(Some(m::REVIEW_BUSY.into()));
            }
            Ok(proposal)
        });
        match outcome {
            Ok(Some(proposal)) => self.offer_extension_review(call, proposal, window, cx),
            Ok(None) => self.extension_status(m::NO_CHANGES.into(), cx),
            Err(Some(notice)) => self.extension_failure(call.key, notice, cx),
            Err(None) => cx.notify(),
        }
        self.refresh_extension_palette(window, cx);
    }
}

/// Exchanges messages with the child until it has finished, returning its one proposal.
async fn drive(
    view: &WeakEntity<FoilApp>,
    call: &Invocation,
    checked: Task<Result<(), Notice>>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<EditProposal>, Stopped> {
    checked.await?;
    let mut host = view
        .update_in(cx, |app, window, cx| {
            app.submit_extension_call(call, window, cx)
        })
        .map_err(|_| None)??;
    let permissions = call.lease.package().permissions();
    let request = call.request();
    // The note IDs actually given to the child; it may propose changes to no others.
    let mut given: Option<Vec<u64>> = None;
    let mut proposal = None;
    loop {
        let event = host.next().await.map_err(host_notice)?;
        match event {
            HostEvent::ReadNotes => {
                if !permissions.contains(&Capability::ReadNotes) || given.is_some() {
                    return Err(Some(m::PROTOCOL.into()));
                }
                authorize(view, call, CallPhase::Read, cx).await?;
                let note_ids: Vec<u64> = request.notes().iter().map(|id| id.0).collect();
                given = Some(note_ids.clone());
                let answer = Answer::Selection {
                    revision: request.revision(),
                    note_ids,
                };
                host.respond(answer).await.map_err(host_notice)?;
            }
            HostEvent::Propose(input) => {
                if !permissions.contains(&Capability::ProposeEdits) || proposal.is_some() {
                    return Err(Some(m::PROTOCOL.into()));
                }
                authorize(view, call, CallPhase::Propose, cx).await?;
                let shifts = given
                    .as_deref()
                    .filter(|ids| input.validate(request.revision(), ids))
                    .map(|_| shifts(input))
                    .ok_or_else(|| Some(m::INVALID_PROPOSAL.into()))?;
                let base = call.base.clone();
                let prevent_overlap = call.prevent_overlap;
                let built = cx
                    .background_spawn(async move {
                        let proposal = base.propose_transpose(&shifts).map_err(proposal_notice)?;
                        if prevent_overlap {
                            FoilApp::extension_overlap(&proposal)?;
                        }
                        Ok::<_, Notice>(proposal)
                    })
                    .await?;
                proposal = Some(built);
                host.respond(Answer::Accepted).await.map_err(host_notice)?;
            }
            HostEvent::Completed => break,
        }
    }
    policy_check(view, call, cx).await?;
    Ok(proposal)
}

async fn policy_check(
    view: &WeakEntity<FoilApp>,
    call: &Invocation,
    cx: &mut AsyncWindowContext,
) -> Result<(), Stopped> {
    view.update(cx, |app, cx| app.extension_policy_check(call, cx))
        .map_err(|_| None)?
        .await
        .map_err(Some)
}

/// Reads the rules again, then checks the call in its own window before answering the child.
async fn authorize(
    view: &WeakEntity<FoilApp>,
    call: &Invocation,
    phase: CallPhase,
    cx: &mut AsyncWindowContext,
) -> Result<(), Stopped> {
    policy_check(view, call, cx).await?;
    view.update_in(cx, |app, window, cx| {
        app.check_extension_call(call, phase, window, cx)
    })
    .map_err(|_| None)?
    .map_err(Some)
}

/// The shifts of an input that has passed [`ProposalInput::validate`].
fn shifts(input: ProposalInput) -> Vec<(EventId, i16)> {
    input
        .operations
        .into_iter()
        .flat_map(
            |Operation::Transpose {
                 note_ids,
                 semitones,
             }| { note_ids.into_iter().map(move |id| (EventId(id), semitones)) },
        )
        .collect()
}

fn denied(capability: Capability, origin: Origin) -> Notice {
    let capability = match capability {
        Capability::ReadNotes => rules_m::READ_NOTES,
        Capability::ProposeEdits => rules_m::PROPOSE_EDITS,
    };
    let origin = match origin {
        Origin::Default => rules_m::FROM_DEFAULT,
        Origin::Extension => rules_m::FROM_EXTENSION,
        Origin::Command => rules_m::FROM_COMMAND,
    };
    Notice::formatted(move |locale| m::denied(locale, capability, origin))
}

fn proposal_notice(error: EditError) -> Notice {
    match error {
        EditError::ProposalBounds => m::PITCH_RANGE.into(),
        EditError::StaleProposal => m::SONG_CHANGED.into(),
        error => Notice::formatted(move |locale| edit_error(locale, &error)),
    }
}

/// `None` for a cancelled run, which needs no report.
pub(super) fn host_notice(error: HostError) -> Stopped {
    let message = match error {
        HostError::Cancelled => return None,
        HostError::Busy => m::HOST_BUSY,
        HostError::Spawn => m::SPAWN,
        HostError::Timeout => m::TIMEOUT,
        HostError::Protocol => m::PROTOCOL,
        HostError::Disconnected => m::DISCONNECTED,
        HostError::Child(code) => match code {
            FailureCode::InvalidModule => m::INVALID_MODULE,
            FailureCode::Registration => m::REGISTRATION,
            FailureCode::Forbidden => m::FORBIDDEN,
            FailureCode::InvalidProposal => m::INVALID_PROPOSAL,
            FailureCode::Exception => m::EXCEPTION,
            FailureCode::ResourceLimit => m::RESOURCE_LIMIT,
        },
    };
    Some(message.into())
}
