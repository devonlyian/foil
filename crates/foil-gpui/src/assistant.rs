mod external;
mod host;
mod review;
mod scope;
mod view;

#[cfg(test)]
pub(crate) mod tests;

use std::{
    collections::BTreeSet,
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
};

use foil_ai::{
    CancellationToken,
    coordinator::{
        Charge, Connection, ConversationTurn, Coordinator, Error, ModelCall, ModelResult,
        ProjectStamp, PublishedCostBounds, SendApproval, State,
    },
    provider::{ConnectionGeneration, ConnectionId, ProviderRegistry, Support},
    tools::{PermissionMode, ReplyKind, ToolId, ToolName},
};
use foil_audio::AnalysisJob;
use foil_project::{
    review::proposal::{ApprovalAuthor, EditProposal, EditProposalBase, EditScope, RequestScope},
    session::{
        ChannelId, ClipId, Session,
        versions::{CheckpointId, VersionOp, VersionReason},
    },
    time::Time,
};
use gpui_kit::{
    component::input::{IndentInline, OutdentInline, TextareaState},
    *,
};

use crate::{
    analysis::analysis_failed,
    arrange::FoilApp,
    connections::{ConnectionSelector, ConnectionService},
    external::Lease,
    layout::Side,
    messages::{Notice, assistant as m},
    preferences::Preferences,
};
use host::{Base, MixContext, Prepared, RequestHost};
use review::PendingReview;
use scope::ScopeForm;

const COMPOSE_CONTEXT: &str = "FoilAssistantCompose";
actions!(foil_assistant, [SubmitPrompt]);

pub(crate) fn bind_keys(cx: &mut App) {
    let key = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    // A text area takes Tab for indenting. Unbound there, Tab moves the focus as in other fields.
    let input = Some("FoilAssistantCompose > Input");
    cx.bind_keys([
        KeyBinding::new(key, SubmitPrompt, Some(COMPOSE_CONTEXT)),
        KeyBinding::new("tab", Unbind(IndentInline.name().into()), input),
        KeyBinding::new("shift-tab", Unbind(OutdentInline.name().into()), input),
    ]);
}

#[derive(Clone)]
struct Route {
    authority: Authority,
    author: ApprovalAuthor,
}

/// What has to stay valid for a request to run and for its proposal to be applied.
#[derive(Clone)]
enum Authority {
    Model {
        id: ConnectionId,
        lease: ConnectionGeneration,
    },
    External(Lease),
}

impl Authority {
    fn current(&self, service: &ConnectionService) -> bool {
        match self {
            Self::Model { id, lease } => lease.is_current() && service.selected() == Some(*id),
            Self::External(lease) => lease.is_current(),
        }
    }
}

impl Route {
    fn current(&self, service: &ConnectionService) -> bool {
        self.authority.current(service)
    }
}

struct Request {
    project: ProjectStamp,
    route: Route,
    base: Base,
    proof: EditProposalBase,
    checkpoint: Option<CheckpointId>,
    tempo: Option<u16>,
    /// What to measure if the request is about the mix.
    mix: Option<MixContext>,
    draft: SharedString,
    requested_key: Option<SharedString>,
    mode: PermissionMode,
    ever_sent: bool,
    tools: Vec<ToolName>,
}

struct Exchange {
    request: SharedString,
    reply: Option<SharedString>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publishing {
    Checkpoint,
    Branch,
}

pub(crate) struct AssistantState {
    draft: Entity<TextareaState>,
    service: ConnectionService,
    selector: Entity<ConnectionSelector>,
    coordinator: Coordinator<EditProposal>,
    request: Option<Request>,
    review: Option<PendingReview>,
    conversation: Vec<Exchange>,
    mode: PermissionMode,
    continue_turn: bool,
    follow_up: bool,
    run_plan: bool,
    accept_cost: bool,
    disclose: bool,
    retry: bool,
    branch_name: bool,
    publishing: Option<Publishing>,
    notice: Option<Notice>,
    scope: ScopeForm,
    scroll: ScrollHandle,
    setup_open: bool,
    generation: u64,
    permissions: u64,
    epoch: u64,
    task: Option<Task<()>>,
}

impl AssistantState {
    pub(crate) fn new(
        session: &Session,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) -> Self {
        let service = Preferences::connections(cx);
        let selector = cx.new(|cx| ConnectionSelector::new(service.clone(), cx));
        Self {
            draft: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(2)
                    .placeholder(crate::messages::DRAFT.text(cx))
            }),
            service,
            selector,
            coordinator: Coordinator::default(),
            request: None,
            review: None,
            conversation: Vec::new(),
            mode: PermissionMode::Ask,
            continue_turn: false,
            follow_up: true,
            run_plan: false,
            accept_cost: false,
            disclose: false,
            retry: false,
            branch_name: false,
            publishing: None,
            notice: None,
            scope: ScopeForm::new(session, window, cx),
            scroll: ScrollHandle::new(),
            setup_open: true,
            generation,
            permissions: 0,
            epoch: 0,
            task: None,
        }
    }

    pub(crate) fn relocalize(&self, window: &mut Window, cx: &mut App) {
        self.draft.update(cx, |input, cx| {
            input.set_placeholder(crate::messages::DRAFT.text(cx), window, cx)
        });
    }

    #[cfg(test)]
    pub(crate) fn draft(&self) -> &Entity<TextareaState> {
        &self.draft
    }

    pub(crate) fn typing(&self, window: &Window, cx: &App) -> bool {
        self.draft.focus_handle(cx).is_focused(window)
            || self
                .scope
                .inputs()
                .any(|input| input.focus_handle(cx).is_focused(window))
            || self.selector.read(cx).typing(window, cx)
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.draft.read(cx).is_composing()
            || self
                .scope
                .inputs()
                .any(|input| input.read(cx).is_composing())
            || self.selector.read(cx).composing(cx)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn sync_default_tempo(
        &self,
        bpm: u16,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        self.scope.sync_default_tempo(bpm, window, cx);
    }

    pub(crate) fn branch_changed(&mut self) {
        self.revoke();
        self.coordinator = Coordinator::default();
        self.review = None;
        self.branch_name = false;
        self.continue_turn = false;
        self.run_plan = false;
        self.scope.target = scope::Target::Unset;
        self.setup_open = true;
        self.notice = Some(m::BRANCH_CHANGED.into());
    }

    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<FoilApp>) {
        self.revoke();
        self.coordinator = Coordinator::default();
        self.review = None;
        self.conversation.clear();
        self.draft
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn revoke(&mut self) {
        self.permissions += 1;
        self.epoch += 1;
        self.coordinator.stop();
        self.task = None;
        self.request = None;
        self.disclose = false;
        self.publishing = None;
    }

    fn busy(&self) -> bool {
        self.publishing.is_some()
            || matches!(self.coordinator.state(), State::Running | State::Verifying)
    }

    fn stop(&mut self) {
        self.epoch += 1;
        self.coordinator.stop();
        self.publishing = None;
        self.task = None;
        self.disclose = false;
        self.notice = None;
    }

    fn stamp(&self, session: &Session) -> ProjectStamp {
        ProjectStamp {
            window_generation: self.generation,
            document_id: session.versions().project_id(),
            origin: session.origin(),
            branch: session.versions().active_branch(),
            revision: session.revision(),
            permissions_generation: self.permissions,
        }
    }

    fn request_current(&self) -> bool {
        self.request
            .as_ref()
            .is_some_and(|request| request.route.current(&self.service))
    }

    fn fail(&mut self, notice: Notice, cx: &mut Context<FoilApp>) {
        self.notice = Some(notice);
        cx.notify();
    }

    fn route(&self) -> Result<(Connection, Route), Notice> {
        let id = self.service.selected().ok_or(m::NO_CONNECTION)?;
        let registry = self
            .service
            .registry()
            .map_err(|error| m::error(Error::Provider(error)))?;
        let profile = registry
            .connections()
            .map_err(|error| m::error(Error::Provider(error)))?
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or(m::NO_CONNECTION)?;
        let lease = registry
            .connection_generation(id)
            .map_err(|error| m::error(Error::Provider(error)))?;
        let model = profile.model.as_deref().ok_or(m::NO_CONNECTION)?;
        let models = registry
            .cached_models(id)
            .map_err(|error| m::error(Error::Provider(error)))?;
        let catalog_model = models.iter().find(|entry| entry.id == model);
        let bounds = catalog_model.and_then(|model| {
            let rates = model.pricing?;
            // Profiles may contain user estimates; only published catalog maxima
            // are suitable for enforcing a hard cap.
            Some(PublishedCostBounds {
                max_input_tokens: model.max_input_tokens?.try_into().ok()?,
                max_output_tokens: model.max_output_tokens?.try_into().ok()?,
                max_usd_per_token: rates.input_usd_per_token.max(rates.output_usd_per_token),
            })
        });
        let connection = Connection::new(&profile, lease.clone(), bounds)
            .map_err(m::error)?
            .with_native_tools(catalog_model.map_or(Support::Unknown, |model| model.native_tools));
        let route = Route {
            authority: Authority::Model { id, lease },
            author: ApprovalAuthor::new("Assistant", profile.provider.as_str(), model),
        };
        Ok((connection, route))
    }
}

impl FoilApp {
    /// Whether the Assistant has a request or proposal that another review must wait for.
    pub(crate) fn assistant_review_busy(&self) -> bool {
        self.assistant.busy() || self.assistant.disclose || self.assistant.review.is_some()
    }

    pub(crate) fn sync_assistant_authority(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.assistant;
        let request_revoked = state
            .request
            .as_ref()
            .is_some_and(|request| !request.route.current(&state.service));
        let review_revoked = state
            .review
            .as_mut()
            .is_some_and(|review| review.revoke_if_connection_changed(&state.service));
        if request_revoked || review_revoked {
            state.revoke();
            state.notice = Some(match self.session.revoke_approvals() {
                Ok(()) => m::AUTH_CHANGED.into(),
                Err(error) => proposal_error(error),
            });
        }
        if review_revoked && self.assistant_owns_comparison() {
            self.invalidate_music_comparison(cx);
            self.clear_music_comparison(cx);
        }
    }

    pub(crate) fn assistant_opened(&mut self, cx: &mut Context<Self>) {
        self.clear_external_arrival();
        if !self.session.is_demo()
            && (!self.has_music_comparison() || self.assistant_owns_comparison())
            && self
                .assistant
                .review
                .as_ref()
                .is_some_and(|review| review.stats().is_none())
        {
            self.install_assistant_comparison(cx);
        }
    }

    pub(crate) fn assistant_closed(&mut self) {
        self.assistant.revoke();
        self.assistant.coordinator = Coordinator::default();
        self.assistant.review = None;
        self.assistant.conversation.clear();
    }

    pub(crate) fn assistant_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session.is_demo()
            || self.panels.side != Some(Side::Assistant)
            || self.assistant.composing(cx)
        {
            return false;
        }
        if self
            .assistant
            .selector
            .update(cx, |selector, cx| selector.dismiss(window, cx))
        {
            return true;
        }
        if self.assistant.disclose && !self.assistant.busy() {
            self.assistant.disclose = false;
            cx.notify();
            return true;
        }
        if self.assistant.branch_name && !self.assistant.busy() {
            self.assistant.branch_name = false;
            cx.notify();
            return true;
        }
        if self.assistant_owns_comparison() {
            return self.close_music_comparison(window, cx);
        }
        false
    }

    /// Whether the next request refines the waiting proposal instead of using the chosen scope.
    fn assistant_follows(&self) -> bool {
        self.assistant.review.as_ref().is_some_and(|review| {
            self.assistant.mode == PermissionMode::Agent
                && self.assistant.follow_up
                && review.authorized(&self.assistant.service)
                && review.can_follow(self.session.revision())
        })
    }

    /// What the next request measures if it is about the mix.
    fn assistant_mix(&self) -> Option<MixContext> {
        let range = self.assistant.scope.mix_range(self.loop_region())?;
        (!self.assistant_follows()).then(|| MixContext {
            range,
            rate_hz: self.render_rate(),
        })
    }

    fn prepare_assistant_prompt(&mut self, cx: &mut Context<Self>) -> Result<(), Notice> {
        if self.extensions.review.is_some() {
            return Err(m::EXTENSION_REVIEW.into());
        }
        let mix = self.assistant_mix();
        if let Some(mix) = &mix {
            AnalysisJob::prepare(&self.session, &mix.range, mix.rate_hz, false)
                .map_err(analysis_failed)?;
        }
        let stamp = self.assistant.stamp(&self.session);
        let (connection, route) = self.assistant.route()?;
        let mode = self.assistant.mode;
        let resolved = self
            .assistant
            .scope
            .resolve(&self.session, self.loop_region(), mode, cx);
        let follows = self.assistant_follows();
        let follow = self.assistant.review.as_ref().filter(|_| follows);
        let cursor = self
            .session
            .tempo()
            .time_at(self.transport.beat)
            .unwrap_or(Time::ZERO);
        let (music, limits, key) = if let Some(review) = follow {
            (
                review.follow_music(&self.session, cursor)?,
                self.assistant.scope.limits(cx)?,
                None,
            )
        } else {
            let resolved = resolved.as_ref().map_err(Clone::clone)?;
            (
                resolved.music(&self.session, cursor),
                resolved.limits,
                resolved.key.as_deref(),
            )
        };
        let draft = self.assistant.draft.read(cx).value();
        let prompt = if let Some(key) = key {
            format!("{draft}\n\nRequested musical key: {key}")
        } else {
            draft.to_string()
        };
        let requested_key = key.map(|key| key.to_owned().into());
        let continued = self
            .assistant
            .coordinator
            .turn()
            .cloned()
            .filter(|_| self.assistant.continue_turn || self.assistant.run_plan);
        if self.assistant.run_plan {
            self.assistant
                .coordinator
                .run_plan(continued.ok_or(m::AUTH_CHANGED)?, prompt)
                .map_err(m::error)?;
        } else {
            self.assistant
                .coordinator
                .begin(mode, prompt, continued)
                .map_err(m::error)?;
        }
        // Scope operations and the disclosure are generated together. The editor's
        // current selection never retargets a consented request.
        let proof_music = music.range.clone();
        let request = self
            .assistant
            .coordinator
            .set_scope(stamp, music, connection, limits)
            .map_err(m::error)?;
        let project = RequestScope::new(&self.session, request.id(), cursor, proof_music)
            .with_window_generation(stamp.window_generation);
        let (proof, base, tempo) = if let Some(review) = follow {
            let proof = self
                .session
                .freeze_proposal_base(&EditScope::new(project, []))
                .map_err(proposal_error)?;
            let base = review
                .proposal()
                .freeze_follow_up(review.checked(), request.id())
                .map_err(proposal_error)?;
            (proof, Base::FollowUp(base), None)
        } else {
            let resolved = resolved?;
            let project = project.with_selection(
                resolved.tracks.iter().copied(),
                resolved.clips.iter().copied(),
                resolved.notes.iter().copied(),
            );
            let proof = self
                .session
                .freeze_proposal_base(&resolved.edit_scope(project, mode))
                .map_err(proposal_error)?;
            (proof.clone(), Base::Original(proof), resolved.tempo)
        };
        self.assistant.request = Some(Request {
            project: stamp,
            route,
            base,
            proof,
            checkpoint: None,
            tempo,
            mix,
            draft,
            requested_key,
            mode,
            ever_sent: false,
            tools: Vec::new(),
        });
        self.assistant.accept_cost = false;
        self.assistant.disclose = true;
        self.assistant.retry = false;
        self.assistant.scroll.set_offset(Point::default());
        self.assistant.epoch += 1;
        self.assistant.notice = None;
        Ok(())
    }

    fn assistant_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_assistant_authority(cx);
        if self.assistant.busy()
            || self.assistant.composing(cx)
            || self.settings.is_open()
            || self.replacing()
        {
            return;
        }
        if !self.assistant.disclose {
            if self.assistant_mix().is_none() {
                self.disclose_assistant_prompt(cx);
                return;
            }
            if self.refuse_during_recording(cx) {
                return;
            }
            // The mixer and the analysis include what an open plug-in window has changed.
            let epoch = self.assistant.epoch;
            self.after_plugin_flush(window, cx, move |app, result, _, cx| {
                if app.assistant.epoch != epoch || app.assistant.busy() || app.replacing() {
                    return;
                }
                match result {
                    Ok(()) => app.disclose_assistant_prompt(cx),
                    Err(notice) => app.assistant.fail(notice, cx),
                }
            });
            return;
        }
        let result = self.send_assistant_disclosure(window, cx);
        if let Err(notice) = result {
            self.assistant.fail(notice, cx);
        }
    }

    fn disclose_assistant_prompt(&mut self, cx: &mut Context<Self>) {
        if let Err(notice) = self.prepare_assistant_prompt(cx) {
            self.assistant.fail(notice, cx);
        }
        cx.notify();
    }

    fn send_assistant_disclosure(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        if self.extensions.review.is_some() {
            return Err(m::EXTENSION_REVIEW.into());
        }
        let stamp = self.assistant.stamp(&self.session);
        let Some(request) = &self.assistant.request else {
            return Err(m::INVALID_SCOPE.into());
        };
        if !request.route.current(&self.assistant.service) {
            self.assistant.revoke();
            return Err(m::AUTH_CHANGED.into());
        }
        if stamp != request.project {
            self.assistant.disclose = false;
            return Err(m::STALE.into());
        }
        let disclosure = self
            .assistant
            .coordinator
            .disclosure()
            .ok_or(m::INVALID_SCOPE)?;
        if disclosure.usd_limit.is_none()
            && !matches!(disclosure.charge, Charge::Local)
            && !self.assistant.accept_cost
        {
            return Err(m::CHECKBOX_COST.into());
        }
        if disclosure.usd_limit.is_some()
            && matches!(
                disclosure.charge,
                Charge::Subscription | Charge::PotentiallyBillable(None)
            )
        {
            return Err(m::error(Error::CostUndetermined));
        }
        if let (Some(limit), Charge::PotentiallyBillable(Some(bound))) =
            (disclosure.usd_limit, disclosure.charge)
            && bound > limit
        {
            return Err(m::error(Error::BudgetExceeded));
        }
        if request.mode == PermissionMode::Agent && request.checkpoint.is_none() {
            let transition = self
                .session
                .prepare_version(VersionOp::Checkpoint {
                    label: m::CHECKPOINT_LABEL.text(cx).into(),
                    reason: VersionReason::BeforeAgent,
                })
                .map_err(crate::messages::history::version_error)?;
            let epoch = self.assistant.epoch;
            self.publish_version_transition(
                transition,
                Some(Box::new(move |app, result, window, cx| {
                    if app.assistant.epoch != epoch {
                        return;
                    }
                    app.assistant.publishing = None;
                    let sent = result.and_then(|()| app.assistant_checkpoint_finished(window, cx));
                    if let Err(notice) = sent {
                        app.assistant.fail(notice, cx);
                    }
                    cx.notify();
                })),
                window,
                cx,
            )?;
            self.assistant.publishing = Some(Publishing::Checkpoint);
        } else {
            self.start_assistant_call(window, cx)?;
        }
        Ok(())
    }

    fn assistant_checkpoint_finished(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        let request = self.assistant.request.as_mut().ok_or(m::INVALID_SCOPE)?;
        request.checkpoint = self
            .session
            .versions()
            .checkpoints()
            .rev()
            .find(|checkpoint| request.proof.matches_checkpoint(checkpoint))
            .map(|checkpoint| checkpoint.id());
        if request.checkpoint.is_none() {
            return Err(m::error(Error::CheckpointRequired));
        }
        self.start_assistant_call(window, cx)
    }

    fn start_assistant_call(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        let stamp = self.assistant.stamp(&self.session);
        if !self.assistant.request_current() {
            return Err(m::AUTH_CHANGED.into());
        }
        let registry = self
            .assistant
            .service
            .registry()
            .map_err(|error| m::error(Error::Provider(error)))?
            .clone();
        let request = self.assistant.request.as_mut().ok_or(m::INVALID_SCOPE)?;
        let disclosure = self
            .assistant
            .coordinator
            .disclosure()
            .ok_or(m::INVALID_SCOPE)?;
        let approval = SendApproval {
            request_id: disclosure.request_id,
            accept_without_usd_limit: self.assistant.accept_cost,
        };
        let host = RequestHost {
            base: &request.base,
            checkpoint: request.checkpoint,
            prepared: Prepared::default(),
        };
        let call = if self.assistant.retry {
            self.assistant.coordinator.retry(approval, stamp, &host)
        } else {
            self.assistant.coordinator.send(approval, stamp, &host)
        }
        .map_err(m::error)?;
        if !request.ever_sent {
            self.assistant.conversation.push(Exchange {
                request: request.draft.clone(),
                reply: None,
            });
            request.ever_sent = true;
        }
        self.assistant.disclose = false;
        self.assistant.run_plan = false;
        self.assistant.continue_turn = false;
        self.assistant.notice = None;
        self.assistant.setup_open = false;
        self.spawn_assistant_call(call, registry, window, cx);
        cx.notify();
        Ok(())
    }

    fn spawn_assistant_call(
        &mut self,
        call: ModelCall,
        registry: ProviderRegistry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The bounded provider runtime owns credentials and HTTP; this task
        // delivers progress and completion only to the originating window.
        let cancel = call.cancellation();
        let epoch = self.assistant.epoch;
        let mut updates = call.progress_updates();
        self.assistant.task = Some(cx.spawn_in(window, async move |view, cx| {
            let mut completion = pin!(call.complete(&registry));
            let result = loop {
                let mut changed = pin!(updates.changed());
                match poll_fn(|cx| {
                    if let Poll::Ready(result) = completion.as_mut().poll(cx) {
                        Poll::Ready(Ok(result))
                    } else {
                        changed.as_mut().poll(cx).map(Err)
                    }
                })
                .await
                {
                    Ok(result) => break result,
                    Err(None) => break completion.await,
                    Err(Some(_)) => {
                        let active = view.update_in(cx, |app, _, cx| {
                            if app.assistant.epoch != epoch {
                                return false;
                            }
                            cx.notify();
                            true
                        });
                        if !active.unwrap_or(false) {
                            return;
                        }
                    }
                }
            };
            view.update_in(cx, |app, window, cx| {
                app.receive_assistant_call(epoch, result, cancel, window, cx)
            })
            .ok();
        }));
    }

    fn receive_assistant_call(
        &mut self,
        epoch: u64,
        result: ModelResult,
        cancel: CancellationToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.assistant.epoch != epoch {
            return;
        }
        if !self.assistant.request_current() {
            self.sync_assistant_authority(cx);
            cx.notify();
            return;
        }
        let stamp = self.assistant.stamp(&self.session);
        match self.assistant.coordinator.receive(result, stamp) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                self.assistant.fail(m::error(error), cx);
                return;
            }
        }
        let (Some(reply), Some(request), Some(deadline)) = (
            self.assistant.coordinator.pending_reply(),
            &self.assistant.request,
            self.assistant.coordinator.verification_deadline(),
        ) else {
            return;
        };
        let tools = reply
            .calls
            .iter()
            .map(|call| call.name())
            .collect::<Vec<_>>();
        if tools.is_empty()
            || (reply.kind == ReplyKind::Read && request.project.revision != stamp.revision)
        {
            self.verify_assistant_reply(epoch, Prepared::default(), tools, window, cx);
            return;
        }
        let reply = reply.clone();
        let base = request.base.clone();
        let tempo = request.tempo;
        let mix = request.mix.clone();
        let prepared = cx.background_spawn(async move {
            Prepared::verify(&base, tempo, mix.as_ref(), reply, &cancel, deadline)
        });
        self.assistant.task = Some(cx.spawn_in(window, async move |view, cx| {
            let prepared = prepared.await;
            view.update_in(cx, |app, window, cx| {
                app.verify_assistant_reply(epoch, prepared, tools, window, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn verify_assistant_reply(
        &mut self,
        epoch: u64,
        prepared: Prepared,
        tools: Vec<ToolName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.assistant.epoch != epoch {
            return;
        }
        if !self.assistant.request_current() {
            self.sync_assistant_authority(cx);
            cx.notify();
            return;
        }
        let state = &mut self.assistant;
        let stamp = state.stamp(&self.session);
        let Some(request) = &mut state.request else {
            return;
        };
        let proposal_reply = state
            .coordinator
            .pending_reply()
            .is_some_and(|reply| reply.kind == ReplyKind::Proposal);
        let mut host = RequestHost {
            base: &request.base,
            checkpoint: request.checkpoint,
            prepared,
        };
        match state.coordinator.verify(stamp, &mut host) {
            Ok(Some(call)) => {
                request.tools.extend(tools);
                let registry = match state.service.registry() {
                    Ok(registry) => registry.clone(),
                    Err(error) => {
                        state.coordinator.stop();
                        state.fail(m::error(Error::Provider(error)), cx);
                        return;
                    }
                };
                self.spawn_assistant_call(call, registry, window, cx);
            }
            Ok(None) => {
                if proposal_reply {
                    request.tools.extend(tools);
                }
                if let Some(turn) = state.coordinator.turn()
                    && let Some(exchange) = state.conversation.last_mut()
                {
                    exchange.reply = Some(view::markdown_lines(turn.text()));
                }
                if state.draft.read(cx).value() == request.draft {
                    state
                        .draft
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
                if proposal_reply
                    && let (Some(review), Some(checkpoint), Some(turn)) = (
                        state.coordinator.review(),
                        request.checkpoint,
                        state.coordinator.turn(),
                    )
                {
                    state.review = Some(PendingReview::new(
                        review.proposal().clone(),
                        request.route.clone(),
                        checkpoint,
                        view::markdown_lines(turn.text()),
                        request.mix.clone(),
                    ));
                    if self.assistant_owns_comparison()
                        && self.assistant.review.as_ref().is_some_and(|review| {
                            review.stale(stamp.revision) || self.assistant_recording_busy()
                        })
                    {
                        self.invalidate_music_comparison(cx);
                        self.clear_music_comparison(cx);
                    }
                    if self.panels.side == Some(Side::Assistant) || self.assistant_owns_comparison()
                    {
                        self.install_assistant_comparison(cx);
                    }
                }
            }
            Err(error) => {
                state.fail(m::error(error), cx);
            }
        }
        cx.notify();
    }

    fn assistant_repeat(&mut self, cx: &mut Context<Self>) {
        if self.assistant.busy() || !self.assistant.request_current() {
            return;
        }
        self.assistant.retry = true;
        self.assistant.accept_cost = false;
        self.assistant.disclose = true;
        self.assistant.notice = None;
        cx.notify();
    }

    fn assistant_run_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.assistant.mode = PermissionMode::Agent;
        self.assistant.run_plan = true;
        self.assistant.follow_up = false;
        self.assistant.setup_open = true;
        if self.assistant.draft.read(cx).value().trim().is_empty() {
            self.assistant.draft.update(cx, |input, cx| {
                input.set_value(m::RUN_PLAN_PROMPT.text(cx), window, cx)
            });
        }
        cx.notify();
    }

    fn assistant_stop(&mut self, cx: &mut Context<Self>) {
        self.assistant.stop();
        if self.assistant_owns_comparison() {
            self.invalidate_music_comparison(cx);
            self.clear_music_comparison(cx);
        }
        cx.notify();
    }
}

fn proposal_error(error: foil_project::session::EditError) -> Notice {
    crate::messages::notice!(crate::messages::clip_edit::edit_error, cause = error => ref)
}

fn continuation(state: &AssistantState) -> Option<&ConversationTurn> {
    state.coordinator.turn().filter(|_| state.request_current())
}

fn tools_ids(tracks: &BTreeSet<ChannelId>, clips: &BTreeSet<ClipId>) -> (Vec<ToolId>, Vec<ToolId>) {
    let tracks = tracks
        .iter()
        .filter_map(|id| match id {
            ChannelId::Track(id) => Some(ToolId(*id)),
            _ => None,
        })
        .collect();
    let clips = clips
        .iter()
        .filter_map(|id| match id {
            ClipId::Project(id) => Some(ToolId(*id)),
            _ => None,
        })
        .collect();
    (tracks, clips)
}
