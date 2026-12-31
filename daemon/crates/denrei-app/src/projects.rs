//! The projects that sessions belong to: the directories their agents work in.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::ends::{places, short};
use crate::session::{CODEX_WORKTREES, home};
use crate::text::composed;

/// The project of a session.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Project {
    /// The same for the same directory: in any worktree an agent made of it, and below the home
    /// directory on another Mac.
    key: String,
    /// The directory's name, with as many of those above it as tell it from the others.
    name: String,
}

/// The project of each working directory.
pub(crate) fn projects(cwds: &[String]) -> Vec<Project> {
    let homes: Vec<_> = cwds.iter().map(|cwd| Home::of(cwd)).collect();
    let known: BTreeSet<_> = homes.iter().filter_map(Home::known).collect();
    let keys: Vec<_> = homes.iter().map(|home| home.among(&known)).collect();
    let names = places(&keys.iter().cloned().collect());
    keys.into_iter()
        .map(|key| Project {
            name: names[&key].clone(),
            key,
        })
        .collect()
}

/// The directory that a working directory stands for.
enum Home {
    Known(String),
    /// In a worktree Codex made: its path has the repository's name, not where that is.
    Named(String),
}

impl Home {
    fn of(cwd: &str) -> Self {
        // Macs may write the same accented letter in two ways.
        let cwd = composed(cwd);
        let cwd = home(&cwd);
        let made = cwd.split_once(CODEX_WORKTREES);
        match made.and_then(|(_, worktree)| worktree.split_once('/')) {
            Some((_, named)) => Self::Named(named.to_owned()),
            None => Self::Known(short(&cwd)),
        }
    }

    fn known(&self) -> Option<&str> {
        match self {
            Self::Known(path) => Some(path),
            Self::Named(_) => None,
        }
    }

    /// Of a worktree, the one directory of that name among those `known`; its name when there is
    /// none, or more than one.
    fn among(&self, known: &BTreeSet<&str>) -> String {
        let named = match self {
            Self::Known(path) => return path.clone(),
            Self::Named(named) => named,
        };
        let mut its = known.iter().filter(|path| {
            path.strip_suffix(named.as_str())
                .is_some_and(|above| above.ends_with('/'))
        });
        match (its.next(), its.next()) {
            (Some(one), None) => (*one).to_owned(),
            _ => named.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_the_directory_on_any_mac() {
        let cwds = [
            "/Users/me/src/shop",
            "/Users/me/src/shop/.claude/worktrees/calm-river",
            "/Users/other/src/shop",
            "/Users/me/work/api",
            "/Users/me/src/api",
        ];
        let found = projects(&cwds.map(str::to_owned));
        let said: Vec<_> = found.iter().map(|p| (&*p.key, &*p.name)).collect();
        assert_eq!(
            said,
            [
                ("~/src/shop", "shop"),
                ("~/src/shop", "shop"),
                ("~/src/shop", "shop"),
                ("~/work/api", "work/api"),
                ("~/src/api", "src/api"),
            ]
        );
    }

    fn said(cwds: &[&str]) -> Vec<(String, String)> {
        let cwds: Vec<_> = cwds.iter().map(|cwd| (*cwd).to_owned()).collect();
        let found = projects(&cwds).into_iter();
        found.map(|p| (p.key, p.name)).collect()
    }

    #[test]
    fn a_worktree_of_codex_goes_by_its_repository_name() {
        let (one, other) = (
            "/Users/me/.codex/worktrees/ab12/shop",
            "/Users/me/.codex/worktrees/cd34/shop",
        );
        let pair = |key: &str, name: &str| (key.to_owned(), name.to_owned());
        let shop = pair("~/src/shop", "shop");
        assert_eq!(
            said(&[one, "/Users/me/src/shop", other]),
            [shop.clone(), shop.clone(), shop.clone()]
        );
        // Claude Code made a worktree in it.
        let inner = format!("{one}/.claude/worktrees/calm-river");
        assert_eq!(said(&[&inner, "/Users/me/src/shop"])[0], shop);
        // The repository isn't in the list: its worktrees are together.
        let alone = pair("shop", "shop");
        assert_eq!(
            said(&[one, "/Users/me/src/workshop", other]),
            [alone.clone(), pair("~/src/workshop", "workshop"), alone]
        );
        // Two could be it.
        let found = said(&[one, "/Users/me/src/shop", "/Users/me/old/shop"]);
        assert_eq!(found[0], pair("shop", "shop"));
        assert_eq!(found[1], pair("~/src/shop", "src/shop"));
    }

    #[test]
    fn an_accent_is_the_same_however_it_is_written() {
        let found = said(&["/Users/me/caf\u{e9}", "/Users/me/cafe\u{301}"]);
        assert_eq!(found[0], found[1]);
    }
}
