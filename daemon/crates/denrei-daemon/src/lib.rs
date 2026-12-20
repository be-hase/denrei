//! The denrei daemon: session state, agent hook handling and the local control socket.
//!
//! See docs/spec/01-architecture.md for how the parts fit together.

pub mod attach;
pub mod bonjour;
pub mod channels;
pub mod codesign;
pub mod codex;
pub mod config;
pub mod control;
pub mod diff;
pub mod engine;
pub mod internet;
pub mod keychain;
pub mod keys;
pub mod launch;
pub mod link;
pub mod local;
pub mod pairing;
pub mod paths;
pub mod plugins;
pub mod presence;
pub mod push;
pub mod redact;
pub mod store;
pub mod transcript;
pub mod util;
pub mod vocab;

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
    // Directories and files earlier versions made readable by others.
    paths.fix_modes();
    // The state (database, host keys) isn't to be restored from a backup: devices would
    // see discovery keys and address generations they have moved past.
    if let Err(e) = paths::exclude_from_backup(&paths.data) {
        tracing::warn!(error = %e, dir = %paths.data.display(), "cannot leave the state out of backups");
    }
    let store = Store::open(&paths.db)?;
    let transport = cfg.transport.clone();
    let bins = launch::Bins {
        claude: cfg.claude_bin.clone(),
        codex: cfg.codex_bin.clone(),
        home: launch::Locations::from_env().home,
    };
    let mut engine = Engine::new(cfg, store)?;
    // Codex's model catalog, read when a device asks for it.
    engine.set_codex_models(Arc::new(launch::models::Catalog::new(bins.clone())));
    // Attachments: a private directory inside the data directory; files no attachment names
    // (an upload a crash cut short, one the purge missed) go now.
    match attach::ensure_dir(&paths.attachments()) {
        Ok(dir) => {
            engine.set_attachments_dir(dir.clone());
            attach::sweep(&dir, &engine.attachment_files());
        }
        Err(e) => {
            tracing::error!(error = %e, "the attachments directory can't be used; attachments are off");
        }
    }
    let engine: SharedEngine = Arc::new(Mutex::new(engine));
    // The agents' commands for launches run off the engine lock.
    let (launch_tx, launch_rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = launch::Runner::new(bins, Arc::new(engine::Reporter(engine.clone())));
    let launcher = tokio::spawn(runner.run(launch_rx));
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_launcher(launch_tx);
    tracing::info!(socket = %paths.socket.display(), "denrei daemon started");
    let peers = Arc::new(codesign::PeerCheck::detect());
    match &*peers {
        codesign::PeerCheck::Required { .. } => tracing::info!("{}", peers.describe()),
        codesign::PeerCheck::Off => tracing::warn!("{}", peers.describe()),
        codesign::PeerCheck::Unavailable(_) => tracing::error!("{}", peers.describe()),
    }
    #[cfg(feature = "dev-client")]
    tracing::warn!("control socket: development clients accepted (dev-client feature)");

    let keys = keys::HostKeys::load(&paths.data)?.map(Arc::new);
    if let Some(k) = &keys {
        engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_host_keys(k.clone());
    }
    let pairing = pairing::Pairing::default();
    // Without pushes the local path still works: a failure here doesn't stop the daemon.
    // Local network only, there is no push service, and so no internet path either.
    let push = if !transport.internet {
        tracing::info!("local network only: no internet path and no push gateway");
        None
    } else {
        match push::PushService::new(engine.clone(), keys.clone(), pairing.clone()) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "the push service failed to start");
                None
            }
        }
    };
    let push_worker = push.clone().map(|p| tokio::spawn(p.run()));
    let alerts = push.clone().map(|p| tokio::spawn(push::alerts::run(p)));
    let live = push.clone().map(|p| tokio::spawn(push::live::run(p)));
    let channels = channels::Channels::default();
    let ctx = keys.as_ref().map(|k| {
        Arc::new(link::LinkCtx {
            engine: engine.clone(),
            keys: k.clone(),
            pairing: pairing.clone(),
            channels: channels.clone(),
        })
    });
    // Offers come as pushes: without the push service there is no internet path.
    let internet = match (&ctx, &push) {
        (Some(ctx), Some(push)) => Some(internet::Internet::start(
            ctx.clone(),
            push.clone(),
            transport.rtc_config(),
            transport.allows_any_class(),
        )),
        _ => None,
    };
    let local = match &ctx {
        Some(ctx) if transport.local => match local::start(ctx.clone(), transport.listen_port) {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "the local path failed to start");
                None
            }
        },
        None if transport.local => {
            tracing::warn!("no host keys; run denrei init to accept devices");
            None
        }
        _ => None,
    };
    let local_path = local.clone();
    let internet_path = internet.clone();
    // A revocation, at the Mac or by the device, ends what the device has open.
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_cut_off(control::cut_off(
            local.clone(),
            internet.as_ref().map(|i| i.weak()),
            channels.clone(),
        ));
    let services = control::Services {
        local,
        keys,
        pairing,
        push,
        internet,
        channels: channels.clone(),
        peers,
    };

    // Text written between hooks while a turn runs.
    let tails = tokio::spawn(control::follow_transcripts(engine.clone()));
    let maint = engine.clone();
    let maintenance = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let (files, dir) = {
                let mut e = maint.lock().unwrap_or_else(|e| e.into_inner());
                (e.maintenance(), e.attachments_dir())
            };
            if let Some(dir) = dir
                && !files.is_empty()
            {
                let _ =
                    tokio::task::spawn_blocking(move || attach::remove_files(&dir, &files)).await;
            }
        }
    });

    let result = tokio::select! {
        r = control::serve(&bound.listener, engine.clone(), services) => r,
        () = shutdown => Ok(()),
    };
    maintenance.abort();
    tails.abort();
    launcher.abort();
    if let Some(w) = &push_worker {
        w.abort();
    }
    if let Some(a) = &alerts {
        a.abort();
    }
    if let Some(l) = &live {
        l.abort();
    }
    if let Some(l) = &local_path {
        l.shutdown().await;
    }
    if let Some(i) = &internet_path {
        i.shutdown();
    }
    channels.end_all();
    // Connection tasks may still run: stop all writes before another daemon can start.
    engine.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
    drop(bound);
    tracing::info!("denrei daemon stopped");
    result
}
