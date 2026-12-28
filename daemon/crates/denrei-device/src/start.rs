//! Opening the device for an app in another language, which describes it in JSON
//! (over JNI, or the C ABI of `denrei-ios`).

use std::sync::Arc;

use denrei_proto::ids::{Signer, parse_pub, unb64};
use denrei_proto::notify::{Environment, Service};
use denrei_proto::{AppInfo, ProtoError};
use p256::SecretKey;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;

use crate::{Device, HttpAnswer, Keys, NotifySetup, PairedHost, Platform, Setup};

/// The signing key, which stays where the platform keeps it.
pub trait Sign: Send + Sync + 'static {
    /// Signs with ECDSA over SHA-256. `None` if it can't.
    fn sign(&self, message: &[u8]) -> Option<Signature>;
}

#[derive(Deserialize)]
struct Start {
    version: String,
    build: Option<u64>,
    gateway: Option<String>,
    /// `denrei-rtc`'s configuration.
    rtc: serde_json::Value,
    /// The signing key's public half, and the box key, base64url.
    sign_key: String,
    box_secret: String,
    hosts: Vec<PairedHost>,
    #[serde(default)]
    notify: Option<Notify>,
}

/// Notifications, in a build that has them.
#[derive(Deserialize)]
struct Notify {
    /// The gateway's notification key, and the private half of this device's, base64url.
    gateway_key: String,
    secret: String,
    service: Service,
    #[serde(default)]
    env: Option<Environment>,
    app: String,
}

struct PlatformKey<P> {
    platform: Arc<P>,
    public: VerifyingKey,
}

impl<P: Sign> Signer for PlatformKey<P> {
    fn public(&self) -> VerifyingKey {
        self.public
    }

    fn sign_message(&self, msg: &[u8]) -> Result<[u8; 64], ProtoError> {
        self.platform
            .sign(msg)
            .map(|s| s.to_bytes().into())
            .ok_or(ProtoError::Signer)
    }
}

impl Device {
    /// The device as `setup` (JSON) describes it, on the app's `platform`. An error says what
    /// can't be used, for the log.
    pub fn open<P: Platform + Sign>(setup: &[u8], platform: Arc<P>) -> Result<Self, String> {
        fn text(e: impl ToString) -> String {
            e.to_string()
        }
        let start: Start = serde_json::from_slice(setup).map_err(text)?;
        let box_secret = unb64(&start.box_secret).map_err(text)?;
        let public = unb64(&start.sign_key).and_then(|k| parse_pub(&k));
        let keys = Keys {
            signer: Arc::new(PlatformKey {
                platform: platform.clone(),
                public: public.map_err(text)?,
            }),
            box_secret: SecretKey::from_slice(&box_secret).map_err(text)?,
        };
        let notify = start.notify.map(|n| {
            let gateway = unb64(&n.gateway_key).map_err(text)?;
            parse_pub(&gateway).map_err(text)?;
            let secret = unb64(&n.secret).map_err(text)?;
            Ok::<_, String>(NotifySetup {
                gateway,
                service: n.service,
                env: n.env,
                app: n.app,
                secret: SecretKey::from_slice(&secret).map_err(text)?,
            })
        });
        let setup = Setup {
            app: AppInfo {
                version: start.version,
                build: start.build,
            },
            gateway: start.gateway,
            rtc: denrei_rtc::Config::from_json(start.rtc.to_string().as_bytes()).map_err(text)?,
            notify: notify.transpose()?,
        };
        Self::new(setup, keys, platform, start.hosts).map_err(text)
    }
}

impl HttpAnswer {
    /// What the app's `post` gave: `{"status", "retry_after", "body"}`, or `{"error"}`.
    pub fn read(answer: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            status: u16,
            retry_after: Option<u64>,
            #[serde(default)]
            body: String,
            error: Option<String>,
        }
        let a: Answer = serde_json::from_slice(answer).map_err(|e| e.to_string())?;
        match a.error {
            Some(e) => Err(e),
            None => Ok(Self {
                status: a.status,
                retry_after: a.retry_after,
                body: a.body.into_bytes(),
            }),
        }
    }
}
