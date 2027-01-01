//! The device side of the local path, for `denrei dev-client --pair` and `--device`: what the
//! iOS app does, in a terminal.

use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use denrei_daemon::pairing::{PairConfirm, PairRequest, PairResponse, parse_link};
use denrei_proto::handshake::{
    Channel, DeviceAuth, DeviceHandshake, DeviceResume, Ephemeral, Mode, pairing_proof,
};
use denrei_proto::ids::{b64, id_of, parse_pub, pub_bytes, unb64};
use denrei_proto::local::{encode_frame, take_frame};
use denrei_proto::notify::{
    ADDRESS_LIFETIME, AddressBody, CTX_ADDRESS, Content, Environment, Service, open_content,
    seal_token,
};
use denrei_proto::rng::OsRng;
use denrei_proto::signed::Signed;
use denrei_proto::{ClientMessage, CommandOp, ProtoError, fingerprint, sealed::box_public};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::Generate;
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
    /// The device's grant for the relay, from the pairing answer or a `welcome`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_grant: Option<denrei_proto::signed::Signed>,
    /// This enrollment of the device, from the pairing answer or a `welcome`: its sealed
    /// messages name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment: Option<i64>,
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

    /// Opens something the host sealed to this device, such as a relay reply.
    pub(crate) fn open_sealed(&self, sealed: &str) -> anyhow::Result<Vec<u8>> {
        let host_key = parse_pub(&unb64(&self.host_key)?)?;
        let host_id = denrei_proto::ids::decode_id(&self.host_id)?;
        let sign = self.sign_key()?;
        Ok(denrei_proto::sealed::open(
            denrei_proto::sealed::Kind::Push,
            &host_id,
            &id_of(sign.verifying_key()),
            &host_key,
            &self.box_secret()?.to_bytes(),
            &unb64(sealed)?,
        )?)
    }

    /// `notify.set` for the kinds `on`, with an address whose made-up token is sealed to the
    /// gateway's key. The app has a key only for notifications; this device uses its box key.
    pub(crate) fn notify_set(&self, gateway: &str, on: &[&str]) -> anyhow::Result<CommandOp> {
        let sign = self.sign_key()?;
        let key = b64(&box_public(&self.box_secret()?));
        let address = AddressBody {
            v: 1,
            device: b64(&pub_bytes(sign.verifying_key())),
            host: self.host_key.clone(),
            enrollment: self.enrollment.context("the Mac gave no enrollment")?,
            service: Service::Apns,
            app: "app.example".into(),
            env: Some(Environment::Development),
            token: seal_token(&unb64(gateway)?, sign.verifying_key(), &[7; 32], &mut OsRng)?,
            hubs: vec![],
            expires: denrei_daemon::util::now_secs() + ADDRESS_LIFETIME,
        };
        Ok(CommandOp::NotifySet {
            on: on.iter().map(|&g| g.into()).collect(),
            address: Some(Signed::seal(&sign, CTX_ADDRESS, &address)?),
            key: Some(key),
            hubs: vec![],
        })
    }

    /// Opens what a notification from the host says.
    pub(crate) fn open_notification(&self, message: &str) -> anyhow::Result<Content> {
        Ok(open_content(
            &denrei_proto::ids::decode_id(&self.host_id)?,
            &id_of(self.sign_key()?.verifying_key()),
            &parse_pub(&unb64(&self.host_key)?)?,
            &self.box_secret()?.to_bytes(),
            message,
        )?)
    }

    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(IDENTITY_FILE);
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "no paired dev device ({}); pair first with denrei dev-client --pair <link>",
                path.display()
            )
        })?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Keeps the enrollment and the grant a `welcome` carries, when they differ from the
    /// ones kept.
    pub(crate) fn learn_welcome(
        &mut self,
        dir: &Path,
        enrollment: Option<i64>,
        grant: Option<&denrei_proto::signed::Signed>,
    ) -> anyhow::Result<()> {
        let mut changed = false;
        if enrollment.is_some() && enrollment != self.enrollment {
            self.enrollment = enrollment;
            changed = true;
        }
        if let Some(g) = grant
            && self.host_grant.as_ref() != Some(g)
        {
            self.host_grant = Some(g.clone());
            changed = true;
        }
        if changed {
            self.save(dir)?;
        }
        Ok(())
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

/// A transport the channel runs on: frames in, payloads out. Dropping it closes it.
pub(crate) struct Pipe {
    rx: mpsc::Receiver<anyhow::Result<Vec<u8>>>,
    tx: mpsc::Sender<Vec<u8>>,
    tasks: Vec<tokio::task::AbortHandle>,
    /// "local" or "internet".
    pub kind: &'static str,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Pipe {
    pub(crate) fn new(
        kind: &'static str,
        rx: mpsc::Receiver<anyhow::Result<Vec<u8>>>,
        tx: mpsc::Sender<Vec<u8>>,
        tasks: Vec<tokio::task::AbortHandle>,
    ) -> Self {
        Self {
            rx,
            tx,
            tasks,
            kind,
        }
    }

    /// A TCP connection to the daemon's local path.
    pub(crate) async fn tcp(addr: SocketAddr) -> anyhow::Result<Self> {
        let (mut rd, Writer(frames)) = open(addr).await?;
        let (in_tx, rx) = mpsc::channel(64);
        let (tx, mut out) = mpsc::channel::<Vec<u8>>(64);
        let reader = tokio::spawn(async move {
            loop {
                let next = rd.next().await.transpose();
                let end = !matches!(next, Some(Ok(_)));
                if let Some(item) = next
                    && in_tx.send(item).await.is_err()
                {
                    return;
                }
                if end {
                    return;
                }
            }
        });
        let writer = tokio::spawn(async move {
            while let Some(payload) = out.recv().await {
                let Ok(frame) = encode_frame(&payload) else {
                    return;
                };
                if frames.send(frame).await.is_err() {
                    return;
                }
            }
        });
        Ok(Self::new(
            "local",
            rx,
            tx,
            vec![reader.abort_handle(), writer.abort_handle()],
        ))
    }

    pub(crate) async fn send(&self, payload: Vec<u8>) -> anyhow::Result<()> {
        self.tx
            .send(payload)
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))
    }

    /// The next frame, within `within`.
    pub(crate) async fn expect(&mut self, within: Duration) -> anyhow::Result<Vec<u8>> {
        timeout(within, self.rx.recv())
            .await
            .context("the daemon did not answer")?
            .context("the daemon closed the connection")?
    }
}

/// An open channel to the daemon. It outlives its transport: [`DeviceConn::resume`] moves it
/// to another (docs/spec/06-security.md#channel-resumption).
pub struct DeviceConn {
    pipe: Option<Pipe>,
    channel: Channel,
    device_id: [u8; 16],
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
            if let Some(frame) = take_frame(&mut self.buf)? {
                return Ok(Some(frame));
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
    /// A new channel on `pipe`, with a full handshake.
    pub(crate) async fn handshake(
        mut pipe: Pipe,
        host_key: &[u8],
        key: &SigningKey,
    ) -> anyhow::Result<Self> {
        let host_key = parse_pub(host_key)?;
        let device_id = id_of(key.verifying_key());
        let (hs, m1) = DeviceHandshake::start(
            Mode::Device,
            host_key,
            device_id,
            Ephemeral::random(&mut OsRng),
        );
        pipe.send(m1).await?;
        let m2 = pipe.expect(Duration::from_secs(30)).await?;
        let (m3, channel) = hs.finish(&m2, DeviceAuth::Key(key))?;
        pipe.send(m3).await?;
        Ok(Self {
            pipe: Some(pipe),
            channel,
            device_id,
            unacked: 0,
            unacked_bytes: 0,
            ack_due: None,
            last_sent: Instant::now(),
        })
    }

    /// Seals and sends a record; an empty one only acknowledges. Without a transport an
    /// application record is kept, and sent again once the channel is resumed. Fails, and
    /// the channel goes on, when the send window is full.
    async fn send_record(&mut self, plaintext: &[u8]) -> anyhow::Result<()> {
        if let Some(pipe) = &self.pipe {
            // Room first, so a record is never sealed and then dropped by a cancelled caller.
            let sent = match pipe.tx.reserve().await {
                Ok(permit) => match self.channel.seal(plaintext) {
                    Ok(record) => {
                        permit.send(record);
                        true
                    }
                    // Acknowledgements the daemon doesn't take in: the transport is stuck,
                    // not the channel.
                    Err(ProtoError::Stalled) if plaintext.is_empty() => false,
                    Err(e) => return Err(e.into()),
                },
                Err(_) => false,
            };
            if !sent {
                self.pipe = None;
            }
            if sent || plaintext.is_empty() {
                self.sent();
                return Ok(());
            }
        }
        if !plaintext.is_empty() {
            self.channel.seal(plaintext)?;
        }
        self.sent();
        Ok(())
    }

    fn sent(&mut self) {
        self.unacked = 0;
        self.unacked_bytes = 0;
        self.ack_due = None;
        self.last_sent = Instant::now();
    }

    pub async fn send(&mut self, msg: &ClientMessage) -> anyhow::Result<()> {
        self.send_record(&serde_json::to_vec(msg)?).await
    }

    /// The transport the channel is on, if any.
    pub fn transport(&self) -> Option<&'static str> {
        self.pipe.as_ref().map(|p| p.kind)
    }

    /// Closes the transport without a word, as a broken connection would. The channel is
    /// kept for [`Self::resume`].
    pub fn drop_transport(&mut self) {
        self.pipe = None;
    }

    /// Moves the channel to `pipe`: R1 to R4, then the records the daemon is missing, again.
    /// Returns where the daemon's records resumed (`next_h`).
    pub async fn resume(&mut self, mut pipe: Pipe) -> anyhow::Result<u64> {
        let mut n_d = [0u8; 32];
        rand_core::Rng::fill_bytes(&mut OsRng, &mut n_d);
        let (r, r1) = DeviceResume::start(&self.channel, self.device_id, n_d);
        pipe.send(r1).await?;
        let r2 = pipe.expect(Duration::from_secs(5)).await?;
        let (r3, next_h, confirm) = r.finish(&self.channel, &r2)?;
        let permit = pipe
            .tx
            .reserve()
            .await
            .map_err(|_| anyhow::anyhow!("the connection closed"))?;
        // From R3 on the daemon may have moved the channel: the old transport is done.
        self.pipe = None;
        permit.send(r3);
        let r4 = pipe.expect(Duration::from_secs(5)).await?;
        confirm.check(&self.channel, &r4)?;
        for record in self.channel.resend(next_h)? {
            pipe.send(record).await?;
        }
        self.pipe = Some(pipe);
        self.ack_due = Some(Instant::now());
        Ok(next_h)
    }

    /// The next application message, or `None` once the transport ended; the channel stays,
    /// for [`Self::resume`]. Without a transport it waits forever. An error ends the channel.
    /// Cancel-safe while waiting; a due acknowledgement or keepalive is written in full
    /// before reading on.
    pub async fn next(&mut self) -> anyhow::Result<Option<String>> {
        loop {
            let due = self.ack_due.unwrap_or(self.last_sent + KEEPALIVE);
            let Some(pipe) = self.pipe.as_mut() else {
                return std::future::pending().await;
            };
            let frame = tokio::select! {
                f = pipe.rx.recv() => f,
                () = tokio::time::sleep_until(due) => {
                    self.send_record(b"").await?;
                    if self.pipe.is_none() {
                        // The daemon took no more acknowledgements: the transport is done.
                        return Ok(None);
                    }
                    continue;
                }
            };
            let Some(Ok(frame)) = frame else {
                self.pipe = None;
                return Ok(None);
            };
            let opened = match self.channel.open(&frame) {
                Ok(o) => o,
                // A record that isn't the daemon's, or a gap, ends the transport, not the
                // channel.
                Err(e) if e.closes_transport() => {
                    self.pipe = None;
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
            if let Some(pt) = opened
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
    let conn = DeviceConn::handshake(Pipe::tcp(addr).await?, &unb64(&id.host_key)?, &key).await?;
    Ok((conn, id))
}

/// Pairs a new dev device from a pairing link, with the daemon at `addr`.
pub async fn pair(dir: &Path, addr: SocketAddr, link: &str, name: &str) -> anyhow::Result<()> {
    let l = parse_link(link)?;
    let sign_key = SigningKey::generate_from_rng(&mut OsRng);
    let box_key = SecretKey::generate_from_rng(&mut OsRng);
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
        "Compare these words with the ones shown by denrei pair:\n\n    {}\n",
        words.join(" ")
    );
    let req = PairRequest {
        t: "pair".into(),
        name: name.into(),
        model: "denrei dev-client".into(),
        sign_key: b64(&pub_bytes(sign_key.verifying_key())),
        box_key: b64(&box_public(&box_key)),
        proof: b64(&pairing_proof(&sign_key, &channel.th3)?),
        rev: Some(denrei_proto::REVISION),
        min_rev: Some(denrei_proto::MIN_REVISION),
    };
    send_frame(&wr, &channel.seal(&serde_json::to_vec(&req)?)?).await?;
    println!("Waiting for confirmation at the Mac…");
    let mut last_sent = Instant::now();
    // The device's side confirms as soon as the host has named itself: this terminal
    // stands in for a user who compared the words.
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
            let msg: serde_json::Value = serde_json::from_slice(&pt)?;
            if msg.get("t").and_then(serde_json::Value::as_str) == Some("pair.host") {
                let name = msg.get("name").and_then(serde_json::Value::as_str);
                println!("Mac: {}", name.unwrap_or_default());
                let confirm = serde_json::to_vec(&PairConfirm::new(true))?;
                send_frame(&wr, &channel.seal(&confirm)?).await?;
                last_sent = Instant::now();
                continue;
            }
            break serde_json::from_value(msg)?;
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
        host_grant: host.grant.clone(),
        enrollment: host.enrollment,
    }
    .save(dir)?;
    println!("Paired with {} as {name}.", host.name);
    Ok(())
}
