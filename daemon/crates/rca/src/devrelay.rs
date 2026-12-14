//! The device side of the relay transport, for `rca dev-client --pair` and `--relay`: what
//! the iOS app does, in a terminal.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use rand_core::OsRng;
use rca_daemon::pairing::{PairRequest, PairResponse, parse_link};
use rca_daemon::relay::connect_url;
use rca_proto::frame::{Control, Frame, KIND_CONTROL, KIND_DATA};
use rca_proto::handshake::{Channel, DeviceAuth, DeviceHandshake, Ephemeral, Mode, pairing_proof};
use rca_proto::ids::{
    b64, decode_id, encode_id, id_of, parse_pub, pub_bytes, relay_auth_message, sha256, sign, unb64,
};
use rca_proto::{ClientMessage, fingerprint, sealed::box_public};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const IDENTITY_FILE: &str = "dev-device.json";

/// A paired development device. The secrets are kept in a file readable only by the user.
#[derive(Serialize, Deserialize)]
pub struct Identity {
    pub relay: String,
    pub host_id: String,
    pub host_key: String,
    pub host_name: String,
    pub name: String,
    sign_secret: String,
    box_secret: String,
}

impl Identity {
    fn sign_key(&self) -> anyhow::Result<SigningKey> {
        Ok(SigningKey::from(SecretKey::from_slice(&unb64(
            &self.sign_secret,
        )?)?))
    }

    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(IDENTITY_FILE);
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "no paired dev device ({}); pair first with rca dev-client --pair <link>",
                path.display()
            )
        })?;
        Ok(serde_json::from_str(&text)?)
    }

    fn save(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(IDENTITY_FILE);
        let tmp = dir.join(format!("{IDENTITY_FILE}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// An open channel to the daemon over the relay.
pub struct RelayConn {
    ws: Ws,
    channel: Channel,
    /// Records received since the last record sent (which carries the ack).
    unacked: u64,
    unacked_bytes: usize,
    ack_due: Option<tokio::time::Instant>,
    /// A sealed ack-only record not yet written: always written before anything newer.
    pending_ack: Option<Vec<u8>>,
}

async fn recv_frame(ws: &mut Ws) -> anyhow::Result<Option<Frame>> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(b))) => return Ok(Some(Frame::decode(&b)?)),
            Some(Ok(Message::Close(c))) => {
                let why = c
                    .map(|c| format!("{} {}", u16::from(c.code), c.reason))
                    .unwrap_or_default();
                bail!("the relay closed the connection {why}")
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
            None => return Ok(None),
        }
    }
}

/// The next control message, failing on relay errors.
async fn expect_control(ws: &mut Ws, what: &str) -> anyhow::Result<Control> {
    loop {
        let f = timeout(Duration::from_secs(15), recv_frame(ws))
            .await
            .with_context(|| format!("waiting for {what}"))??
            .with_context(|| format!("the relay closed the connection before {what}"))?;
        if f.kind != KIND_CONTROL {
            continue;
        }
        match f.control_msg()? {
            Control::Error { code, message, .. } => {
                bail!("relay: {code} {}", message.unwrap_or_default())
            }
            c => return Ok(c),
        }
    }
}

/// The next data payload (a handshake message), skipping control messages.
async fn expect_data(ws: &mut Ws) -> anyhow::Result<Vec<u8>> {
    loop {
        let f = timeout(Duration::from_secs(30), recv_frame(ws))
            .await
            .context("the daemon did not answer")??
            .context("the relay closed the connection")?;
        match f.kind {
            KIND_DATA => return Ok(f.payload),
            _ => {
                if let Control::Error { code, message, .. } = f.control_msg()? {
                    bail!("relay: {code} {}", message.unwrap_or_default());
                }
            }
        }
    }
}

async fn send_data(ws: &mut Ws, payload: Vec<u8>) -> anyhow::Result<()> {
    ws.send(Message::Binary(
        Frame::data([0; 16], payload).encode().into(),
    ))
    .await?;
    Ok(())
}

async fn handshake(
    ws: &mut Ws,
    mode: Mode,
    host_key: &[u8],
    device_id: [u8; 16],
    auth: DeviceAuth<'_>,
) -> anyhow::Result<Channel> {
    let host_key = parse_pub(host_key)?;
    let (hs, m1) = DeviceHandshake::start(mode, host_key, device_id, Ephemeral::random(&mut OsRng));
    send_data(ws, m1).await?;
    let m2 = expect_data(ws).await?;
    let (m3, channel) = hs.finish(&m2, auth)?;
    send_data(ws, m3).await?;
    Ok(channel)
}

impl RelayConn {
    /// Writes a pending ack-only record. Written again if interrupted: the daemon drops the
    /// duplicate, while a lost record would leave a gap.
    async fn flush_ack(&mut self) -> anyhow::Result<()> {
        if let Some(r) = self.pending_ack.clone() {
            send_data(&mut self.ws, r).await?;
            self.pending_ack = None;
        }
        Ok(())
    }

    fn seal_ack(&mut self) -> anyhow::Result<()> {
        if self.pending_ack.is_none() {
            self.pending_ack = Some(self.channel.seal(b"")?);
        }
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        Ok(())
    }

    pub async fn send(&mut self, msg: &ClientMessage) -> anyhow::Result<()> {
        self.flush_ack().await?;
        let record = self.channel.seal(&serde_json::to_vec(msg)?)?;
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        send_data(&mut self.ws, record).await
    }

    /// The next application message. Relay notices are printed. Cancel-safe.
    pub async fn next(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            self.flush_ack().await?;
            let due = self.ack_due;
            let f = tokio::select! {
                f = recv_frame(&mut self.ws) => f?,
                () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                    self.seal_ack()?;
                    continue;
                }
            };
            let Some(f) = f else {
                return Ok(None);
            };
            match f.kind {
                KIND_DATA => match self.channel.open(&f.payload)? {
                    Some(pt) if !pt.is_empty() => {
                        self.unacked += 1;
                        self.unacked_bytes += f.payload.len();
                        if self.unacked >= 32 || self.unacked_bytes >= 1024 * 1024 {
                            self.seal_ack()?;
                        } else if self.ack_due.is_none() {
                            self.ack_due =
                                Some(tokio::time::Instant::now() + Duration::from_secs(1));
                        }
                        return Ok(Some(String::from_utf8(pt)?));
                    }
                    _ => {}
                },
                _ => match f.control_msg()? {
                    Control::Host { online: false } => {
                        println!("(the daemon disconnected from the relay)");
                        return Ok(None);
                    }
                    Control::Error { code, message, .. } => {
                        println!("(relay: {code} {})", message.unwrap_or_default())
                    }
                    _ => {}
                },
            }
        }
    }
}

/// Connects to the daemon as the paired dev device.
pub async fn connect(dir: &Path) -> anyhow::Result<(RelayConn, Identity)> {
    let id = Identity::load(dir)?;
    let key = id.sign_key()?;
    let device_id = id_of(key.verifying_key());
    let host_id = decode_id(&id.host_id)?;
    let url = connect_url(
        &id.relay,
        &format!(
            "/v1/hosts/{}/devices/{}/connect",
            id.host_id,
            encode_id(&device_id)
        ),
    )?;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .context("cannot connect to the relay")?;
    let Control::Challenge { c } = expect_control(&mut ws, "the challenge").await? else {
        bail!("expected a challenge from the relay")
    };
    let sig = sign(&key, &relay_auth_message(&host_id, &device_id, &unb64(&c)?));
    ws.send(Message::Binary(
        Frame::control(
            [0; 16],
            &Control::Auth {
                key: None,
                sig: b64(&sig),
            },
        )
        .encode()
        .into(),
    ))
    .await?;
    let Control::Ready { .. } = expect_control(&mut ws, "ready").await? else {
        bail!("expected ready")
    };
    match expect_control(&mut ws, "the host state").await? {
        Control::Host { online: true } => {}
        Control::Host { online: false } => bail!("the daemon is not connected to the relay"),
        other => bail!("unexpected {other:?}"),
    }
    let channel = handshake(
        &mut ws,
        Mode::Device,
        &unb64(&id.host_key)?,
        device_id,
        DeviceAuth::Key(&key),
    )
    .await?;
    Ok((
        RelayConn {
            ws,
            channel,
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            pending_ack: None,
        },
        id,
    ))
}

/// Pairs a new dev device from a pairing link.
pub async fn pair(dir: &Path, link: &str, name: &str) -> anyhow::Result<()> {
    let l = parse_link(link)?;
    let sign_key = SigningKey::random(&mut OsRng);
    let box_key = SecretKey::random(&mut OsRng);
    let device_id = id_of(sign_key.verifying_key());
    let url = connect_url(&l.relay, &format!("/v1/hosts/{}/pair", l.host_id))?;
    let (mut ws, _) = tokio_tungstenite::connect_async(&url)
        .await
        .context("cannot connect to the relay")?;
    let hash = sha256(&[&l.ticket]);
    ws.send(Message::Binary(
        Frame::control([0; 16], &Control::PairAuth { hash: b64(&hash) })
            .encode()
            .into(),
    ))
    .await?;
    let Control::Ready { .. } = expect_control(&mut ws, "ready").await? else {
        bail!("expected ready")
    };
    let Control::Host { online: true } = expect_control(&mut ws, "the host state").await? else {
        bail!("the daemon is not connected to the relay")
    };
    let mut channel = handshake(
        &mut ws,
        Mode::Pairing,
        &l.host_key,
        device_id,
        DeviceAuth::Ticket(&l.ticket),
    )
    .await?;
    let words = fingerprint::words(&channel.th3);
    println!(
        "Compare these words with the ones shown by rca pair:\n\n    {}\n",
        words.join(" ")
    );
    let req = PairRequest {
        t: "pair".into(),
        name: name.into(),
        model: "rca dev-client".into(),
        sign_key: b64(&pub_bytes(sign_key.verifying_key())),
        box_key: b64(&box_public(&box_key)),
        proof: b64(&pairing_proof(&sign_key, &channel.th3)),
    };
    let record = channel.seal(&serde_json::to_vec(&req)?)?;
    send_data(&mut ws, record).await?;
    println!("Waiting for confirmation at the Mac…");
    let resp: PairResponse = loop {
        let f = recv_frame(&mut ws)
            .await?
            .context("the relay closed the connection")?;
        if f.kind == KIND_DATA
            && let Some(pt) = channel.open(&f.payload)?
            && !pt.is_empty()
        {
            break serde_json::from_slice(&pt)?;
        }
    };
    let Some(host) = resp.host.filter(|_| resp.ok) else {
        bail!("pairing failed: {}", resp.message.unwrap_or_default())
    };
    anyhow::ensure!(
        host.id == l.host_id,
        "the daemon answered with another host id"
    );
    parse_pub(&unb64(&host.box_key)?)?;
    Identity {
        relay: l.relay,
        host_id: l.host_id,
        host_key: b64(&l.host_key),
        host_name: host.name.clone(),
        name: name.into(),
        sign_secret: b64(&sign_key.to_bytes()),
        box_secret: b64(&box_key.to_bytes()),
    }
    .save(dir)?;
    println!("Paired with {} as {name}.", host.name);
    Ok(())
}
