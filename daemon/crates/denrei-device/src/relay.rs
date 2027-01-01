//! Requests to a Mac through the gateway's relay (docs/spec/04-transport.md#relay).

use std::sync::Arc;
use std::time::Instant;

use denrei_proto::ids::{Signer, unb64};
use denrei_proto::relay::{MAX_MESSAGE, RelayBody};
use denrei_proto::rng::OsRng;
use denrei_proto::sealed::{self, Kind};
use denrei_proto::signed::Signed;
use p256::ecdsa::VerifyingKey;
use serde::Deserialize;
use serde_json::Value;

use crate::fail::Fail;
use crate::{Keys, Platform, now_secs, random16};

const MAX_REPLY: usize = 8 * 1024;
const MAX_ANSWER: usize = 16 * 1024;
const DEFAULT_RETRY_AFTER: u64 = 60;

/// An answer to a `POST`.
pub struct HttpAnswer {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum RelayError {
    Offline,
    NoReply,
    Replayed,
    Limited(u64),
    /// It may have reached the Mac: the network, a `5xx`, or an answer that can't be read.
    Failed(String),
    Refused(String),
}

impl From<RelayError> for Fail {
    fn from(e: RelayError) -> Self {
        match e {
            RelayError::Offline => Self::RelayOffline,
            RelayError::Limited(retry_after) => Self::RelayLimited { retry_after },
            RelayError::NoReply => Self::NoAnswer,
            RelayError::Replayed => Self::Relay {
                why: "replayed".into(),
            },
            RelayError::Failed(why) | RelayError::Refused(why) => Self::Relay { why },
        }
    }
}

/// Checks a gateway URL: `https`, or `http` to this machine. No credentials, query or
/// fragment. Returns it without a trailing slash.
pub fn check_gateway(text: &str) -> Option<String> {
    let u = url::Url::parse(text.trim()).ok()?;
    let loopback = matches!(
        u.host_str()?,
        "localhost" | "127.0.0.1" | "[::1]" | "10.0.2.2"
    );
    let plain = u.scheme() == "http" && loopback && cfg!(debug_assertions);
    ((u.scheme() == "https" || plain)
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none())
    .then(|| u.as_str().trim_end_matches('/').to_owned())
}

#[derive(Clone)]
pub(crate) struct Relay {
    pub base: String,
    pub platform: Arc<dyn Platform>,
}

/// The Mac a sealed message goes to.
pub(crate) struct To<'a> {
    pub key: &'a VerifyingKey,
    pub box_key: &'a [u8],
}

/// The relay request's `message`: `msg` sealed to the Mac. `None` when it doesn't fit.
pub(crate) fn seal(to: &To<'_>, keys: &Keys, msg: &Value) -> Result<Option<String>, Fail> {
    let payload = serde_json::to_vec(msg).map_err(|e| Fail::unexpected(e.to_string()))?;
    let host = denrei_proto::ids::id_of(to.key);
    let sealed = tokio::task::block_in_place(|| {
        sealed::seal(
            Kind::Command,
            &host,
            &keys.id(),
            &*keys.signer,
            to.box_key,
            &payload,
            &mut OsRng,
        )
    })?;
    let text = denrei_proto::relay::relay_message(&keys.id(), &sealed);
    Ok((text.len() <= MAX_MESSAGE).then_some(text))
}

/// Opens what the Mac replied; `None` for anything it didn't seal to this device.
pub(crate) fn open(key: &VerifyingKey, keys: &Keys, reply: &str) -> Option<Value> {
    let plain = sealed::open(
        Kind::Push,
        &denrei_proto::ids::id_of(key),
        &keys.id(),
        key,
        &keys.box_secret.to_bytes(),
        &unb64(reply).ok()?,
    )
    .ok()?;
    let v: Value = serde_json::from_slice(&plain).ok()?;
    // A signaling message is fresh: it expires within 10 minutes (and one for the clocks).
    let expires = v.get("expires").and_then(Value::as_u64)?;
    let now = now_secs();
    (expires > now && expires <= now + 660).then_some(v)
}

impl Relay {
    /// Sends one request; the Mac's reply, if it sent one.
    pub async fn send(
        &self,
        message: String,
        grant: &Signed,
        signer: &dyn Signer,
    ) -> Result<Option<String>, RelayError> {
        let body = tokio::task::block_in_place(|| {
            RelayBody::new(signer, grant.clone(), random16(), now_secs(), message)
        })
        .and_then(|b| {
            serde_json::to_vec(&b).map_err(|_| denrei_proto::ProtoError::Malformed("request"))
        })
        .map_err(|e| RelayError::Refused(e.to_string()))?;
        let (platform, url) = (self.platform.clone(), format!("{}/v1/relay", self.base));
        let began = Instant::now();
        let result = tokio::task::spawn_blocking(move || platform.post(&url, &body))
            .await
            .unwrap_or_else(|_| Err("the request failed".into()))
            .map_err(RelayError::Failed)
            .and_then(read);
        // Said here: a failure that is tried again shows nowhere else. A replay is tried again
        // at once.
        if let Err(e) = &result
            && !matches!(e, RelayError::Replayed)
        {
            let ms = began.elapsed().as_millis();
            self.platform
                .log(&format!("a request to the gateway, after {ms} ms: {e:?}"));
        }
        result
    }
}

fn read(answer: HttpAnswer) -> Result<Option<String>, RelayError> {
    #[derive(Deserialize)]
    struct Answer {
        reply: Option<String>,
    }
    #[derive(Deserialize, Default)]
    struct Refusal {
        error: Option<String>,
        retry_after: Option<u64>,
    }
    let malformed = || RelayError::Failed("the gateway's answer is malformed".into());
    if answer.body.len() > MAX_ANSWER {
        return Err(malformed());
    }
    if (200..300).contains(&answer.status) {
        let a: Answer = serde_json::from_slice(&answer.body).map_err(|_| malformed())?;
        return match a.reply {
            Some(r) if r.len() > MAX_REPLY => Err(malformed()),
            r => Ok(r),
        };
    }
    let refusal: Refusal = serde_json::from_slice(&answer.body).unwrap_or_default();
    let why = || {
        let said: String = refusal
            .error
            .iter()
            .flat_map(|e| e.chars().take(200))
            .collect();
        format!("the gateway answered {} {said}", answer.status)
    };
    Err(match answer.status {
        409 => RelayError::Replayed,
        429 => RelayError::Limited(
            refusal
                .retry_after
                .or(answer.retry_after)
                .unwrap_or(DEFAULT_RETRY_AFTER)
                .min(3600),
        ),
        503 => RelayError::Offline,
        504 => RelayError::NoReply,
        500.. => RelayError::Failed(why()),
        _ => RelayError::Refused(why()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_gateways() {
        assert_eq!(
            check_gateway("https://g.example/").as_deref(),
            Some("https://g.example")
        );
        for bad in [
            "http://g.example",
            "https://a@g.example",
            "https://g.example?x=1",
            "g",
        ] {
            assert_eq!(check_gateway(bad), None, "{bad}");
        }
    }

    #[test]
    fn refusals_say_when_to_come_back() {
        let answer = |status, body: &str| {
            read(HttpAnswer {
                status,
                retry_after: None,
                body: body.into(),
            })
        };
        assert!(matches!(
            answer(429, r#"{"retry_after":9}"#),
            Err(RelayError::Limited(9))
        ));
        assert!(matches!(answer(429, ""), Err(RelayError::Limited(60))));
        assert!(matches!(answer(503, ""), Err(RelayError::Offline)));
        assert!(matches!(answer(500, ""), Err(RelayError::Failed(_))));
        assert!(matches!(answer(403, ""), Err(RelayError::Refused(_))));
        assert!(matches!(answer(200, "{}"), Ok(None)));
    }
}
