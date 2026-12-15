//! The device side of the local path, for `rca dev-client --pair` and `--device`: what the
//! iOS app does, in a terminal.

use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use rand_core::OsRng;
use rca_daemon::pairing::{PairRequest, PairResponse, parse_link};
use rca_proto::handshake::{Channel, DeviceAuth, DeviceHandshake, Ephemeral, Mode, pairing_proof};
use rca_proto::ids::{b64, id_of, parse_pub, pub_bytes, unb64};
use rca_proto::local::{encode_frame, frame_len};
use rca_proto::{ClientMessage, fingerprint, sealed::box_public};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};

/// Send an empty record after this long without sending; give up after this long without
/// hearing anything (docs/spec/04-transport.md#limits).
const KEEPALIVE: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(45);
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);

const IDENTITY_FILE: &str = "dev-device.json";

/// A paired development device. The secrets are kept in a file readable only by the user.
#[derive(Serialize, Deserialize)]
pub struct Identity {
    pub host_id: String,
    pub host_key: String,
    pub host_name: String,
    pub name: String,
    sign_secret: String,
    box_secret: String,
    /// The host's box key, for sealed messages to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_box: Option<String>,
    /// The Mac app's push address for this device, from the pairing answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_push: Option<rca_proto::push::Signed>,
}

impl Identity {
    pub(crate) fn sign_key(&self) -> anyhow::Result<SigningKey> {
        Ok(SigningKey::from(SecretKey::from_slice(&unb64(
            &self.sign_secret,
        )?)?))
    }

    pub(crate) fn box_secret(&self) -> anyhow::Result<SecretKey> {
        Ok(SecretKey::from_slice(&unb64(&self.box_secret)?)?)
    }

    /// The device's public signing key, as a binding names its owner.
    pub(crate) fn owner(&self) -> anyhow::Result<String> {
        Ok(b64(&pub_bytes(self.sign_key()?.verifying_key())))
    }

    /// Signs an address for the host over `binding` (a binding the gateway issued to this
    /// device's key), as the app does for its push tokens.
    pub(crate) fn address(
        &self,
        binding: rca_proto::push::Signed,
        generation: u64,
    ) -> anyhow::Result<rca_proto::push::Signed> {
        let host_key = parse_pub(&unb64(&self.host_key)?)?;
        let now = rca_daemon::util::now_secs();
        Ok(rca_proto::push::Address::issue(
            &self.sign_key()?,
            binding,
            &host_key,
            rca_proto::push::Purpose::Peer,
            generation,
            now + 400 * 86_400,
        )?)
    }

    /// Opens something the host sealed to this device (a push, or a Live Activity's
    /// reference).
    pub(crate) fn open_sealed(&self, sealed: &str) -> anyhow::Result<Vec<u8>> {
        let host_key = parse_pub(&unb64(&self.host_key)?)?;
        let host_id = rca_proto::ids::decode_id(&self.host_id)?;
        let sign = self.sign_key()?;
        Ok(rca_proto::sealed::open(
            rca_proto::sealed::Kind::Push,
            &host_id,
            &id_of(sign.verifying_key()),
            &host_key,
            &self.box_secret()?.to_bytes(),
            &unb64(sealed)?,
        )?)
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

/// An open channel to the daemon over the local path.
pub struct DeviceConn {
    rd: FrameReader,
    wr: Writer,
    channel: Channel,
    /// Records received since the last record sent (which carries the ack).
    unacked: u64,
    unacked_bytes: usize,
    ack_due: Option<Instant>,
    last_sent: Instant,
}

/// Reads frames; cancel-safe, since a partly read frame stays in the buffer.
struct FrameReader {
    rd: OwnedReadHalf,
    buf: Vec<u8>,
    last_heard: Instant,
}

impl FrameReader {
    /// The next frame, or `None` at the end of the stream.
    async fn next(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        loop {
            if self.buf.len() >= 4 {
                let len = frame_len(self.buf[..4].try_into().expect("4 bytes"))?;
                if self.buf.len() >= 4 + len {
                    let frame = self.buf[4..4 + len].to_vec();
                    self.buf.drain(..4 + len);
                    return Ok(Some(frame));
                }
            }
            let mut chunk = [0u8; 16 * 1024];
            let n = tokio::time::timeout_at(self.last_heard + SILENCE, self.rd.read(&mut chunk))
                .await
                .context("the daemon went silent")??;
            if n == 0 {
                return Ok(None);
            }
            self.last_heard = Instant::now();
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn expect(&mut self) -> anyhow::Result<Vec<u8>> {
        timeout(Duration::from_secs(30), self.next())
            .await
            .context("the daemon did not answer")??
            .context("the daemon closed the connection")
    }
}

/// Writes frames in order on its own task, so a frame handed over is never cut short by a
/// cancelled caller. A write that fails or stalls closes the connection.
struct Writer(mpsc::Sender<Vec<u8>>);

impl Writer {
    fn spawn(mut wr: OwnedWriteHalf) -> Self {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                match timeout(WRITE_TIMEOUT, wr.write_all(&frame)).await {
                    Ok(Ok(())) => {}
                    _ => break,
                }
            }
            let _ = wr.shutdown().await;
        });
        Self(tx)
    }

    /// Room for one frame. Cancel-safe: take it before sealing a record, so a record is
    /// never sealed without being sent.
    async fn reserve(&self) -> anyhow::Result<mpsc::Permit<'_, Vec<u8>>> {
        self.0
            .reserve()
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))
    }
}

async fn send_frame(wr: &Writer, payload: &[u8]) -> anyhow::Result<()> {
    let frame = encode_frame(payload)?;
    wr.reserve().await?.send(frame);
    Ok(())
}

async fn open(addr: SocketAddr) -> anyhow::Result<(FrameReader, Writer)> {
    let stream = timeout(Duration::from_secs(10), TcpStream::connect(addr))
        .await
        .context("connecting timed out")?
        .with_context(|| format!("cannot connect to the daemon at {addr}"))?;
    stream.set_nodelay(true)?;
    let (rd, wr) = stream.into_split();
    Ok((
        FrameReader {
            rd,
            buf: Vec::new(),
            last_heard: Instant::now(),
        },
        Writer::spawn(wr),
    ))
}

async fn handshake(
    rd: &mut FrameReader,
    wr: &Writer,
    mode: Mode,
    host_key: &[u8],
    device_id: [u8; 16],
    auth: DeviceAuth<'_>,
) -> anyhow::Result<Channel> {
    let host_key = parse_pub(host_key)?;
    let (hs, m1) = DeviceHandshake::start(mode, host_key, device_id, Ephemeral::random(&mut OsRng));
    send_frame(wr, &m1).await?;
    let m2 = rd.expect().await?;
    let (m3, channel) = hs.finish(&m2, auth)?;
    send_frame(wr, &m3).await?;
    Ok(channel)
}

impl DeviceConn {
    async fn send_record(&mut self, plaintext: &[u8]) -> anyhow::Result<()> {
        let permit = self.wr.reserve().await?;
        let record = self.channel.seal(plaintext)?;
        permit.send(encode_frame(&record)?);
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        self.last_sent = Instant::now();
        Ok(())
    }

    pub async fn send(&mut self, msg: &ClientMessage) -> anyhow::Result<()> {
        self.send_record(&serde_json::to_vec(msg)?).await
    }

    /// The next application message. Cancel-safe while waiting; a due acknowledgement or
    /// keepalive is written in full before reading on.
    pub async fn next(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            let due = self.ack_due.unwrap_or(self.last_sent + KEEPALIVE);
            let frame = tokio::select! {
                f = self.rd.next() => f?,
                () = tokio::time::sleep_until(due) => {
                    self.send_record(b"").await?;
                    continue;
                }
            };
            let Some(frame) = frame else {
                return Ok(None);
            };
            if let Some(pt) = self.channel.open(&frame)?
                && !pt.is_empty()
            {
                self.unacked += 1;
                self.unacked_bytes += frame.len();
                if self.unacked >= 32 || self.unacked_bytes >= 1024 * 1024 {
                    self.ack_due = Some(Instant::now());
                } else if self.ack_due.is_none() {
                    self.ack_due = Some(Instant::now() + Duration::from_secs(1));
                }
                return Ok(Some(String::from_utf8(pt)?));
            }
        }
    }
}

/// Connects to the daemon at `addr` as the paired dev device.
pub async fn connect(dir: &Path, addr: SocketAddr) -> anyhow::Result<(DeviceConn, Identity)> {
    let id = Identity::load(dir)?;
    let key = id.sign_key()?;
    let device_id = id_of(key.verifying_key());
    let (mut rd, wr) = open(addr).await?;
    let channel = handshake(
        &mut rd,
        &wr,
        Mode::Device,
        &unb64(&id.host_key)?,
        device_id,
        DeviceAuth::Key(&key),
    )
    .await?;
    Ok((
        DeviceConn {
            rd,
            wr,
            channel,
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            last_sent: Instant::now(),
        },
        id,
    ))
}

/// Pairs a new dev device from a pairing link, with the daemon at `addr`.
pub async fn pair(dir: &Path, addr: SocketAddr, link: &str, name: &str) -> anyhow::Result<()> {
    let l = parse_link(link)?;
    let sign_key = SigningKey::random(&mut OsRng);
    let box_key = SecretKey::random(&mut OsRng);
    let device_id = id_of(sign_key.verifying_key());
    let (mut rd, wr) = open(addr).await?;
    let mut channel = handshake(
        &mut rd,
        &wr,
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
        push: Default::default(),
    };
    send_frame(&wr, &channel.seal(&serde_json::to_vec(&req)?)?).await?;
    println!("Waiting for confirmation at the Mac…");
    let mut last_sent = Instant::now();
    let resp: PairResponse = loop {
        let frame = tokio::select! {
            f = rd.next() => f?.context("the daemon closed the connection")?,
            () = tokio::time::sleep_until(last_sent + KEEPALIVE) => {
                send_frame(&wr, &channel.seal(b"")?).await?;
                last_sent = Instant::now();
                continue;
            }
        };
        if let Some(pt) = channel.open(&frame)?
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
    anyhow::ensure!(
        unb64(&host.box_key)? == l.box_key,
        "the daemon answered with another box key"
    );
    Identity {
        host_id: l.host_id,
        host_key: b64(&l.host_key),
        host_name: host.name.clone(),
        name: name.into(),
        sign_secret: b64(&sign_key.to_bytes()),
        box_secret: b64(&box_key.to_bytes()),
        host_box: Some(b64(&l.box_key)),
        host_push: host.push.clone(),
    }
    .save(dir)?;
    println!("Paired with {} as {name}.", host.name);
    Ok(())
}
