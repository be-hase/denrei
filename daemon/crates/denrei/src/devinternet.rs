//! The device side of the internet path, for end-to-end tests on one machine
//! (`denrei dev-client --internet`). Only an `e2e-unsignaled-classes` build has it: both sides
//! use `denrei-rtc` on the loopback interface, which no other build can.
//!
//! As the paired dev device it gathers its candidates, prints the gateway request that
//! carries its `rtc.offer` (sealed to the host, sent with the Mac app's address from the
//! pairing answer), and reads the push that carries the answer from standard input, as the
//! APNs payload the app would receive. It then runs the channel handshake and `hello` on
//! the data channel, prints the `welcome` and exits; with `--switch` it stays, and moves the
//! channel between this path and the local one on command (channel resumption).

use std::io::BufRead;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_proto::ids::{b64, decode_id, encode_id, id_of, parse_pub, pub_bytes, unb64};
use denrei_proto::push::{
    Address, BINDING_LIFETIME, BindingBody, Purpose, PushBody, RequestBody, Signed,
};
use denrei_proto::rtc::Ice;
use denrei_proto::sealed::{self, Kind};
use denrei_proto::{AppInfo, ClientMessage, Hello, Resume, Want};
use denrei_rtc::{AttemptId, Event, EventKind, Role, Rtc};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::devdevice::{DeviceConn, Identity, Pipe};

const WAIT: Duration = Duration::from_secs(20);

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

/// The device's app address for the host, for the offer's `reply`. Its binding is made up:
/// the end-to-end gateway routes by token and doesn't check bindings.
fn reply_address(
    sign: &p256::ecdsa::SigningKey,
    host_key: &p256::ecdsa::VerifyingKey,
    token: &str,
    now: u64,
) -> anyhow::Result<Signed> {
    let body = BindingBody {
        v: 1,
        token: token.into(),
        app: "ios".into(),
        env: "sandbox".into(),
        topic: "com.example.denrei".into(),
        owner: b64(&pub_bytes(sign.verifying_key())),
        issued: now,
        expires: now + BINDING_LIFETIME,
    };
    let binding = Signed {
        body: b64(&serde_json::to_vec(&body)?),
        sig: b64(&[0u8; 64]),
    };
    // A higher generation each run.
    Ok(Address::issue(
        sign,
        binding,
        host_key,
        Purpose::Peer,
        now,
        now + 30 * 86_400,
    )?)
}

/// What an attempt needs of the paired device.
struct Keys {
    sign: p256::ecdsa::SigningKey,
    boxk: p256::SecretKey,
    host_key: p256::ecdsa::VerifyingKey,
    host_id: [u8; 16],
    host_box: Vec<u8>,
    host_push: Signed,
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
            host_push: id
                .host_push
                .clone()
                .context("no address of the Mac app; pair again while it has a push binding")?,
            device_id,
            enrollment: id.enrollment.context("no enrollment; pair again")?,
            sign,
        })
    }
}

/// Standard input, a line at a time: pushes (APNs payloads, as JSON) and commands.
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

/// Opens a data channel to the host: the offer goes out as a gateway request on standard
/// output, the answer comes in as a push on `lines`.
async fn open_attempt(
    k: &Keys,
    token: &str,
    lines: &mut mpsc::UnboundedReceiver<String>,
) -> anyhow::Result<Pipe> {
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
    let offer = json!({
        "t": "rtc.offer", "id": b64(&random16()), "expires": now + 60,
        "attempt": b64(&attempt), "ice": serde_json::from_str::<Value>(&ice)?,
        "reply": reply_address(&k.sign, &k.host_key, token, now)?,
        "enrollment": k.enrollment,
    });
    let sealed = sealed::seal(
        Kind::Command,
        &k.host_id,
        &k.device_id,
        &k.sign,
        &k.host_box,
        &serde_json::to_vec(&offer)?,
        &mut OsRng,
    )?;
    let request = RequestBody {
        address_sig: String::new(),
        id: b64(&random16()),
        kind: "sealed".into(),
        urgent: Some(true),
        from: Some(encode_id(&k.device_id)),
        expires: now + 60,
        collapse: None,
        alert: None,
        payload: Some(Value::String(b64(&sealed))),
    };
    let body = PushBody::new(&k.sign, &k.host_push, request)?;
    println!("{}", json!({"push": body}));

    // The answer, as the APNs payload the app gets. Other pushes (an acknowledgement of
    // the reply address) are passed over.
    let answer = loop {
        let line = timeout(WAIT, lines.recv())
            .await
            .context("no answer")?
            .context("standard input ended before the answer")?;
        let payload: Value = serde_json::from_str(&line).context("a push payload")?;
        let s = payload["denrei"]["s"]
            .as_str()
            .context("not a sealed push")?;
        let msg = sealed::open(
            Kind::Push,
            &k.host_id,
            &k.device_id,
            &k.host_key,
            &k.boxk.to_bytes(),
            &unb64(s)?,
        )
        .context("a push from the host doesn't check out")?;
        let msg: Value = serde_json::from_slice(&msg)?;
        if msg["t"] == "rtc.answer" && msg["attempt"] == b64(&attempt) {
            break msg;
        }
        println!("{}", json!({"skipped": msg["t"]}));
    };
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
pub async fn connect(dir: &Path, token: &str, switch: Option<SocketAddr>) -> anyhow::Result<()> {
    let mut id = Identity::load(dir)?;
    let k = Keys::load(&id)?;
    let mut lines = stdin_lines();
    let pipe = open_attempt(&k, token, &mut lines).await?;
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
    id.learn_enrollment(dir, welcome["host"]["enrollment"].as_i64())?;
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
                            open_attempt(&k, token, &mut lines).await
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
                    // A push meanwhile (an acknowledgement of the reply address).
                    other if other.starts_with('{') => {}
                    other => println!("{}", json!({"unknown": other})),
                }
            }
        }
    }
}
