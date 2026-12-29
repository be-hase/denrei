//! The images in the composer. The app holds them and uploads them; the rules here only need to
//! know which are there.

use serde::{Deserialize, Serialize};

/// The most an instruction takes.
const MOST: usize = 6;

/// The images an instruction was sent with: those in the composer they came from.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Uploaded(Vec<String>);

/// Each image's own id, and the Mac's once it is uploaded.
#[derive(Debug, Default, Deserialize)]
#[serde(from = "Vec<(String, Option<String>)>")]
pub(crate) struct Images {
    there: Vec<(String, Option<String>)>,
    changes: ImageChanges,
}

/// What the app does with them.
#[derive(Debug, Default, Serialize)]
pub(crate) struct ImageChanges {
    /// They were sent: they go.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clear: Vec<String>,
    /// The Mac took these uploads and then dropped them: they are in the composer again, and are
    /// uploaded anew when they are sent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub put_back: Vec<String>,
    /// Written for the session before it was here: they go to its composer as they are.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub take: Vec<String>,
    /// All there are uploaded anew when they are sent.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub forget: bool,
}

impl ImageChanges {
    pub fn is_empty(&self) -> bool {
        self.clear.is_empty() && self.put_back.is_empty() && self.take.is_empty() && !self.forget
    }
}

impl From<Vec<(String, Option<String>)>> for Images {
    fn from(there: Vec<(String, Option<String>)>) -> Self {
        Self {
            there,
            changes: ImageChanges::default(),
        }
    }
}

impl Images {
    pub fn is_empty(&self) -> bool {
        self.there.is_empty()
    }

    /// The Mac's ids of those it has.
    pub fn uploaded(&self) -> impl Iterator<Item = &String> {
        self.there.iter().filter_map(|(_, upload)| upload.as_ref())
    }

    /// Those `sent` has are there (without it, none), and no other.
    pub fn unchanged_since(&self, sent: Option<&Uploaded>) -> bool {
        let sent = sent.map_or(&[][..], |s| &s.0);
        self.there.iter().all(|(id, _)| sent.contains(id))
            && sent
                .iter()
                .all(|id| self.there.iter().any(|(there, _)| there == id))
    }

    pub fn clear(&mut self, sent: Uploaded) {
        self.there.retain(|(id, _)| !sent.0.contains(id));
        self.changes.clear.extend(sent.0);
    }

    pub fn take(&mut self, given: Vec<String>) {
        self.there.extend(given.iter().map(|id| (id.clone(), None)));
        self.changes.take.extend(given);
    }

    pub fn forget(&mut self) {
        for (_, upload) in &mut self.there {
            *upload = None;
        }
        self.changes.forget = true;
    }

    /// How many of these aren't here any more.
    fn gone(&self, uploads: &[String]) -> usize {
        let gone = uploads.iter();
        gone.filter(|id| !self.uploaded().any(|there| there == *id))
            .count()
    }

    pub fn room_for(&self, uploads: &[String]) -> bool {
        self.gone(uploads) <= MOST.saturating_sub(self.there.len())
    }

    pub fn put_back(&mut self, uploads: &[String]) {
        let gone = self.gone(uploads);
        for (_, upload) in &mut self.there {
            if upload.as_ref().is_some_and(|id| uploads.contains(id)) {
                *upload = None;
            }
        }
        // Their own ids are up to the app.
        self.there.extend((0..gone).map(|_| (String::new(), None)));
        self.changes.put_back.extend_from_slice(uploads);
    }

    pub fn into_changes(self) -> ImageChanges {
        self.changes
    }
}
