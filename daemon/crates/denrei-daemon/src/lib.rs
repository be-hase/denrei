//! The denrei daemon: session state, the agents it runs and the local control socket.
//!
//! See docs/spec/01-architecture.md for how the parts fit together.

pub mod agent_env;
pub mod attach;
pub mod bonjour;
pub mod channels;
pub mod codesign;
pub mod codex;
pub mod config;
pub mod control;
pub mod diff;
pub mod engine;
pub mod files;
pub mod internet;
pub mod keychain;
pub mod keys;
pub mod launch;
pub mod link;
pub mod local;
pub mod notify;
pub mod owned;
pub mod pairing;
pub mod paths;
pub mod plugins;
pub mod redact;
pub mod relay;
pub mod side;
pub mod store;
pub mod task_log;
pub mod tasks;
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
    let gateway = cfg.relay.gateway.clone();
    let loc = launch::Locations::from_env();
    let claude_sessions = loc.claude.join("sessions");
    let release_after = cfg.release_after;
    let bins = launch::Bins {
        claude: cfg.claude_bin.clone(),
        codex: cfg.codex_bin.clone(),
        home: loc.home,
        claude_config: loc.claude,
    };
    let mut engine = Engine::new(cfg, store)?;
    engine.end_attached_sessions();
    // Codex's model catalog, read when a device asks for it.
    engine.set_codex_models(Arc::new(launch::models::Catalog::new(bins.clone())));
    // Claude Code's, and the agents' slash commands, likewise.
    engine.set_claude_catalog(Arc::new(launch::models::Catalog::claude(bins.clone())));
    engine.set_command_lists(Arc::new(launch::slash::Lists::new(bins.clone())));
    engine.set_launch_bins(bins.clone());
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
    // The Claude Code processes the daemon runs for device sessions.
    let (owned_tx, owned_rx) = tokio::sync::mpsc::unbounded_channel();
    let spawner = Arc::new(owned::ClaudeSpawner { bins: bins.clone() });
    // And the Codex threads, on the user's own Codex app-server.
    let connector = Arc::new(owned::codex::AppServer { bins: bins.clone() });
    let (sides_tx, sides_rx) = tokio::sync::mpsc::unbounded_channel();
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_codex(connector.clone());
    let owned_task = tokio::spawn(owned::run(
        engine.clone(),
        owned_rx,
        spawner,
        connector,
        release_after,
        Some(claude_sessions.clone()),
        sides_rx,
    ));
    // Side chats: asked in those processes, and on app-servers of their own.
    let (side_tx, side_rx) = tokio::sync::mpsc::unbounded_channel();
    let sides = tokio::spawn(side::run(
        engine.clone(),
        side_rx,
        bins.clone(),
        sides_tx,
        Arc::new(side::Server { bins: bins.clone() }),
    ));
    let mac_watch = tokio::spawn(owned::watch_mac(engine.clone(), claude_sessions));
    let codex_watch = tokio::spawn(launch::writers::watch(engine.clone()));
    let app_watch = tokio::spawn(launch::app_log::watch(engine.clone()));
    let runner = launch::Runner::new(bins, Arc::new(engine::Reporter(engine.clone())));
    let launcher = tokio::spawn(runner.run(launch_rx));
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_launcher(launch_tx);
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_owned_driver(owned_tx);
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_side_runner(side_tx);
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
    let pairing = pairing::Pairing::default();
    // Local network only, there is no relay, and so no internet path either. Without a
    // gateway or host keys there is none either; the local path still works.
    let relay = match (&keys, &gateway) {
        _ if !transport.internet => {
            tracing::info!("local network only: no internet path and no relay");
            None
        }
        (Some(k), Some(url)) => match url::Url::parse(url) {
            Ok(url) => Some((
                relay::RelayService::new(engine.clone(), k.clone(), pairing.clone()),
                url,
            )),
            Err(e) => {
                tracing::error!(error = %e, "the relay gateway URL is malformed");
                None
            }
        },
        (Some(_), None) => {
            tracing::info!("no relay gateway: devices reach this Mac on the local network only");
            None
        }
        (None, _) => None,
    };
    let relay_task = relay
        .clone()
        .map(|(r, url)| tokio::spawn(relay::socket::run(r, url)));
    let relay = relay.map(|(r, _)| r);
    if let (Some(_), Some(k)) = (&relay, &keys) {
        engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_relay_keys(k.clone());
    }
    // Notifications go to the gateway, or, from a Mac set to the local network only, through
    // the hubs its devices name.
    let to_gateway = relay.as_ref().and(gateway.as_deref()).and_then(|url| {
        notify::gateway(url)
            .inspect_err(|e| tracing::error!(error = %format!("{e:#}"), "no notifications"))
            .ok()
    });
    let way = match &to_gateway {
        Some(g) => Some(notify::Way::Gateway(g.clone())),
        None => (!transport.internet).then(notify::Way::hubs),
    };
    let notifying = match (&keys, way) {
        (Some(k), Some(way)) => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let set = engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_notices(tx, &k.public());
            match set {
                Ok(()) => {
                    let (engine, keys) = (engine.clone(), k.clone());
                    let sender = notify::Sender { engine, keys, way };
                    Some(tokio::spawn(sender.run(rx)))
                }
                Err(e) => {
                    tracing::error!(error = %format!("{e:#}"), "no notifications");
                    None
                }
            }
        }
        _ => None,
    };
    if notifying.is_none() {
        engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .no_notices();
    }
    // A hub passes on those of other Macs too.
    let desk = match (&keys, to_gateway) {
        (Some(k), Some(g)) if transport.relays_for_others() => {
            engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_hub_notify(true);
            Some(Arc::new(notify::HubDesk::new(engine.clone(), k.clone(), g)))
        }
        _ => None,
    };
    let channels = channels::Channels::default();
    let ctx = keys.as_ref().map(|k| {
        Arc::new(link::LinkCtx {
            engine: engine.clone(),
            keys: k.clone(),
            pairing: pairing.clone(),
            channels: channels.clone(),
            desk: desk.clone(),
        })
    });
    // Offers come through the relay: without it there is no internet path.
    let internet = match (&ctx, &relay) {
        (Some(ctx), Some(relay)) => {
            let i = internet::Internet::start(
                ctx.clone(),
                relay.clone(),
                transport.rtc_config(),
                transport.allows_any_class(),
            );
            i.set_hub(transport.relays_for_others());
            engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_hub(transport.relays_for_others());
            if transport.relays_for_others() {
                tracing::info!(
                    "this Mac is a hub: it relays channels to other Macs on its network"
                );
            }
            Some(i)
        }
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
        relay,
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
    mac_watch.abort();
    codex_watch.abort();
    app_watch.abort();
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_side_runner();
    // The processes the daemon runs end with it: their input closes (a turn is
    // interrupted), and those that don't exit are ended.
    engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_owned_driver();
    let _ = tokio::join!(owned_task, sides);
    launcher.abort();
    if let Some(n) = &notifying {
        n.abort();
    }
    if let Some(r) = &relay_task {
        r.abort();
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
