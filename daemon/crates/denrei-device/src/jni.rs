//! The library's face to the Android app: `dev.hsbrysk.denrei.core.Native`
//! (android/app/src/main/kotlin/…/core/Native.kt). Text crosses as UTF-8 bytes.

use std::sync::{Arc, Mutex, PoisonError};

use denrei_app::Host;
use denrei_proto::AppInfo;
use denrei_proto::ProtoError;
use denrei_proto::ids::{Signer, parse_pub, unb64};
use jni::objects::{JByteArray, JClass, JObject, JValue};
use jni::refs::Global;
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::sys::jlong;
use jni::{Env, EnvUnowned, JavaVM, jni_sig, jni_str};
use p256::SecretKey;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;

use crate::{Device, HttpAnswer, Keys, PairedHost, Platform, Setup};

/// Thrown to the app as a `RuntimeException`.
#[derive(Debug)]
struct Failure(String);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

impl From<jni::errors::Error> for Failure {
    fn from(e: jni::errors::Error) -> Self {
        failure(e)
    }
}

fn failure(e: impl ToString) -> Failure {
    Failure(e.to_string())
}

/// The app's `Platform` object. It also signs, with the key in the Android Keystore.
struct App {
    vm: JavaVM,
    object: Global<JObject<'static>>,
}

impl App {
    /// Calls a method that takes byte arrays. An exception it throws is an error here.
    fn call<T>(
        &self,
        name: &JNIStr,
        sig: &MethodSignature<'_, '_>,
        args: &[&[u8]],
        read: impl FnOnce(&mut Env<'_>, jni::JValueOwned<'_>) -> jni::errors::Result<T>,
    ) -> jni::errors::Result<T> {
        self.vm.attach_current_thread(|env| {
            let arrays = args
                .iter()
                .map(|a| env.byte_array_from_slice(a))
                .collect::<Result<Vec<_>, _>>()?;
            let values: Vec<JValue> = arrays.iter().map(|a| JValue::Object(a.as_ref())).collect();
            let result = env.call_method(&self.object, name, sig, &values);
            if env.exception_check() {
                env.exception_clear();
            }
            read(env, result?)
        })
    }
}

/// The bytes of a returned array; `None` for null.
fn bytes(env: &mut Env<'_>, v: jni::JValueOwned<'_>) -> jni::errors::Result<Option<Vec<u8>>> {
    let object = v.l()?;
    if object.is_null() {
        return Ok(None);
    }
    let array = env.cast_local::<JByteArray>(object)?;
    env.convert_byte_array(&array).map(Some)
}

impl Platform for App {
    fn post(&self, url: &str, body: &[u8]) -> Result<HttpAnswer, String> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            status: u16,
            retry_after: Option<u64>,
            #[serde(default)]
            body: String,
            error: Option<String>,
        }
        let answer = self
            .call(
                jni_str!("post"),
                &jni_sig!("([B[B)[B"),
                &[url.as_bytes(), body],
                bytes,
            )
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let a: Answer = serde_json::from_slice(&answer).map_err(|e| e.to_string())?;
        match a.error {
            Some(e) => Err(e),
            None => Ok(HttpAnswer {
                status: a.status,
                retry_after: a.retry_after,
                body: a.body.into_bytes(),
            }),
        }
    }

    fn store(&self, host: &PairedHost) -> bool {
        serde_json::to_vec(host).is_ok_and(|json| {
            self.call(jni_str!("store"), &jni_sig!("([B)Z"), &[&json], |_, v| {
                v.z()
            })
            .unwrap_or(false)
        })
    }

    fn event(&self, link: u64, host: &str, kind: &str, json: &str) {
        let link = link.to_string();
        let args = [
            link.as_bytes(),
            host.as_bytes(),
            kind.as_bytes(),
            json.as_bytes(),
        ];
        let _ = self.call(
            jni_str!("event"),
            &jni_sig!("([B[B[B[B)V"),
            &args,
            |_, _| Ok(()),
        );
    }

    fn log(&self, line: &str) {
        let args = [line.as_bytes()];
        let _ = self.call(jni_str!("log"), &jni_sig!("([B)V"), &args, |_, _| Ok(()));
    }
}

struct KeystoreKey {
    app: Arc<App>,
    public: VerifyingKey,
}

impl Signer for KeystoreKey {
    fn public(&self) -> VerifyingKey {
        self.public
    }

    fn sign_message(&self, msg: &[u8]) -> Result<[u8; 64], ProtoError> {
        // The Keystore answers with a DER signature.
        self.app
            .call(jni_str!("sign"), &jni_sig!("([B)[B"), &[msg], bytes)
            .ok()
            .flatten()
            .and_then(|der| Signature::from_der(&der).ok())
            .map(|s| s.to_bytes().into())
            .ok_or(ProtoError::Signer)
    }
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
}

fn create(env: &mut Env<'_>, app: &JObject<'_>, setup: &JByteArray<'_>) -> Result<jlong, Failure> {
    let start: Start = serde_json::from_slice(&env.convert_byte_array(setup)?).map_err(failure)?;
    let app = Arc::new(App {
        vm: env.get_java_vm()?,
        object: env.new_global_ref(app)?,
    });
    let box_secret = unb64(&start.box_secret).map_err(failure)?;
    let keys = Keys {
        signer: Arc::new(KeystoreKey {
            app: app.clone(),
            public: unb64(&start.sign_key)
                .and_then(|k| parse_pub(&k))
                .map_err(failure)?,
        }),
        box_secret: SecretKey::from_slice(&box_secret).map_err(failure)?,
    };
    let setup = Setup {
        app: AppInfo {
            version: start.version,
            build: start.build,
        },
        gateway: start.gateway,
        rtc: denrei_rtc::Config::from_json(start.rtc.to_string().as_bytes()).map_err(failure)?,
    };
    let device = Device::new(setup, keys, app, start.hosts).map_err(failure)?;
    Ok(Box::into_raw(Box::new(device)) as jlong)
}

/// `Native.create(platform, setup)`: the device, which lives as long as the process.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_create<'a>(
    mut env: EnvUnowned<'a>,
    _class: JClass<'a>,
    platform: JObject<'a>,
    setup: JByteArray<'a>,
) -> jlong {
    env.with_env(|env| create(env, &platform, &setup))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `Native.call(device, command)`: runs a command (`Device::call`), and gives its answer.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_call<'a>(
    mut env: EnvUnowned<'a>,
    _class: JClass<'a>,
    device: jlong,
    command: JByteArray<'a>,
) -> JByteArray<'a> {
    env.with_env(|env| -> Result<_, Failure> {
        // SAFETY: `create` made it, it is never freed, and `Device` is `Sync`.
        let device = unsafe { &*(device as *const Device) };
        let answer = device.call(&env.convert_byte_array(&command)?);
        let answer = answer.map_err(failure)?;
        Ok(env.byte_array_from_slice(answer.to_string().as_bytes())?)
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `Native.open()`: the sessions of one Mac, until `close`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_open(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) -> jlong {
    Box::into_raw(Box::<Mutex<Host>>::default()) as jlong
}

/// `Native.close(host)`: they go, once nothing uses them any more.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_close(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    host: jlong,
) {
    // SAFETY: `open` made it, and the app closes it once, after its last call.
    drop(unsafe { Box::from_raw(host as *mut Mutex<Host>) });
}

/// `Native.tell(host, call)`: something the Mac said or the user did (`Host::call`), and what
/// changed with it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_tell<'a>(
    mut env: EnvUnowned<'a>,
    _class: JClass<'a>,
    host: jlong,
    call: JByteArray<'a>,
) -> JByteArray<'a> {
    env.with_env(|env| -> Result<_, Failure> {
        // SAFETY: `open` made it, and the app closes it after its last call.
        let host = unsafe { &*(host as *const Mutex<Host>) };
        let call = env.convert_byte_array(&call)?;
        let answer = host
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call(std::str::from_utf8(&call).map_err(failure)?)
            .map_err(failure)?;
        Ok(env.byte_array_from_slice(&answer)?)
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `Native.text(detail)`: what a text of the Mac's says to the user (`denrei_app::text`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_hsbrysk_denrei_core_Native_text<'a>(
    mut env: EnvUnowned<'a>,
    _class: JClass<'a>,
    detail: JByteArray<'a>,
) -> JByteArray<'a> {
    env.with_env(|env| -> Result<_, Failure> {
        let detail = env.convert_byte_array(&detail)?;
        let text = denrei_app::text(&detail).map_err(failure)?;
        Ok(env.byte_array_from_slice(&text)?)
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
