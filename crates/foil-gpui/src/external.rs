//! External AI tools: the local MCP server's settings, lifetime and permissions. Reading the song
//! and preparing proposals stay with the Assistant, whose review is the only way to apply them.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use foil_ai::{
    credentials::CredentialStore,
    mcp::{McpCall, McpCalls, McpServer, McpStartError},
};
use gpui_kit::{
    base::TestSupportExt as _,
    component::{Disableable as _, checkbox::Checkbox, scroll::ScrollableElement as _},
    prelude::*,
    *,
};
use uuid::Uuid;

use crate::{
    arrange::{FoilApp, button, column, row},
    messages::{Locale, Message, Notice, external as m},
    preferences::{ExternalSettings, Preferences, settings_group, settings_readout},
    theme::palette,
};

/// Projects beyond this are forgotten, oldest permission first.
const MAX_PROJECTS: usize = 256;

/// Permission for one external proposal. Withdrawing it also invalidates a waiting review.
#[derive(Clone, Default)]
pub(crate) struct Lease(Arc<AtomicBool>);

impl Lease {
    pub(crate) fn is_current(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }

    fn withdraw(&mut self) {
        self.0.store(true, Ordering::Release);
        *self = Self::default();
    }
}

enum Server {
    Off,
    Starting,
    On(McpServer),
    Failed { reason: Notice, port_taken: bool },
}

pub(crate) struct ExternalTools {
    settings: ExternalSettings,
    server: Server,
    lease: Lease,
    /// The project and request of the latest proposal, to report what became of it.
    pub(crate) last: Option<(Uuid, Uuid)>,
    /// The status that announced a proposal, until the user sees it in Assistant.
    arrival: Option<Notice>,
    changing: bool,
    notice: Option<Notice>,
    serving: Option<Task<()>>,
    copy_focus: FocusHandle,
    #[cfg(test)]
    pub(crate) store: Option<Arc<dyn CredentialStore>>,
}

enum Change {
    Enable(bool),
    Project(bool),
    NewPort,
    Revoke,
}

struct Applied {
    settings: ExternalSettings,
    problem: Option<Notice>,
    /// Absent when the change didn't touch the server.
    started: Option<Started>,
}

type Started = Result<(McpServer, McpCalls), McpStartError>;

/// Starts the server and remembers a port that the system picked. Blocks.
fn start(
    store: Result<Arc<dyn CredentialStore>, Notice>,
    settings: &mut ExternalSettings,
    preferences: &crate::preferences::SettingsWriter,
) -> (Option<Started>, Option<Notice>) {
    let store = match store {
        Ok(store) => store,
        Err(problem) => return (None, Some(problem)),
    };
    let started = McpServer::start(store, settings.credential, settings.port);
    let mut problem = None;
    if let Ok((server, _)) = &started
        && settings.port != Some(server.port())
    {
        settings.port = Some(server.port());
        problem = preferences.external(settings).err();
    }
    (Some(started), problem)
}

impl ExternalTools {
    pub(crate) fn new(cx: &mut Context<FoilApp>) -> Self {
        Self {
            settings: Preferences::external(cx),
            server: Server::Off,
            lease: Lease::default(),
            last: None,
            arrival: None,
            changing: false,
            notice: None,
            serving: None,
            copy_focus: cx.focus_handle().tab_stop(true),
            #[cfg(test)]
            store: None,
        }
    }

    /// Drops the outcome of an earlier change when the settings open again.
    pub(crate) fn opened(&mut self) {
        self.notice = None;
    }

    pub(crate) fn lease(&self) -> &Lease {
        &self.lease
    }

    pub(crate) fn allows(&self, project: Uuid) -> bool {
        self.settings.enabled && self.settings.projects.contains(&project)
    }
}

impl FoilApp {
    fn external_store(&self, cx: &App) -> Result<Arc<dyn CredentialStore>, Notice> {
        #[cfg(test)]
        if let Some(store) = &self.external.store {
            return Ok(store.clone());
        }
        Preferences::connections(cx)
            .registry()
            .map(foil_ai::provider::ProviderRegistry::credential_store)
            .map_err(|_| m::NO_CREDENTIALS.into())
    }

    /// Starts the server at launch if the user left it on.
    pub(crate) fn start_external_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.external.settings.enabled || self.external.changing {
            return;
        }
        let store = self.external_store(cx);
        let writer = Preferences::writer(cx);
        let mut settings = self.external.settings.clone();
        self.external.server = Server::Starting;
        self.run_external_change(
            async move {
                let (started, problem) = start(store, &mut settings, &writer);
                Applied {
                    settings,
                    problem,
                    started,
                }
            },
            None,
            window,
            cx,
        );
    }

    /// Saves first, so a failure leaves both the settings and the server as they were. Only
    /// revoking stops access before anything else can fail.
    fn change_external(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if self.external.changing {
            return;
        }
        let project = self.session.versions().project_id();
        let store = self.external_store(cx);
        let writer = Preferences::writer(cx);
        let mut next = self.external.settings.clone();
        self.external.notice = None;
        let done = match change {
            Change::Enable(enabled) => {
                next.enabled = enabled;
                if enabled {
                    self.external.server = Server::Starting;
                }
                None
            }
            Change::Project(allowed) => {
                next.projects.retain(|id| *id != project);
                if allowed {
                    next.projects.push(project);
                    let extra = next.projects.len().saturating_sub(MAX_PROJECTS);
                    next.projects.drain(..extra);
                }
                None
            }
            Change::NewPort => {
                next.port = None;
                self.external.server = Server::Starting;
                None
            }
            Change::Revoke => {
                next.projects.clear();
                self.external.settings.projects.clear();
                self.withdraw_external(cx);
                Some(m::REVOKED)
            }
        };
        let current = self.external.settings.clone();
        let server = match change {
            Change::Revoke => {
                self.external.serving = None;
                Some(std::mem::replace(
                    &mut self.external.server,
                    Server::Starting,
                ))
            }
            _ => None,
        };
        let work = async move {
            match change {
                Change::Project(_) => match writer.external(&next) {
                    Ok(()) => Applied {
                        settings: next,
                        problem: None,
                        started: None,
                    },
                    Err(problem) => Applied {
                        settings: current,
                        problem: Some(problem),
                        started: None,
                    },
                },
                Change::Enable(_) | Change::NewPort => {
                    if let Err(problem) = writer.external(&next) {
                        return Applied {
                            settings: current,
                            problem: Some(problem),
                            started: None,
                        };
                    }
                    let (started, problem) = if next.enabled {
                        start(store, &mut next, &writer)
                    } else {
                        (None, None)
                    };
                    Applied {
                        settings: next,
                        problem,
                        started,
                    }
                }
                Change::Revoke => {
                    // Close the port before the old token goes away.
                    drop(server);
                    let deleted = store.and_then(|store| {
                        store
                            .delete(next.credential)
                            .map(|()| store)
                            .map_err(|_| m::TOKEN_KEPT.into())
                    });
                    let mut problem = deleted.as_ref().err().map(|_| m::TOKEN_KEPT.into());
                    next.enabled &= deleted.is_ok();
                    if let Err(unsaved) = writer.external(&next) {
                        next.enabled = false;
                        problem = Some(unsaved);
                    }
                    let mut started = None;
                    if next.enabled {
                        let (server, unsaved) = start(deleted, &mut next, &writer);
                        started = server;
                        problem = problem.or(unsaved);
                    }
                    Applied {
                        settings: next,
                        problem,
                        started,
                    }
                }
            }
        };
        self.run_external_change(work, done, window, cx);
    }

    fn run_external_change(
        &mut self,
        work: impl Future<Output = Applied> + Send + 'static,
        done: Option<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.external.changing = true;
        let work = cx.background_spawn(work);
        cx.spawn_in(window, async move |view, cx| {
            let applied = work.await;
            view.update_in(cx, |app, window, cx| {
                app.external_changed(applied, done, window, cx);
            })
            .ok(); // The window closed; dropping the result stops the server.
        })
        .detach();
        cx.notify();
    }

    fn external_changed(
        &mut self,
        applied: Applied,
        done: Option<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.external.changing = false;
        let project = self.session.versions().project_id();
        let allowed = self.external.allows(project);
        self.external.settings = applied.settings;
        self.external.notice = applied.problem.or_else(|| done.map(Notice::from));
        let previous = match applied.started {
            Some(Ok((server, calls))) => {
                self.serve_external_calls(calls, window, cx);
                std::mem::replace(&mut self.external.server, Server::On(server))
            }
            Some(Err(error)) => {
                let port_taken = matches!(error, McpStartError::PortInUse(_));
                let reason = match error {
                    McpStartError::Credentials(_) => m::NO_CREDENTIALS.into(),
                    McpStartError::PortInUse(port) => {
                        Notice::formatted(move |locale| m::port_in_use(locale, port))
                    }
                    McpStartError::Io(error) => {
                        let error = error.to_string();
                        Notice::formatted(move |locale| m::start_error(locale, &error))
                    }
                };
                self.external.serving = None;
                std::mem::replace(
                    &mut self.external.server,
                    Server::Failed { reason, port_taken },
                )
            }
            None if !self.external.settings.enabled
                || matches!(self.external.server, Server::Starting) =>
            {
                self.external.serving = None;
                std::mem::replace(&mut self.external.server, Server::Off)
            }
            None => Server::Off,
        };
        if let Server::On(previous) = previous {
            // Dropping waits for the server thread.
            cx.background_spawn(async move { drop(previous) }).detach();
        }
        if allowed && !self.external.allows(project) {
            self.withdraw_external(cx);
        }
        cx.notify();
    }

    pub(crate) fn announce_external(&mut self, client: String) {
        let arrival = Notice::formatted(move |locale| m::arrived(locale, &client));
        self.document.status = Some(arrival.clone());
        self.external.arrival = Some(arrival);
    }

    /// Leaves any newer status alone.
    pub(crate) fn clear_external_arrival(&mut self) {
        if let (Some(arrival), Some(status)) = (self.external.arrival.take(), &self.document.status)
            && arrival.same(status)
        {
            self.document.status = None;
        }
    }

    fn withdraw_external(&mut self, cx: &mut Context<Self>) {
        self.clear_external_arrival();
        self.external.lease.withdraw();
        self.sync_assistant_authority(cx);
    }

    /// Answers one call at a time, in order.
    fn serve_external_calls(
        &mut self,
        mut calls: McpCalls,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.external.serving = Some(cx.spawn_in(window, async move |view, cx| {
            while let Some(call) = calls.next().await {
                let answered =
                    view.update_in(cx, |app, window, cx| app.answer_external(call, window, cx));
                match answered {
                    Ok(answered) => answered.await,
                    Err(_) => return, // The window closed.
                }
            }
        }));
    }

    pub(crate) fn answer_external(
        &mut self,
        call: McpCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let answer = self.external_answer(&call, window, cx);
        cx.spawn(async move |_, _| call.reply(answer.await))
    }

    fn copy_external_settings(&mut self, cx: &mut Context<Self>) {
        if let Server::On(server) = &self.external.server {
            let config = server.client_config();
            cx.write_to_clipboard(ClipboardItem::new_string(config.expose().to_owned()));
            self.external.notice = Some(m::COPIED.into());
            cx.notify();
        }
    }

    pub(crate) fn external_content(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let tools = &self.external;
        let settings = &tools.settings;
        let busy = tools.changing;
        let (address, failure, port_taken) = match &tools.server {
            Server::On(server) => (server.url(), None, false),
            Server::Off => (m::OFF.text(cx).to_owned(), None, false),
            Server::Starting => (m::STARTING.text(cx).to_owned(), None, false),
            &Server::Failed {
                ref reason,
                port_taken,
            } => (m::NOT_RUNNING.text(cx).to_owned(), Some(reason), port_taken),
        };
        let running = matches!(tools.server, Server::On(_));
        let project = self.session.versions().project_id();
        let name = self.project_label(cx);
        let caption = |message: Message| div().text_color(p.secondary).child(message.text(cx));
        let notice = failure.or(tools.notice.as_ref()).map(|notice| {
            let text = notice.render(cx);
            div()
                .id("mcp-notice")
                .role(if failure.is_some() {
                    Role::Alert
                } else {
                    Role::Status
                })
                .test_support()
                .aria_label(text.clone())
                .child(text)
        });
        column()
            .id("external-page")
            .size_full()
            .gap_3()
            .p_1()
            .child(
                settings_group(p)
                    .child(
                        Checkbox::new("mcp-enabled")
                            .label(m::ENABLE.text(cx))
                            .checked(settings.enabled)
                            .disabled(busy)
                            .on_click(cx.listener(|app, checked, window, cx| {
                                app.change_external(Change::Enable(*checked), window, cx)
                            })),
                    )
                    .child(caption(m::DISCLOSURE)),
            )
            .children(notice)
            .child(
                settings_group(p)
                    .child(settings_readout(
                        "mcp-address",
                        m::ADDRESS.text(cx),
                        address,
                        p,
                    ))
                    .child(
                        row()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                button("mcp-copy", m::COPY.text(cx))
                                    .outline()
                                    .track_focus(&tools.copy_focus)
                                    .tooltip(m::COPY_HINT.text(cx))
                                    .disabled(!running)
                                    .on_click(
                                        cx.listener(|app, _, _, cx| app.copy_external_settings(cx)),
                                    ),
                            )
                            .when(port_taken, |row| {
                                row.child(
                                    button("mcp-new-port", m::NEW_PORT.text(cx))
                                        .outline()
                                        .tab_stop(true)
                                        .disabled(busy)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.change_external(Change::NewPort, window, cx)
                                        })),
                                )
                            })
                            .child(
                                button("mcp-revoke", m::REVOKE.text(cx))
                                    .outline()
                                    .tab_stop(true)
                                    .disabled(busy)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.change_external(Change::Revoke, window, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                settings_group(p)
                    .child(
                        Checkbox::new("mcp-project")
                            .label(m::allow_project(locale, &name))
                            .checked(settings.projects.contains(&project))
                            .disabled(busy || !settings.enabled || self.session.is_demo())
                            .on_click(cx.listener(|app, checked, window, cx| {
                                app.change_external(Change::Project(*checked), window, cx)
                            })),
                    )
                    .child(caption(m::REVIEWED)),
            )
            .overflow_y_scrollbar()
    }
}
