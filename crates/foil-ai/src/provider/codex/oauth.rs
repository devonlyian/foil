use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, header::CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout_at};
use url::Url;
use zeroize::Zeroizing;

use super::{
    Action, BrowserAuthorization, P, ProviderError, error, invalid, read_json, send, status_error,
};
use crate::CancellationToken;
use crate::provider::{
    CodexAccount, cancellable,
    pkce::{Callback, Loopback, Proof},
};

const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const TOKEN_PATH: &str = "oauth/token";
const CALLBACK_PATH: &str = "/auth/callback";
const DEVICE_REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
const LOGIN_LIMIT: Duration = Duration::from_secs(600);
const DEVICE_LIMIT: Duration = Duration::from_secs(15 * 60);

#[derive(Deserialize, Serialize)]
pub(in crate::provider) struct Tokens {
    #[serde(deserialize_with = "secret", serialize_with = "serialize_secret")]
    pub access: Zeroizing<String>,
    #[serde(deserialize_with = "secret", serialize_with = "serialize_secret")]
    pub refresh: Zeroizing<String>,
    pub expires_at: u64,
    #[serde(skip)]
    pub account: Option<CodexAccount>,
}

impl Tokens {
    pub fn parse_account(&mut self) -> Result<(), ProviderError> {
        if !valid_secret(&self.access) || !valid_secret(&self.refresh) {
            return Err(invalid());
        }
        let mut jwt = self.access.split('.');
        let (_, Some(payload), Some(_), None) = (jwt.next(), jwt.next(), jwt.next(), jwt.next())
        else {
            return Err(invalid());
        };
        let payload = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).map_err(|_| invalid())?);
        // Pi's openai-codex OAuth reads this unverified claim for backend routing only.
        // The service verifies the bearer token; these are not authorization attributes.
        #[derive(Deserialize)]
        struct Jwt {
            #[serde(rename = "https://api.openai.com/auth")]
            auth: Claims,
        }
        #[derive(Deserialize)]
        struct Claims {
            chatgpt_account_id: String,
            chatgpt_plan_type: Option<String>,
            chatgpt_data_residency: Option<String>,
            chatgpt_compute_residency: Option<String>,
        }
        let Jwt { auth } = serde_json::from_slice::<Jwt>(&payload).map_err(|_| invalid())?;
        let residency = auth
            .chatgpt_data_residency
            .into_iter()
            .chain(auth.chatgpt_compute_residency)
            .find(|value| !value.trim().is_empty())
            .filter(|value| !value.trim().eq_ignore_ascii_case("no_constraint"));
        if !valid_label(&auth.chatgpt_account_id)
            || residency
                .as_ref()
                .is_some_and(|value| !valid_label(value.trim()))
        {
            return Err(invalid());
        }
        self.account = Some(CodexAccount {
            account_id: auth.chatgpt_account_id,
            plan_type: auth.chatgpt_plan_type.filter(|value| valid_label(value)),
            residency: residency.map(|value| value.trim().to_owned()),
        });
        Ok(())
    }

    pub fn needs_refresh(&self) -> Result<bool, ProviderError> {
        Ok(self.expires_at <= now()?.saturating_add(60))
    }
}

fn valid_label(value: &str) -> bool {
    !value.is_empty() && value.len() < 256 && value.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_secret(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

fn secret<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(de).map(Zeroizing::new)
}

fn serialize_secret<S: serde::Serializer>(
    value: &Zeroizing<String>,
    ser: S,
) -> Result<S::Ok, S::Error> {
    ser.serialize_str(value)
}

pub(in crate::provider) enum Flow {
    Browser {
        listener: Loopback,
        proof: Proof,
    },
    Device {
        id: Zeroizing<String>,
        code: Zeroizing<String>,
        interval: Duration,
        expires: Instant,
    },
}

impl Flow {
    pub async fn start(
        client: &Client,
        base: &Url,
        device: bool,
        ports: [u16; 2],
    ) -> Result<(Self, BrowserAuthorization), ProviderError> {
        if !device {
            // OMP's openai-codex.kdl documents the two allowlisted callback ports.
            for port in ports {
                if let Ok(listener) = Loopback::bind(P, port, CALLBACK_PATH, LOGIN_LIMIT).await {
                    let proof = Proof::new(P)?;
                    let mut url = endpoint(base, "oauth/authorize")?;
                    // Use Pi's narrower scope; Foil doesn't request connector access.
                    url.query_pairs_mut().extend_pairs([
                        ("response_type", "code"),
                        ("client_id", CLIENT_ID),
                        ("redirect_uri", &listener.redirect_uri()),
                        ("scope", "openid profile email offline_access"),
                        ("code_challenge", &proof.challenge),
                        ("code_challenge_method", "S256"),
                        ("state", &proof.state),
                        ("id_token_add_organizations", "true"),
                        ("codex_cli_simplified_flow", "true"),
                        ("originator", "foil"),
                    ]);
                    return Ok((
                        Self::Browser { listener, proof },
                        BrowserAuthorization::from_url(url),
                    ));
                }
            }
        }
        let response = send(
            client
                .post(endpoint(base, "api/accounts/deviceauth/usercode")?)
                .json(&json!({"client_id": CLIENT_ID})),
        )
        .await?;
        if !response.status().is_success() {
            return Err(status_error(response, Action::LoginRejected, None).await);
        }
        #[derive(Deserialize)]
        struct Device {
            #[serde(deserialize_with = "secret")]
            device_auth_id: Zeroizing<String>,
            #[serde(deserialize_with = "secret")]
            user_code: Zeroizing<String>,
            interval: Value,
        }
        let Device {
            device_auth_id,
            user_code,
            interval,
        } = read_json(response).await?;
        let seconds = interval
            .as_u64()
            .or_else(|| interval.as_str()?.trim().parse().ok())
            .ok_or_else(invalid)?;
        if !valid_label(&user_code)
            || !valid_secret(&device_auth_id)
            || seconds >= DEVICE_LIMIT.as_secs()
        {
            return Err(invalid());
        }
        let browser = BrowserAuthorization::device(
            endpoint(base, "codex/device")?,
            Zeroizing::new(user_code.to_string()),
        );
        Ok((
            Self::Device {
                id: device_auth_id,
                code: user_code,
                interval: Duration::from_secs(seconds),
                expires: Instant::now() + DEVICE_LIMIT,
            },
            browser,
        ))
    }

    pub async fn finish<R, F, Work>(
        self,
        client: &Client,
        base: &Url,
        cancel: &CancellationToken,
        commit: F,
    ) -> Result<R, ProviderError>
    where
        F: FnOnce(Tokens) -> Work,
        Work: Future<Output = Result<R, ProviderError>>,
    {
        let (callback, tokens) = match self {
            Self::Browser { listener, proof } => {
                let redirect = listener.redirect_uri();
                let expires = listener.expires();
                let callback = listener.accept(&proof.state, cancel).await?;
                let tokens = cancellable(
                    P,
                    cancel,
                    before(
                        expires,
                        exchange(client, base, &callback.code, &proof.verifier, &redirect),
                    ),
                )
                .await;
                (Some(callback), tokens)
            }
            Self::Device {
                id,
                code,
                interval,
                expires,
            } => {
                let tokens = cancellable(
                    P,
                    cancel,
                    before(expires, async {
                        let grant = poll_device(client, base, &id, &code, interval).await?;
                        exchange(
                            client,
                            base,
                            &grant.authorization_code,
                            &grant.code_verifier,
                            DEVICE_REDIRECT,
                        )
                        .await
                    }),
                )
                .await;
                (None, tokens)
            }
        };
        let result = match tokens {
            Ok(tokens) => commit(tokens).await,
            Err(error) => Err(error),
        };
        if let Some(callback) = callback {
            Callback::respond(callback, result.is_ok()).await;
        }
        result
    }
}

#[derive(Deserialize)]
struct Grant {
    #[serde(deserialize_with = "secret")]
    authorization_code: Zeroizing<String>,
    #[serde(deserialize_with = "secret")]
    code_verifier: Zeroizing<String>,
}

async fn poll_device(
    client: &Client,
    base: &Url,
    id: &str,
    code: &str,
    interval: Duration,
) -> Result<Grant, ProviderError> {
    let url = endpoint(base, "api/accounts/deviceauth/token")?;
    let mut interval = interval.max(Duration::from_secs(1));
    loop {
        sleep(interval).await;
        let response = send(
            client
                .post(url.clone())
                .json(&json!({"device_auth_id": id, "user_code": code})),
        )
        .await?;
        match response.status().as_u16() {
            403 | 404 => continue, // Pi/OMP: the browser approval is still pending.
            200 => {
                let grant: Grant = read_json(response).await?;
                return if valid_secret(&grant.authorization_code)
                    && valid_secret(&grant.code_verifier)
                {
                    Ok(grant)
                } else {
                    Err(invalid())
                };
            }
            status => {
                let body: Value = read_json(response).await?;
                match oauth_error(&body) {
                    Some("deviceauth_authorization_pending") => continue,
                    Some("slow_down") => interval = interval.saturating_add(Duration::from_secs(5)),
                    _ => {
                        return Err(super::http_error(
                            status,
                            Action::LoginRejected,
                            Some(&body),
                        ));
                    }
                }
            }
        }
    }
}

async fn exchange(
    client: &Client,
    base: &Url,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<Tokens, ProviderError> {
    token(
        client,
        base,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect),
        ],
        false,
    )
    .await
}

pub(super) async fn refresh(
    client: &Client,
    base: &Url,
    refresh_token: &str,
) -> Result<Tokens, ProviderError> {
    token(
        client,
        base,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", CLIENT_ID),
        ],
        true,
    )
    .await
}

async fn token(
    client: &Client,
    base: &Url,
    form: &[(&str, &str)],
    refresh: bool,
) -> Result<Tokens, ProviderError> {
    let encoded: String = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().copied())
        .finish();
    let response = send(
        client
            .post(endpoint(base, TOKEN_PATH)?)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encoded),
    )
    .await?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body: Option<Value> = read_json(response).await.ok();
        if refresh && body.as_ref().and_then(oauth_error) == Some("invalid_grant") {
            let error = error(Action::Reconnect).with_status(status);
            return Err(match body {
                Some(body) => error.with_upstream(&body),
                None => error,
            });
        }
        let fallback = if !refresh && status == 400 {
            Action::LoginRejected
        } else {
            Action::Retry
        };
        return Err(super::http_error(status, fallback, body.as_ref()));
    }
    #[derive(Deserialize)]
    struct TokenReply {
        #[serde(deserialize_with = "secret")]
        access_token: Zeroizing<String>,
        #[serde(deserialize_with = "secret")]
        refresh_token: Zeroizing<String>,
        expires_in: u64,
    }
    let reply: TokenReply = read_json(response).await?;
    if reply.expires_in == 0 {
        return Err(invalid());
    }
    let mut tokens = Tokens {
        access: reply.access_token,
        refresh: reply.refresh_token,
        expires_at: now()?.checked_add(reply.expires_in).ok_or_else(invalid)?,
        account: None,
    };
    tokens.parse_account()?;
    Ok(tokens)
}

fn oauth_error(body: &Value) -> Option<&str> {
    body["error"]
        .as_str()
        .or_else(|| body["error"]["code"].as_str())
}

fn now() -> Result<u64, ProviderError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| error(Action::RuntimeUnavailable))
}

fn endpoint(base: &Url, path: &str) -> Result<Url, ProviderError> {
    base.join(path)
        .map_err(|_| error(Action::RuntimeUnavailable))
}

async fn before<T>(
    expires: Instant,
    operation: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    if Instant::now() >= expires {
        return Err(error(Action::TimedOut));
    }
    let result = timeout_at(expires, operation)
        .await
        .map_err(|_| error(Action::TimedOut))?;
    if Instant::now() >= expires {
        return Err(error(Action::TimedOut));
    }
    result
}
