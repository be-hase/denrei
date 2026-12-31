//! What End Sessions lists: the sessions whose agents still run and the launches still starting, to
//! end several at once (docs/spec/07-ios-app.md#end).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::may::Mac;
use crate::session::{CLAUDE_WORKTREES, CODEX_WORKTREES, Title, file_name, home};
use crate::text::{Text, same, say, tr};
use crate::{Host, Shown};

/// How much of a long title is compared: the apps show no more of it.
const TITLE: usize = 80;

/// One that can be ended. The app sorts them by their titles, as its language does.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct End {
    /// Names it in the list.
    key: String,
    /// What is ended: the launch, so that an End which arrives after another device ended and
    /// resumed the conversation ends nothing of the new launch. Else the session, when this device
    /// doesn't know its launch.
    #[serde(skip_serializing_if = "Option::is_none")]
    launch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    s: Option<String>,
    title: Title,
    /// The agent, the directory, and what else is to know.
    detail: Text,
    /// Something is lost by ending it, or it is still starting.
    asks: bool,
    /// For [`says`].
    ending: Ending,
}

/// What ending one does.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ending {
    /// Its conversation goes on at the Mac.
    stays_at_mac: bool,
    /// Instructions wait in it.
    queued: bool,
    /// Something is scheduled in it that ending it stops.
    scheduled: bool,
    /// The Mac doesn't resume its agent's conversations.
    cannot_resume: bool,
}

/// What the app asks about those chosen.
#[derive(Deserialize)]
pub(crate) struct Chosen {
    ending: Vec<Ending>,
}

/// What ending those chosen does, each on a line.
pub(crate) fn says(chosen: &Chosen) -> Vec<Text> {
    let all = &chosen.ending;
    let any = |what: fn(&Ending) -> bool| all.iter().any(what);
    let mut says = if !all.is_empty() && all.iter().all(|e| e.stays_at_mac) {
        vec![tr(
            "These sessions end here, and their conversations stay open at the Mac.",
        )]
    } else {
        let mut says = vec![
            tr("Their agents stop on the Mac, and work under way is interrupted."),
            if any(|e| e.cannot_resume) {
                tr("The conversations stay, and you can continue them at the Mac.")
            } else {
                tr("The conversations stay, and you can resume them at any time.")
            },
        ];
        if any(|e| e.stays_at_mac) {
            says.push(tr("The ones open at the Mac stay open there."));
        }
        says
    };
    if any(|e| e.scheduled) {
        says.push(tr(
            "What is scheduled in them won't run while they're ended.",
        ));
    }
    if any(|e| e.queued) {
        says.push(tr("Instructions still waiting are discarded."));
    }
    says
}

/// What else is to know of one.
#[derive(Clone, Copy)]
enum Note {
    Starting,
    StopFailed,
    OpenAtMac,
}

struct Found<'a> {
    end: End,
    agent: &'a str,
    path: &'a str,
    note: Option<Note>,
}

impl<'a> Found<'a> {
    fn new(key: String, agent: &'a str, path: &'a str, session: Option<&Shown>, mac: &Mac) -> Self {
        let may = session.map(|shown| &shown.view.may);
        let summary = session.map(|shown| shown.session.summary());
        let open_at_mac = may.is_some_and(|may| may.open_at_mac);
        let scheduled = summary.is_some_and(|s| s.background().any(|(kind, _)| kind == "schedule"));
        let title = session.map_or_else(
            || Title {
                text: file_name(path).to_owned(),
                long: false,
            },
            |shown| shown.session.title(),
        );
        Self {
            end: End {
                key,
                launch: None,
                s: None,
                title,
                detail: Text::Joined(Vec::new()),
                asks: may.is_none_or(|may| may.end_asks),
                ending: Ending {
                    stays_at_mac: may.is_some_and(|may| may.stays_at_mac),
                    queued: summary.is_some_and(|s| s.queue() > 0),
                    scheduled: scheduled && !open_at_mac,
                    cannot_resume: mac.cannot_resume(agent),
                },
            },
            agent,
            path,
            note: open_at_mac.then_some(Note::OpenAtMac),
        }
    }

    fn title(&self) -> &str {
        let Title { text, long } = &self.end.title;
        let end = text.char_indices().nth(TITLE).filter(|_| *long);
        end.map_or(text, |(end, _)| &text[..end])
    }

    /// Reads the same, but for the worktree of the same repository it is in.
    fn twin_of(&self, other: &Self) -> bool {
        !same(self.path, other.path)
            && self.agent == other.agent
            && same(self.title(), other.title())
            && same(&home(self.path), &home(other.path))
    }
}

/// All that can be ended, by their keys.
pub(crate) fn ends(host: &Host) -> Vec<End> {
    let (launches, mac) = (&host.launches, &host.mac);
    let mut found = Vec::new();
    let mut covered = BTreeSet::new();
    for launch in launches.running() {
        let session = launch.session.and_then(|id| host.sessions.get(id));
        let cwd = session.map(|shown| shown.session.summary().cwd());
        if let Some(shown) = session {
            let its = shown.session.summary().launch_id();
            // Its session is another launch's by this time, or has ended.
            if its.is_some_and(|its| its != launch.id) || !shown.view.may.end {
                continue;
            }
        }
        let path = cwd.unwrap_or(launch.path);
        let key = format!("l:{}", launch.id);
        let mut one = Found::new(key, launch.agent, path, session, mac);
        one.end.launch = Some(launch.id.to_owned());
        if launch.starting {
            one.note = Some(Note::Starting);
        }
        covered.insert(launch.id);
        found.push(one);
    }
    // A launch this device doesn't know, or one whose stop failed.
    for (id, shown) in &host.sessions {
        let may = &shown.view.may;
        let launch = may.launch.as_deref();
        if !may.end || launch.is_some_and(|launch| covered.contains(launch)) {
            continue;
        }
        let s = shown.session.summary();
        let mut one = Found::new(format!("s:{id}"), s.agent(), s.cwd(), Some(shown), mac);
        one.end.launch = launch.map(str::to_owned);
        one.end.s = launch.is_none().then(|| id.clone());
        if may.stop_failed {
            one.note = Some(Note::StopFailed);
        }
        found.push(one);
    }
    let details = details(&found);
    let mut ends: Vec<_> = found
        .into_iter()
        .zip(details)
        .map(|(one, detail)| End { detail, ..one.end })
        .collect();
    ends.sort_by(|a, b| a.key.cmp(&b.key));
    ends
}

/// The agent and the directory of each, with its note. Sessions of one name in worktrees of one
/// repository are told apart by the worktrees' own names.
fn details(found: &[Found]) -> Vec<Text> {
    let homes = found.iter().map(|one| home(one.path)).collect();
    let places = places(&homes);
    let detail = |one: &Found| {
        let agent = match one.agent {
            "claude" => "Claude Code",
            "codex" => "Codex",
            other => other,
        };
        let mut parts = vec![agent.into(), places[&home(one.path)].as_str().into()];
        let made = one.path.split_once(CLAUDE_WORKTREES);
        if made.is_some() || one.path.contains(CODEX_WORKTREES) {
            parts.push(tr("Worktree"));
        }
        if let Some((_, worktree)) = made
            && found.iter().any(|other| one.twin_of(other))
        {
            parts.push(worktree.split('/').next().unwrap_or(worktree).into());
        }
        match one.note {
            Some(Note::Starting) => say("%@ · starting", [Text::Joined(parts).into()]),
            Some(Note::StopFailed) => say("%@ · couldn't be stopped", [Text::Joined(parts).into()]),
            Some(Note::OpenAtMac) => {
                parts.push(tr("Open at the Mac"));
                Text::Joined(parts)
            }
            None => Text::Joined(parts),
        }
    };
    found.iter().map(detail).collect()
}

/// Each path by its directory's name, with as many of those above it as tell it from the others.
pub(crate) fn places(paths: &BTreeSet<String>) -> BTreeMap<String, String> {
    let parts: BTreeMap<_, Vec<_>> = paths
        .iter()
        .map(|path| (path, path.split('/').filter(|p| !p.is_empty()).collect()))
        .collect();
    let place = |path: &String, mine: &[&str]| {
        let told = |n: &usize| {
            let end = &mine[mine.len() - n..];
            let ends = |its: &[&str]| {
                its.len() >= *n
                    && end
                        .iter()
                        .zip(&its[its.len() - n..])
                        .all(|(a, b)| same(a, b))
            };
            !parts
                .iter()
                .any(|(other, its)| !same(other, path) && ends(its))
        };
        match (1..mine.len()).find(told) {
            Some(n) => mine[mine.len() - n..].join("/"),
            None => short(path),
        }
    };
    parts
        .iter()
        .map(|(path, mine)| ((*path).clone(), place(path, mine)))
        .collect()
}

/// The path with the Mac's home directory as `~`.
pub(crate) fn short(path: &str) -> String {
    let below = path.strip_prefix("/Users/").and_then(|rest| {
        let user = rest.find('/').unwrap_or(rest.len());
        (user > 0).then(|| &rest[user..])
    });
    below.map_or_else(|| path.to_owned(), |below| format!("~{below}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_told_apart() {
        let paths = [
            "/src/shop",
            "/Users/me/shop",
            "/Users/me/notes",
            "/shop",
            "/",
        ];
        let places = places(&paths.map(str::to_owned).into());
        let said: Vec<_> = paths.iter().map(|path| &*places[*path]).collect();
        // One whose whole path is needed is written as a path.
        assert_eq!(said, ["/src/shop", "me/shop", "notes", "/shop", "/"]);
        let deep = ["/Users/me/a/x/api", "/Users/me/b/x/api"].map(str::to_owned);
        assert!(
            super::places(&deep.into())
                .into_values()
                .eq(["a/x/api", "b/x/api"])
        );
        // A folder made in the Finder has the marks of its letters as characters of their own.
        let marks = ["/Users/me/a/カ\u{3099}イト\u{3099}", "/Users/me/b/ガイド"].map(str::to_owned);
        let said = super::places(&marks.into()).into_values();
        assert!(said.eq(["a/カ\u{3099}イト\u{3099}", "b/ガイド"]));
        assert_eq!(short("/Users/me"), "~");
        assert_eq!(short("/Users//x"), "/Users//x");
        assert_eq!(short("/Users/me/x"), "~/x");
    }
}
