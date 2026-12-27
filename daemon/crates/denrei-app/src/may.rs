//! What a device may do with a session, and what the user is told of that.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::event::{AtMac, Summary, turn};
use crate::launches::Launches;
use crate::session::{CLAUDE_WORKTREES, CODEX_WORKTREES, Session};
use crate::settings::{Catalog, Choice};
use crate::text::{Text, same, tr};

const CLAUDE: &str = "claude";
const CODEX: &str = "codex";

/// What the app knows of the Mac beside its messages.
#[derive(Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Mac {
    pub online: bool,
    /// The agents whose conversations it resumes.
    resumes: BTreeSet<String>,
    /// What it said it takes, for each agent it did.
    catalogs: BTreeMap<String, Catalog>,
    #[serde(default)]
    defaults: Vec<Unchosen>,
}

/// What an agent runs with when nothing is chosen, as the Mac last said.
#[derive(PartialEq, Eq, Deserialize)]
struct Unchosen {
    agent: String,
    /// None: wherever.
    path: Option<String>,
    /// None when it couldn't say.
    runs: Option<Choice>,
}

impl Mac {
    /// It said what it takes for `agent`, and doesn't resume its conversations.
    pub fn cannot_resume(&self, agent: &str) -> bool {
        self.catalogs.contains_key(agent) && !self.resumes(agent)
    }

    pub fn resumes(&self, agent: &str) -> bool {
        self.resumes.contains(agent)
    }

    pub fn catalog(&self, agent: &str) -> Option<&Catalog> {
        self.catalogs.get(agent)
    }

    fn unchosen(&self, agent: &str, path: Option<&str>) -> Option<&Unchosen> {
        let mut said = self.defaults.iter();
        said.find(|d| {
            d.agent == agent
                && match (&d.path, path) {
                    (Some(one), Some(other)) => same(one, other),
                    (one, other) => one.is_none() && other.is_none(),
                }
        })
    }

    /// Never what it said of another place: a project may be set up to ask about more.
    pub fn defaults(&self, agent: &str, path: Option<&str>) -> Option<&Choice> {
        self.unchosen(agent, path)?.runs.as_ref()
    }

    /// It is still to say what `agent` runs with in `path`, and may.
    pub fn awaits_defaults(&self, agent: &str, path: Option<&str>) -> bool {
        self.online && self.unchosen(agent, path).is_none()
    }
}

/// Where a session is in the list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    NeedsYou,
    Running,
    #[default]
    Idle,
    Ended,
}

impl Section {
    pub fn of(s: &Summary) -> Self {
        // Closed, or not used from devices any more.
        if s.closed() || !s.rc() {
            return Self::Ended;
        }
        match (s.turn(), s.at_mac()) {
            (turn::AWAITING_APPROVAL, _) => Self::NeedsYou,
            (turn::RUNNING | turn::STOPPING, _) => Self::Running,
            // A turn of what has it at the Mac, which isn't the session's.
            (_, Some(AtMac::Waiting)) => Self::NeedsYou,
            (_, Some(AtMac::Busy)) => Self::Running,
            _ => Self::Idle,
        }
    }
}

/// How `command` opens the conversation at the Mac.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Opening {
    /// It goes on there.
    #[default]
    There,
    /// There too, at the same time: a Codex thread on the app-server the terminal uses.
    Besides,
    /// There once it has been ended here: denrei for Mac 0.1.4 and older.
    OnceEnded,
}

/// Where `/clear` and `/new` start the new session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
struct Fresh {
    path: String,
    worktree: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct May {
    /// The id of the agent's conversation, which `resume` takes.
    pub conversation: Option<String>,
    /// Something at the Mac has it: the Mac queues instructions meanwhile.
    pub open_at_mac: bool,
    /// Another Codex at the Mac has its thread: this device can go on in a copy.
    pub copy: bool,
    /// Its Codex thread is archived: nothing goes on in it until it is taken out.
    pub archived: bool,
    /// It ended here, and something at the Mac may still have it.
    pub maybe_open_at_mac: bool,

    /// It is launched and still runs.
    pub end: bool,
    /// The launch that ends then. None when this device doesn't know it: the session is ended.
    pub launch: Option<String>,
    /// What its launch started couldn't be stopped, and no stop since was told.
    pub stop_failed: bool,
    /// Ending it stops nothing at the Mac: something else there has the conversation.
    pub stays_at_mac: bool,
    /// Ending it stops or loses something, or it goes on at the Mac: it asks first.
    pub end_asks: bool,
    /// What that says, each on a line.
    end_says: Vec<Text>,
    /// It is attached at the Mac (denrei for Mac 0.1.4 and older): a device disconnects it instead.
    disconnect: bool,
    /// What that says. Always there, as `end_says` is: it may be on the screen when the session
    /// closes.
    disconnect_says: Option<Text>,
    /// It is in Ended, and End doesn't apply to it.
    resume: bool,
    /// For one in Ended, in place of what it does.
    ended_says: Option<Text>,

    /// It has settings to change.
    settings: bool,
    /// It takes them in place, during a turn too: Claude Code that the Mac's denrei runs.
    pub settings_anytime: bool,
    /// Why they can't be changed now.
    settings_blocked: Option<Text>,

    /// The command that opens its conversation in a terminal at the Mac.
    command: Option<String>,
    opening: Opening,
    fresh: Fresh,
}

/// `id`: the session, which is `agent:conversation`.
pub(crate) fn may(id: &str, session: &Session, launches: &Launches, mac: &Mac) -> May {
    let s = session.summary();
    let agent = s.agent();
    let launched = s.surface() == "launched";
    let live = Section::of(s) != Section::Ended;
    let held = s.held();
    let launch = launches.of(id);
    let cannot_resume = mac.cannot_resume(agent);
    let conversation = Some(agent)
        .filter(|agent| [CLAUDE, CODEX].contains(agent))
        .and_then(|agent| id.strip_prefix(agent)?.strip_prefix(':'))
        .filter(|id| !id.is_empty());

    let stop_failed = s
        .launch_id()
        .or(launch)
        .is_some_and(|id| launches.stop_failed(id));
    let end = launched
        && !s.closed()
        // Its stop failed: End tries again.
        && (stop_failed
            // A Mac that runs device sessions itself ends the launch with the session.
            || (s.rc() || held.is_none() && !mac.resumes(agent))
                // Once its launch has ended, it is on its way out.
                && s.launch_id()
                    .and_then(|id| launches.active(id))
                    .or_else(|| launches.active(launch?))
                    .unwrap_or(true));

    let open_at_mac = held == Some("mac") && live;
    let copy = agent == CODEX && live && s.mac_copies();
    // Work of its own runs: what was started at the Mac goes on there.
    let runs = |by_mac: bool| {
        s.background()
            .any(|(kind, by)| kind != "schedule" && by == by_mac)
    };
    let turn_runs = s.turn() != turn::IDLE;
    let own_work = turn_runs && !s.turn_at_mac() || s.has_subagents() || runs(false);
    let stays_at_mac = live
        && !stop_failed
        && (open_at_mac || !own_work && (copy || turn_runs && s.turn_at_mac() || runs(true)));
    // Something is scheduled in it, which runs only while it is open.
    let scheduled = s.background().any(|(kind, _)| kind == "schedule");

    let end_says = {
        let mut says = if stays_at_mac {
            vec![tr(
                "This session ends here, and its conversation stays open at the Mac.",
            )]
        } else {
            vec![
                if own_work {
                    tr("Its agent stops on the Mac, and the work under way is interrupted.")
                } else {
                    tr("Its agent stops on the Mac.")
                },
                if cannot_resume {
                    tr("The conversation stays, and you can continue it at the Mac.")
                } else {
                    tr("The conversation stays, and you can resume it at any time.")
                },
            ]
        };
        if scheduled && !open_at_mac {
            says.push(tr("What is scheduled in it won't run while it's ended."));
        }
        if s.queue() > 0 {
            says.push(tr("Instructions still waiting are discarded."));
        }
        says
    };

    let maybe_open_at_mac = !live && !s.closed() && (held == Some("mac") || !launched);
    let ended_says = (!live).then(|| {
        if end {
            tr("Its agent may still be running on the Mac. End the session to stop it.")
        } else if maybe_open_at_mac {
            tr("This session has ended here. It may still be open at the Mac.")
        } else if cannot_resume {
            tr("This session has ended. Update Denrei for Mac to resume it here.")
        } else {
            tr("This session has ended.")
        }
    });
    let disconnect = !launched && live;
    let disconnect_says = if cannot_resume {
        tr(
            "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac, update Denrei for Mac, and resume it here.",
        )
    } else {
        tr(
            "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac and resume it here.",
        )
    };

    let settings_anytime = agent == CLAUDE && held.is_some();
    let settings_blocked = if !mac.online {
        Some(tr(
            "Settings can be changed only while connected to the Mac.",
        ))
    } else if !s.rc() {
        Some(tr("This session has ended."))
    } else if s.restarting() {
        Some(tr("The session is restarting with the new settings."))
    } else if settings_anytime {
        None
    } else if session.asks() || s.turn() == turn::AWAITING_APPROVAL {
        Some(tr(
            "An approval is waiting. Settings can be changed once it is answered and the turn has ended.",
        ))
    } else if turn_runs {
        Some(tr(
            "A turn is running. Settings can be changed once it has ended.",
        ))
    } else {
        None
    };

    let hint = s.attach_hint().filter(|hint| !hint.is_empty());
    let command = match (held, conversation) {
        (Some(held), Some(id)) if agent == CLAUDE && launched => {
            // Open there already, or held by a process left from before a restart: nothing opens
            // it.
            if held == "mac" || held == "leftover" || !turn_runs && session.rows.unbegun() {
                None
            } else if end {
                // The Mac's denrei hands the conversation over, whatever it is doing.
                Some(format!("denrei resume {id}"))
            } else if held == "released" && mac.online {
                Some(hint.map_or_else(|| format!("claude --resume {id}"), str::to_owned))
            } else {
                None
            }
        }
        (Some(_), None) if agent == CLAUDE && launched => None,
        _ => hint.map(str::to_owned),
    };
    let opening = if agent != CODEX {
        Opening::There
    } else if mac.resumes(CODEX) {
        Opening::Besides
    } else if mac.catalogs.contains_key(CODEX) {
        Opening::OnceEnded
    } else {
        Opening::There
    };

    May {
        conversation: conversation.map(str::to_owned),
        open_at_mac,
        copy,
        archived: s.archived() && live,
        maybe_open_at_mac,
        end,
        launch: s
            .launch_id()
            .or_else(|| launches.to_end(id))
            .map(str::to_owned),
        stop_failed,
        stays_at_mac,
        end_asks: s.queue() > 0
            || cannot_resume
            || !live
            || stop_failed
            || stays_at_mac
            || own_work
            || scheduled,
        end_says,
        disconnect,
        disconnect_says: Some(disconnect_says),
        resume: !live && conversation.is_some() && mac.resumes(agent) && !end,
        ended_says,
        settings: launched && live,
        settings_anytime,
        settings_blocked,
        command,
        opening,
        fresh: fresh(s, launch, launches),
    }
}

/// The directory, and whether in a new worktree. Nothing is launched in a worktree an agent made.
fn fresh(s: &Summary, launch: Option<&str>, launches: &Launches) -> Fresh {
    let cwd = s.cwd();
    let place = s
        .launch_id()
        .and_then(|id| launches.place(id))
        .or_else(|| launches.place(launch?));
    let worktree = place.is_some_and(|(_, worktree)| worktree)
        || cwd.contains(CLAUDE_WORKTREES)
        || cwd.contains(CODEX_WORKTREES);
    let path = match place {
        _ if !worktree => cwd,
        Some((path, _)) => path,
        None => cwd.split(CLAUDE_WORKTREES).next().unwrap_or(cwd),
    };
    Fresh {
        path: path.to_owned(),
        worktree,
    }
}
