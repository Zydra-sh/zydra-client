// SPDX-License-Identifier: AGPL-3.0-only
//! The chat's download buttons (`Capability::FILE_OFFER`): the desktop
//! answers a click with an offer, and the file goes to Downloads as the
//! terminal client saves it ([`crate::download`]). The click is the user's
//! word for it, so the window asks no second question, and an offer no
//! click asked for is refused.

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use zydra_proto::chat::ChatEntry;
use zydra_proto::client::FileEvent;
use zydra_proto::provider::{Provider, ProviderSnapshot};

use crate::app::{apply_files, home_relative};
use crate::download::{Download, destination};
use crate::session;

/// How long after a click its offer may take.
const OFFER_WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Saves {
    clicked: Option<Instant>,
    offers: VecDeque<zydra_proto::control::FileOffer>,
    downloads: Vec<Download>,
}

impl Saves {
    /// Looks for a click on a download button among what goes to the
    /// desktop.
    pub fn sent(&mut self, sends: &[Provider], provider: Option<&ProviderSnapshot>) {
        let download = |send: &Provider| {
            let Provider::CardAction { window: Some(window), action, .. } = send else { return false };
            let chat = provider.and_then(|provider| provider.chat(*window));
            chat.is_some_and(|chat| chat.entries.iter().any(|entry| matches!(entry, ChatEntry::Download { action: button, .. } if button == action)))
        };
        if sends.iter().any(download) {
            self.clicked = Some(Instant::now());
        }
    }

    /// The desktop's file events; files go to `folder`. Returns the offers
    /// to accept and what to tell the user.
    pub fn take(&mut self, events: &[FileEvent], folder: &Path) -> (Vec<u64>, Vec<String>) {
        let mut notices = Vec::new();
        apply_files(&mut self.offers, &mut self.downloads, &mut notices, events);
        let mut accept = Vec::new();
        for offer in self.offers.drain(..) {
            if self.clicked.take().is_none_or(|at| at.elapsed() > OFFER_WAIT) {
                session::log(format_args!("window: refused an offered file nothing was clicked for: {}", zydra_agent_ui::text::clean_name(&offer.name)));
                continue;
            }
            let to = destination(folder, &offer.name);
            match Download::start(&offer, to.clone()) {
                Ok(download) => {
                    self.downloads.push(download);
                    accept.push(offer.id);
                }
                Err(error) => notices.push(format!("{} was not saved: {error}", home_relative(&to.to_string_lossy()))),
            }
        }
        (accept, notices)
    }

    /// The connection went: no more chunks come.
    pub fn abandon(&mut self) {
        self.clicked = None;
        self.downloads.clear();
    }
}

#[cfg(test)]
mod tests {
    use zydra_proto::chat::ChatModel;
    use zydra_proto::control::{FileChunk, FileOffer};
    use zydra_proto::provider::{dock_handle, dock_kind};

    use super::*;

    #[test]
    fn a_clicked_download_is_saved_and_an_offer_out_of_the_blue_is_refused() {
        let folder = std::env::temp_dir().join(format!("zydra-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let body = b"a report".to_vec();
        let sha256 = ring::digest::digest(&ring::digest::SHA256, &body).as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
        let offer = FileEvent::Offer(FileOffer { id: 3, name: "report.txt".into(), size: body.len() as u64, sha256, source: "here".into() });
        let mut saves = Saves::default();
        assert_eq!(saves.take(std::slice::from_ref(&offer), &folder), (vec![], vec![]));
        let handle = dock_handle(dock_kind::SIDE_CHAT);
        let chat = ChatModel { handle, panel: 22, entries: vec![ChatEntry::Download { label: "report.txt".into(), action: 0x2100 }], ..ChatModel::default() };
        let provider = ProviderSnapshot { chats: vec![chat], ..ProviderSnapshot::default() };
        let click = |action| Provider::CardAction { window: Some(handle), panel: 22, action };
        saves.sent(&[click(0x1000)], Some(&provider));
        assert!(saves.take(std::slice::from_ref(&offer), &folder).0.is_empty(), "another button");
        saves.sent(&[click(0x2100)], Some(&provider));
        assert_eq!(saves.take(std::slice::from_ref(&offer), &folder).0, [3]);
        let (_, notices) = saves.take(&[FileEvent::Chunk(FileChunk { id: 3, offset: 0, bytes: body.clone() }), FileEvent::Done(3)], &folder);
        assert!(notices.len() == 1 && notices[0].starts_with("Saved "), "{notices:?}");
        assert_eq!(std::fs::read(folder.join("report.txt")).unwrap(), body);
        assert!(saves.take(&[offer], &folder).0.is_empty(), "one click, one file");
        let _ = std::fs::remove_dir_all(folder);
    }
}
