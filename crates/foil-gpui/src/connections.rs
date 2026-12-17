mod service;
mod view;

#[cfg(test)]
mod tests;

pub(crate) use service::ConnectionService;

use foil_ai::{
    CancellationToken,
    credentials::{ApiKey, KeychainWait},
    provider::{
        AuthMethod, CodexLoginMethod, CodexRiskAcknowledgement, ConnectionGeneration, ConnectionId,
        ConnectionProfile, KeyVerification, LocalDiscovery, ModelInfo, ProviderError, ProviderId,
    },
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};

use crate::messages::{Message, connections as m};
use service::{LoginPrompt, PageCursor, Profile, Reply, Request, track_keychain};

struct Editor {
    profile: ConnectionProfile,
    replacing: bool,
    name: Option<Entity<InputState>>,
    base: Option<Entity<InputState>>,
    model: Option<Entity<InputState>>,
    key: Option<Entity<InputState>>,
    _events: Vec<Subscription>,
}

impl Editor {
    fn inputs(&self) -> impl Iterator<Item = &Entity<InputState>> {
        [&self.name, &self.base, &self.model, &self.key]
            .into_iter()
            .flatten()
    }
}

enum Form {
    Provider(Option<Vec<LocalDiscovery>>),
    Auth(ProviderId),
    Edit(Editor),
    Codex {
        editor: Editor,
        acknowledged: bool,
    },
    Probe(ConnectionProfile, Option<ConnectionGeneration>),
    Disconnect(ConnectionProfile),
    Model {
        profile: ConnectionProfile,
        input: Entity<InputState>,
        _event: Subscription,
    },
}

impl Form {
    fn inputs(&self) -> impl Iterator<Item = &Entity<InputState>> {
        let (editor, model) = match self {
            Self::Edit(editor) | Self::Codex { editor, .. } => (Some(editor), None),
            Self::Model { input, .. } => (None, Some(input)),
            _ => (None, None),
        };
        editor.into_iter().flat_map(Editor::inputs).chain(model)
    }
}

#[derive(Default)]
struct Catalog {
    models: Vec<ModelInfo>,
    next: Option<PageCursor>,
    loaded: bool,
    offset: usize,
}

enum OperationKind {
    Save,
    SaveKey,
    Select { same_model: bool },
    Login,
    Status,
    Account { report_status: bool },
    DiscoverLocal,
    Probe,
    Models { refresh: bool },
    Remove,
}

impl OperationKind {
    fn cancellable(&self) -> bool {
        matches!(
            self,
            Self::SaveKey
                | Self::Login
                | Self::Status
                | Self::Account { .. }
                | Self::DiscoverLocal
                | Self::Probe
                | Self::Models { .. }
        )
    }

    fn allows_disconnect(&self) -> bool {
        matches!(
            self,
            Self::Status | Self::Account { .. } | Self::Probe | Self::Models { .. }
        )
    }

    fn label(&self) -> Message {
        match self {
            Self::Save | Self::SaveKey | Self::Select { .. } => m::SAVING,
            Self::Login | Self::Probe | Self::Status | Self::Account { .. } => m::CHECKING,
            Self::DiscoverLocal => m::FINDING_LOCAL,
            Self::Models { .. } => m::LOADING_MODELS,
            Self::Remove => m::REMOVING,
        }
    }
}

struct Operation {
    epoch: u64,
    kind: OperationKind,
    cancel: CancellationToken,
    login: Option<LoginPrompt>,
    connection: Option<ConnectionGeneration>,
    keychain: Option<KeychainWait>,
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Retained model picker and connection commands shared by Settings and the Assistant.
pub(crate) struct ConnectionSelector {
    service: ConnectionService,
    viewing: Option<ConnectionId>,
    trigger: FocusHandle,
    form_focus: FocusHandle,
    form: Option<Form>,
    restore: Option<FocusHandle>,
    search: Option<Entity<InputState>>,
    _search: Option<Subscription>,
    catalog: Catalog,
    epoch: u64,
    active: Option<Operation>,
    feedback: Option<Result<Message, ProviderError>>,
    codex_plan: Option<Option<String>>,
}

impl ConnectionSelector {
    pub(crate) fn new(service: ConnectionService, cx: &mut Context<Self>) -> Self {
        let viewing = service.selected();
        let models = viewing
            .and_then(|id| {
                service
                    .backend()
                    .and_then(|backend| backend.cached_models(id))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            viewing,
            service,
            trigger: cx.focus_handle().tab_stop(true),
            form_focus: cx.focus_handle(),
            form: None,
            restore: None,
            search: None,
            _search: None,
            catalog: Catalog {
                models,
                ..Catalog::default()
            },
            epoch: 0,
            active: None,
            feedback: None,
            codex_plan: None,
        }
    }

    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trigger.focus(window, cx);
        if !self.catalog.models.is_empty() {
            self.search_input(window, cx);
        }
        self.load_account(window, cx);
    }

    fn inputs(&self) -> impl Iterator<Item = &Entity<InputState>> {
        self.form
            .iter()
            .flat_map(Form::inputs)
            .chain(self.search.iter())
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.inputs().any(|input| input.read(cx).is_composing())
    }

    pub(crate) fn typing(&self, window: &Window, cx: &App) -> bool {
        self.inputs()
            .any(|input| input.focus_handle(cx).is_focused(window))
    }

    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.form.is_some() {
            self.close_form(window, cx);
        } else if self.active.as_ref().is_some_and(|op| op.kind.cancellable()) {
            self.stop(cx);
        } else {
            return false;
        }
        true
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = self
            .active
            .as_ref()
            .filter(|op| matches!(op.kind, OperationKind::SaveKey | OperationKind::Login))
        {
            // Cancelling a store that has started publishing cannot roll it back.
            // Wait for the authoritative result before offering another mutation.
            op.cancel.cancel();
            cx.notify();
            return;
        }
        self.active = None;
        self.feedback = Some(Ok(m::STOPPED));
        cx.notify();
    }

    fn profiles(&self) -> Result<Vec<Profile>, ProviderError> {
        self.service.backend()?.profiles()
    }

    fn profile(&self, id: ConnectionId) -> Option<ConnectionProfile> {
        self.profiles()
            .ok()?
            .into_iter()
            .find(|p| p.value.id == id && p.available)
            .map(|p| p.value)
    }

    fn load_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(profile) = self.viewing.and_then(|id| self.profile(id))
            && profile.provider == ProviderId::Codex
        {
            self.run(
                Request::Account(profile.id),
                OperationKind::Account {
                    report_status: false,
                },
                window,
                cx,
            );
        }
    }

    fn inspect(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewing != Some(id) {
            self.active = None;
            self.viewing = Some(id);
            self.catalog = Catalog {
                models: self
                    .service
                    .backend()
                    .and_then(|backend| backend.cached_models(id))
                    .unwrap_or_default(),
                ..Catalog::default()
            };
            self.search = None;
            self._search = None;
            self.feedback = None;
            self.codex_plan = None;
            if !self.catalog.models.is_empty() {
                self.search_input(window, cx);
            }
            cx.notify();
        }
        if self.codex_plan.is_none() {
            self.load_account(window, cx);
        }
    }

    fn show_form(&mut self, form: Form, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_none() {
            self.restore = window.focused(cx);
        }
        let focus = form.inputs().next().map(|input| input.focus_handle(cx));
        self.form = Some(form);
        self.feedback = None;
        focus.as_ref().unwrap_or(&self.form_focus).focus(window, cx);
        cx.notify();
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        if matches!(
            self.active.as_ref().map(|op| &op.kind),
            Some(OperationKind::DiscoverLocal)
        ) {
            self.active = None;
        }
        // Form controls reappear in the next frame; their retained handle is valid.
        self.restore
            .take()
            .as_ref()
            .unwrap_or(&self.trigger)
            .focus(window, cx);
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.is_none() {
            self.show_form(Form::Provider(None), window, cx);
        }
    }

    fn choose_provider(
        &mut self,
        provider: ProviderId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match provider {
            ProviderId::OpenRouter | ProviderId::OpenAiCompatible => {
                self.show_form(Form::Auth(provider), window, cx);
            }
            ProviderId::Codex => self.new_editor(provider, AuthMethod::CodexLogin, window, cx),
            p if p.default_local_url().is_some() => {
                self.new_editor(p, AuthMethod::Local, window, cx)
            }
            _ => self.new_editor(provider, AuthMethod::ApiKey, window, cx),
        }
    }

    fn new_editor(
        &mut self,
        provider: ProviderId,
        auth: AuthMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile =
            ConnectionProfile::new(provider, m::provider(provider).text(cx).to_owned(), auth);
        self.edit(profile, false, window, cx);
    }

    fn edit(
        &mut self,
        profile: ConnectionProfile,
        replacing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compatible = profile.provider == ProviderId::OpenAiCompatible;
        let local_url = profile.provider.default_local_url();
        let has_key = profile.auth_method == AuthMethod::ApiKey;
        let mut editor = Editor {
            name: (!replacing).then(|| {
                cx.new(|cx| InputState::new(window, cx).default_value(profile.label.clone()))
            }),
            base: ((compatible || local_url.is_some()) && !replacing).then(|| {
                cx.new(|cx| {
                    InputState::new(window, cx).default_value(local_url.unwrap_or_default())
                })
            }),
            model: (compatible && has_key && !replacing)
                .then(|| cx.new(|cx| InputState::new(window, cx))),
            key: has_key.then(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .autocorrect(false)
                        .context_menu(false)
                })
            }),
            profile,
            replacing,
            _events: Vec::new(),
        };
        editor._events = editor
            .inputs()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |selector, _, event: &InputEvent, window, cx| {
                        if matches!(
                            event,
                            InputEvent::PressEnter {
                                secondary: false,
                                shift: false
                            }
                        ) {
                            selector.submit(KeyVerification::Catalog, window, cx);
                        }
                    },
                )
            })
            .collect();
        let form = if editor.profile.provider == ProviderId::Codex {
            Form::Codex {
                editor,
                acknowledged: false,
            }
        } else {
            Form::Edit(editor)
        };
        self.show_form(form, window, cx);
    }

    fn submit(&mut self, verify: KeyVerification, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(cx) || self.active.is_some() || !matches!(self.form, Some(Form::Edit(_)))
        {
            return;
        }
        let Some(Form::Edit(mut editor)) = self.form.take() else {
            return;
        };
        if let Some(input) = editor.name.take() {
            editor.profile.label = input.read(cx).value().trim().to_owned();
        }
        if let Some(input) = editor.base.take() {
            let value = input.read(cx).value();
            let url = value.trim();
            editor.profile.base_url =
                (Some(url) != editor.profile.provider.default_local_url()).then(|| url.to_owned());
        }
        if let Some(input) = editor.model.take() {
            let value = input.read(cx).value();
            let model = value.trim();
            editor.profile.model = (!model.is_empty()).then(|| model.to_owned());
        }
        let key = editor.key.take().and_then(|input| {
            let secret = input.read(cx).text().to_string();
            (!secret.is_empty()).then(|| ApiKey::new(secret))
        });
        let profile = editor.profile;
        let replacing = editor.replacing;
        // Taking the entire form drops the secret input and its undo history,
        // even if validation, the credential store, or publication fails.
        drop(editor._events);
        self.close_form(window, cx);
        if profile.label.is_empty()
            || profile.base_url.as_deref() == Some("")
            || (profile.auth_method == AuthMethod::ApiKey && key.is_none())
            || (verify == KeyVerification::FixedJsonProbe && profile.model.is_none())
        {
            self.feedback = Some(Ok(m::MISSING_FIELDS));
            cx.notify();
            return;
        }
        match profile.auth_method {
            AuthMethod::CodexLogin => unreachable!("Codex has its own acknowledgement form"),
            AuthMethod::OpenRouterPkce => {
                let previous = replacing.then_some(profile.id);
                self.router(profile, previous, window, cx);
            }
            AuthMethod::Local => {
                let request = Request::AddLocal(profile, self.service.publish(None, None));
                self.run(request, OperationKind::Save, window, cx);
            }
            AuthMethod::ApiKey => {
                if let Some(key) = key {
                    let publish = self.service.publish(None, replacing.then_some(profile.id));
                    let request = Request::StoreKey {
                        profile,
                        replacing,
                        key,
                        verify,
                        publish,
                    };
                    self.run(request, OperationKind::SaveKey, window, cx);
                }
            }
        }
    }

    fn codex(&mut self, method: CodexLoginMethod, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(cx) || self.active.is_some() {
            return;
        }
        let Some(Form::Codex {
            editor,
            acknowledged: true,
        }) = &mut self.form
        else {
            return;
        };
        if let Some(input) = &editor.name {
            let value = input.read(cx).value();
            let label = value.trim();
            if label.is_empty() {
                self.feedback = Some(Ok(m::MISSING_FIELDS));
                cx.notify();
                return;
            }
            editor.profile.label = label.to_owned();
        }
        let previous = editor.replacing.then_some(editor.profile.id);
        let request = Request::Codex {
            profile: editor.profile.clone(),
            previous,
            method,
            risk: CodexRiskAcknowledgement::Acknowledged,
            publish: self.service.publish(None, previous),
        };
        self.close_form(window, cx);
        self.run(request, OperationKind::Login, window, cx);
    }

    fn discover_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            Request::DiscoverLocal,
            OperationKind::DiscoverLocal,
            window,
            cx,
        );
    }

    fn add_discovered(
        &mut self,
        provider: ProviderId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::Provider(Some(engines))) = &self.form else {
            return;
        };
        if self.active.is_some() || !engines.iter().any(|engine| engine.provider == provider) {
            return;
        }
        let profile = ConnectionProfile::new(
            provider,
            m::provider(provider).text(cx).to_owned(),
            AuthMethod::Local,
        );
        self.close_form(window, cx);
        self.run(
            Request::AddLocal(profile, self.service.publish(None, None)),
            OperationKind::Save,
            window,
            cx,
        );
    }

    fn router(
        &mut self,
        profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = Request::OpenRouter(profile, previous, self.service.publish(None, previous));
        self.run(request, OperationKind::Login, window, cx);
    }

    fn models(
        &mut self,
        id: ConnectionId,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = if refresh {
            None
        } else {
            self.catalog.next.clone()
        };
        self.run(
            Request::Models(id, cursor),
            OperationKind::Models { refresh },
            window,
            cx,
        );
    }

    fn search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx));
            self._search = Some(cx.subscribe(&input, |selector, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    selector.catalog.offset = 0;
                    cx.notify();
                }
            }));
            self.search = Some(input);
        }
    }

    fn manual_model(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).default_value(profile.model.clone().unwrap_or_default())
        });
        let event = cx.subscribe_in(
            &input,
            window,
            |selector, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false
                    }
                ) {
                    selector.submit_model(window, cx);
                }
            },
        );
        self.show_form(
            Form::Model {
                profile,
                input,
                _event: event,
            },
            window,
            cx,
        );
    }

    fn submit_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Form::Model { profile, input, .. }) = &self.form else {
            return;
        };
        if self.composing(cx) {
            return;
        }
        let id = profile.id;
        let model = input.read(cx).value().trim().to_owned();
        if model.is_empty() {
            self.feedback = Some(Ok(m::MISSING_FIELDS));
            cx.notify();
            return;
        }
        self.close_form(window, cx);
        self.select(id, model, window, cx);
    }

    fn select(
        &mut self,
        id: ConnectionId,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut profile) = self.profile(id) {
            let same_model = profile.model.as_deref() == Some(model.as_str());
            profile.model = Some(model);
            let request = Request::Select(profile, self.service.publish(Some(id), None));
            self.run(request, OperationKind::Select { same_model }, window, cx);
        }
    }

    fn confirm_probe(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self
            .service
            .backend()
            .and_then(|backend| backend.generation(profile.id))
        {
            Ok(generation) => {
                if self.profile(profile.id).as_ref() == Some(&profile) {
                    self.show_form(Form::Probe(profile, generation), window, cx);
                }
            }
            Err(error) => {
                self.feedback = Some(Err(error));
                cx.notify();
            }
        }
    }

    fn disconnect(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_form(window, cx);
        match self
            .service
            .backend()
            .and_then(|backend| backend.revoke(id))
        {
            Ok(()) => {
                crate::preferences::Preferences::connection_changed(cx);
                self.active = None;
                self.catalog = Catalog::default();
                self.search = None;
                self._search = None;
                self.codex_plan = None;
                self.run(
                    Request::Remove(id, self.service.publish(None, None)),
                    OperationKind::Remove,
                    window,
                    cx,
                );
            }
            Err(error) => {
                self.feedback = Some(Err(error));
                cx.notify();
            }
        }
    }

    fn run(
        &mut self,
        request: Request,
        kind: OperationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.is_some() {
            return;
        }
        let backend = match self.service.backend() {
            Ok(backend) => backend,
            Err(error) => {
                self.feedback = Some(Err(error));
                cx.notify();
                return;
            }
        };
        let connection = match request
            .read_target()
            .map(|id| backend.generation(id))
            .transpose()
        {
            Ok(generation) => generation.flatten(),
            Err(error) => {
                self.feedback = Some(Err(error));
                cx.notify();
                return;
            }
        };
        self.epoch += 1;
        let epoch = self.epoch;
        let cancel = CancellationToken::new();
        let work = backend.run(request, cancel.clone());
        let mut keychain = backend.keychain_wait();
        self.active = Some(Operation {
            epoch,
            kind,
            cancel,
            login: None,
            connection,
            keychain: keychain.clone(),
        });
        self.feedback = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = track_keychain(work, &mut keychain, || {
                this.update_in(cx, |selector, _, cx| {
                    selector.refresh_keychain_notice(epoch, cx)
                })
                .ok();
            })
            .await;
            let result = match result {
                Ok(Reply::Login(login)) => {
                    let handoff = this.update_in(cx, |selector, _, cx| {
                        let active = selector
                            .active
                            .as_mut()
                            .filter(|active| active.epoch == epoch)?;
                        if active.cancel.is_cancelled() {
                            login.cancel.cancel();
                            return None;
                        }
                        active.cancel = login.cancel;
                        active.login = Some(login.prompt);
                        let wait = (login.start)(cx);
                        cx.notify();
                        Some(wait)
                    });
                    match handoff {
                        Ok(Some(wait)) => track_keychain(wait, &mut keychain, || {
                            this.update_in(cx, |selector, _, cx| {
                                selector.refresh_keychain_notice(epoch, cx)
                            })
                            .ok();
                        })
                        .await
                        .map(Reply::Saved),
                        Ok(None) => {
                            Err(ProviderError::general(foil_ai::provider::Action::Cancelled))
                        }
                        Err(_) => return,
                    }
                }
                result => result,
            };
            this.update_in(cx, |selector, window, cx| {
                selector.finish(epoch, result, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn refresh_keychain_notice(&self, epoch: u64, cx: &mut Context<Self>) {
        if self.active.as_ref().is_some_and(|op| op.epoch == epoch) {
            cx.notify();
        }
    }

    fn finish(
        &mut self,
        epoch: u64,
        result: Result<Reply, ProviderError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_ref().is_none_or(|op| op.epoch != epoch) {
            return;
        }
        let Some(active) = self.active.take() else {
            return;
        };
        if result.is_ok()
            && active
                .connection
                .as_ref()
                .is_some_and(|generation| !generation.is_current())
        {
            cx.notify();
            return;
        }
        match result {
            Ok(Reply::Saved(id)) => {
                crate::preferences::Preferences::connection_changed(cx);
                self.inspect(id, window, cx);
            }
            Ok(Reply::Removed) => {
                crate::preferences::Preferences::connection_changed(cx);
                self.viewing = self.service.selected();
            }
            Ok(Reply::Models(page)) => {
                if matches!(active.kind, OperationKind::Models { refresh: true }) {
                    self.catalog = Catalog::default();
                }
                for model in page.models {
                    if let Some(old) = self
                        .catalog
                        .models
                        .iter_mut()
                        .find(|old| old.id == model.id)
                    {
                        *old = model;
                    } else {
                        self.catalog.models.push(model);
                    }
                }
                self.catalog.loaded = true;
                self.catalog.next = page.next;
                self.search_input(window, cx);
            }
            Ok(Reply::Status(status)) => self.feedback = Some(Ok(m::status(status))),
            Ok(Reply::AccountPlan(plan)) => {
                self.codex_plan = Some(plan);
                if matches!(
                    active.kind,
                    OperationKind::Account {
                        report_status: true
                    }
                ) {
                    self.feedback = Some(Ok(m::status(foil_ai::provider::ConnectionStatus::Ready)));
                }
            }
            Ok(Reply::LocalEngines(engines)) => {
                if let Some(Form::Provider(results)) = &mut self.form {
                    *results = Some(engines);
                }
            }
            Ok(Reply::ProbePassed) => self.feedback = Some(Ok(m::PROBE_PASSED)),
            Ok(Reply::Selected) => {
                crate::preferences::Preferences::connection_changed(cx);
                if matches!(active.kind, OperationKind::Select { same_model: false }) {
                    // A changed model creates a new connection lease; its old cursor cannot be reused.
                    self.catalog.next = None;
                }
            }
            Ok(Reply::Deleted) => {}
            Ok(Reply::Login(_)) => unreachable!("login handoff is handled before completion"),
            Err(error) => self.feedback = Some(Err(error)),
        }
        cx.notify();
    }
}
