// SPDX-License-Identifier: AGPL-3.0-only
//! The side chat's Feed tab (ZPKM v2 spec 7), drawn with `zydra-ui`: jobs
//! waiting for your approval first, each a card drawn from agentd's
//! structured fields (what the job would say or the diff against what you
//! approved last, its schedule and tools) with Approve and Reject; then
//! requests from other machines (spec 7.3), newest first; then the jobs as
//! a table with their next and last run and Run; then the runs as cards,
//! newest first. A click on a run, a job's row or a request that ran opens
//! the run's transcript in a tab of its own, with a reply line.

use zydra_desktop_paint::palette::mix;
use zydra_proto::input::{Key, KeyAction};
use zydra_proto::scene::Role;
use zydra_ui::layout::*;
use zydra_ui::parts::{self, Column, Cx, Kind};
use zydra_ui::{Rgb, St, act, split};

use super::{K, Outcome};
use crate::chat::{Approval, Chats};
use crate::gate::Gate;

/// Runs and requests listed, at most.
const LISTED: usize = 50;

/// The keys the Feed's footer shows.
pub(super) const HINTS: [(&str, &str); 3] = [("Enter", "open"), ("a", "approve"), ("r", "run now")];

pub(super) fn scroll_key() -> u64 {
    zydra_ui::key(&["side", "feed"])
}

/// What a click on one of the Feed's targets asks for: an outcome for the
/// desktop, or a run to open.
pub(super) enum Clicked {
    Outcome(Outcome),
    /// The waiting job at this place is to be approved.
    Approve(usize),
    Open(String),
}

/// The bits of a job's ticket its buttons' ids carry: a click is for the job
/// it was drawn on, wherever its card has moved.
fn tag(gate: &Gate, chats: &Chats, card: &Approval) -> usize {
    (gate.job(card, schedule(chats, card)).tag() & 0xF_FFFF) as usize
}

/// When the job of `card` runs, as org writes it.
pub(super) fn schedule<'c>(chats: &'c Chats, card: &Approval) -> &'c str {
    chats.job(&card.job).map_or("", |job| job.schedule.trim_matches(['<', '>']))
}

pub(super) fn clicked(kind: u8, index: usize, chats: &Chats, gate: &Gate) -> Option<Clicked> {
    let card = |index: usize| chats.approvals.iter().position(|card| tag(gate, chats, card) == index);
    match kind {
        k if k == K::Approve as u8 => card(index).map(Clicked::Approve),
        k if k == K::Reject as u8 => card(index).and_then(|index| chats.approvals.get(index)).map(|card| Clicked::Outcome(Outcome::Reject { job: card.job.clone(), hash: card.hash.clone() })),
        k if k == K::RunNow as u8 => chats.jobs.get(index).filter(|job| job.approved).map(|job| Clicked::Outcome(Outcome::RunNow(job.id.clone()))),
        k if k == K::OpenRun as u8 => chats.runs.get(index).map(|run| Clicked::Open(run.id.clone())),
        // A job's row opens its newest run.
        k if k == K::Job as u8 => chats.jobs.get(index).and_then(|job| chats.runs.iter().find(|run| run.job == job.id)).map(|run| Clicked::Open(run.id.clone())),
        _ => None,
    }
}

/// A letter as the hints show it, with the focus on `focus`: `a` approves
/// the focused card (else the first), `r` runs the focused job now.
pub(super) fn shortcut(key: &Key, focus: Option<u32>, chats: &Chats, gate: &Gate) -> Option<Clicked> {
    // A held key starts nothing.
    if key.mods != 0 || key.action != KeyAction::Press {
        return None;
    }
    let focused = focus.map(split);
    match key.key.as_str() {
        "a" => {
            let card = match focused {
                Some((kind, index)) if kind == K::Approve as u8 || kind == K::Reject as u8 => index,
                _ => tag(gate, chats, chats.approvals.first()?),
            };
            clicked(K::Approve as u8, card, chats, gate)
        }
        "r" => match focused {
            Some((kind, index)) if kind == K::Job as u8 || kind == K::RunNow as u8 => clicked(K::RunNow as u8, index, chats, gate),
            _ => None,
        },
        _ => None,
    }
}

/// `unix` in local time: `Mon 08:00`.
pub fn when(unix: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let time = unix as libc::time_t;
    // SAFETY: tm is plain data; both pointers are valid for the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    #[cfg(unix)]
    let failed = unsafe { libc::localtime_r(&time, &mut tm) }.is_null();
    #[cfg(windows)]
    let failed = unsafe { libc::localtime_s(&mut tm, &time) } != 0;
    if failed {
        return String::new();
    }
    format!("{} {:02}:{:02}", DAYS[tm.tm_wday.rem_euclid(7) as usize], tm.tm_hour, tm.tm_min)
}

/// A run's state as a mark and words.
fn state_of(state: &str) -> (&'static str, &'static str) {
    match state {
        "running" => ("\u{25D4}", "Running"),
        "waiting" => ("?", "Waiting for your answer"),
        "done" => ("\u{2713}", "Done"),
        "rejected" => ("\u{2298}", "Refused"),
        "limit" => ("\u{29D7}", "Stopped at its time limit"),
        _ => ("\u{2717}", "Failed"),
    }
}

/// A request's state as a mark and words.
fn request_state(state: &str) -> (&'static str, &'static str) {
    match state {
        "queued" => ("\u{25CC}", "Waiting for a free run"),
        "refused" => ("\u{2298}", "Refused"),
        other => state_of(other),
    }
}

/// The colour a run's or a request's state reads in.
fn ink(cx: Cx<'_>, state: &str) -> Rgb {
    match state {
        "failed" | "rejected" | "limit" | "refused" => cx.t.danger,
        "waiting" | "running" | "queued" => cx.t.accent,
        _ => cx.t.ok,
    }
}

/// The Feed, scrolled on its own.
pub(super) fn page<'a>(cx: Cx<'a>, chats: &'a Chats, gate: &Gate) -> El<'a> {
    let t = cx.t;
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    if !chats.approvals.is_empty() {
        items.push(auto(parts::section(t, "Waiting for you", &chats.approvals.len().to_string())));
        for index in 0..chats.approvals.len() {
            items.push(auto(approval(cx, chats, index, gate)));
            items.push(auto(gap(1)));
        }
    }
    if !chats.requests.is_empty() {
        items.push(auto(parts::section(t, "Requests from other machines", "")));
        for request in chats.requests.iter().take(LISTED) {
            let (mark, words) = request_state(&request.state);
            let asked = request.text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("").to_owned();
            let head = row(vec![
                auto(line(vec![sp(format!("{mark} "), St::fg(ink(cx, &request.state))), sp(format!("{}: ", request.from), St::fg(t.text).bold())])),
                fill(line(vec![sp(asked, St::fg(t.text))])),
                auto(line(vec![sp(format!(" {}", when(request.received)), St::fg(t.muted))])),
            ]);
            let job = request.job.as_deref().map(|job| chats.job(job).map_or(job, |known| known.title.as_str()));
            let said = match (request.state.as_str(), job) {
                ("queued" | "running", Some(job)) => format!("{words}: {job}"),
                _ if !request.summary.is_empty() => request.summary.clone(),
                _ => words.to_owned(),
            };
            let entry = col(vec![auto(head), auto(hanging(vec![sp(format!("  {said}"), St::fg(t.muted))], 2))]);
            // One that ran opens its run.
            match request.run.as_deref().and_then(|run| chats.runs.iter().position(|known| known.id == run)) {
                Some(index) => items.push(auto(control(act(K::OpenRun as u8, index), act(K::OpenRun as u8, 0), Role::ROW, entry))),
                None => items.push(auto(entry)),
            }
        }
        items.push(auto(gap(1)));
    }
    if !chats.jobs.is_empty() {
        items.push(auto(parts::section(t, "Jobs", &chats.jobs.len().to_string())));
        let columns = [Column { head: "Job", size: Sz::Fill(1), right: false }, Column { head: "Next", size: Sz::Px(9), right: false }, Column { head: "Last", size: Sz::Px(7), right: false }, Column { head: "", size: Sz::Px(7), right: true }];
        let rows = chats
            .jobs
            .iter()
            .enumerate()
            .map(|(index, job)| {
                let last = chats.runs.iter().find(|run| run.job == job.id);
                let next = match (job.approved, job.next) {
                    (true, Some(next)) => when(next),
                    _ => "\u{2014}".to_owned(),
                };
                let last_cell: El<'a> = match last {
                    Some(run) => line(vec![sp(format!("{} ", state_of(&run.state).0), St::fg(ink(cx, &run.state))), sp(when(run.started).split(' ').nth(1).unwrap_or("").to_owned(), St::fg(t.muted))]),
                    None => line(vec![sp("\u{2014}", St::fg(t.faint))]),
                };
                let run_cell: El<'a> = if job.approved {
                    let id = act(K::RunNow as u8, index);
                    click(id, Role::BUTTON, right(vec![sp("\u{25B8} Run", St::fg(t.accent))]))
                } else {
                    right(vec![sp("\u{25CB} new", St::fg(t.warning))])
                };
                let name = line(vec![sp(job.title.clone(), St { bold: !job.approved, ..St::fg(t.text) })]);
                (act(K::Job as u8, index), vec![name, line(vec![sp(next, St::fg(t.muted))]), last_cell, run_cell])
            })
            .collect();
        items.push(auto(parts::table(cx, &columns, rows, None, act(K::Job as u8, 0))));
        // What "new" means, said once.
        if chats.jobs.iter().any(|job| !job.approved) {
            items.push(auto(para(vec![sp("New jobs wait for your approval before they run.", St::fg(t.muted).italic())])));
        }
        items.push(auto(gap(1)));
    }
    if !chats.runs.is_empty() {
        items.push(auto(parts::section(t, "Runs", "")));
        for (index, run) in chats.runs.iter().enumerate().take(LISTED) {
            let (mark, words) = state_of(&run.state);
            let title = chats.job(&run.job).map_or_else(|| run.job.clone(), |job| job.title.clone());
            let head = row(vec![
                auto(line(vec![sp(format!("{mark} "), St::fg(ink(cx, &run.state)).bold())])),
                fill(line(vec![sp(title, St::fg(t.text).bold())])),
                auto(line(vec![sp(format!(" {}", when(run.started)), St::fg(t.muted))])),
            ]);
            let summary = if run.summary.is_empty() || matches!(run.state.as_str(), "running" | "waiting") { words.to_owned() } else { run.summary.clone() };
            let id = act(K::OpenRun as u8, index);
            let lit = cx.lit(id);
            let body = col(vec![auto(head), auto(para(vec![sp(summary, St::fg(t.muted))]))]);
            let card = frame(body).bg(if lit { t.lifted } else { t.raised }).border(Border::Edge(ink(cx, &run.state), "\u{258E}")).pad(0, 1, 0, 1).el();
            items.push(auto(control(id, act(K::OpenRun as u8, 0), Role::ROW, card)));
            items.push(auto(gap(1)));
        }
    }
    if items.is_empty() {
        items.push(auto(para(vec![sp("No jobs yet. A job is an org heading tagged :agent: in ~/notes. Its runs show here.", St::fg(t.muted).italic())])));
    }
    Box::new(Scroll { child: Box::new(Col { items, gap: 0 }), key: scroll_key(), pin: Pin::Top(cx.ui.scroll(scroll_key())), thumb: Some(t.faint) })
}

/// A job waiting for your approval: a card with what it would say (or
/// the diff against what you approved), its schedule and tools, and
/// Approve and Reject.
fn approval<'a>(cx: Cx<'a>, chats: &'a Chats, index: usize, gate: &Gate) -> El<'a> {
    let t = cx.t;
    let card = &chats.approvals[index];
    let what = if card.change.is_some() { "Changed job" } else { "New job" };
    let head = row(vec![auto(parts::badge(t, what, t.warning, t.raised)), auto(hgap(1)), fill(line(vec![sp(card.title.clone(), St::fg(t.text).bold())]))]);
    // All it says, its schedule and its tools: the gate hears which rows
    // of it were shown.
    let mut items: Vec<(Sz, El<'a>)> = Vec::new();
    let text = card.change.as_deref().unwrap_or(&card.text);
    for text in text.lines() {
        // A diff's lines keep the colour of their mark.
        let (fg, bg) = match card.change.is_some() {
            true if text.starts_with("+ ") => (t.add_fg, Some(t.add_bg)),
            true if text.starts_with("- ") => (t.del_fg, Some(t.del_bg)),
            _ => (t.text, None),
        };
        let mut st = St::fg(fg);
        st.bg = bg;
        let el = hanging(vec![sp(text.to_string(), st)], 2);
        items.push(auto(match bg {
            Some(bg) => frame(el).bg(bg).el(),
            None => el,
        }));
    }
    let mut tags: Vec<El<'a>> = Vec::new();
    let schedule = schedule(chats, card);
    if !schedule.is_empty() {
        tags.push(parts::badge(t, &format!("\u{27F3} {schedule}"), t.accent, t.raised));
    }
    if card.tools.is_empty() {
        tags.push(parts::badge(t, "no tools", t.muted, t.raised));
    }
    for tool in &card.tools {
        tags.push(parts::badge(t, tool, t.warning, t.raised));
    }
    items.push(auto(gap(1)));
    items.push(auto(Box::new(Flow { items: tags, gap: 1 })));
    let ticket = gate.job(card, schedule);
    let id = tag(gate, chats, card);
    let group = act(K::Approve as u8, id);
    let approve = if gate.open(ticket) { Kind::Primary } else { Kind::Waiting };
    let body: El<'a> = Box::new(Watched(ticket.key(), col(items)));
    let mut items = vec![auto(head), auto(gap(1)), auto(body), auto(gap(1))];
    items.push(auto(row_gap(
        vec![auto(parts::button(cx, "Approve", approve, act(K::Approve as u8, id), group)), auto(parts::button(cx, "Reject", Kind::Danger, act(K::Reject as u8, id), group))],
        1,
    )));
    let edge = mix(t.raised, t.warning, 0.9);
    frame(col(items)).bg(t.raised).border(Border::Edge(edge, "\u{258E}")).pad(0, 1, 0, 1).el()
}
