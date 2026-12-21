// SPDX-License-Identifier: AGPL-3.0-only
//! Public workspaces from the desktop's own panel: what the desktop asks
//! the host ([`WorkspaceRequest`]) and what the host answers
//! ([`WorkspaceReply`]). The same types travel two ways:
//!
//! - On the owner's SSH connection, inside the guest protocol: the ask as
//!   `HostAction::Workspaces`, the answer as `Request::Workspaces`, both
//!   JSON (backend `guest_protocol`, protocol 48).
//! - For a browser, between the desktop and the host's relay only: the ask
//!   as `Control::HostRequest(HostRequest::Workspaces)`, the answer as
//!   `Control::HostAnswer(HostAnswer::Workspaces)`, on a connection whose
//!   relay offered [`crate::control::Capability::HOST_WORKSPACES`]. A client
//!   never sends either and never sees one.
//!
//! The desktop only asks. The host acts: it reads the account store, runs
//! the guest's own `tar` and `upload` helpers, and confirms a publish, an
//! unpublish and an address change on its own screen first (the owner's
//! SSH terminal, or a host confirmation in the asking browser). The desktop
//! is untrusted: every field is checked again on the host.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// Rows of a listing; more do not decode.
pub const MAX_ROWS: usize = 24;
/// Lines of a finished ask's text; more do not decode.
pub const MAX_LINES: usize = 40;
/// One line of text, in characters.
pub const MAX_LINE: usize = 240;
/// A search query or a description, in characters.
pub const MAX_TEXT: usize = 200;
/// A handle, a name, a reference, an address or a home directory.
pub const MAX_NAME: usize = 120;
/// Tools a publish declares, or a row needs; more do not decode.
pub const MAX_TOOLS: usize = 24;

/// One ask from the desktop's panel. `serial` comes back on every answer,
/// so the panel drops the answers of an ask it no longer waits for.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRequest {
    pub serial: u32,
    pub ask: WorkspaceAsk,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WorkspaceAsk {
    /// `workspace search WORDS`.
    Search { query: String },
    /// `workspace list`: the account's own public workspaces.
    Own,
    /// `workspace names`: the account's VM addresses.
    Names,
    /// `workspace fork HANDLE/NAME [DIR]`; an empty `directory` takes the
    /// default, `forks/HANDLE--NAME`.
    Fork { reference: String, directory: String },
    /// `workspace publish DIR NAME [--tools a,b] [--with-history]
    /// [DESCRIPTION]`. The host asks the owner first.
    Publish { directory: String, name: String, description: String, #[serde(deserialize_with = "bounded_tools")] tools: Vec<String>, history: bool },
    /// `workspace unpublish NAME`. The host asks the owner first.
    Unpublish { name: String },
    /// `workspace name add NAME [SIDE-VM]`; an empty `side` is the
    /// desktop. The host asks the owner first.
    AddName { name: String, side: String },
    /// `workspace name remove NAME`. The host asks the owner first.
    RemoveName { name: String },
}

/// The host's answer to the ask with `serial`. Serial 0 is the host's own
/// word, not an answer ([`WorkspaceAnswer::Offered`]).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceReply {
    pub serial: u32,
    pub answer: WorkspaceAnswer,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WorkspaceAnswer {
    /// Whether this host answers the panel at all, told to the owner's
    /// desktop as its SSH session attaches.
    Offered(bool),
    /// Search results or the account's own public workspaces.
    Listing(#[serde(deserialize_with = "bounded_rows")] Vec<WorkspaceRow>),
    /// The account's VM addresses.
    Names(#[serde(deserialize_with = "bounded_addresses")] Vec<AddressRow>),
    /// One step of a fork or publish under way.
    Progress(String),
    /// The ask ran: whether it worked, and what the command would have
    /// printed, line by line. A fork that worked names the home directory
    /// it made (`fork`), for the panel's "Let agents run this fork's
    /// automation".
    Done {
        ok: bool,
        #[serde(deserialize_with = "bounded_lines")]
        lines: Vec<String>,
        fork: String,
    },
    /// Nothing ran: the owner said no on the host's screen, the dialog
    /// could not show, or the host refused before asking. One line why.
    Declined(String),
}

/// A public workspace as a listing shows it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRow {
    pub handle: String,
    pub name: String,
    pub description: String,
    /// Distinct accounts that forked it.
    pub forks: u64,
    pub files: u64,
    /// The kept snapshot's compressed size.
    pub bytes: u64,
    /// Declared tools, then tool files the filter found.
    #[serde(deserialize_with = "bounded_tools")]
    pub needs: Vec<String>,
}

/// A VM address: `ssh <address>@zydra.sh`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AddressRow {
    pub address: String,
    /// The Side-VM it reaches; empty for the desktop.
    pub side: String,
}

/// Reads at most `max` elements, growing the list as they arrive, so a
/// claimed count cannot make the decoder reserve memory.
struct Bounded<T> {
    max: usize,
    what: &'static str,
    item: core::marker::PhantomData<T>,
}

impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Bounded<T> {
    type Value = Vec<T>;

    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "at most {} {}", self.max, self.what)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            if items.len() == self.max {
                return Err(serde::de::Error::invalid_length(items.len() + 1, &self));
            }
            items.push(item);
        }
        Ok(items)
    }
}

fn bounded<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D, max: usize, what: &'static str) -> Result<Vec<T>, D::Error> {
    deserializer.deserialize_seq(Bounded { max, what, item: core::marker::PhantomData })
}

fn bounded_tools<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    bounded(deserializer, MAX_TOOLS, "tools")
}

fn bounded_rows<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<WorkspaceRow>, D::Error> {
    bounded(deserializer, MAX_ROWS, "rows")
}

fn bounded_addresses<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<AddressRow>, D::Error> {
    bounded(deserializer, MAX_ROWS, "addresses")
}

fn bounded_lines<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    bounded(deserializer, MAX_LINES, "lines")
}

/// One line of at most `max` characters, without control characters.
fn line(text: &str, max: usize) -> bool {
    text.chars().count() <= max && !text.chars().any(char::is_control)
}

/// A word: one line without spaces, at most [`MAX_NAME`] characters.
fn word(text: &str) -> bool {
    line(text, MAX_NAME) && !text.chars().any(char::is_whitespace)
}

impl WorkspaceRequest {
    /// Whether the ask keeps the limits above: names, directories and
    /// references are words, the query and description one line each, the
    /// tools words. The host refuses one that fails.
    pub fn is_consistent(&self) -> bool {
        match &self.ask {
            WorkspaceAsk::Search { query } => line(query, MAX_TEXT),
            WorkspaceAsk::Own | WorkspaceAsk::Names => true,
            WorkspaceAsk::Fork { reference, directory } => word(reference) && !reference.is_empty() && word(directory),
            WorkspaceAsk::Publish { directory, name, description, tools, .. } => {
                word(directory)
                    && !directory.is_empty()
                    && word(name)
                    && !name.is_empty()
                    && line(description, MAX_TEXT)
                    && tools.len() <= MAX_TOOLS
                    && tools.iter().all(|tool| word(tool) && !tool.is_empty() && !tool.contains(','))
            }
            WorkspaceAsk::Unpublish { name } | WorkspaceAsk::RemoveName { name } => word(name) && !name.is_empty(),
            WorkspaceAsk::AddName { name, side } => word(name) && !name.is_empty() && word(side),
        }
    }

    /// Whether the host asks the owner on its own screen before it runs:
    /// everything that changes what the account shows the world.
    pub fn needs_confirmation(&self) -> bool {
        matches!(self.ask, WorkspaceAsk::Publish { .. } | WorkspaceAsk::Unpublish { .. } | WorkspaceAsk::AddName { .. } | WorkspaceAsk::RemoveName { .. })
    }
}

impl WorkspaceReply {
    /// Whether the answer keeps the limits above. The desktop drops one
    /// that fails.
    pub fn is_consistent(&self) -> bool {
        match &self.answer {
            WorkspaceAnswer::Offered(_) => true,
            WorkspaceAnswer::Listing(rows) => {
                rows.len() <= MAX_ROWS
                    && rows.iter().all(|row| {
                        word(&row.handle)
                            && word(&row.name)
                            && line(&row.description, MAX_TEXT)
                            && row.needs.len() <= MAX_TOOLS
                            && row.needs.iter().all(|tool| line(tool, MAX_NAME))
                    })
            }
            WorkspaceAnswer::Names(rows) => rows.len() <= MAX_ROWS && rows.iter().all(|row| word(&row.address) && word(&row.side)),
            WorkspaceAnswer::Progress(text) | WorkspaceAnswer::Declined(text) => line(text, MAX_LINE),
            WorkspaceAnswer::Done { lines, fork, .. } => lines.len() <= MAX_LINES && lines.iter().all(|text| line(text, MAX_LINE)) && word(fork),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    fn ask(ask: WorkspaceAsk) -> WorkspaceRequest {
        WorkspaceRequest { serial: 1, ask }
    }

    #[test]
    fn asks_keep_words_and_lines() {
        assert!(ask(WorkspaceAsk::Search { query: "mc mod".into() }).is_consistent());
        assert!(!ask(WorkspaceAsk::Search { query: "a\nb".into() }).is_consistent());
        assert!(ask(WorkspaceAsk::Fork { reference: "alice/mc".into(), directory: String::new() }).is_consistent());
        assert!(!ask(WorkspaceAsk::Fork { reference: "alice/mc".into(), directory: "a b".into() }).is_consistent());
        assert!(!ask(WorkspaceAsk::Fork { reference: String::new(), directory: String::new() }).is_consistent());
        let publish = |tools: Vec<String>, directory: &str| WorkspaceAsk::Publish { directory: directory.into(), name: "mc".into(), description: "A mod".into(), tools, history: false };
        assert!(ask(publish(vec!["jdk21".into()], "projects/mc")).is_consistent());
        assert!(!ask(publish(vec!["jdk21,gradle".into()], "projects/mc")).is_consistent(), "a tool name with a comma would split into two on the host");
        assert!(ask(publish(vec![], "--tools")).is_consistent(), "a dash word is a word here; the host's own checks refuse it");
        assert!(!ask(publish(vec![], "")).is_consistent());
        assert!(!ask(WorkspaceAsk::Unpublish { name: "x".repeat(MAX_NAME + 1) }).is_consistent());
        assert!(ask(WorkspaceAsk::AddName { name: "box".into(), side: String::new() }).is_consistent());
    }

    #[test]
    fn only_changes_the_world_sees_need_the_hosts_confirmation() {
        assert!(!ask(WorkspaceAsk::Search { query: String::new() }).needs_confirmation());
        assert!(!ask(WorkspaceAsk::Fork { reference: "a/b".into(), directory: String::new() }).needs_confirmation());
        assert!(!ask(WorkspaceAsk::Own).needs_confirmation());
        assert!(ask(WorkspaceAsk::Unpublish { name: "b".into() }).needs_confirmation());
        assert!(ask(WorkspaceAsk::RemoveName { name: "b".into() }).needs_confirmation());
        assert!(ask(WorkspaceAsk::AddName { name: "b".into(), side: String::new() }).needs_confirmation());
    }

    #[test]
    fn replies_keep_their_limits() {
        let row = WorkspaceRow { handle: "alice".into(), name: "mc".into(), description: "A mod".into(), forks: 3, files: 9, bytes: 1024, needs: vec!["jdk21".into()] };
        assert!(WorkspaceReply { serial: 2, answer: WorkspaceAnswer::Listing(vec![row.clone(); MAX_ROWS]) }.is_consistent());
        assert!(!WorkspaceReply { serial: 2, answer: WorkspaceAnswer::Listing(vec![row; MAX_ROWS + 1]) }.is_consistent());
        assert!(!WorkspaceReply { serial: 2, answer: WorkspaceAnswer::Progress("a\u{1b}[2J".into()) }.is_consistent());
        let done = WorkspaceAnswer::Done { ok: true, lines: vec!["Forked alice/mc".to_string()], fork: "forks/alice--mc".into() };
        assert!(WorkspaceReply { serial: 2, answer: done }.is_consistent());
    }
}
