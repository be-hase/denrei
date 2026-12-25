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
/// A browse that is held open is looked at again this often.
const LOOK: Duration = Duration::from_millis(250);

/// A `_denrei._tcp` service the platform sees on the network now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Service {
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

pub(crate) type Services = watch::Receiver<Arc<Vec<Service>>>;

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
    /// hasn't been tried 2 s in, one at a time, until one works or the browse ends.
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
        let mut tried: HashSet<(String, Vec<SocketAddr>)> = HashSet::new();
        let mut last = Fail::NotFound;
        loop {
            let over =
                start.elapsed() >= BROWSE && !self.held.load(Ordering::Relaxed) || tags.is_empty();
            let next = if fallback.is_some() && (over || start.elapsed() >= FALLBACK_AFTER) {
                fallback.take().map(|a| (false, vec![a]))
            } else {
                let seen = services.borrow_and_update().clone();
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
                    return Err(last);
                }
                let mut wake = Instant::now() + LOOK;
                if start.elapsed() < BROWSE {
                    wake = start + BROWSE;
                    if fallback.is_some() {
                        wake = start + FALLBACK_AFTER;
                    }
                }
                tokio::select! {
                    r = services.changed() => if r.is_err() { return Err(last) },
                    () = sleep_until(wake) => {}
                }
                continue;
            };
            if announced {
                let _ = self.signs.send(Sign::Found);
            }
            match attempt(addrs).await {
                Ok(t) => return Ok(t),
                Err(e) if e.settles() => return Err(e),
                Err(e) => {
                    let _ = self.signs.send(Sign::Failed);
                    last = e;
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
    let has = |s: &[Service]| {
        s.iter()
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
/// dropped, which closes what it opened. True: the local one won.
pub(crate) async fn race<'a, T: Send + 'a>(
    after: Duration,
    through_hub: bool,
    local: impl FnOnce(Search) -> Boxed<'a, T>,
    internet: Option<Later<'a, T>>,
) -> Result<(T, bool), Fail> {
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
                Err(e) if e.settles() => return Err(e),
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
                    Err(e) if e.settles() => return Err(e),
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

/// The failure to report: the internet path's, unless the local one is more than not finding
/// the Mac. Through a hub, the hub's failure says why the Mac wasn't reached.
fn telling(local: Option<Fail>, internet: Option<Fail>, through_hub: bool) -> Fail {
    let Some(internet) = internet else {
        return local.unwrap_or(Fail::NotFound);
    };
    match local {
        Some(l) if internet == Fail::HubUnlinked => l,
        Some(l)
            if !through_hub
                && !matches!(l, Fail::NotFound | Fail::Timeout { .. })
                && matches!(internet, Fail::NoAnswer | Fail::Closed) =>
        {
            l
        }
        _ => internet,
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
        let (tx, rx) = watch::channel(Arc::new(vec![Service {
            name: "TAG".into(),
            addrs: vec!["127.0.0.1:9".parse().unwrap()],
        }]));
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
}
