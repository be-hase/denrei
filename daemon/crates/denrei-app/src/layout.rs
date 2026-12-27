//! How a session's timeline is laid out (docs/spec/07-ios-app.md#session): tool calls next to each
//! other share one box, the same notice said again in a row shows once with a count, the tool calls
//! of a turn that ended with a reply fold into one line, and so do those next to each other in a
//! turn that runs, but for the one that runs now.
//!
//! An entry says how many of the rows it takes, one entry after the other. So what changes in one
//! turn changes nothing of the others.

use std::collections::{HashSet, VecDeque};
use std::ops::Range;

use serde::Serialize;

use crate::rows::{Kept, KeptKind};
use crate::text::{Text, composed};

/// Fewer tool calls aren't folded: their line would say no less than they do.
const FOLD_FROM: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Entry {
    /// An instruction, a reply, or what a command said.
    Row,
    /// The same notice, said that many times in a row.
    Notice(usize),
    /// Tool calls next to each other.
    Tools(usize),
    Fold(Box<Fold>),
}

/// Tool calls in one line: a turn's that ended with a reply, with the text between them, or
/// finished ones next to each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Fold {
    /// The line of a running turn's isn't the one the turn gets at its end, which starts closed.
    id: String,
    tools: usize,
    /// The files its edits changed.
    files: usize,
    added: usize,
    removed: usize,
    failed: usize,
    denied: usize,
    /// What it shows when it is open.
    holds: Vec<Entry>,
}

impl Entry {
    fn rows(&self) -> usize {
        match self {
            Self::Row => 1,
            Self::Notice(rows) | Self::Tools(rows) => *rows,
            Self::Fold(fold) => fold.holds.iter().map(Self::rows).sum(),
        }
    }
}

/// Other entries in place of `gone` of them, from `at` on.
#[derive(Debug, Serialize)]
pub(crate) struct Splice {
    at: usize,
    gone: usize,
    then: Vec<Entry>,
}

/// What became of the rows since they were laid out.
#[derive(Debug, Default)]
pub(crate) struct Touched {
    /// So many went from the start.
    pub dropped: usize,
    /// The first that is another now, or isn't there any more.
    pub from: Option<usize>,
}

impl Touched {
    pub fn at(&mut self, i: usize) {
        self.from = Some(self.from.map_or(i, |from| from.min(i)));
    }

    pub fn drop(&mut self, rows: usize) {
        self.dropped += rows;
        self.from = self.from.map(|from| from.saturating_sub(rows));
    }
}

#[derive(Default)]
pub(crate) struct Layout {
    entries: Vec<Entry>,
    /// The tool calls whose details show, which don't fold away from under the reader while the
    /// turn runs; and the folds that are open, where they show anyway.
    open: HashSet<String>,
    opened: bool,
    running: bool,
}

type Rows = VecDeque<Kept>;

impl Layout {
    pub fn opens(&mut self, open: HashSet<String>) {
        self.opened |= open != self.open;
        self.open = open;
    }

    /// Takes the rows as they are now. `running`: the last turn hasn't ended.
    pub fn lay(&mut self, rows: &Rows, touched: Touched, running: bool) -> Vec<Splice> {
        let mut splices = Vec::new();
        let mut from = touched.from.map(|from| turn_of(rows, from));
        if running != self.running {
            let last = turn_of(rows, rows.len());
            from = Some(from.map_or(last, |from| from.min(last)));
        }
        if self.opened {
            from = Some(0);
        }
        (self.running, self.opened) = (running, false);
        if touched.dropped > 0 {
            // The turn that begins the timeline now lost its start.
            let first = turn_end(rows, 0);
            if from.is_some_and(|from| from <= first) || first == rows.len() {
                splices.extend(self.put(rows, 0..rows.len(), self.entries.len()));
                from = None;
            } else {
                let gone = self.taking(touched.dropped + first);
                splices.extend(self.put(rows, 0..first, gone));
            }
        }
        if let Some(from) = from {
            let at = self.taking(from);
            let gone = self.entries.len() - at;
            splices.extend(self.put_at(rows, at, from..rows.len(), gone));
        }
        debug_assert_eq!(self.entries, self.laid(rows, 0..rows.len()));
        splices
    }

    /// How many entries take the first `rows`.
    fn taking(&self, rows: usize) -> usize {
        let mut taken = 0;
        self.entries
            .iter()
            .take_while(|entry| {
                taken += entry.rows();
                taken <= rows
            })
            .count()
    }

    fn put(&mut self, rows: &Rows, turns: Range<usize>, gone: usize) -> Option<Splice> {
        self.put_at(rows, 0, turns, gone)
    }

    /// Lays out `turns`, in place of `gone` entries from `at` on. None when they are the same.
    fn put_at(
        &mut self,
        rows: &Rows,
        at: usize,
        turns: Range<usize>,
        gone: usize,
    ) -> Option<Splice> {
        let mut then = self.laid(rows, turns);
        let was = &self.entries[at..at + gone];
        let same = was.iter().zip(&then).take_while(|(a, b)| a == b).count();
        let after = was[same..]
            .iter()
            .rev()
            .zip(then[same..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        then.truncate(then.len() - after);
        let then = then.split_off(same);
        let (at, gone) = (at + same, gone - same - after);
        if gone == 0 && then.is_empty() {
            return None;
        }
        self.entries.splice(at..at + gone, then.iter().cloned());
        Some(Splice { at, gone, then })
    }

    /// The entries of the turns in `rows[turns]`.
    fn laid(&self, rows: &Rows, turns: Range<usize>) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut start = turns.start;
        while start < turns.end {
            let end = turn_end(rows, start);
            let runs = self.running && end == rows.len();
            match foldable(rows, start..end).filter(|_| !runs) {
                Some(span) => {
                    out.extend(group(rows, start..span.start));
                    out.push(fold("fold-", rows, span.clone()));
                    out.extend(group(rows, span.end..end));
                }
                None => {
                    let mut at = start;
                    for entry in group(rows, start..end) {
                        let taken = entry.rows();
                        if let Entry::Tools(_) = entry {
                            self.fold_run(rows, at..at + taken, &mut out);
                        } else {
                            out.push(entry);
                        }
                        at += taken;
                    }
                }
            }
            start = end;
        }
        out
    }

    /// Tool calls next to each other, with those that have finished folded into one line when there
    /// are enough of them. From the first that still runs or is open, they stay as rows.
    fn fold_run(&self, rows: &Rows, span: Range<usize>, out: &mut Vec<Entry>) {
        let shown = self.open.contains(&format!("run-{}", rows[span.start].id));
        let done = rows
            .range(span.clone())
            .take_while(|row| !row.kind.runs() && (shown || !self.open.contains(&row.id)))
            .count();
        let mut left = span.len();
        if done >= FOLD_FROM {
            out.push(fold("run-", rows, span.start..span.start + done));
            left -= done;
        }
        if left > 0 {
            out.push(Entry::Tools(left));
        }
    }
}

/// Where the turn after the one that begins at `start` does: one starts at each instruction.
fn turn_end(rows: &Rows, start: usize) -> usize {
    (start + 1..rows.len())
        .find(|&i| matches!(rows[i].kind, KeptKind::User))
        .unwrap_or(rows.len())
}

/// Where the turn that a change of row `i` changes begins: the one before it, for an instruction.
fn turn_of(rows: &Rows, i: usize) -> usize {
    (1..i.min(rows.len()))
        .rev()
        .find(|&i| matches!(rows[i].kind, KeptKind::User))
        .unwrap_or(0)
}

/// The part of a turn that folds: from its first tool call to its last, when it has enough of them
/// and nothing between them that has to stay in view (the reply, a warning). One with no final reply
/// after them, as when it was stopped, has nothing that stands for them: it stays as it was while it
/// ran.
fn foldable(rows: &Rows, turn: Range<usize>) -> Option<Range<usize>> {
    let tool = |i: &usize| matches!(rows[*i].kind, KeptKind::Tool { .. });
    let replies = |kind: &KeptKind| matches!(kind, KeptKind::Assistant { last: true, .. });
    if turn.clone().filter(tool).count() < FOLD_FROM {
        return None;
    }
    let first = turn.clone().find(tool)?;
    let last = turn.clone().rev().find(tool)?;
    let answered = rows.range(last..turn.end).any(|row| replies(&row.kind));
    let folds = rows.range(first..=last).all(|row| match &row.kind {
        KeptKind::Tool { .. } => true,
        KeptKind::Assistant { last, .. } => !last,
        KeptKind::Notice { level, .. } => level == "info",
        _ => false,
    });
    (answered && folds).then_some(first..last + 1)
}

/// Entries for rows that don't fold.
fn group(rows: &Rows, span: Range<usize>) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut said: Option<(&Text, &String)> = None;
    for row in rows.range(span) {
        let now = match &row.kind {
            KeptKind::Notice { text, level } => Some((text, level)),
            _ => None,
        };
        let again = said
            .zip(now)
            .is_some_and(|(was, now)| was.0.same(now.0) && was.1 == now.1);
        match (&row.kind, out.last_mut()) {
            (KeptKind::Tool { .. }, Some(Entry::Tools(tools))) => *tools += 1,
            (KeptKind::Tool { .. }, _) => out.push(Entry::Tools(1)),
            (KeptKind::Notice { .. }, Some(Entry::Notice(times))) if again => *times += 1,
            (KeptKind::Notice { .. }, _) => out.push(Entry::Notice(1)),
            _ => out.push(Entry::Row),
        }
        said = now;
    }
    out
}

fn fold(prefix: &str, rows: &Rows, span: Range<usize>) -> Entry {
    let mut fold = Fold {
        id: format!("{prefix}{}", rows[span.start].id),
        tools: 0,
        files: 0,
        added: 0,
        removed: 0,
        failed: 0,
        denied: 0,
        holds: group(rows, span.clone()),
    };
    let mut files = HashSet::new();
    for row in rows.range(span) {
        let KeptKind::Tool {
            ok, denied, edit, ..
        } = &row.kind
        else {
            continue;
        };
        fold.tools += 1;
        if *denied {
            fold.denied += 1;
        } else if *ok == Some(false) {
            fold.failed += 1;
        }
        if let Some(edit) = edit {
            fold.added += edit.added;
            fold.removed += edit.removed;
            files.insert(composed(&edit.about));
        }
    }
    fold.files = files.len();
    Entry::Fold(Box::new(fold))
}

/// What a diff changes.
pub(crate) struct Edit {
    /// What its call is about: a file.
    about: String,
    added: usize,
    removed: usize,
}

impl Edit {
    pub fn new(about: &str, diff: &str) -> Self {
        let lines = |sign: &str, file: &str| {
            diff.split('\n')
                .filter(|line| line.starts_with(sign) && !line.starts_with(file))
                .count()
        };
        Self {
            about: about.to_owned(),
            added: lines("+", "+++"),
            removed: lines("-", "---"),
        }
    }
}
