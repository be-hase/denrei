//! A device in a terminal, for `scripts/device-e2e.py`: commands come in as JSON lines on
//! stdin, and events go out as JSON lines on stdout.
//!
//!     device <directory> [--gateway <url>] [--rtc-config <json>] [--notify-key <key>]
//!
//! With the gateway's notification key it takes notifications, as an Android app `app.example`

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_device::{Device, HttpAnswer, Keys, NotifySetup, PairedHost, Platform, Setup};
use denrei_proto::AppInfo;
use denrei_proto::rng::OsRng;
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::Generate;
use serde_json::{Value, json};

struct Terminal {
    hosts: PathBuf,
    writing: Mutex<()>,
}

impl Terminal {
    fn load(&self) -> Vec<PairedHost> {
        std::fs::read(&self.hosts)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn change(&self, f: impl FnOnce(&mut Vec<PairedHost>)) -> bool {
        let _one = self.writing.lock().unwrap();
        let mut hosts = self.load();
        f(&mut hosts);
        std::fs::write(&self.hosts, serde_json::to_vec(&hosts).unwrap()).is_ok()
    }
}

fn line(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Plain HTTP to a local gateway: all a test needs.
fn exchange(url: &str, body: &[u8]) -> std::io::Result<Vec<u8>> {
    let rest = url.strip_prefix("http://").unwrap_or_default();
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut s = TcpStream::connect(host)?;
    s.set_read_timeout(Some(Duration::from_secs(20)))?;
    write!(
        s,
        "POST /{path} HTTP/1.0\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)?;
    let mut all = Vec::new();
    s.read_to_end(&mut all)?;
    Ok(all)
}

impl Platform for Terminal {
    fn post(&self, url: &str, body: &[u8]) -> Result<HttpAnswer, String> {
        let all = exchange(url, body).map_err(|e| e.to_string())?;
        let at = all.windows(4).position(|w| w == b"\r\n\r\n");
        let at = at.ok_or("no head")?;
        let head = String::from_utf8_lossy(&all[..at]).to_lowercase();
        if head.contains("transfer-encoding: chunked") {
            return Err("a chunked answer".into());
        }
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok());
        let status = status.ok_or("no status")?;
        line(&json!({"kind": "posted", "status": status}));
        Ok(HttpAnswer {
            status,
            retry_after: None,
            body: all[at + 4..].to_vec(),
        })
    }

    fn store(&self, host: &PairedHost) -> bool {
        self.change(|hosts| match hosts.iter_mut().find(|h| h.id == host.id) {
            Some(h) => *h = host.clone(),
            None => hosts.push(host.clone()),
        })
    }

    fn event(&self, _link: u64, host: &str, kind: &str, json: &str) {
        let data: Value = serde_json::from_str(json).unwrap();
        line(&json!({"host": host, "kind": kind, "data": data}));
    }

    fn log(&self, text: &str) {
        line(&json!({"kind": "log", "data": text}));
    }
}

fn key(dir: &Path, name: &str) -> [u8; 32] {
    let path = dir.join(name);
    if let Ok(b) = std::fs::read(&path) {
        return b.try_into().unwrap();
    }
    let k: [u8; 32] = SecretKey::generate_from_rng(&mut OsRng).to_bytes().into();
    std::fs::write(path, k).unwrap();
    k
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let option = |name: &str| {
        let at = args.iter().position(|a| a == name)?;
        args.get(at + 1).cloned()
    };
    let dir = PathBuf::from(&args[0]);
    std::fs::create_dir_all(&dir).unwrap();
    let terminal = Arc::new(Terminal {
        hosts: dir.join("hosts.json"),
        writing: Mutex::default(),
    });
    let keys = Keys {
        signer: Arc::new(SigningKey::from_slice(&key(&dir, "sign")).unwrap()),
        box_secret: SecretKey::from_slice(&key(&dir, "box")).unwrap(),
    };
    let rtc = option("--rtc-config").unwrap_or_else(|| "{}".into());
    let setup = Setup {
        app: AppInfo {
            version: "e2e".into(),
            build: None,
        },
        gateway: option("--gateway"),
        rtc: denrei_rtc::Config::from_json(rtc.as_bytes()).expect("the denrei-rtc configuration"),
        notify: option("--notify-key").map(|gateway| NotifySetup {
            gateway: denrei_proto::ids::unb64(&gateway).expect("a key"),
            service: denrei_proto::notify::Service::Fcm,
            env: None,
            app: "app.example".into(),
            secret: SecretKey::from_slice(&key(&dir, "notify")).unwrap(),
        }),
    };
    let hosts = terminal.load();
    let device = Device::new(setup, keys, terminal.clone(), hosts).unwrap();
    device.foreground(true);
    for text in std::io::stdin().lock().lines() {
        let Ok(text) = text else { break };
        let answer = device.call(text.as_bytes()).expect("a command");
        line(&json!({"kind": "answer", "data": answer}));
    }
    device.shutdown();
}
