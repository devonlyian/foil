use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, timeout},
};
use url::Url;
use zeroize::Zeroizing;

use crate::{CancellationToken, credentials::ApiKey};

use super::{Action, BrowserAuthorization, ProviderError, ProviderId, http::Http};

const P: ProviderId = ProviderId::OpenRouter;
const LOGIN_LIMIT: Duration = Duration::from_secs(600);
const REQUEST_LIMIT: Duration = Duration::from_secs(3);
const MAX_REQUEST: usize = 8192;

pub(super) struct Loopback {
    provider: ProviderId,
    ipv4: TcpListener,
    ipv6: Option<TcpListener>,
    host: String,
    path: &'static str,
    expires: Instant,
}

pub(super) struct Proof {
    pub verifier: Zeroizing<String>,
    pub state: Zeroizing<String>,
    pub challenge: String,
}

impl Proof {
    pub fn new(provider: ProviderId) -> Result<Self, ProviderError> {
        let verifier = random(provider)?;
        let state = random(provider)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Ok(Self {
            verifier,
            state,
            challenge,
        })
    }
}

pub(super) struct Callback {
    pub code: Zeroizing<String>,
    stream: TcpStream,
}

pub(super) struct Flow {
    listener: Loopback,
    proof: Proof,
}

impl Flow {
    pub async fn start() -> Result<(Self, BrowserAuthorization), ProviderError> {
        let proof = Proof::new(P)?;
        let listener = Loopback::bind(P, 0, "/callback", LOGIN_LIMIT)
            .await
            .map_err(|_| error(Action::Retry))?;
        let mut url =
            Url::parse("https://openrouter.ai/auth").map_err(|_| error(Action::InvalidProfile))?;
        url.query_pairs_mut()
            .append_pair("callback_url", &listener.redirect_uri())
            .append_pair("code_challenge", &proof.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &proof.state)
            .append_pair("key_label", "Foil");
        Ok((
            Self { listener, proof },
            BrowserAuthorization::from_url(url),
        ))
    }

    pub async fn accept(self, cancel: &CancellationToken) -> Result<RouterCallback, ProviderError> {
        let expires = self.listener.expires();
        let callback = self.listener.accept(&self.proof.state, cancel).await?;
        Ok(RouterCallback {
            callback,
            verifier: self.proof.verifier,
            expires,
        })
    }
}

impl Loopback {
    pub async fn bind(
        provider: ProviderId,
        port: u16,
        path: &'static str,
        limit: Duration,
    ) -> io::Result<Self> {
        let ipv4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = ipv4.local_addr()?.port();
        let ipv6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(listener) => Some(listener),
            // Do not send a localhost redirect if the other address family belongs
            // to an unrelated listener. IPv4 alone is sufficient without IPv6.
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
            Err(_) => None,
        };
        Ok(Self {
            provider,
            ipv4,
            ipv6,
            host: format!("localhost:{port}"),
            path,
            expires: Instant::now() + limit,
        })
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://{}{}", self.host, self.path)
    }

    pub fn expires(&self) -> Instant {
        self.expires
    }

    pub async fn accept(
        self,
        state: &str,
        cancel: &CancellationToken,
    ) -> Result<Callback, ProviderError> {
        let provider = self.provider;
        if Instant::now() >= self.expires {
            return Err(ProviderError::new(provider, Action::TimedOut));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ProviderError::new(provider, Action::Cancelled)),
            _ = tokio::time::sleep_until(self.expires) => Err(ProviderError::new(provider, Action::TimedOut)),
            result = self.callback(state) => result,
        }
    }

    async fn callback(self, state: &str) -> Result<Callback, ProviderError> {
        loop {
            let (mut stream, peer) = if let Some(ipv6) = &self.ipv6 {
                tokio::select! {
                    result = self.ipv4.accept() => result,
                    result = ipv6.accept() => result,
                }
            } else {
                self.ipv4.accept().await
            }
            .map_err(|_| ProviderError::new(self.provider, Action::Retry))?;
            if !peer.ip().is_loopback() {
                continue;
            }
            let result = timeout(REQUEST_LIMIT, async {
                let request = read_head(&mut stream).await?;
                parse(&request, &self.host, self.path, state, self.provider == P)
            })
            .await;
            match result {
                Ok(Some(Decision::Authorized(code))) => {
                    // Consuming the listeners closes admission before the one-time exchange starts.
                    return Ok(Callback { code, stream });
                }
                Ok(Some(Decision::Denied)) => {
                    respond(&mut stream, false).await;
                    return Err(ProviderError::new(self.provider, Action::LoginRejected));
                }
                Ok(None) | Err(_) => respond(&mut stream, false).await,
            }
        }
    }
}

pub(super) struct RouterCallback {
    callback: Callback,
    verifier: Zeroizing<String>,
    expires: Instant,
}

impl RouterCallback {
    pub async fn exchange(&self, http: &Http) -> Result<ApiKey, ProviderError> {
        tokio::time::timeout_at(
            self.expires,
            http.exchange(&self.callback.code, &self.verifier),
        )
        .await
        .map_err(|_| error(Action::TimedOut))?
    }

    pub async fn respond(self, success: bool) {
        self.callback.respond(success).await;
    }
}

impl Callback {
    pub async fn respond(mut self, success: bool) {
        respond(&mut self.stream, success).await;
    }
}

fn random(provider: ProviderId) -> Result<Zeroizing<String>, ProviderError> {
    let mut data = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *data)
        .map_err(|_| ProviderError::new(provider, Action::RuntimeUnavailable))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(data.as_slice())))
}

async fn read_head(stream: &mut TcpStream) -> Option<Zeroizing<Vec<u8>>> {
    let mut result = Zeroizing::new(Vec::new());
    let mut buffer = Zeroizing::new([0u8; 1024]);
    while result.len() < MAX_REQUEST {
        let count = stream.read(&mut *buffer).await.ok()?;
        if count == 0 || count > MAX_REQUEST - result.len() {
            return None;
        }
        let old_len = result.len();
        result.extend_from_slice(&buffer[..count]);
        if let Some(end) = result[old_len.saturating_sub(3)..]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
        {
            let end = old_len.saturating_sub(3) + end + 4;
            // Do not accept a pipelined request or a request with a body.
            return (end == result.len()).then_some(result);
        }
    }
    None
}

enum Decision {
    Authorized(Zeroizing<String>),
    Denied,
}

fn parse(
    bytes: &[u8],
    expected_host: &str,
    expected_path: &str,
    expected_state: &str,
    allow_denial_without_state: bool,
) -> Option<Decision> {
    let mut lines = std::str::from_utf8(bytes).ok()?.split("\r\n");
    let mut request = lines.next()?.split(' ');
    if request.next()? != "GET" {
        return None;
    }
    let target = request.next()?;
    if request.next()? != "HTTP/1.1" || request.next().is_some() {
        return None;
    }
    let (path, query) = target.split_once('?')?;
    if path != expected_path || query.contains('#') {
        return None;
    }
    let mut host = None;
    let mut content_length = false;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("host") && host.replace(value.trim()).is_some() {
            return None;
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
        if name.eq_ignore_ascii_case("content-length") {
            if content_length || value.trim() != "0" {
                return None;
            }
            content_length = true;
        }
    }
    if host != Some(expected_host) {
        return None;
    }
    let mut state = None;
    let mut code = None;
    let mut denied = false;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "state" if state.is_none() => state = Some(Zeroizing::new(value.into_owned())),
            "code" if code.is_none() => code = Some(Zeroizing::new(value.into_owned())),
            "error" if !denied => denied = true,
            "state" | "code" | "error" => return None,
            _ => {}
        }
    }
    if denied
        && code.is_none()
        && (state.as_deref().is_some_and(|s| s == expected_state)
            || (allow_denial_without_state && state.is_none()))
    {
        // OpenRouter omits state on denial; never use a denial callback to exchange a key.
        return Some(Decision::Denied);
    }
    if denied || !state.as_deref().is_some_and(|s| s == expected_state) {
        return None;
    }
    code.filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
        .map(Decision::Authorized)
}

async fn respond(stream: &mut TcpStream, success: bool) {
    let (status, body) = if success {
        (
            "200 OK",
            "Foil connection authorized. You can close this tab.",
        )
    } else {
        (
            "400 Bad Request",
            "Foil connection was not authorized. Return to Foil to continue.",
        )
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // A browser closing the tab cannot undo an already-published local credential.
    drop(timeout(REQUEST_LIMIT, stream.write_all(head.as_bytes())).await);
}

fn error(action: Action) -> ProviderError {
    ProviderError::new(P, action)
}
