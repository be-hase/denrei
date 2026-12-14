//! The rca daemon: session state, agent hook handling and the local control socket.
//!
//! See docs/spec/01-architecture.md for how the parts fit together.

pub mod bonjour;
pub mod config;
pub mod control;
pub mod diff;
pub mod engine;
pub mod keys;
pub mod link;
pub mod local;
pub mod pairing;
pub mod paths;
pub mod redact;
pub mod store;
pub mod transcript;
pub mod util;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::Config;
use crate::control::SharedEngine;
use crate::engine::Engine;
use crate::paths::Paths;
use crate::store::Store;

/// Binds the socket, recovers state from the database and serves until the future returned
/// by `shutdown` completes.
pub async fn run(
    paths: &Paths,
    cfg: Config,
    shutdown: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    // Bind first: if another daemon is running, its state must not be touched.
    let bound = control::bind(paths)?;
    control::ensure_private_dir(&paths.data)?;
    let store = Store::open(&paths.db)?;
    let transport = cfg.transport.clone();
    let engine: SharedEngine = Arc::new(Mutex::new(Engine::new(cfg, store)?));
    tracing::info!(socket = %paths.socket.display(), "rca daemon started");

    let keys = keys::HostKeys::load(&paths.data)?.map(Arc::new);
    let pairing = pairing::Pairing::default();
    let local = match &keys {
        Some(k) if transport.local => {
            let ctx = Arc::new(link::LinkCtx {
                engine: engine.clone(),
                keys: k.clone(),
                pairing: pairing.clone(),
            });
            match local::start(ctx, transport.listen_port) {
                Ok(l) => Some(l),
                Err(e) => {
                    tracing::error!(error = %format!("{e:#}"), "the local path failed to start");
                    None
                }
            }
        }
        None if transport.local => {
            tracing::warn!("no host keys; run rca init to accept devices");
            None
        }
        _ => None,
    };
    let local_path = local.clone();
    let services = control::Services {
        local,
        keys,
        pairing,
    };

    let maint = engine.clone();
    let maintenance = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            maint
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .maintenance();
        }
    });

    let result = tokio::select! {
        r = control::serve(&bound.listener, engine.clone(), services) => r,
        () = shutdown => Ok(()),
    };
    maintenance.abort();
    if let Some(l) = &local_path {
        l.shutdown().await;
    }
    // Connection tasks may still run: stop all writes before another daemon can start.
    engine.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
    drop(bound);
    tracing::info!("rca daemon stopped");
    result
}
