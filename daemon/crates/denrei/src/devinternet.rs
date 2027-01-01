//! The device side of the internet path, for end-to-end tests on one machine
//! (`denrei dev-client --internet`). Only an `e2e-unsignaled-classes` build has it: both sides
//! use `denrei-rtc` on the loopback interface, which no other build can.
//!
//! As the paired dev device it gathers its candidates and sends its `rtc.offer`, sealed to
//! the host, through the gateway's relay with the grant it was given (`POST /v1/relay`): the
//! gateway's answer carries the host's reply, the `rtc.answer`. A reply without one (the
//! answer wasn't gathered in time) has it send the offer again. It then runs the channel
//! handshake and `hello` on the data channel, prints the `welcome` and exits; with
//! `--switch` it stays, and moves the channel between this path and the local one on
//! command (channel resumption).

use std::io::BufRead;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_proto::ids::{b64, decode_id, id_of, parse_pub, unb64};
use denrei_proto::relay::{RelayBody, relay_message};
use denrei_proto::rng::OsRng;
use denrei_proto::rtc::Ice;
use denrei_proto::sealed::{self, Kind};
use denrei_proto::signed::Signed;
use denrei_proto::{AppInfo, ClientMessage, Hello, Resume, Want};
use denrei_rtc::{AttemptId, Event, EventKind, Role, Rtc};
use rand_core::Rng;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::devdevice::{DeviceConn, Identity, Pipe};

const WAIT: Duration = Duration::from_secs(20);
/// Offers sent for one attempt before it gives up.
const TRIES: usize = 4;

struct Side {
    rtc: Rtc,
    rx: mpsc::UnboundedReceiver<Event>,
    id: AttemptId,
}

impl Side {
    async fn next(&mut self) -> anyhow::Result<EventKind> {
        loop {
            let ev = timeout(WAIT, self.rx.recv())
                .await
                .context("denrei-rtc went quiet")?
                .context("denrei-rtc stopped")?;
            if ev.attempt != self.id {
                continue;
            }
            if let EventKind::Closed { reason, detail } = &ev.kind {
                bail!("the attempt closed: {} ({detail})", reason.as_str());
            }
            return Ok(ev.kind);
        }
    }
}

fn random16() -> [u8; 16] {
    let mut a = [0u8; 16];
    OsRng.fill_bytes(&mut a);
    a
}

/// What an attempt needs of the paired device.
struct Keys {
    sign: p256::ecdsa::SigningKey,
    boxk: p256::SecretKey,
    host_key: p256::ecdsa::VerifyingKey,
    host_id: [u8; 16],
    host_box: Vec<u8>,
    grant: Signed,
    device_id: [u8; 16],
    enrollment: i64,
}

impl Keys {
    fn load(id: &Identity) -> anyhow::Result<Self> {
        let sign = id.sign_key()?;
        let device_id = id_of(sign.verifying_key());
        Ok(Self {
            boxk: id.box_secret()?,
            host_key: parse_pub(&unb64(&id.host_key)?)?,
            host_id: decode_id(&id.host_id)?,
            host_box: unb64(
                id.host_box
                    .as_deref()
                    .context("no host box key; pair again")?,
            )?,
            grant: id
                .host_grant
                .clone()
                .context("no relay grant; pair again while the daemon has a gateway")?,
            device_id,
            enrollment: id.enrollment.context("no enrollment; pair again")?,
            sign,
        })
    }
}

/// Standard input, a line at a time: commands.
fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// `POST` of a JSON body to a gateway on this machine (`http://127.0.0.1:port`): the status
/// and the JSON answer.
async fn post(gateway: &url::Url, path: &str, body: &Value) -> anyhow::Result<(u16, Value)> {
    anyhow::ensure!(gateway.scheme() == "http", "the dev gateway must be http");
    let host = gateway.host_str().context("no host")?;
    let port = gateway.port().unwrap_or(80);
    let mut conn = tokio::net::TcpStream::connect((host, port)).await?;
    let body = body.to_string();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    conn.write_all(request.as_bytes()).await?;
    let mut raw = Vec::new();
    timeout(WAIT, conn.read_to_end(&mut raw))
        .await
        .context("the gateway didn't answer")??;
    let text = String::from_utf8(raw)?;
    let (head, rest) = text.split_once("\r\n\r\n").context("no HTTP answer")?;
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .context("no status")?;
    // A chunked body: the chunks joined.
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut out = String::new();
        let mut rest = rest;
        while let Some((size, more)) = rest.split_once("\r\n") {
            let n = usize::from_str_radix(size.trim(), 16)?;
            if n == 0 {
                break;
            }
            out.push_str(more.get(..n).context("a short chunk")?);
            rest = more.get(n + 2..).unwrap_or_default();
        }
        out
    } else {
        rest.to_owned()
    };
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

/// Sends `msg`, sealed to the host, through the relay: the host's reply, opened, if it sent
/// one.
async fn relay(k: &Keys, gateway: &url::Url, msg: &Value) -> anyhow::Result<Option<Value>> {
    let sealed = sealed::seal(
        Kind::Command,
        &k.host_id,
        &k.device_id,
        &k.sign,
        &k.host_box,
        &serde_json::to_vec(msg)?,
        &mut OsRng,
    )?;
    let body = RelayBody::new(
        &k.sign,
        k.grant.clone(),
        random16(),
        denrei_daemon::util::now_secs(),
        relay_message(&k.device_id, &sealed),
    )?;
    let (status, answer) = post(gateway, "/v1/relay", &serde_json::to_value(&body)?).await?;
    println!("{}", json!({"relayed": msg["t"], "status": status}));
    anyhow::ensure!(status == 200, "the gateway answered {status}: {answer}");
    let Some(reply) = answer.get("reply").and_then(Value::as_str) else {
        return Ok(None);
    };
    let plain = sealed::open(
        Kind::Push,
        &k.host_id,
        &k.device_id,
        &k.host_key,
        &k.boxk.to_bytes(),
        &unb64(reply)?,
    )
    .context("a reply from the host doesn't check out")?;
    Ok(Some(serde_json::from_slice(&plain)?))
}

/// Opens a data channel to the host: the offer goes through the relay, and the answer
/// comes back as its reply.
async fn open_attempt(k: &Keys, gateway: &url::Url) -> anyhow::Result<Pipe> {
    let (tx, rx) = mpsc::unbounded_channel();
    let rtc = Rtc::with_sink(
        denrei_rtc::Config {
            stun: Vec::new(),
            interfaces: Some(vec!["lo0".into(), "lo".into()]),
            port_mapping: false,
            e2e_allow_unsignaled_classes: true,
        },
        move |e| {
            let _ = tx.send(e);
        },
    )?;
    let a = rtc.begin(Role::Device, Duration::from_secs(60))?;
    let mut side = Side { rtc, rx, id: a };
    let EventKind::Gathered(ice) = side.next().await? else {
        bail!("expected the candidates first")
    };
    let now = denrei_daemon::util::now_secs();
    let attempt = random16();
    let ice: Value = serde_json::from_str(&ice)?;
    let mut answer = None;
    for _ in 0..TRIES {
        // The same attempt each time, with a new id.
        let offer = json!({
            "t": "rtc.offer", "id": b64(&random16()), "expires": now + 60,
            "attempt": b64(&attempt), "ice": ice, "enrollment": k.enrollment,
        });
        match relay(k, gateway, &offer).await? {
            Some(m) if m["t"] == "rtc.answer" && m["attempt"] == b64(&attempt) => {
                answer = Some(m);
                break;
            }
            Some(m) => bail!("the host answered {m}"),
            None => println!("{}", json!({"no_answer_yet": true})),
        }
    }
    let answer = answer.context("no answer")?;
    let host_ice = Ice::from_value(&answer["ice"])?;
    side.rtc
        .apply_remote(a, &host_ice, Duration::from_secs(10))?;
    let path = loop {
        if let EventKind::Open(p) = side.next().await? {
            break p;
        }
    };
    println!("{}", json!({"open": path}));
    Ok(pipe(side))
}

/// The open attempt as a transport for the channel. Dropping it closes the attempt.
fn pipe(side: Side) -> Pipe {
    let Side { rtc, mut rx, id } = side;
    let rtc = std::sync::Arc::new(rtc);
    let (in_tx, frames) = mpsc::channel(64);
    let (tx, mut out) = mpsc::channel::<Vec<u8>>(64);
    let reading = rtc.clone();
    let reader = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if ev.attempt != id {
                continue;
            }
            let item = match ev.kind {
                EventKind::Frame(f) => {
                    let _ = reading.consumed(id, 1);
                    Ok(f)
                }
                EventKind::Closed { reason, detail } => Err(anyhow::anyhow!(
                    "the attempt closed: {} ({detail})",
                    reason.as_str()
                )),
                _ => continue,
            };
            let end = item.is_err();
            if in_tx.send(item).await.is_err() || end {
                return;
            }
        }
    });
    let writer = tokio::spawn(async move {
        while let Some(payload) = out.recv().await {
            loop {
                match rtc.send(id, payload.clone()) {
                    Ok(()) => break,
                    Err(denrei_rtc::Error::Busy) => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Err(_) => return,
                }
            }
        }
    });
    Pipe::new(
        "internet",
        frames,
        tx,
        vec![reader.abort_handle(), writer.abort_handle()],
    )
}

/// Connects over the internet path and says `hello`. Without `switch` it prints the
/// `welcome` and exits. With it, it goes on, printing each message as JSON, and takes
/// commands from standard input: `/drop` (close the transport without a word),
/// `/resume local` and `/resume internet` (resume the channel on a new transport, without a
/// handshake; local at `switch`'s address), `/quit`.
pub async fn connect(dir: &Path, gateway: &str, switch: Option<SocketAddr>) -> anyhow::Result<()> {
    let gateway = url::Url::parse(gateway).context("the gateway URL")?;
    let mut id = Identity::load(dir)?;
    let k = Keys::load(&id)?;
    let mut lines = stdin_lines();
    let pipe = open_attempt(&k, &gateway).await?;
    let mut conn = DeviceConn::handshake(pipe, &unb64(&id.host_key)?, &k.sign).await?;
    let hello = ClientMessage::Hello(Hello {
        app: AppInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            build: None,
        },
        clock: denrei_daemon::util::now_ms(),
        resume: Resume::default(),
        want: Want::default(),
        rev: Some(denrei_proto::REVISION),
        min_rev: Some(denrei_proto::MIN_REVISION),
    });
    conn.send(&hello).await?;
    let welcome: Value = serde_json::from_str(
        &timeout(WAIT, conn.next())
            .await
            .context("no welcome")??
            .context("the daemon closed the channel")?,
    )?;
    if welcome["t"] != "welcome" {
        bail!("expected welcome, got {welcome}");
    }
    let grant = serde_json::from_value::<Signed>(welcome["host"]["grant"].clone()).ok();
    id.learn_welcome(dir, welcome["host"]["enrollment"].as_i64(), grant.as_ref())?;
    println!("{}", json!({"welcome": welcome}));
    let Some(addr) = switch else {
        return Ok(());
    };
    loop {
        tokio::select! {
            m = conn.next() => {
                let Some(m) = m? else {
                    println!("{}", json!({"closed": true}));
                    continue;
                };
                println!("{m}");
            }
            line = lines.recv() => {
                let Some(line) = line else { return Ok(()) };
                match line.trim() {
                    "/quit" => return Ok(()),
                    "/drop" => {
                        conn.drop_transport();
                        println!("{}", json!({"dropped": true}));
                    }
                    "/resume local" | "/resume internet" => {
                        let pipe = if line.trim().ends_with("local") {
                            Pipe::tcp(addr).await
                        } else {
                            open_attempt(&k, &gateway).await
                        };
                        let resumed = match pipe {
                            Ok(pipe) => {
                                let kind = pipe.kind;
                                conn.resume(pipe).await.map(|next| (kind, next))
                            }
                            Err(e) => Err(e),
                        };
                        match resumed {
                            Ok((kind, next)) => {
                                println!("{}", json!({"resumed": kind, "next_h": next}));
                            }
                            Err(e) => println!("{}", json!({"resume_failed": format!("{e:#}")})),
                        }
                    }
                    other => println!("{}", json!({"unknown": other})),
                }
            }
        }
    }
}
