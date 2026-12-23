// SPDX-License-Identifier: AGPL-3.0-only
//! A scene as the frames that carry it. A frame holds at most
//! `zydra_proto::frame::MAX_FRAME` (4 MiB), and one of the agent chat's
//! pictures nearly fills it, so pictures never ride with anything else: a
//! snapshot leaves them out, and each one the client does not hold goes in
//! a delta of its own, before the delta whose panels name it.
//!
//! Only what went out counts as held. A picture that did not go is sent
//! again with the next scene; when a snapshot or a delta did not, the
//! client gets a snapshot next.

use zydra_proto::Message;
use zydra_proto::cosmoja::CosmojaSnapshot;
use zydra_proto::delta;
use zydra_proto::provider::{Provider, ProviderDelta, ProviderOp, ProviderSnapshot};
use zydra_proto::scene::{Edge, Image, MAX_IMAGE_SIDE, RichSnapshot, Scene, SceneDelta, SceneOp};

use super::Sent;

/// Puts one message on its way; false when it is too large for a frame,
/// and then nothing of it went.
pub(super) type Send<'a> = &'a mut dyn FnMut(&Message) -> bool;

/// Appends `message` to `out` as [`Send`] does, and logs one that no frame
/// takes.
pub(super) fn put(out: &mut Vec<u8>, message: &Message) -> bool {
    match message.encode(out) {
        Ok(()) => true,
        Err(error) => {
            let what = match message {
                Message::Scene(Scene::Delta(_)) => "a scene delta",
                Message::Scene(_) => "a scene",
                Message::Provider(Provider::Delta(_)) => "a provider delta",
                Message::Provider(_) => "a provider scene",
                Message::Pane(_) => "a pane",
                Message::Tile(_) => "a tile",
                _ => "a message",
            };
            eprintln!("zydra --local-server: {what} was not sent: {error}");
            false
        }
    }
}

/// Whether an image goes in a frame of its own: a picture. Icons ride with
/// the scene that names them.
fn alone(image: &Image) -> bool {
    image.width.max(image.height) > MAX_IMAGE_SIDE
}

/// Sends the pictures of `now` that `held` lacks, each through `send`;
/// `held` gets those that went, `now` loses those that did not.
fn pictures(held: &mut Vec<Image>, now: &mut Vec<Image>, mut send: impl FnMut(Image) -> bool) {
    now.retain(|image| {
        if !alone(image) || held.contains(image) {
            return true;
        }
        let sent = send(image.clone());
        if sent {
            held.retain(|old| old.id != image.id);
            held.push(image.clone());
        }
        sent
    });
}

/// Brings a rich client from `held` (None: nothing, a snapshot first) to
/// `now`; `revision` is the last one used. Returns what the client holds
/// after it, None when it needs a snapshot next.
pub(super) fn rich(held: Option<Sent>, mut now: Sent, revision: &mut u64, bounce: Option<Edge>, send: Send) -> Option<Sent> {
    // Without a Cosmoja scene on one side there are no ops between them.
    let held = held.filter(|held| held.cosmoja.is_some() == now.cosmoja.is_some());
    let (mut held, bounce) = match held {
        Some(held) => (held, bounce),
        None => {
            *revision += 1;
            now.scene.revision = *revision;
            // The models follow the snapshot, which carries none.
            let mut first = Sent { models: Vec::new(), ..now.clone() };
            first.rich.images.retain(|image| !alone(image));
            let snapshot = match first.cosmoja.clone() {
                Some(cosmoja) => Scene::CosmojaSnapshot(CosmojaSnapshot { scene: first.scene.clone(), rich: first.rich.clone(), cosmoja, picture: None }),
                None => Scene::RichSnapshot(RichSnapshot { scene: first.scene.clone(), rich: first.rich.clone() }),
            };
            if !send(&Message::Scene(snapshot)) {
                return None;
            }
            (first, None)
        }
    };
    pictures(&mut held.rich.images, &mut now.rich.images, |image| {
        let sent = send(&Message::Scene(Scene::Delta(SceneDelta { revision: *revision + 1, ops: vec![SceneOp::Image(image)] })));
        *revision += u64::from(sent);
        sent
    });
    let mut ops = delta::scene(&held.scene, &now.scene);
    if let (Some(from), Some(to)) = (&held.cosmoja, &now.cosmoja) {
        delta::cosmoja(from, to, &mut ops);
    }
    delta::models(&held.models, &now.models, &now.scene.panels, &mut ops);
    let images = now.rich.images.iter().filter(|image| !held.rich.images.contains(image)).cloned().collect();
    // A resize lands at once, as the guest's does.
    let resized = held.scene.screen != now.scene.screen;
    delta::rich(&held.rich, &now.rich, &now.scene.panels, images, resized, bounce, &mut ops);
    if !ops.is_empty() {
        if !send(&Message::Scene(Scene::Delta(SceneDelta { revision: *revision + 1, ops }))) {
            return None;
        }
        *revision += 1;
    }
    Some(now)
}

/// Brings a provider client from `held` (None: nothing, a snapshot first)
/// to `now`, as [`rich`] does. Docks and their chats are not in a
/// snapshot's wire form: right after one they go as ops.
pub(super) fn provider(held: Option<ProviderSnapshot>, mut now: ProviderSnapshot, revision: &mut u64, send: Send) -> Option<ProviderSnapshot> {
    let mut held = match held {
        Some(held) => held,
        None => {
            *revision += 1;
            let mut first = ProviderSnapshot { revision: *revision, docks: Vec::new(), chats: Vec::new(), ..now.clone() };
            first.images.retain(|image| !alone(image));
            if !send(&Message::Provider(Provider::Snapshot(first.clone()))) {
                return None;
            }
            first
        }
    };
    let mut delta = |ops: Vec<ProviderOp>| {
        let sent = send(&Message::Provider(Provider::Delta(ProviderDelta { revision: *revision + 1, ops })));
        *revision += u64::from(sent);
        sent
    };
    pictures(&mut held.images, &mut now.images, |image| delta(vec![ProviderOp::Image(image)]));
    let ops = crate::mux::provider::delta(&held, &now);
    if !ops.is_empty() && !delta(ops) {
        return None;
    }
    now.revision = *revision;
    Some(now)
}

#[cfg(test)]
mod tests;
