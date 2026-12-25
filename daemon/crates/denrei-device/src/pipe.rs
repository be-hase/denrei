//! A transport the channel runs on: frames in, frames out (docs/spec/04-transport.md#framing).
//! Dropping it closes it.

use std::any::Any;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::local::{encode_frame, take_frame};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::fail::Fail;

const CONNECT: Duration = Duration::from_secs(5);
/// The next address of a service is tried this long after the one before.
const STAGGER: Duration = Duration::from_millis(250);
const WRITE: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "path", rename_all = "snake_case")]
pub enum Path {
    Local,
    /// With the candidate pair, for the log.
    Internet {
        pair: String,
    },
}

/// When something last came from the peer: a part of a frame counts.
#[derive(Clone)]
pub(crate) struct Heard(Arc<Mutex<Instant>>);

impl Heard {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    pub fn now(&self) {
        *self.0.lock().unwrap() = Instant::now();
    }

    pub fn last(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

pub(crate) struct Pipe {
    pub rx: mpsc::Receiver<Result<Vec<u8>, Fail>>,
    pub tx: mpsc::Sender<Vec<u8>>,
    pub path: Path,
    /// Where the Mac was reached, on the local path.
    pub address: Option<SocketAddr>,
    pub heard: Heard,
    pub tasks: Vec<AbortHandle>,
    /// What lives as long as the pipe: the internet attempt.
    #[expect(dead_code, reason = "only its drop matters")]
    pub held: Option<Box<dyn Any + Send + Sync>>,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Pipe {
    pub async fn send(&self, frame: Vec<u8>) -> Result<(), Fail> {
        self.tx.send(frame).await.map_err(|_| Fail::Disconnected)
    }

    pub async fn recv(&mut self) -> Result<Vec<u8>, Fail> {
        self.rx.recv().await.unwrap_or(Err(Fail::Disconnected))
    }

    /// Connects to the first of a service's addresses that answers.
    pub async fn connect(addrs: &[SocketAddr]) -> Result<Self, Fail> {
        let mut tries: FuturesUnordered<_> = addrs
            .iter()
            .zip(0u32..)
            .map(|(&a, i)| async move {
                sleep(STAGGER * i).await;
                match timeout(CONNECT, TcpStream::connect(a)).await {
                    Ok(Ok(s)) => Ok((s, a)),
                    Ok(Err(e)) => Err(Fail::network(e)),
                    Err(_) => Err(Fail::timeout("the connection")),
                }
            })
            .collect();
        let mut last = Fail::NotFound;
        while let Some(r) = tries.next().await {
            match r {
                Ok((stream, addr)) => return Self::tcp(stream, addr),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn tcp(stream: TcpStream, addr: SocketAddr) -> Result<Self, Fail> {
        stream.set_nodelay(true).map_err(Fail::network)?;
        let (mut rd, mut wr) = stream.into_split();
        let heard = Heard::new();
        let (in_tx, rx) = mpsc::channel(64);
        let (tx, mut out) = mpsc::channel::<Vec<u8>>(64);
        let hearing = heard.clone();
        let reader = tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 16 * 1024];
            loop {
                loop {
                    let item = match take_frame(&mut buf) {
                        Ok(Some(frame)) => Ok(frame),
                        Ok(None) => break,
                        Err(e) => Err(e.into()),
                    };
                    let end = item.is_err();
                    if in_tx.send(item).await.is_err() || end {
                        return;
                    }
                }
                match rd.read(&mut chunk).await {
                    Ok(0) => {
                        let _ = in_tx.send(Err(Fail::Disconnected)).await;
                        return;
                    }
                    Ok(n) => {
                        hearing.now();
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(e) => {
                        let _ = in_tx.send(Err(Fail::network(e))).await;
                        return;
                    }
                }
            }
        });
        let writer = tokio::spawn(async move {
            while let Some(payload) = out.recv().await {
                let Ok(frame) = encode_frame(&payload) else {
                    return;
                };
                match timeout(WRITE, wr.write_all(&frame)).await {
                    Ok(Ok(())) => {}
                    _ => return,
                }
            }
        });
        Ok(Self {
            rx,
            tx,
            path: Path::Local,
            address: Some(addr),
            heard,
            tasks: vec![reader.abort_handle(), writer.abort_handle()],
            held: None,
        })
    }
}
