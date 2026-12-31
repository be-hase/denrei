//! Finding a Mac on the local network, and racing that with the internet path
//! (docs/spec/04-transport.md#choosing-a-path).

use std::collections::HashSet;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

use crate::fail::Fail;

pub(crate) const BROWSE: Duration = Duration::from_secs(10);
/// How long the local path has before the internet path starts too.
pub(crate) const INTERNET_AFTER: Duration = Duration::from_secs(1);
const FALLBACK_AFTER: Duration = Duration::from_secs(2);
/// How much longer a browse goes on while the platform gives the app no access to the local
/// network, as it does while it asks the user for that.
const PERMISSION: Duration = Duration::from_secs(60);
/// Why nothing was found then.
pub(crate) const NO_ACCESS: &str = "local network access is off for this app";
/// A browse that is held open is looked at again this often.
const LOOK: Duration = Duration::from_millis(250);

/// A `_denrei._tcp` service the platform sees on the network now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Service {
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

/// The local network as the platform sees it now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Around {
    pub services: Vec<Service>,
    /// The app has no access to the local network, or not yet.
    pub denied: bool,
    /// Seen before the app last stopped looking, not since: the device may be on another
    /// network by now. They are tried, but the internet path doesn't wait for them.
    pub old: bool,
}

pub(crate) type Services = watch::Receiver<Arc<Around>>;

/// What the local search tells the race.
pub(crate) enum Sign {
    Found,
    Failed,
}

pub(crate) struct Search {
    signs: mpsc::UnboundedSender<Sign>,
    /// The internet path is trying: the search goes on meanwhile.
    held: Arc<AtomicBool>,
}

impl Search {
    /// Tries what answers to one of `tags`, and `fallback` (the last address) ahead of what
    /// hasn't been tried 2 s in, one at a time, until one works or the browse ends. Without
    /// access to the local network the browse waits for it, and starts over once it is there;
    /// so does a `fallback` that failed meanwhile.
    pub async fn first<T, F, Fut>(
        &self,
        mut services: Services,
        tags: &[String],
        mut fallback: Option<SocketAddr>,
        attempt: F,
    ) -> Result<T, Fail>
    where
        F: Fn(Vec<SocketAddr>) -> Fut,
        Fut: Future<Output = Result<T, Fail>>,
    {
        let start = Instant::now();
        let mut ends = start + BROWSE;
        let mut tried: HashSet<(String, Vec<SocketAddr>)> = HashSet::new();
        let mut last = None;
        let mut denied = false;
        let mut old = false;
        let (mut again, mut retried) = (None, false);
        loop {
            let around = services.borrow_and_update().clone();
            if around.denied && !denied {
                ends = ends.max(start + BROWSE + PERMISSION);
            } else if denied && !around.denied {
                ends = Instant::now() + BROWSE;
            }
            denied = around.denied;
            if old && !around.old {
                // Seen again: what failed before may work on this network.
                tried.clear();
            }
            old = around.old;
            let over = Instant::now() >= ends && !self.held.load(Ordering::Relaxed)
                || tags.is_empty() && !denied;
            if again.is_some() && (over || !denied) {
                fallback = again.take();
                retried = true;
            }
            let next = if fallback.is_some() && (over || start.elapsed() >= FALLBACK_AFTER) {
                fallback.take().map(|a| (false, vec![a]))
            } else {
                let seen = &around.services;
                // One that went away and came back is tried again.
                tried.retain(|(n, a)| seen.iter().any(|s| s.name == *n && s.addrs == *a));
                seen.iter()
                    .filter(|s| tags.iter().any(|t| t.eq_ignore_ascii_case(&s.name)))
                    .find(|s| {
                        !s.addrs.is_empty() && tried.insert((s.name.clone(), s.addrs.clone()))
                    })
                    .map(|s| (true, s.addrs.clone()))
            };
            let Some((announced, addrs)) = next else {
                if over {
                    return Err(last.unwrap_or(if denied {
                        Fail::network(NO_ACCESS)
                    } else {
                        Fail::NotFound
                    }));
                }
                let mut wake = Instant::now() + LOOK;
                if wake < ends {
                    wake = ends;
                    if fallback.is_some() {
                        wake = start + FALLBACK_AFTER;
                    }
                }
                tokio::select! {
                    r = services.changed() => if r.is_err() {
                        return Err(last.unwrap_or(Fail::NotFound));
                    },
                    () = sleep_until(wake) => {}
                }
                continue;
            };
            if announced && !old {
                let _ = self.signs.send(Sign::Found);
            }
            let address = addrs[0];
            match attempt(addrs).await {
                Ok(t) => return Ok(t),
                Err(e) if e.settles() => return Err(e),
                Err(e) => {
                    let _ = self.signs.send(Sign::Failed);
                    last = Some(e);
                    if !announced && !retried && (denied || services.borrow().denied) {
                        again = Some(address);
                    }
                }
            }
        }
    }
}

/// The services as they are, for one look without a race.
pub(crate) fn alone() -> Search {
    Search {
        signs: mpsc::unbounded_channel().0,
        held: Arc::default(),
    }
}

/// Waits up to `within` for a service with one of `tags`, that wasn't there at `since`.
pub(crate) async fn appears(services: &mut Services, tags: &[String], within: Duration) {
    let has = |a: &Around| {
        !a.old
            && a.services
                .iter()
                .any(|s| tags.iter().any(|t| t.eq_ignore_ascii_case(&s.name)))
    };
    let end = Instant::now() + within;
    let mut there = has(&services.borrow_and_update());
    while let Ok(Ok(())) = timeout_at(end, services.changed()).await {
        let now = has(&services.borrow_and_update());
        if now && !there {
            return;
        }
        there = now;
    }
}

pub(crate) type Boxed<'a, T> = Pin<Box<dyn Future<Output = Result<T, Fail>> + Send + 'a>>;

/// The internet side of a race, begun when its turn comes.
pub(crate) type Later<'a, T> = Box<dyn FnOnce() -> Boxed<'a, T> + Send + 'a>;

pub(crate) fn later<'a, T>(begin: impl FnOnce() -> Boxed<'a, T> + Send + 'a) -> Later<'a, T> {
    Box::new(begin)
}

/// Runs `local` at once, and `internet` once `after` has passed without a local candidate or
/// once a candidate or the whole search failed. The first to succeed wins, and the other is
/// dropped, which closes what it opened. True: the local one won, or its failure is the one told.
pub(crate) async fn race<'a, T: Send + 'a>(
    after: Duration,
    through_hub: bool,
    local: impl FnOnce(Search) -> Boxed<'a, T>,
    internet: Option<Later<'a, T>>,
) -> Result<(T, bool), (Fail, bool)> {
    let (signs, mut seen) = mpsc::unbounded_channel();
    let held = Arc::new(AtomicBool::new(false));
    let mut local = local(Search {
        signs,
        held: held.clone(),
    });
    let mut waiting = internet;
    let mut trying: Option<Boxed<'a, T>> = None;
    let timer = sleep(after);
    tokio::pin!(timer);
    let (mut timed, mut found) = (false, false);
    let (mut local_failed, mut internet_failed) = (None, None);
    loop {
        let mut start = false;
        tokio::select! {
            r = &mut local, if local_failed.is_none() => match r {
                Ok(t) => return Ok((t, true)),
                Err(e) if e.settles() => return Err((e, true)),
                Err(e) => {
                    local_failed = Some(e);
                    start = true;
                }
            },
            r = async { trying.as_mut().expect("checked").await }, if trying.is_some() => {
                trying = None;
                held.store(false, Ordering::Relaxed);
                match r {
                    Ok(t) => return Ok((t, false)),
                    Err(e) if e.settles() => return Err((e, false)),
                    Err(e) => internet_failed = Some(e),
                }
            }
            Some(s) = seen.recv() => match s {
                Sign::Found => found = true,
                Sign::Failed => start = true,
            },
            () = &mut timer, if !timed => {
                timed = true;
                start = !found;
            }
        }
        if start && let Some(begin) = waiting.take() {
            held.store(true, Ordering::Relaxed);
            trying = Some(begin());
        }
        if local_failed.is_some() && trying.is_none() {
            return Err(telling(local_failed, internet_failed, through_hub));
        }
    }
}

/// Whether the local path's failure says more than the internet path's.
fn more(local: &Fail, internet: &Fail) -> bool {
    match (local, internet) {
        (Fail::NotFound | Fail::Timeout { .. }, _) => false,
        // An address from another network: that the gateway can't be reached says more.
        (Fail::Network { .. }, Fail::Relay { .. }) => false,
        (_, i) => matches!(i, Fail::NoAnswer | Fail::Closed | Fail::Relay { .. }),
    }
}

/// The failure to report, and whether it is the local path's: the internet path's, unless the local one is more than not finding
/// the Mac. Through a hub, the hub's failure says why the Mac wasn't reached.
fn telling(local: Option<Fail>, internet: Option<Fail>, through_hub: bool) -> (Fail, bool) {
    let Some(internet) = internet else {
        return (local.unwrap_or(Fail::NotFound), true);
    };
    match local {
        Some(l) if internet == Fail::HubUnlinked => (l, true),
        Some(l) if !through_hub && more(&l, &internet) => (l, true),
        _ => (internet, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed<T: Send + 'static>(
        f: impl Future<Output = Result<T, Fail>> + Send + 'static,
    ) -> Boxed<'static, T> {
        Box::pin(f)
    }

    #[tokio::test(start_paused = true)]
    async fn the_internet_path_waits_for_a_local_candidate() {
        let (tx, rx) = watch::channel(Arc::new(Around {
            services: vec![Service {
                name: "TAG".into(),
                addrs: vec!["127.0.0.1:9".parse().unwrap()],
            }],
            ..Around::default()
        }));
        let run = |slow: u64, works: bool| {
            let rx = rx.clone();
            race(
                INTERNET_AFTER,
                false,
                move |search| {
                    boxed(async move {
                        search
                            .first(rx, &["tag".into()], None, |_| async move {
                                sleep(Duration::from_secs(slow)).await;
                                if works {
                                    Ok("local")
                                } else {
                                    Err(Fail::Disconnected)
                                }
                            })
                            .await
                    })
                },
                Some(Box::new(|| {
                    boxed(async {
                        sleep(Duration::from_secs(1)).await;
                        Ok("internet")
                    })
                })),
            )
        };
        assert_eq!(run(4, true).await, Ok(("local", true)));
        assert_eq!(run(4, false).await, Ok(("internet", false)));
        // Nothing on the network: the internet path after a second.
        tx.send_replace(Arc::default());
        let start = Instant::now();
        assert_eq!(run(0, true).await, Ok(("internet", false)));
        assert_eq!(start.elapsed().as_secs(), 2);
    }

    #[test]
    fn the_failure_told_is_the_one_that_says_more() {
        let relay = || Fail::Relay { why: "off".into() };
        let aborted = || Fail::Aborted { why: "no".into() };
        // The gateway can't be reached, and nothing is on the network.
        assert_eq!(
            telling(Some(Fail::NotFound), Some(relay()), false),
            (relay(), false)
        );
        assert_eq!(
            telling(Some(aborted()), Some(relay()), false),
            (aborted(), true)
        );
        // Nobody at the last address, on another network.
        assert_eq!(
            telling(Some(Fail::network("refused")), Some(relay()), false),
            (relay(), false)
        );
        // Through a hub, the hub's; but not once the link to it is off, or without a way to it.
        assert_eq!(
            telling(Some(aborted()), Some(Fail::NoAnswer), true),
            (Fail::NoAnswer, false)
        );
        assert_eq!(
            telling(Some(Fail::NotFound), Some(Fail::HubUnlinked), true),
            (Fail::NotFound, true)
        );
        assert_eq!(
            telling(Some(Fail::NotFound), None, false),
            (Fail::NotFound, true)
        );
    }

    /// Races a local path to a service seen before the app stopped looking with an internet path
    /// of a second. `again`: when it is seen on this network too, and answers from then on.
    async fn with_an_old_service(after: Duration, again: Option<Duration>) -> (bool, Duration) {
        let around = |old| {
            Arc::new(Around {
                services: vec![Service {
                    name: "tag".into(),
                    addrs: vec!["10.0.0.2:5".parse().unwrap()],
                }],
                old,
                ..Around::default()
            })
        };
        let (tx, rx) = watch::channel(around(true));
        let start = Instant::now();
        let see = tx.clone();
        let run = race(
            after,
            false,
            move |search| {
                boxed(async move {
                    search
                        .first(rx, &["tag".into()], None, |_| {
                            let there = !tx.borrow().old;
                            async move {
                                if there {
                                    return Ok(());
                                }
                                // Nobody there: no answer, not even a refusal.
                                sleep(Duration::from_secs(5)).await;
                                Err(Fail::timeout("the connection"))
                            }
                        })
                        .await
                })
            },
            Some(Box::new(move || {
                boxed(async move {
                    sleep(Duration::from_secs(if again.is_some() { 60 } else { 1 })).await;
                    Ok(())
                })
            })),
        );
        let seen = async {
            if let Some(again) = again {
                sleep(again).await;
                see.send_replace(around(false));
            }
        };
        let (r, ()) = tokio::join!(run, seen);
        (r.unwrap().1, start.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn the_internet_path_does_not_wait_for_a_service_seen_earlier() {
        let secs = Duration::from_secs;
        assert_eq!(
            with_an_old_service(INTERNET_AFTER, None).await,
            (false, secs(2))
        );
        // On a cellular network.
        assert_eq!(
            with_an_old_service(Duration::ZERO, None).await.1.as_secs(),
            1
        );
        // Seen again, it is tried again.
        assert_eq!(
            with_an_old_service(INTERNET_AFTER, Some(secs(2))).await,
            (true, secs(5))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_address_is_tried_after_a_while() {
        let (_tx, rx) = watch::channel(Arc::default());
        let start = Instant::now();
        let at = "10.0.0.2:5".parse().unwrap();
        let r = alone()
            .first(
                rx.clone(),
                &["t".into()],
                Some(at),
                |a| async move { Ok(a) },
            )
            .await;
        assert_eq!(r, Ok(vec![at]));
        assert_eq!(start.elapsed(), FALLBACK_AFTER);
        let r: Result<(), _> = alone()
            .first(rx, &["t".into()], None, |_| async { Ok(()) })
            .await;
        assert_eq!(r, Err(Fail::NotFound));
    }

    /// Runs a search with the last address `at`, and gives the network access after
    /// `granted`, if ever. What became of it, after how long, and the tries.
    async fn waiting_for_access(granted: Option<Duration>) -> (Result<(), Fail>, Duration, usize) {
        let (tx, rx) = watch::channel(Arc::new(Around {
            denied: true,
            ..Around::default()
        }));
        let start = Instant::now();
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let search = alone();
        let tags = ["t".to_owned()];
        let at = "10.0.0.2:5".parse().unwrap();
        let access = tx.clone();
        let run = search.first(rx, &tags, Some(at), |_| async {
            tries.fetch_add(1, Ordering::Relaxed);
            if access.borrow().denied {
                Err(Fail::Disconnected)
            } else {
                Ok(())
            }
        });
        let grant = async {
            if let Some(after) = granted {
                sleep(after).await;
                tx.send_replace(Arc::default());
            }
            std::future::pending::<()>().await;
        };
        let r = tokio::select! {
            r = run => r,
            () = grant => unreachable!(),
        };
        (r, start.elapsed(), tries.load(Ordering::Relaxed))
    }

    #[tokio::test(start_paused = true)]
    async fn a_search_waits_for_access_to_the_local_network() {
        // The last address is tried again as soon as the user allows it.
        let after = Duration::from_secs(40);
        assert_eq!(waiting_for_access(Some(after)).await, (Ok(()), after, 2));
        // Never allowed: once more at the end.
        let (r, took, tries) = waiting_for_access(None).await;
        assert_eq!((r, tries), (Err(Fail::Disconnected), 2));
        assert_eq!(took, BROWSE + PERMISSION);
    }

    #[tokio::test(start_paused = true)]
    async fn what_a_search_without_access_says() {
        let (tx, rx) = watch::channel(Arc::new(Around {
            denied: true,
            ..Around::default()
        }));
        let start = Instant::now();
        let look = |rx| async move {
            let r: Result<(), _> = alone()
                .first(rx, &["t".into()], None, |_| async { Ok(()) })
                .await;
            r
        };
        assert_eq!(look(rx.clone()).await, Err(Fail::network(NO_ACCESS)));
        assert_eq!(start.elapsed(), BROWSE + PERMISSION);
        // Allowed: the services have the usual time to show up from then on.
        let start = Instant::now();
        let (r, ()) = tokio::join!(look(rx), async {
            sleep(Duration::from_secs(30)).await;
            tx.send_replace(Arc::default());
        });
        assert_eq!(r, Err(Fail::NotFound));
        assert_eq!(start.elapsed(), Duration::from_secs(30) + BROWSE);
    }
}
