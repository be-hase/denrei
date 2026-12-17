//! The HTTPS client of the push gateway (docs/spec/04-transport.md#push-gateway).
//!
//! Requests are small and the daemon never waits long for one: short timeouts, no redirects,
//! and answers read up to a small limit.

use std::time::Duration;

use denrei_proto::push::Signed;
use serde_json::Value;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest answer read from the gateway.
const MAX_ANSWER: usize = 64 * 1024;
/// Waited after a `429` without a usable `Retry-After`.
const DEFAULT_RETRY_AFTER: u64 = 60;

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// The gateway answered with an error status.
    #[error("the gateway answered {status}{}", message_suffix(.message))]
    Status {
        status: u16,
        message: String,
        /// From `Retry-After`, for `429`.
        retry_after: Option<u64>,
        /// APNs's reason, when the gateway passes on its refusal (`502`, error `APNs`).
        apns: Option<String>,
    },
    #[error("cannot reach the gateway: {0}")]
    Network(String),
    /// The request never left (no connection was made).
    #[error("cannot reach the gateway: {0}")]
    Unreachable(String),
    #[error("the gateway's answer is malformed")]
    Malformed,
    #[error("the request is too large for the gateway")]
    TooLarge,
}

fn message_suffix(m: &str) -> String {
    if m.is_empty() {
        String::new()
    } else {
        format!(" ({m})")
    }
}

impl GatewayError {
    /// Whether APNs answered the push with an error, so it wasn't delivered: `Some(true)`
    /// when that error may pass (APNs busy or shutting down, the gateway's provider token,
    /// or no reason given), `Some(false)` when it won't, `None` when the push may have been
    /// delivered (the gateway got no answer from APNs).
    pub fn apns_refused(&self) -> Option<bool> {
        match self {
            Self::Status {
                apns: Some(reason), ..
            } if reason != "unreachable" => Some(matches!(
                reason.as_str(),
                "" | "InternalServerError"
                    | "ServiceUnavailable"
                    | "Shutdown"
                    | "TooManyRequests"
                    | "ExpiredProviderToken"
                    | "InvalidProviderToken"
                    | "TooManyProviderTokenUpdates"
            )),
            _ => None,
        }
    }

    /// The gateway's `error`, for an error status.
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Status { message, .. } => Some(message),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// Seconds to wait before the next request, when the gateway said so.
    pub fn retry_after(&self) -> Option<u64> {
        match self {
            Self::Status {
                status: 429,
                retry_after,
                ..
            } => Some(retry_after.unwrap_or(DEFAULT_RETRY_AFTER)),
            _ => None,
        }
    }
}

/// Checks a gateway URL: `https`, or `http` to this machine only (for tests and local
/// development). No credentials, query or fragment. Returns it without a trailing slash.
/// Errors never repeat the URL.
pub fn check_url(raw: &str) -> anyhow::Result<String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| anyhow::anyhow!("not a URL"))?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(a)) if a.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(a)) if a.is_loopback())
        || url.host_str() == Some("localhost");
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    anyhow::ensure!(
        scheme_ok
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "the gateway URL must be https, without credentials, query or fragment"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Checks a gateway URL the Mac app gives: as [`check_url`], and also `https` to a public
/// host name. No IP address, no `localhost`, no single-label or local name (`.local`,
/// `.localhost`, `.internal`, `.home.arpa`, `.lan`). Other gateways, a local one for
/// development among them, come only from `push.gateway` in the config.
pub fn check_public_url(raw: &str) -> anyhow::Result<String> {
    let checked = check_url(raw)?;
    let url = url::Url::parse(&checked).map_err(|_| anyhow::anyhow!("not a URL"))?;
    let public = match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            const LOCAL: &[&str] = &["localhost", "local", "internal", "home.arpa", "lan"];
            d.contains('.')
                && !LOCAL
                    .iter()
                    .any(|l| d == *l || d.ends_with(&format!(".{l}")))
        }
        _ => false,
    };
    anyhow::ensure!(
        url.scheme() == "https" && public,
        "the Mac app's gateway must be https to a public host name; set push.gateway in the \
         config for another one"
    );
    Ok(checked)
}

#[derive(Clone)]
pub struct Gateway {
    http: reqwest::Client,
}

impl Gateway {
    pub fn new() -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("denrei/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http })
    }

    /// POSTs a JSON body. Returns the answer's JSON (`null` when it has none) for a `2xx`.
    async fn post(&self, base: &str, path: &str, body: Vec<u8>) -> Result<Value, GatewayError> {
        let base = check_url(base).map_err(|e| GatewayError::Unreachable(e.to_string()))?;
        let mut resp = self
            .http
            .post(format!("{base}{path}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    GatewayError::Unreachable(network_reason(&e))
                } else {
                    GatewayError::Network(network_reason(&e))
                }
            })?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| s.min(24 * 3600));
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| GatewayError::Network(network_reason(&e)))?
        {
            if bytes.len() + chunk.len() > MAX_ANSWER {
                return Err(GatewayError::Malformed);
            }
            bytes.extend_from_slice(&chunk);
        }
        let json: Option<Value> = serde_json::from_slice(&bytes).ok();
        if (200..300).contains(&status) {
            return Ok(json.unwrap_or(Value::Null));
        }
        if status == 413 {
            return Err(GatewayError::TooLarge);
        }
        let message = json
            .as_ref()
            .and_then(|j| j.get("error"))
            .and_then(Value::as_str)
            .map(|m| crate::util::printable(&crate::util::truncate_chars(m, 200)))
            .unwrap_or_default();
        let apns = (status == 502 && message == "APNs")
            .then(|| json.as_ref()?.get("reason")?.as_str().map(str::to_owned))
            .flatten()
            .map(|r| crate::util::printable(&crate::util::truncate_chars(&r, 64)));
        Err(GatewayError::Status {
            status,
            message,
            retry_after,
            apns,
        })
    }

    /// `POST /v1/bind`: asks for a challenge push.
    pub async fn bind(&self, base: &str, req: &Value) -> Result<(), GatewayError> {
        let body = serde_json::to_vec(req).map_err(|_| GatewayError::Malformed)?;
        self.post(base, "/v1/bind", body).await.map(|_| ())
    }

    /// `POST /v1/bind/confirm`: returns the binding.
    pub async fn confirm(&self, base: &str, req: &Value) -> Result<Signed, GatewayError> {
        let body = serde_json::to_vec(req).map_err(|_| GatewayError::Malformed)?;
        let answer = self.post(base, "/v1/bind/confirm", body).await?;
        answer
            .get("binding")
            .cloned()
            .and_then(|b| serde_json::from_value(b).ok())
            .ok_or(GatewayError::Malformed)
    }

    /// `POST /v1/push` with a body already checked against the size budget.
    pub async fn push(&self, base: &str, body: Vec<u8>) -> Result<(), GatewayError> {
        self.post(base, "/v1/push", body).await.map(|_| ())
    }
}

/// Why a request failed, without the URL (reqwest includes it in its messages).
fn network_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else if e.is_body() || e.is_decode() {
        "the answer was cut off".into()
    } else {
        "request failed".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_urls() {
        assert_eq!(
            check_url("https://gw.example/").unwrap(),
            "https://gw.example"
        );
        assert_eq!(
            check_url("https://gw.example/base/").unwrap(),
            "https://gw.example/base"
        );
        assert!(check_url("http://127.0.0.1:8787").is_ok());
        assert!(check_url("http://localhost:8787").is_ok());
        assert!(check_url("http://gw.example").is_err());
        assert!(check_url("https://u:p@gw.example").is_err());
        assert!(check_url("https://gw.example/?x=1").is_err());
        assert!(check_url("ftp://gw.example").is_err());
        assert!(check_url("gw.example").is_err());

        // From the Mac app: public https host names only.
        assert!(check_public_url("https://gw.example.com/").is_ok());
        for url in [
            "http://127.0.0.1:8787",
            "https://127.0.0.1",
            "https://10.0.0.1",
            "https://[::1]",
            "https://localhost",
            "https://gw.localhost",
            "https://mac.local",
            "https://gw.internal",
            "https://router.home.arpa",
            "https://intranet",
            "http://gw.example.com",
        ] {
            assert!(check_public_url(url).is_err(), "{url}");
        }
    }
}
