//! The loopback listener. Authentication happens here, before the MCP SDK sees a request.

use std::{convert::Infallible, sync::Arc, time::Duration};

use http_body_util::{BodyExt as _, Empty, combinators::BoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{AUTHORIZATION, HeaderMap, HeaderValue, WWW_AUTHENTICATE},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest as _, Sha256};
use tokio::{net::TcpListener, sync::Semaphore};

use super::handler::Service;
use crate::CancellationToken;

const MAX_CONNECTIONS: usize = 8;
/// Also closes idle keep-alive connections, which would otherwise hold a slot.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

struct Gate {
    token: [u8; 32],
    mcp: Service,
}

pub(super) async fn serve(
    listener: TcpListener,
    token: [u8; 32],
    mcp: Service,
    stop: CancellationToken,
) {
    let gate = Arc::new(Gate { token, mcp });
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let accept = async {
        // The semaphore is never closed, so acquiring only waits.
        while let Ok(slot) = slots.clone().acquire_owned().await {
            let Ok((stream, _)) = listener.accept().await else {
                // Aborted handshakes and exhausted descriptors pass; don't spin on them.
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            };
            let gate = gate.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let service = service_fn(move |request| {
                    let gate = gate.clone();
                    async move { Ok::<_, Infallible>(respond(&gate, request).await) }
                });
                // An error means this client broke off or timed out; nobody else is affected.
                http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(HEADER_TIMEOUT)
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    };
    stop.run_until_cancelled(accept).await;
}

async fn respond(
    gate: &Gate,
    mut request: Request<Incoming>,
) -> Response<BoxBody<Bytes, Infallible>> {
    if !authorized(request.headers(), &gate.token) {
        let mut response = empty(StatusCode::UNAUTHORIZED);
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }
    // The SDK's trace logging prints request headers; the token must not reach it.
    request.headers_mut().remove(AUTHORIZATION);
    if request.uri().path() != "/mcp" {
        return empty(StatusCode::NOT_FOUND);
    }
    gate.mcp.handle(request).await
}

fn authorized(headers: &HeaderMap, expected: &[u8; 32]) -> bool {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.as_bytes().split_at_checked("Bearer ".len()))
        .is_some_and(|(scheme, token)| {
            let token: [u8; 32] = Sha256::digest(token).into();
            // Compare every byte so the time taken says nothing about the expected digest.
            let difference = token
                .iter()
                .zip(expected)
                .fold(0, |difference, (a, b)| difference | (a ^ b));
            scheme.eq_ignore_ascii_case(b"Bearer ") && std::hint::black_box(difference) == 0
        })
}

fn empty(status: StatusCode) -> Response<BoxBody<Bytes, Infallible>> {
    let mut response = Response::new(Empty::new().boxed());
    *response.status_mut() = status;
    response
}
