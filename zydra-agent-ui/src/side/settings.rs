// SPDX-License-Identifier: AGPL-3.0-only
//! The agent settings (ZPKM v2 spec 5), drawn with `zydra-ui` in place of
//! the transcript: the plan's harness and the Model, Memory and Knowledge
//! slots as dropdowns whose menu lists every choice, the Model slot's
//! runner as a segmented choice, the Tools providers as switches, the
//! phone approvals' passkey threshold as a segmented choice, recipes that
//! would fill a slot with Launch, and what to expect of local models.

use zydra_ui::layout::*;
use zydra_ui::parts::{self, Cx, Kind, MenuRow};
use zydra_ui::{St, act, split};

use super::{K, Outcome, PASSKEY_CHOICES, SLOT_ROWS, offered};
use crate::chat::Chats;
use crate::wire::{Provider, Slots};

/// The harnesses the plan row offers: id, label, what pays for it.
const HARNESSES: [(&str, &str, &str); 2] = [("claude", "Claude Code", "your Claude plan"), ("codex", "Codex", "your ChatGPT plan")];
/// A dropdown's row: the plan's harness, then the slots in `SLOT_ROWS`.
const HARNESS_ROW: usize = 0;
/// Choices per dropdown, at most (the menu's ids keep room for them).
const PER_ROW: usize = 256;
/// The label column.
const LABEL: u16 = 11;
/// The page's scroll region.
pub(super) fn scroll_key() -> u64 {
    zydra_ui::key(&["side", "settings"])
}

/// What a passkey threshold is called on its segment.
fn passkey_word(from: u8) -> &'static str {
    match from {
        0 => "All",
        3 => "Risk 3+",
        4 => "Risk 4",
        _ => "None",
    }
}

/// A dropdown's choices: (id or None, label, note), in menu order.
fn choices<'c>(row: usize, chats: &'c Chats) -> Vec<(Option<&'c str>, String, String)> {
    if row == HARNESS_ROW {
        return HARNESSES.iter().map(|(id, label, note)| (Some(*id), (*label).to_owned(), (*note).to_owned())).collect();
    }
    let slot = SLOT_ROWS[row - 1].1;
    let none = if slot == "model" { "Your plan" } else { "None" };
    let mut out = vec![(None, none.to_owned(), String::new())];
    if let Some((_, providers)) = chats.slots.as_ref() {
        out.extend(providers.iter().filter(|provider| provider.slot == slot).map(|provider| (Some(provider.recipe.as_str()), provider.name.clone(), where_it_runs(provider))));
    }
    out
}

/// A provider's note: where it answers.
fn where_it_runs(provider: &Provider) -> String {
    let host = provider.url.split("://").nth(1).and_then(|rest| rest.split('/').next()).unwrap_or("");
    match provider.protocol.as_str() {
        "openai" => format!("OpenAI-style API {host}"),
        _ => format!("MCP {host}"),
    }
}

/// Which choice of `row` is chosen now.
fn chosen(row: usize, chats: &Chats, harness: &str) -> usize {
    if row == HARNESS_ROW {
        return HARNESSES.iter().position(|(_, label, _)| *label == harness).unwrap_or(0);
    }
    let Some((slots, _)) = chats.slots.as_ref() else { return 0 };
    let now = match SLOT_ROWS[row - 1].1 {
        "model" => slots.model.as_deref(),
        "memory" => slots.memory.as_deref(),
        _ => slots.knowledge.as_deref(),
    };
    choices(row, chats).iter().position(|(id, ..)| *id == now).unwrap_or(0)
}

/// The settings page and the open dropdown's menu.
pub(super) fn page<'a>(cx: Cx<'a>, chats: &'a Chats, harness: &str, passkey_from: Option<u8>, width: u16) -> (El<'a>, Vec<Overlay<'a>>) {
    let t = cx.t;
    let field = |label: &str, control: El<'a>| -> El<'a> { row(vec![px(LABEL, line(vec![sp(label, St::fg(t.muted))])), auto(control)]) };
    let note = |text: &str| -> El<'a> { para(vec![sp(text, St::fg(t.muted).italic())]) };
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    let dropdown = |row: usize, label: &str, items: &mut Vec<(Sz, El<'a>)>| {
        let all = choices(row, chats);
        let at = chosen(row, chats, harness);
        let value = all.get(at).map_or(String::new(), |(_, label, _)| label.clone());
        items.push(auto(field(label, parts::dropdown(cx, &value, "", act(K::Pick as u8, row)))));
    };
    items.push(auto(parts::section(t, "Runs on", "")));
    dropdown(HARNESS_ROW, "Harness", &mut items);
    let mut notes: Vec<String> = Vec::new();
    match chats.slots.as_ref() {
        Some((slots, providers)) => {
            for (index, (label, slot)) in SLOT_ROWS.iter().enumerate() {
                dropdown(index + 1, label, &mut items);
                if *slot == "model" && slots.model.is_some() {
                    let hermes = slots.runner.as_deref() == Some("hermes");
                    let runner = parts::segmented(cx, &[("OpenCode", act(K::Runner as u8, 0)), ("Hermes", act(K::Runner as u8, 1))], usize::from(hermes), act(K::Runner as u8, 0));
                    items.push(auto(field("Runs in", runner)));
                    if hermes {
                        items.push(auto(note(&format!("{} Jobs don't run in it.", crate::context::HERMES_ASKS))));
                    }
                }
            }
            let tools: Vec<&Provider> = providers.iter().filter(|provider| provider.slot == "tools").collect();
            items.push(auto(gap(1)));
            let on = tools.iter().filter(|provider| slots.tools.contains(&provider.recipe)).count();
            items.push(auto(parts::section(t, "Tools", &if tools.is_empty() { String::new() } else { format!("{on} on") })));
            if tools.is_empty() {
                items.push(auto(note("Recipes that provide tools show here while they run.")));
            }
            for (index, provider) in tools.iter().enumerate() {
                let id = act(K::Tool as u8, index);
                let head = col(vec![auto(line(vec![sp(provider.name.clone(), St::fg(t.text).bold())])), auto(line(vec![sp(where_it_runs(provider), St::fg(t.muted))]))]);
                items.push(auto(row(vec![fill(head), auto(parts::toggle(cx, slots.tools.contains(&provider.recipe), id))])));
            }
            if providers.iter().any(|provider| provider.slot == "model") || chats.offered.iter().any(|provider| provider.slot == "model") {
                notes.push(super::LOCAL_MODELS.to_owned());
            }
            if providers.is_empty() && chats.offered.is_empty() {
                notes.push("Recipes that provide a model, memory, knowledge or tools show here while they run.".to_owned());
            }
        }
        None => notes.push("Asking the agent host\u{2026}".to_owned()),
    }
    if let Some(from) = passkey_from {
        items.push(auto(gap(1)));
        items.push(auto(parts::section(t, "Passkey for phone approvals", "")));
        let options: Vec<(&str, u32)> = PASSKEY_CHOICES.iter().enumerate().map(|(index, choice)| (passkey_word(*choice), act(K::Passkey as u8, index))).collect();
        let at = PASSKEY_CHOICES.iter().position(|choice| *choice == from).unwrap_or(PASSKEY_CHOICES.len() - 1);
        items.push(auto(parts::segmented(cx, &options, at, act(K::Passkey as u8, 0))));
        let (text, ink) = if from >= 5 { (super::PASSKEY_NEVER, t.danger) } else { (super::PASSKEY_NOTE, t.muted) };
        items.push(auto(para(vec![sp(text, St::fg(ink))])));
    }
    let offers = offered(chats);
    if !offers.is_empty() {
        items.push(auto(gap(1)));
        items.push(auto(parts::section(t, "Not running", "")));
        for (index, provider) in offers.iter().enumerate() {
            let slot = SLOT_ROWS.iter().copied().chain([("Tools", "tools")]).find(|(_, slot)| *slot == provider.slot).map_or("", |(label, _)| label);
            let name = line(vec![sp(format!("{} ({slot})", provider.name), St::fg(t.text))]);
            let launch = parts::button(cx, "Launch", Kind::Plain, act(K::Launch as u8, index), act(K::Launch as u8, 0));
            items.push(auto(row(vec![fill(name), auto(launch)])));
        }
    }
    if let Some(machine) = chats.machine_note.as_deref() {
        notes.push(machine.to_owned());
    }
    for text in notes {
        items.push(auto(gap(1)));
        items.push(auto(note(&text)));
    }
    let body = Box::new(Col { items, gap: 0 });
    let page: El<'a> = Box::new(Scroll { child: body, key: scroll_key(), pin: Pin::Top(cx.ui.scroll(scroll_key())), thumb: Some(t.faint) });
    let mut overlays = Vec::new();
    if let Some(menu) = cx.ui.menu {
        let (kind, row) = split(menu.owner);
        if kind == K::Pick as u8 {
            let all = choices(row, chats);
            let at = chosen(row, chats, harness);
            let ids: Vec<u32> = (0..all.len()).map(|index| if index == at { act(K::Keep as u8, row) } else { act(K::Choice as u8, row * PER_ROW + index) }).collect();
            let rows: Vec<MenuRow<'_>> = all.iter().zip(&ids).enumerate().map(|(index, ((_, label, note), id))| MenuRow { icon: "", label, note, chosen: index == at, id: *id }).collect();
            let w = width.saturating_sub(LABEL).max(24).min(width);
            overlays.push(Overlay { anchor: menu.owner, child: parts::menu(cx, &rows), w, dx: 0 });
        }
    }
    (page, overlays)
}

/// The menu row lit when `row`'s menu opens: the chosen one.
pub(super) fn lit_on_open(row: usize, chats: &Chats, harness: &str) -> usize {
    chosen(row, chats, harness)
}

/// A click (or Enter, or Space) on one of the page's controls.
pub(super) fn clicked(kind: u8, index: usize, chats: &Chats) -> Option<Outcome> {
    let slots = || chats.slots.as_ref().map(|(slots, _)| slots.clone());
    if kind == K::Choice as u8 {
        let (row, choice) = (index / PER_ROW, index % PER_ROW);
        if row == HARNESS_ROW {
            // Two harnesses: choosing the other one switches.
            return Some(Outcome::SwitchHarness);
        }
        let mut slots = slots()?;
        let recipe = choices(row, chats).get(choice)?.0.map(str::to_owned);
        match SLOT_ROWS.get(row - 1)?.1 {
            "model" => slots.model = recipe,
            "memory" => slots.memory = recipe,
            _ => slots.knowledge = recipe,
        }
        return Some(Outcome::SetSlots(slots));
    }
    if kind == K::Runner as u8 {
        let runner = (index == 1).then(|| "hermes".to_owned());
        return Some(Outcome::SetSlots(Slots { runner, ..slots()? }));
    }
    if kind == K::Tool as u8 {
        let (current, providers) = chats.slots.as_ref()?;
        let provider = providers.iter().filter(|provider| provider.slot == "tools").nth(index)?;
        let mut slots = current.clone();
        match slots.tools.iter().position(|recipe| *recipe == provider.recipe) {
            Some(at) => {
                slots.tools.remove(at);
            }
            None => slots.tools.push(provider.recipe.clone()),
        }
        return Some(Outcome::SetSlots(slots));
    }
    if kind == K::Launch as u8 {
        return offered(chats).get(index).map(|provider| Outcome::Launch(provider.recipe.clone()));
    }
    if kind == K::Passkey as u8 {
        return PASSKEY_CHOICES.get(index).map(|from| Outcome::PasskeyFrom(*from));
    }
    None
}

/// The keys the page's footer shows.
pub(super) const HINTS: [(&str, &str); 3] = [("Enter", "change"), ("Space", "toggle"), ("Esc", "close")];
