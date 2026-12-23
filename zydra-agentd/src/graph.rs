// SPDX-License-Identifier: AGPL-3.0-only
//! The notes as a graph, for ZPKM's Brain (`zydra brain`): one node per
//! note in the folder (the notes `notes::Notes` lists), one link per pair of
//! notes that link to each other, by a `denote:` link or an Org `id:` link to
//! a heading or file of another note (its `:ID:` property).
//!
//! What the agent did shows too. A note tagged `feed` is the agent's: a job
//! run or a request's answer wrote it (`feed`, `requests`). Every note it
//! links to or names by identifier (its run log lists the notes a run read
//! or wrote) gets an `agent` link from it and counts as touched by the agent
//! when that note was last written.
//!
//! Links to notes that aren't in the folder are listed apart (`missing`),
//! never drawn.

use std::collections::HashMap;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use super::notes::{self, Notes, valid_id};

/// The tag of notes the agent wrote.
pub const AGENT_TAG: &str = "feed";

#[derive(Debug, Default, Serialize)]
pub struct Graph {
    pub notes: Vec<Node>,
    /// Each pair of linked notes once; `from` and `to` index `notes`.
    pub links: Vec<Link>,
    pub missing: Vec<Missing>,
}

#[derive(Debug, Serialize)]
pub struct Node {
    pub id: String,
    pub title: String,
    /// The file name's keywords, in written order.
    pub tags: Vec<String>,
    pub file: String,
    /// Links to and from other notes.
    pub degree: usize,
    /// The agent wrote it (tagged `feed`).
    pub agent: bool,
    /// When the agent last wrote or named it (Unix seconds, the agent's
    /// note's modification time).
    pub touched: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Denote,
    Id,
    /// From the agent's note to a note it linked to or named.
    Agent,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Link {
    pub from: usize,
    pub to: usize,
    pub kind: Kind,
}

/// A link whose target isn't a note in the folder: `to` is the Denote
/// identifier, or `id:` and the Org ID.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub from: String,
    pub to: String,
}

/// The `:ID:` properties in `text`.
fn org_ids(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let line = line.trim_start();
        let value = line.get(..4).filter(|key| key.eq_ignore_ascii_case(":ID:")).map(|_| line[4..].trim())?;
        (!value.is_empty() && !value.contains(char::is_whitespace)).then_some(value)
    })
}

/// The targets of `[[id:...]]` links in `text`, each once, in order.
fn id_links(text: &str) -> Vec<&str> {
    let mut targets: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("[[id:") {
        rest = &rest[at + 5..];
        let end = rest.find([']', '[', '\n']).unwrap_or(rest.len());
        let target = rest[..end].split("::").next().unwrap_or("").trim();
        if !target.is_empty() && !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// Every Denote identifier written in `text` on its own (no digit right
/// before or after), each once, in order.
fn named_ids(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut ids: Vec<&str> = Vec::new();
    let mut at = 0;
    while at + 15 <= bytes.len() {
        if bytes[at + 8] == b'T'
            && (at == 0 || !bytes[at - 1].is_ascii_digit())
            && bytes.get(at + 15).is_none_or(|next| !next.is_ascii_digit())
            && let Some(id) = text.get(at..at + 15).filter(|id| valid_id(id))
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
            at += 15;
        } else {
            at += 1;
        }
    }
    ids
}

impl Notes {
    /// The folder's notes and their links.
    pub fn graph(&self) -> Graph {
        struct Read {
            text: String,
            modified: Option<i64>,
        }
        let listed = self.list();
        let mut graph = Graph::default();
        let mut texts = Vec::with_capacity(listed.len());
        for (name, file) in listed {
            let text = self.read_text(&file, notes::MAX_SCAN).map(|(text, _)| text).unwrap_or_default();
            let modified = self
                .dir
                .join(&file)
                .symlink_metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .and_then(|since| i64::try_from(since.as_secs()).ok());
            let agent = name.tags.iter().any(|tag| tag == AGENT_TAG);
            graph.notes.push(Node { id: name.id.clone(), title: notes::title_of(&name, &text), tags: name.tags.clone(), file, degree: 0, agent, touched: None });
            texts.push(Read { text, modified });
        }
        let by_id: HashMap<&str, usize> = graph.notes.iter().enumerate().map(|(index, node)| (node.id.as_str(), index)).collect();
        let mut by_org_id: HashMap<&str, usize> = HashMap::new();
        for (index, read) in texts.iter().enumerate() {
            for id in org_ids(&read.text) {
                by_org_id.entry(id).or_insert(index);
            }
        }
        // Each unordered pair once; an agent's link wins over a plain one.
        let mut pairs: HashMap<(usize, usize), usize> = HashMap::new();
        let mut links: Vec<Link> = Vec::new();
        let mut missing: Vec<Missing> = Vec::new();
        let mut touched: Vec<Option<i64>> = vec![None; graph.notes.len()];
        for (from, read) in texts.iter().enumerate() {
            let agent = graph.notes[from].agent;
            let mut targets: Vec<(usize, Kind)> = Vec::new();
            for id in notes::linked_ids(&read.text) {
                match by_id.get(id.as_str()) {
                    Some(&to) => targets.push((to, Kind::Denote)),
                    None => missing.push(Missing { from: graph.notes[from].id.clone(), to: id }),
                }
            }
            for id in id_links(&read.text) {
                match by_org_id.get(id) {
                    Some(&to) => targets.push((to, Kind::Id)),
                    None => missing.push(Missing { from: graph.notes[from].id.clone(), to: format!("id:{id}") }),
                }
            }
            if agent {
                targets.extend(named_ids(&read.text).into_iter().filter_map(|id| by_id.get(id)).map(|&to| (to, Kind::Agent)));
                touched[from] = touched[from].max(read.modified);
            }
            for (to, kind) in targets {
                if to == from {
                    continue;
                }
                let kind = if agent { Kind::Agent } else { kind };
                if agent {
                    touched[to] = touched[to].max(read.modified);
                }
                match pairs.get(&(from.min(to), from.max(to))) {
                    Some(&at) if kind == Kind::Agent => links[at].kind = Kind::Agent,
                    Some(_) => {}
                    None => {
                        pairs.insert((from.min(to), from.max(to)), links.len());
                        links.push(Link { from, to, kind });
                    }
                }
            }
        }
        for link in &links {
            graph.notes[link.from].degree += 1;
            graph.notes[link.to].degree += 1;
        }
        for (node, touched) in graph.notes.iter_mut().zip(touched) {
            node.touched = touched;
        }
        graph.links = links;
        graph.missing = missing;
        graph
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-graph-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn note(dir: &Path, file: &str, text: &str) {
        std::fs::write(dir.join(file), text).unwrap();
    }

    fn index(graph: &Graph, id: &str) -> usize {
        graph.notes.iter().position(|node| node.id == id).unwrap_or_else(|| panic!("{id} is a node"))
    }

    fn linked(graph: &Graph, a: &str, b: &str) -> Option<Kind> {
        let (a, b) = (index(graph, a), index(graph, b));
        graph.links.iter().find(|link| (link.from, link.to) == (a, b) || (link.from, link.to) == (b, a)).map(|link| link.kind)
    }

    /// Denote links (with a search part or not) and Org ID links to a
    /// heading of another note join two notes once, whichever way they
    /// point; a note linking to itself joins nothing. Degrees count links.
    #[test]
    fn denote_and_org_id_links_join_notes_once() {
        let dir = temp("links");
        note(&dir, "20261201T090000--garden-plan__home_garden.org", "#+title: Garden plan\n\nSee [[denote:20261202T090000][tomatoes]] and [[denote:20261201T090000][itself]].\n");
        note(&dir, "20261202T090000--tomatoes__garden.org", "#+title: Tomatoes\n\n* Varieties\n:PROPERTIES:\n:ID:       5f0c-tomato-varieties\n:END:\nBack to [[denote:20261201T090000::*Beds][the plan]].\n");
        note(&dir, "20261203T090000--seed-order__garden_shopping.md", "---\ntitle: \"Seed order\"\n---\nWhich [[id:5f0c-tomato-varieties][varieties]]? Also [[id:5f0c-tomato-varieties::Cherry]].\n");
        note(&dir, "20261204T090000--alone.txt", "title: Alone\nNo links.\n");
        let graph = Notes::plain(dir.clone()).graph();
        assert_eq!(graph.notes.len(), 4);
        assert_eq!(graph.links.len(), 2, "{:?}", graph.links);
        assert_eq!(linked(&graph, "20261201T090000", "20261202T090000"), Some(Kind::Denote));
        assert_eq!(linked(&graph, "20261203T090000", "20261202T090000"), Some(Kind::Id));
        assert_eq!(linked(&graph, "20261201T090000", "20261203T090000"), None);
        let degree = |id| graph.notes[index(&graph, id)].degree;
        assert_eq!((degree("20261201T090000"), degree("20261202T090000"), degree("20261203T090000"), degree("20261204T090000")), (1, 2, 1, 0));
        assert!(graph.missing.is_empty(), "{:?}", graph.missing);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Titles come from the front matter, keywords from the file name;
    /// only Denote names directly in the folder are notes, never a link.
    #[test]
    fn keywords_and_titles_of_notes_only() {
        let dir = temp("keywords");
        note(&dir, "20261205T100000--reading-list__books_reading.org", "#+title:      Reading list\n#+filetags:   :books:reading:\n");
        note(&dir, "20261206T100000--no-front-matter__people.org", "Just text.\n");
        note(&dir, "inbox.org", "* Not a note [[denote:20261205T100000]]\n");
        std::os::unix::fs::symlink(dir.join("20261205T100000--reading-list__books_reading.org"), dir.join("20261207T100000--link__books.org")).unwrap();
        std::fs::create_dir(dir.join("20261208T100000--folder.org")).unwrap();
        let graph = Notes::plain(dir.clone()).graph();
        let found: Vec<(&str, &str, Vec<&str>)> = graph.notes.iter().map(|node| (node.id.as_str(), node.title.as_str(), node.tags.iter().map(String::as_str).collect())).collect();
        assert_eq!(found, vec![("20261206T100000", "no front matter", vec!["people"]), ("20261205T100000", "Reading list", vec!["books", "reading"])]);
        assert!(graph.links.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Links to notes that aren't there are listed apart, not drawn.
    #[test]
    fn missing_targets_are_listed_not_linked() {
        let dir = temp("missing");
        note(&dir, "20261209T110000--draft__ideas.org", "[[denote:20250101T000000][gone]] [[id:no-such-heading][gone too]] [[denote:20261210T110000][here]]\n");
        note(&dir, "20261210T110000--kept__ideas.org", "#+title: Kept\n");
        let graph = Notes::plain(dir.clone()).graph();
        assert_eq!(graph.links.len(), 1);
        assert_eq!(graph.missing, vec![Missing { from: "20261209T110000".into(), to: "20250101T000000".into() }, Missing { from: "20261209T110000".into(), to: "id:no-such-heading".into() }]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The agent's notes (`feed`) link to every note they name, and those
    /// notes count as touched when the agent's note was written; a plain
    /// note naming an identifier links nothing.
    #[test]
    fn the_agents_notes_touch_what_they_name() {
        let dir = temp("agent");
        note(&dir, "20261211T120000--weekly-review__projects.org", "#+title: Weekly review\n");
        note(&dir, "20261212T120000--trip__travel.org", "#+title: Trip\nThe id 20261211T120000 in prose.\n");
        note(&dir, "20261213T120000--old__travel.org", "#+title: Old\n[[denote:20261212T120000]]\n");
        note(&dir, "20261220T070000--morning-digest__feed_email.org", "#+title: Morning digest\n* Run log\n- notes_read {\"id\":\"20261211T120000\"}\n- linked [[denote:20261213T120000][old]]\n- 120261212T1200001 is no id\n");
        let graph = Notes::plain(dir.clone()).graph();
        let digest = index(&graph, "20261220T070000");
        assert!(graph.notes[digest].agent);
        assert_eq!(linked(&graph, "20261220T070000", "20261211T120000"), Some(Kind::Agent));
        assert_eq!(linked(&graph, "20261220T070000", "20261213T120000"), Some(Kind::Agent));
        assert_eq!(linked(&graph, "20261220T070000", "20261212T120000"), None);
        assert_eq!(linked(&graph, "20261212T120000", "20261211T120000"), None, "plain notes link only by links");
        assert_eq!(linked(&graph, "20261213T120000", "20261212T120000"), Some(Kind::Denote));
        let written = graph.notes[digest].touched.expect("the digest is touched");
        let touched = |id| graph.notes[index(&graph, id)].touched;
        assert_eq!((touched("20261211T120000"), touched("20261213T120000"), touched("20261212T120000")), (Some(written), Some(written), None));
        assert_eq!(graph.links.len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }
}
