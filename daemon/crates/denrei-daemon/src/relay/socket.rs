//! The relay connection (docs/spec/04-transport.md#relay): one WebSocket to the host's
//! object at the gateway, open for as long as the daemon runs.
//!
//! The daemon proves the host key on each connection, pings every 30 seconds, and
//! connects again when the connection ends or a pong doesn't come. Each relayed message is
//! handled in a task of its own; its reply goes back within the gateway's wait, or none does.

use std::sync::Arc;
use std::time::Duration;

use denrei_proto::ids::{b64, sign, unb64};
use denrei_proto::relay::host_auth_message;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::{RelayService, RelayStatus};

/// How often the daemon pings; the gateway counts a host offline after 75 s without one.
pub const PING_EVERY: Duration = Duration::from_secs(30);
/// A ping's pong must come within this, or the daemon connects again.
const PONG_WITHIN: Duration = Duration::from_secs(10);
/// Connecting, and the challenge and its answer, each take at most this long.
const STEP_WITHIN: Duration = Duration::from_secs(15);
/// A write to the gateway must finish within this, or the daemon connects again: a stalled
/// write would otherwise hold up the pings and the pong deadline.
const WRITE_WITHIN: Duration = Duration::from_secs(10);
/// After another connection of this host replaced this one, the daemon waits this long.
const REPLACED_WAIT: Duration = Duration::from_secs(300);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A reply must reach the gateway before its 10 s wait ends.
pub const HANDLE_WITHIN: Duration = Duration::from_secs(8);
/// How long the gateway waits for a reply, from when the daemon got the message: a reply
/// still queued after this goes unsent, since nobody waits for it.
const REPLY_WITHIN: Duration = Duration::from_secs(10);
/// Messages handled at once: as many as the gateway lets wait. Beyond that, one gets no
/// reply at once.
const MAX_HANDLING: usize = 16;
/// The largest message taken from the gateway.
const MAX_MESSAGE: usize = 16 * 1024;
/// The close code of a connection replaced by a newer one of the same host.
const REPLACED: u16 = 4001;

/// The URL of the relay connection at `gateway` for the host key, and the origin the host's
/// proof covers: the gateway's host, with its port when that isn't the default.
pub fn socket_url(gateway: &url::Url, host_key: &[u8]) -> Option<(url::Url, String)> {
    let mut u = gateway.clone();
    let scheme = match gateway.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return None,
    };
    u.set_scheme(scheme).ok()?;
    let path = format!("{}/v1/host", gateway.path().trim_end_matches('/'));
    u.set_path(&path);
    u.set_query(None);
    u.query_pairs_mut().append_pair("key", &b64(host_key));
    let host = gateway.host_str()?;
    let origin = match gateway.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    Some((u, origin))
}

/// How a connection ended.
enum End {
    /// A newer connection of this host took over.
    Replaced,
    Failed(String),
}

/// Keeps the relay connection open, until the task is dropped.
pub async fn run(service: RelayService, gateway: url::Url) {
    let Some((url, origin)) = socket_url(&gateway, &service.keys().public()) else {
        service.set_status(RelayStatus::Off {
            reason: "the gateway URL is not http or https".into(),
        });
        return;
    };
    let mut backoff = BACKOFF_MIN;
    loop {
        let (proved, end) = connection(&service, &url, &origin).await;
        if proved {
            backoff = BACKOFF_MIN;
        }
        match end {
            End::Replaced => {
                tracing::warn!("another connection of this Mac took over the relay; waiting");
                service.set_status(RelayStatus::Connecting {
                    reason: Some("another daemon with this Mac's keys connected".into()),
                });
                sleep(REPLACED_WAIT).await;
            }
            End::Failed(reason) => {
                tracing::info!(reason, "the relay connection ended");
                service.set_status(RelayStatus::Connecting {
                    reason: Some(reason),
                });
                sleep(jitter(backoff)).await;
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}

/// Up to a quarter more, so that hosts don't all come back at once.
fn jitter(d: Duration) -> Duration {
    let mut b = [0u8; 2];
    rand_core::Rng::fill_bytes(&mut denrei_proto::rng::OsRng, &mut b);
    d + d.mul_f64(f64::from(u16::from_be_bytes(b)) / f64::from(u16::MAX) / 4.0)
}

/// One connection, from connecting to its end. Returns whether the host's proof was taken.
async fn connection(service: &RelayService, url: &url::Url, origin: &str) -> (bool, End) {
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(MAX_MESSAGE);
    config.max_frame_size = Some(MAX_MESSAGE);
    let connect = tokio_tungstenite::connect_async_with_config(url.as_str(), Some(config), false);
    let mut ws = match timeout(STEP_WITHIN, connect).await {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(e)) => return (false, End::Failed(format!("cannot connect: {e}"))),
        Err(_) => return (false, End::Failed("connecting timed out".into())),
    };
    // The challenge, then the proof.
    let nonce = match timeout(STEP_WITHIN, next_json(&mut ws)).await {
        Ok(Some(m)) if m.get("t").and_then(Value::as_str) == Some("challenge") => m
            .get("nonce")
            .and_then(Value::as_str)
            .and_then(|n| unb64(n).ok())
            .filter(|n| n.len() == 32),
        _ => None,
    };
    let Some(nonce) = nonce else {
        return (false, End::Failed("no challenge".into()));
    };
    let Ok(signed) = host_auth_message(origin, &nonce) else {
        return (false, End::Failed("the gateway origin is too long".into()));
    };
    let proof = json!({"t": "auth", "sig": b64(&sign(&service.keys().sign, &signed))});
    if let Err(e) = write(&mut ws, proof.to_string()).await {
        return (false, End::Failed(e));
    }
    match timeout(STEP_WITHIN, ws.next()).await {
        Ok(Some(Ok(Message::Text(t))))
            if serde_json::from_str::<Value>(t.as_str())
                .ok()
                .and_then(|m| m.get("t").and_then(Value::as_str).map(|t| t == "ready"))
                == Some(true) => {}
        Ok(Some(Ok(Message::Close(frame)))) => {
            return (
                false,
                closed(frame.map(|f| u16::from(f.code)), "the proof wasn't taken"),
            );
        }
        _ => return (false, End::Failed("the proof wasn't taken".into())),
    }
    tracing::info!("connected to the relay");
    service.set_status(RelayStatus::Connected {
        since: service.now(),
    });

    let (replies_tx, mut replies) = mpsc::unbounded_channel::<(Instant, String)>();
    let handling = Arc::new(Semaphore::new(MAX_HANDLING));
    let mut ping = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    let mut pong_due: Option<Instant> = None;
    let end = loop {
        tokio::select! {
            // What the gateway sent first: a pong that arrived during a long write counts
            // before its deadline is looked at.
            biased;
            m = ws.next() => match m {
                Some(Ok(Message::Text(t))) if t.as_str() == "pong" => pong_due = None,
                Some(Ok(Message::Text(t))) => {
                    relayed(service, t.as_str(), &handling, &replies_tx);
                }
                Some(Ok(Message::Close(frame))) => {
                    break closed(frame.map(|f| u16::from(f.code)), "the gateway closed it");
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => break End::Failed(format!("the connection failed: {e}")),
                None => break End::Failed("the connection ended".into()),
            },
            _ = ping.tick() => {
                if let Err(e) = write(&mut ws, "ping".into()).await {
                    break End::Failed(e);
                }
                pong_due.get_or_insert(Instant::now() + PONG_WITHIN);
            }
            () = async { sleep_until(pong_due.unwrap_or_else(Instant::now)).await }, if pong_due.is_some() => {
                break End::Failed("no pong".into());
            }
            Some((due, reply)) = replies.recv() => {
                if Instant::now() >= due {
                    tracing::debug!("a reply came after the gateway's wait; not sent");
                    continue;
                }
                // A write still going a second after nobody waits for the reply has
                // stalled: the connection ends then, not a full WRITE_WITHIN later.
                let left = due.saturating_duration_since(Instant::now()) + Duration::from_secs(1);
                let within = WRITE_WITHIN.min(left);
                if let Err(e) = write_within(&mut ws, reply, within).await {
                    break End::Failed(e);
                }
            }
        }
    };
    (true, end)
}

/// Hands a relayed message to a task of its own; its reply, or `null`, goes back.
fn relayed(
    service: &RelayService,
    text: &str,
    handling: &Arc<Semaphore>,
    replies: &mpsc::UnboundedSender<(Instant, String)>,
) {
    let due = Instant::now() + REPLY_WITHIN;
    let Ok(m) = serde_json::from_str::<Value>(text) else {
        tracing::debug!("ignored a malformed message from the gateway");
        return;
    };
    let field = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
    if field("t").as_deref() != Some("message") {
        return;
    }
    let (Some(id), Some(purpose), Some(sender), Some(message)) = (
        field("id"),
        field("purpose"),
        field("sender"),
        field("message"),
    ) else {
        tracing::debug!("ignored a relayed message without its fields");
        return;
    };
    let reply_to =
        move |message: Option<String>| json!({"t": "reply", "id": id, "message": message});
    let Ok(permit) = handling.clone().try_acquire_owned() else {
        tracing::info!("too many relayed messages at once; one got no reply");
        let _ = replies.send((due, reply_to(None).to_string()));
        return;
    };
    let service = service.clone();
    let replies = replies.clone();
    tokio::spawn(async move {
        // The task goes on past the wait: a command runs to its end, an attempt gathers, and
        // what they make is kept for a repeat or the device's next channel.
        let work = tokio::spawn(async move {
            let reply = service.handle(&purpose, &sender, &message).await;
            drop(permit);
            reply
        });
        let reply = timeout(HANDLE_WITHIN, work)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        let _ = replies.send((due, reply_to(reply).to_string()));
    });
}

/// Sends a text message, within `WRITE_WITHIN`; the error says why the connection ends.
async fn write<S>(ws: &mut S, text: String) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
{
    write_within(ws, text, WRITE_WITHIN).await
}

/// Sends a text message, within `within`; the error says why the connection ends.
async fn write_within<S>(ws: &mut S, text: String, within: Duration) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
{
    match timeout(within, ws.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("the connection ended".into()),
        Err(_) => Err("a write to the gateway stalled".into()),
    }
}

/// The next text message as a JSON object; `None` when the connection ends or sends
/// something else first.
async fn next_json<S>(ws: &mut S) -> Option<Value>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match ws.next().await? {
            Ok(Message::Text(t)) => return serde_json::from_str(t.as_str()).ok(),
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            _ => return None,
        }
    }
}

/// How a connection the gateway closed with `code` ended.
fn closed(code: Option<u16>, why: &str) -> End {
    match code {
        Some(REPLACED) => End::Replaced,
        Some(code) => End::Failed(format!("{why} ({code})")),
        None => End::Failed(why.to_owned()),
    }
}
