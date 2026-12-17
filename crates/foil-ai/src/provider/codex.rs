use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::oneshot,
    time::{Instant, timeout, timeout_at},
};
use url::Url;

use crate::CancellationToken;

use super::{
    Action, BrowserAuthorization, CodexAccountChange, ConnectionStatus, MAX_RESPONSE_BYTES,
    ModelInfo, ModelReply, ModelRequest, ProviderError, ProviderId, RegistryOptions, Support,
    Usage,
    http::{nonempty, reply},
};

const P: ProviderId = ProviderId::Codex;
const LIMIT: Duration = Duration::from_secs(90);
const CLEANUP: Duration = Duration::from_secs(2);
const LOGIN_LIMIT: Duration = Duration::from_secs(600);
const INSTRUCTIONS: &str = "Respond to Foil's text request. When supplied an output schema, return only the matching JSON object. Do not use any tools.";

pub(super) struct Codex {
    executable: Mutex<Option<PathBuf>>,
    forbidden_roots: Vec<PathBuf>,
    #[cfg(test)]
    fixture: Option<(PathBuf, PathBuf)>,
    account_access: tokio::sync::RwLock<()>,
}

impl Codex {
    pub fn new(options: RegistryOptions) -> Self {
        Self {
            executable: Mutex::new(options.codex_executable),
            forbidden_roots: options.forbidden_codex_roots,
            #[cfg(test)]
            fixture: None,
            account_access: tokio::sync::RwLock::new(()),
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(&mut self, python: PathBuf, script: PathBuf) {
        self.fixture = Some((python, script));
    }

    pub(super) fn lock_configuration(
        &self,
    ) -> Result<tokio::sync::RwLockWriteGuard<'_, ()>, ProviderError> {
        self.account_access
            .try_write()
            .map_err(|_| error(Action::Busy))
    }

    pub(super) fn set_executable(&self, path: PathBuf) {
        *self
            .executable
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(path);
    }

    fn configured_path(&self) -> Option<PathBuf> {
        self.executable
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(super) fn resolve_executable(
        &self,
        explicit: Option<PathBuf>,
    ) -> Result<PathBuf, ProviderError> {
        let path = explicit.or_else(|| self.configured_path());
        resolve(path.as_deref(), self.forbidden_roots.clone())
    }

    async fn open(&self) -> Result<Server, ProviderError> {
        let path = self.configured_path();
        let roots = self.forbidden_roots.clone();
        #[cfg(test)]
        let fixture = self.fixture.clone();
        #[cfg(test)]
        let fixture_program = fixture.as_ref().map(|(program, _)| program.clone());
        #[cfg(not(test))]
        let fixture_program = None;
        let (executable, directory) = tokio::task::spawn_blocking(move || {
            let executable = match fixture_program {
                Some(program) => program,
                None => resolve(path.as_deref(), roots)?,
            };
            let directory = tempfile::tempdir().map_err(|_| error(Action::CodexUnavailable))?;
            Ok((executable, directory))
        })
        .await
        .map_err(|_| error(Action::RuntimeUnavailable))??;
        let mut command = Command::new(executable);
        #[cfg(test)]
        if let Some((_, script)) = fixture {
            command.arg("-I").arg(script);
        }
        command
            .arg("app-server")
            .current_dir(directory.path())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // Never forward inherited provider keys or arbitrary CODEX_* overrides.
        for name in [
            "HOME",
            "USER",
            "LOGNAME",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "SYSTEMROOT",
            "WINDIR",
            "TMPDIR",
            "TEMP",
            "TMP",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|_| error(Action::CodexUnavailable))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| error(Action::CodexUnavailable))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| error(Action::CodexUnavailable))?;
        Ok(Server {
            child,
            input,
            output: BufReader::new(output),
            line: Vec::new(),
            next: 1,
            account_changed: false,
            _directory: directory,
        })
    }

    pub async fn status(
        &self,
        cancel: &CancellationToken,
    ) -> Result<ConnectionStatus, ProviderError> {
        let _account = self
            .account_access
            .try_read()
            .map_err(|_| error(Action::Busy))?;
        let mut server = cancellable(cancel, self.open()).await?;
        let result = cancellable(cancel, async {
            server.initialize().await?;
            server.account().await
        })
        .await;
        server.finish(result).await
    }

    pub async fn models(
        &self,
        cursor: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(Vec<ModelInfo>, Option<String>), ProviderError> {
        let _account = self
            .account_access
            .try_read()
            .map_err(|_| error(Action::Busy))?;
        let mut server = cancellable(cancel, self.open()).await?;
        let result = cancellable(cancel, async {
            server.initialize().await?;
            server.require_account().await?;
            let mut params = json!({"modelProvider":"openai","limit":20,"includeHidden":false});
            if let Some(cursor) = cursor {
                params["cursor"] = json!(cursor);
            }
            let response = server.rpc("model/list", params).await?;
            server.check_account()?;
            let items = response["data"].as_array().ok_or_else(invalid)?;
            let mut models = Vec::with_capacity(items.len());
            for m in items {
                let id = nonempty(&m["model"])
                    .filter(|id| super::valid_model_id(id))
                    .ok_or_else(invalid)?;
                models.push(ModelInfo {
                    provider: P,
                    id: id.into(),
                    display_name: nonempty(&m["displayName"]).unwrap_or(id).into(),
                    structured_output: Support::Supported,
                    native_tools: Support::Unsupported,
                    pricing: None,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    local: false,
                    is_default: m["isDefault"].as_bool() == Some(true),
                });
            }
            Ok((models, nonempty(&response["nextCursor"]).map(str::to_owned)))
        })
        .await;
        server.finish(result).await
    }

    pub async fn login(
        &self,
        change: CodexAccountChange,
        cancel: &CancellationToken,
        ready: oneshot::Sender<Result<Option<BrowserAuthorization>, ProviderError>>,
    ) -> Result<bool, ProviderError> {
        let _account = self
            .account_access
            .try_write()
            .map_err(|_| error(Action::Busy))?;
        let mut server = cancellable(cancel, self.open()).await?;
        let result = server.login(change, cancel, ready).await;
        server.finish(result).await
    }

    pub async fn complete(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelReply, ProviderError> {
        let _account = self
            .account_access
            .try_read()
            .map_err(|_| error(Action::Busy))?;
        let mut server = cancellable(cancel, self.open()).await?;
        let result = server.complete(request, cancel).await;
        server.finish(result).await
    }
}

fn resolve(explicit: Option<&Path>, mut roots: Vec<PathBuf>) -> Result<PathBuf, ProviderError> {
    let cwd = env::current_dir().map_err(|_| error(Action::CodexUnavailable))?;
    if cwd.parent().is_some() {
        roots.push(cwd);
    }
    let roots: Vec<_> = roots
        .into_iter()
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    let resolve = |candidate: &Path| {
        if !candidate.is_absolute() || roots.iter().any(|root| candidate.starts_with(root)) {
            return None;
        }
        let executable = candidate.canonicalize().ok()?;
        if roots.iter().any(|root| executable.starts_with(root)) || !executable.is_file() {
            return None;
        }
        if native_executable(&executable) {
            Some(executable)
        } else {
            None
        }
    };
    if let Some(path) = explicit {
        return resolve(path).ok_or_else(|| error(Action::CodexUnavailable));
    }
    let filename = if cfg!(windows) { "codex.exe" } else { "codex" };
    let path = env::var_os("PATH").ok_or_else(|| error(Action::CodexUnavailable))?;
    env::split_paths(&path)
        .find_map(|dir| resolve(&dir.join(filename)))
        .ok_or_else(|| error(Action::CodexUnavailable))
}

fn native_executable(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    if std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_err()
    {
        return false;
    }
    if cfg!(windows) {
        return magic.starts_with(b"MZ");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !path
            .metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
        {
            return false;
        }
    }
    matches!(
        magic,
        [0x7f, b'E', b'L', b'F']
            | [0xfe, 0xed, 0xfa, 0xce | 0xcf]
            | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
            | [0xca, 0xfe, 0xba, 0xbe | 0xbf]
            | [0xbe | 0xbf, 0xba, 0xfe, 0xca]
    )
}

struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    line: Vec<u8>,
    next: u64,
    account_changed: bool,
    _directory: TempDir,
}

impl Server {
    async fn finish<T>(&mut self, result: Result<T, ProviderError>) -> Result<T, ProviderError> {
        let reaped = match self.child.try_wait() {
            Ok(Some(_)) => Ok(()),
            // kill() waits for the process to be reaped, unlike start_kill().
            _ => self.child.kill().await,
        }
        .map_err(|_| error(Action::Retry));
        result.and_then(|value| {
            reaped?;
            Ok(value)
        })
    }

    async fn send(&mut self, value: Value) -> Result<(), ProviderError> {
        let mut line = serde_json::to_vec(&value).map_err(|_| error(Action::InvalidRequest))?;
        if line.len() > MAX_RESPONSE_BYTES {
            return Err(error(Action::ResponseTooLarge));
        }
        line.push(b'\n');
        self.input
            .write_all(&line)
            .await
            .map_err(|_| error(Action::Retry))
    }

    async fn read(&mut self) -> Result<Value, ProviderError> {
        loop {
            let chunk = self
                .output
                .fill_buf()
                .await
                .map_err(|_| error(Action::Retry))?;
            if chunk.is_empty() {
                return Err(error(Action::Retry));
            }
            let end = chunk.iter().position(|b| *b == b'\n');
            let count = end.map_or(chunk.len(), |i| i + 1);
            if count - usize::from(end.is_some()) > MAX_RESPONSE_BYTES - self.line.len() {
                return Err(error(Action::ResponseTooLarge));
            }
            self.line.extend_from_slice(&chunk[..count]);
            self.output.consume(count);
            if end.is_some() {
                let result = serde_json::from_slice::<Value>(&self.line).map_err(|_| invalid());
                self.line.clear();
                let value = result?;
                if !value.is_object() {
                    return Err(invalid());
                }
                let method = value["method"].as_str();
                if method.is_some() && !value["id"].is_null() {
                    self.send(
                        json!({"id":value["id"],"error":{"code":-32601,"message":"Not allowed"}}),
                    )
                    .await?;
                    return Err(error(Action::CodexToolDenied));
                }
                if method == Some("account/updated") {
                    let params = &value["params"];
                    // This notice marks initial routing discovery for the same authenticated
                    // owner. A missing or unknown reason still invalidates the account.
                    if params["reason"] != "workspaceRoutingReady"
                        || params["authMode"] != "chatgpt"
                    {
                        self.account_changed = true;
                    }
                }
                return Ok(value);
            }
        }
    }

    async fn start(&mut self, method: &str, params: Value) -> Result<u64, ProviderError> {
        let id = self.next;
        self.next += 1;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        Ok(id)
    }

    async fn response(&mut self, id: u64, failure: Action) -> Result<Value, ProviderError> {
        loop {
            let message = self.read().await?;
            if message["id"].as_u64() == Some(id) {
                return take_response(message, failure);
            }
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, ProviderError> {
        let id = self.start(method, params).await?;
        self.response(id, Action::Retry).await
    }

    async fn initialize(&mut self) -> Result<(), ProviderError> {
        self.rpc("initialize", json!({"clientInfo":{"name":"foil","title":"Foil","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        self.send(json!({"method":"initialized","params":{}})).await
    }

    async fn account(&mut self) -> Result<ConnectionStatus, ProviderError> {
        self.account_changed = false;
        let status = self.read_account().await?;
        self.check_account()?;
        Ok(status)
    }

    async fn read_account(&mut self) -> Result<ConnectionStatus, ProviderError> {
        let value = self
            .rpc("account/read", json!({"refreshToken":false}))
            .await?;
        match value.get("account") {
            Some(Value::Null) => Ok(ConnectionStatus::LoginRequired),
            Some(value) if value["type"] == "chatgpt" => Ok(ConnectionStatus::Ready),
            Some(value) if value["type"].is_string() => {
                Ok(ConnectionStatus::SharedCodexAccountInUse)
            }
            _ => Err(invalid()),
        }
    }

    fn check_account(&self) -> Result<(), ProviderError> {
        if self.account_changed {
            return Err(error(Action::Reconnect));
        }
        Ok(())
    }

    async fn require_account(&mut self) -> Result<(), ProviderError> {
        match self.account().await? {
            ConnectionStatus::Ready => Ok(()),
            ConnectionStatus::SharedCodexAccountInUse => Err(error(Action::SharedCodexAccount)),
            _ => Err(error(Action::Reconnect)),
        }
    }

    async fn login(
        &mut self,
        change: CodexAccountChange,
        cancel: &CancellationToken,
        ready: oneshot::Sender<Result<Option<BrowserAuthorization>, ProviderError>>,
    ) -> Result<bool, ProviderError> {
        let status = cancellable(cancel, async {
            self.initialize().await?;
            self.account().await
        })
        .await?;
        match status {
            ConnectionStatus::Ready => {
                ready.send(Ok(None)).map_err(|_| error(Action::Cancelled))?;
                return Ok(false);
            }
            ConnectionStatus::SharedCodexAccountInUse if change == CodexAccountChange::Keep => {
                return Err(error(Action::SharedCodexAccount));
            }
            _ => {}
        }
        check(cancel)?;
        let expires = Instant::now() + LOGIN_LIMIT;
        let id = timeout(
            LIMIT,
            self.start("account/login/start", json!({"type":"chatgpt"})),
        )
        .await
        .map_err(|_| error(Action::TimedOut))??;
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let cleanup = async {
                    let response = self.response(id, Action::LoginRejected).await?;
                    self.cancel_login(nonempty(&response["loginId"]).ok_or_else(invalid)?).await
                };
                return cleanup_after(timeout(CLEANUP, cleanup).await, Action::Cancelled);
            }
            result = timeout(LIMIT, self.response(id, Action::LoginRejected)) => result.map_err(|_| error(Action::TimedOut))??,
        };
        let login_id = nonempty(&response["loginId"]).ok_or_else(invalid)?;
        let url = nonempty(&response["authUrl"])
            .and_then(|s| Url::parse(s).ok())
            .filter(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("auth.openai.com")
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
            });
        let action = if response["type"] != "chatgpt" || url.is_none() {
            Some(Action::LoginRejected)
        } else if ready
            .send(Ok(url.map(BrowserAuthorization::from_url)))
            .is_err()
        {
            Some(Action::Cancelled)
        } else {
            None
        };
        if let Some(action) = action {
            return cleanup_after(timeout(CLEANUP, self.cancel_login(login_id)).await, action);
        }
        let end = tokio::select! {
            biased;
            _ = cancel.cancelled() => Action::Cancelled,
            _ = tokio::time::sleep_until(expires) => Action::TimedOut,
            result = self.login_result(login_id) => {
                result?;
                // An account-updated notification during this read is expected after login.
                return match cancellable(cancel, self.read_account()).await? {
                    ConnectionStatus::Ready => Ok(true),
                    _ => Err(error(Action::Reconnect)),
                };
            }
        };
        cleanup_after(timeout(CLEANUP, self.cancel_login(login_id)).await, end)
    }

    async fn login_result(&mut self, login_id: &str) -> Result<(), ProviderError> {
        loop {
            let message = self.read().await?;
            let params = &message["params"];
            if message["method"] == "account/login/completed" && params["loginId"] == login_id {
                return if params["success"] == true {
                    Ok(())
                } else {
                    Err(error(Action::LoginRejected))
                };
            }
        }
    }

    async fn cancel_login(&mut self, login_id: &str) -> Result<(), ProviderError> {
        self.rpc("account/login/cancel", json!({"loginId":login_id}))
            .await?;
        Ok(())
    }

    async fn complete(
        &mut self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelReply, ProviderError> {
        let deadline = Instant::now() + LIMIT;
        let thread = cancellable(cancel, async {
            self.initialize().await?;
            self.require_account().await?;
            let id = self.start("thread/start", json!({"modelProvider":"openai","model":request.model,
                "ephemeral":true,"isolatedDynamicTools":true,"environments":[],"dynamicTools":[],
                "baseInstructions":INSTRUCTIONS,"developerInstructions":INSTRUCTIONS,"approvalPolicy":"never","sandbox":"read-only"})).await?;
            let reply = self.response(id, Action::CodexIsolationUnavailable).await?;
            self.check_account()?;
            if reply["isolatedDynamicTools"] != true || reply["modelProvider"] != "openai" || reply["model"] != request.model {
                return Err(error(Action::CodexIsolationUnavailable));
            }
            Ok(nonempty(&reply["thread"]["id"]).ok_or_else(invalid)?.to_owned())
        }).await?;
        check(cancel)?;
        let structured = request.output_schema.is_some();
        let mut params = json!({"threadId":thread,"input":[{"type":"text","text":request.text}]});
        if let Some(schema) = request.output_schema {
            params["outputSchema"] = schema;
        }
        // Once the turn ID is known, cancellation must interrupt exactly that turn, not some notification's ID.
        let id = timeout_at(deadline, self.start("turn/start", params))
            .await
            .map_err(|_| error(Action::TimedOut))??;
        let mut turn = None;
        let end = tokio::select! {
            biased;
            _ = cancel.cancelled() => Action::Cancelled,
            _ = tokio::time::sleep_until(deadline) => Action::TimedOut,
            result = self.turn(id, &thread, &mut turn, structured) => {
                match result {
                    Err(e) if e.action == Action::Reconnect => Action::Reconnect,
                    other => return other,
                }
            }
        };
        let cleanup = async {
            let turn = match turn {
                Some(turn) => turn,
                None => self.turn_id(id).await?,
            };
            let interrupt = self
                .start("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
                .await?;
            let (mut acknowledged, mut finished) = (false, false);
            while !acknowledged || !finished {
                let message = self.read().await?;
                if message["id"].as_u64() == Some(interrupt) {
                    take_response(message, Action::Retry)?;
                    acknowledged = true;
                } else if completed(&message, &thread, &turn) {
                    finished = true;
                }
            }
            Ok(())
        };
        cleanup_after(timeout(CLEANUP, cleanup).await, end)
    }

    async fn turn_id(&mut self, id: u64) -> Result<String, ProviderError> {
        let response = self.response(id, Action::Retry).await?;
        Ok(nonempty(&response["turn"]["id"])
            .ok_or_else(invalid)?
            .to_owned())
    }

    async fn turn(
        &mut self,
        id: u64,
        thread: &str,
        turn: &mut Option<String>,
        structured: bool,
    ) -> Result<ModelReply, ProviderError> {
        let active = turn.insert(self.turn_id(id).await?);
        let mut text = None;
        let mut usage = Usage::default();
        loop {
            self.check_account()?;
            let message = self.read().await?;
            let params = &message["params"];
            if params["threadId"] != thread {
                continue;
            }
            if completed(&message, thread, active) {
                if params["turn"]["status"] != "completed" {
                    return Err(error(Action::Incomplete));
                }
                return reply(P, text.ok_or_else(invalid)?, usage, structured);
            }
            if params["turnId"] != *active {
                continue;
            }
            match message["method"].as_str() {
                Some("item/started" | "item/completed") => {
                    let item = &params["item"];
                    match item["type"].as_str() {
                        Some("agentMessage") if message["method"] == "item/completed" => {
                            if item["phase"] != "commentary" {
                                text = Some(item["text"].as_str().ok_or_else(invalid)?.to_owned());
                            }
                        }
                        Some(
                            "userMessage" | "agentMessage" | "reasoning" | "contextCompaction",
                        ) => {}
                        _ => return Err(error(Action::CodexToolDenied)),
                    }
                }
                Some("thread/tokenUsage/updated") => {
                    let last = &params["tokenUsage"]["last"];
                    usage.input_tokens = last["inputTokens"].as_u64();
                    usage.output_tokens = last["outputTokens"].as_u64();
                }
                _ => {}
            }
        }
    }
}

fn completed(message: &Value, thread: &str, turn: &str) -> bool {
    message["method"] == "turn/completed"
        && message["params"]["threadId"] == thread
        && message["params"]["turn"]["id"] == turn
}

fn take_response(mut message: Value, failure: Action) -> Result<Value, ProviderError> {
    if !message["error"].is_null() {
        return Err(error(failure));
    }
    message
        .as_object_mut()
        .and_then(|obj| obj.remove("result"))
        .filter(Value::is_object)
        .ok_or_else(invalid)
}

async fn cancellable<T>(
    cancel: &CancellationToken,
    future: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(error(Action::Cancelled)),
        result = timeout(LIMIT, future) => result.map_err(|_| error(Action::TimedOut))?,
    }
}

fn cleanup_after<T>(
    cleanup: Result<Result<(), ProviderError>, tokio::time::error::Elapsed>,
    action: Action,
) -> Result<T, ProviderError> {
    // The caller will kill/reap the owned child on timeout or protocol failure. Cancellation
    // still wins over any late provider result and never yields data to the caller.
    match cleanup {
        Ok(Err(problem)) if problem.action == Action::CodexToolDenied => Err(problem),
        _ => Err(error(action)),
    }
}

fn check(token: &CancellationToken) -> Result<(), ProviderError> {
    if token.is_cancelled() {
        Err(error(Action::Cancelled))
    } else {
        Ok(())
    }
}

fn error(action: Action) -> ProviderError {
    ProviderError::new(P, action)
}
fn invalid() -> ProviderError {
    error(Action::InvalidResponse)
}
