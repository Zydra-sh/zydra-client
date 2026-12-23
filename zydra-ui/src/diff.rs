// SPDX-License-Identifier: AGPL-3.0-only
//! Unified diffs: Myers' O(ND) algorithm on lines, hunks with a few lines
//! of context and their line numbers, and inside a removed line paired
//! with an added one the words that changed, so a diff can light them.
//!
//! The texts are an agent's: every step is bounded ([`MAX_EDITS`],
//! [`WORK`]), and a screen keeps its diffs ([`Diffs`]) instead of working
//! them out in every frame.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher as _, Hash};
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// What happened to a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    Add,
    Del,
}

/// One line of a diff: its numbers in the old and the new text, its text
/// and the byte ranges of the words that changed (on a paired line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub change: Change,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
    pub lit: Vec<Range<usize>>,
}

/// Lines in a row; hunks are apart by unchanged lines left out.
pub type Hunk = Vec<Line>;

/// Edits Myers gives up past: two texts this different (past what they
/// begin and end with) show as all removed, then all added. Its frontiers
/// take `MAX_EDITS`² * 2 bytes, 8 MB.
const MAX_EDITS: usize = 2000;
/// Comparisons one diff's lines may take, and those of its lines' words
/// together.
const WORK: usize = 8_000_000;
/// Words of a line, at most, for its changed ones to be lit, and edits
/// between two lines.
const MAX_WORDS: usize = 1000;
const MAX_WORD_EDITS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Same(usize, usize),
    Del(usize),
    Add(usize),
}

/// A short edit script from `a` to `b`: what they begin and end with is the
/// same, between them the shortest within `edits` and `work`, else all of
/// `a` removed and all of `b` added.
fn script<T: Eq + Hash>(a: &[T], b: &[T], edits: usize, work: &mut usize) -> Vec<Op> {
    let head = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (a_mid, b_mid) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut ops: Vec<Op> = (0..head).map(|at| Op::Same(at, at)).collect();
    let middle = if a_mid.is_empty() || b_mid.is_empty() { None } else { myers(a_mid, b_mid, edits, work) };
    match middle {
        Some(middle) => ops.extend(middle.into_iter().map(|op| match op {
            Op::Same(i, j) => Op::Same(head + i, head + j),
            Op::Del(i) => Op::Del(head + i),
            Op::Add(j) => Op::Add(head + j),
        })),
        None => {
            ops.extend((head..a.len() - tail).map(Op::Del));
            ops.extend((head..b.len() - tail).map(Op::Add));
        }
    }
    ops.extend((0..tail).map(|at| Op::Same(a.len() - tail + at, b.len() - tail + at)));
    ops
}

/// The shortest edit script from `a` to `b`, `None` past `edits` edits or
/// once `work` is used up.
fn myers<T: Eq + Hash>(a: &[T], b: &[T], edits: usize, work: &mut usize) -> Option<Vec<Op>> {
    // Items as numbers: a comparison is one, however long the lines.
    let mut known: HashMap<&T, u32> = HashMap::new();
    let mut number = |item| {
        let next = known.len() as u32;
        *known.entry(item).or_insert(next)
    };
    let a: Vec<u32> = a.iter().map(&mut number).collect();
    let b: Vec<u32> = b.iter().map(&mut number).collect();
    let (n, m) = (i32::try_from(a.len()).ok()?, i32::try_from(b.len()).ok()?);
    let most = edits.min(a.len() + b.len()) as i32;
    let offset = most + 1;
    let mut v = vec![0i32; 2 * most as usize + 3];
    // The frontier after each step, its d + 1 diagonals -d, -d + 2, … d,
    // one after another.
    let mut trace: Vec<i32> = Vec::new();
    let start = |d: i32| d as usize * (d as usize + 1) / 2;
    let mut found = None;
    'outer: for d in 0..=most {
        for k in (-d..=d).step_by(2) {
            let i = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) { v[i + 1] } else { v[i - 1] + 1 };
            let from = x;
            while x < n && x - k < m && a[x as usize] == b[(x - k) as usize] {
                x += 1;
            }
            v[i] = x;
            let Some(left) = work.checked_sub(1 + (x - from) as usize) else {
                *work = 0;
                return None;
            };
            *work = left;
            if x >= n && x - k >= m {
                found = Some(d);
                break 'outer;
            }
        }
        trace.extend((-d..=d).step_by(2).map(|k| v[(k + offset) as usize]));
    }
    // Back from the end through the saved frontiers.
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=found?).rev() {
        let before = |k: i32| trace[start(d - 1) + ((k + d - 1) / 2) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && before(k - 1) < before(k + 1)) { k + 1 } else { k - 1 };
        let prev_x = before(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Same(x as usize, y as usize));
        }
        ops.push(if x == prev_x { Op::Add(prev_y as usize) } else { Op::Del(prev_x as usize) });
        x = prev_x;
        y = prev_y;
    }
    ops.extend((0..x as usize).rev().map(|at| Op::Same(at, at)));
    ops.reverse();
    Some(ops)
}

/// Words, runs of spaces and single other characters, as byte ranges.
fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let class = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };
        let mut end = at + c.len_utf8();
        if class(c) != 2 {
            while let Some(&(next, d)) = chars.peek() {
                if class(d) != class(c) {
                    break;
                }
                end = next + d.len_utf8();
                chars.next();
            }
        }
        out.push(at..end);
    }
    out
}

/// The changed words of a removed and an added line, as byte ranges in
/// each; none when the lines share too little for it to help.
fn words(old: &str, new: &str, work: &mut usize) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (a, b) = (tokens(old), tokens(new));
    if a.len().max(b.len()) > MAX_WORDS {
        return (Vec::new(), Vec::new());
    }
    let at: Vec<&str> = a.iter().map(|r| &old[r.clone()]).collect();
    let bt: Vec<&str> = b.iter().map(|r| &new[r.clone()]).collect();
    let ops = script(&at, &bt, MAX_WORD_EDITS, work);
    let same: usize = ops.iter().filter_map(|op| if let Op::Same(i, _) = op { Some(a[*i].len()) } else { None }).sum();
    if same * 2 < old.len().max(new.len()) {
        return (Vec::new(), Vec::new());
    }
    let merge = |ranges: &mut Vec<Range<usize>>, r: Range<usize>| match ranges.last_mut() {
        Some(last) if last.end == r.start => last.end = r.end,
        _ => ranges.push(r),
    };
    let (mut lo, mut ln) = (Vec::new(), Vec::new());
    for op in ops {
        match op {
            Op::Del(i) => merge(&mut lo, a[i].clone()),
            Op::Add(j) => merge(&mut ln, b[j].clone()),
            Op::Same(..) => {}
        }
    }
    (lo, ln)
}

/// The diff of `old` to `new` as hunks with `context` unchanged lines
/// around each change. `old` `None` is a new file: every line added.
pub fn diff(old: Option<&str>, new: &str, context: usize) -> Vec<Hunk> {
    let a: Vec<&str> = old.map_or_else(Vec::new, |old| old.lines().collect());
    let b: Vec<&str> = new.lines().collect();
    let ops = script(&a, &b, MAX_EDITS, &mut { WORK });
    // Each line's change and places; the kept ones' texts are copied last.
    struct Place {
        change: Change,
        old: Option<usize>,
        new: Option<usize>,
        lit: Vec<Range<usize>>,
    }
    let mut lines: Vec<Place> = Vec::with_capacity(ops.len());
    let mut work = WORK;
    let mut at = 0;
    while at < ops.len() {
        if let Op::Same(i, j) = ops[at] {
            lines.push(Place { change: Change::Same, old: Some(i), new: Some(j), lit: Vec::new() });
            at += 1;
            continue;
        }
        // A run of removals and additions: pair them for their words.
        let start = at;
        while at < ops.len() && !matches!(ops[at], Op::Same(..)) {
            at += 1;
        }
        let dels: Vec<usize> = ops[start..at].iter().filter_map(|op| if let Op::Del(i) = op { Some(*i) } else { None }).collect();
        let adds: Vec<usize> = ops[start..at].iter().filter_map(|op| if let Op::Add(j) = op { Some(*j) } else { None }).collect();
        let (mut old_lit, mut new_lit): (Vec<_>, Vec<_>) = dels.iter().zip(&adds).map(|(i, j)| words(a[*i], b[*j], &mut work)).unzip();
        old_lit.resize(dels.len(), Vec::new());
        new_lit.resize(adds.len(), Vec::new());
        lines.extend(dels.into_iter().zip(old_lit).map(|(i, lit)| Place { change: Change::Del, old: Some(i), new: None, lit }));
        lines.extend(adds.into_iter().zip(new_lit).map(|(j, lit)| Place { change: Change::Add, old: None, new: Some(j), lit }));
    }
    // Keep `context` lines around each change.
    let mut keep = vec![false; lines.len()];
    let mut kept_to = 0;
    for at in (0..lines.len()).filter(|at| lines[*at].change != Change::Same) {
        let end = (at + context + 1).min(lines.len());
        keep[at.saturating_sub(context).max(kept_to).min(end)..end].fill(true);
        kept_to = end;
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut current: Hunk = Vec::new();
    for (place, kept) in lines.into_iter().zip(keep) {
        if kept {
            let Place { change, old, new, lit } = place;
            let text = new.map(|j| b[j]).or(old.map(|i| a[i])).unwrap_or_default().to_owned();
            current.push(Line { change, old: old.map(|i| i + 1), new: new.map(|j| j + 1), text, lit });
        } else if !current.is_empty() {
            hunks.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        hunks.push(current);
    }
    hunks
}

/// Hunks ready to draw, with what a card says of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub hunks: Vec<Hunk>,
    /// Lines added and removed.
    pub added: usize,
    pub removed: usize,
}

impl Diff {
    pub fn new(hunks: Vec<Hunk>) -> Self {
        let (added, removed) = counts(&hunks);
        Self { hunks, added, removed }
    }

    /// The bytes it takes, about.
    fn size(&self) -> usize {
        self.hunks.iter().flatten().map(|line| size_of::<Line>() + line.text.len() + line.lit.len() * size_of::<Range<usize>>()).sum()
    }
}

/// Lines of unchanged text around each change on a card.
pub const CONTEXT: usize = 3;

/// The diffs a screen shows, kept across frames by what they compare.
/// Shared by clones of the state that owns it.
#[derive(Clone, Default)]
pub struct Diffs(Arc<Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    /// Seeded per screen: an agent can't make two edits that share a key.
    hasher: RandomState,
    diffs: HashMap<u64, Arc<Diff>>,
    size: usize,
}

/// Bytes of diffs kept before the cache starts over.
const DIFFS_KEPT: usize = 16 << 20;

impl Diffs {
    /// The diff of `old` to `new`, as [`diff`] with [`CONTEXT`], worked out
    /// once.
    pub fn of(&self, old: Option<&str>, new: &str) -> Arc<Diff> {
        let work = || Arc::new(Diff::new(diff(old, new, CONTEXT)));
        let Ok(mut kept) = self.0.lock() else { return work() };
        let key = kept.hasher.hash_one((old, new));
        if let Some(diff) = kept.diffs.get(&key) {
            return diff.clone();
        }
        let diff = work();
        let size = diff.size();
        if kept.size + size > DIFFS_KEPT {
            kept.diffs.clear();
            kept.size = 0;
        }
        kept.size += size;
        kept.diffs.insert(key, diff.clone());
        diff
    }
}

impl std::fmt::Debug for Diffs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Diffs")
    }
}

impl PartialEq for Diffs {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Diffs {}

/// Lines added and removed.
pub fn counts(hunks: &[Hunk]) -> (usize, usize) {
    let lines = hunks.iter().flatten();
    let added = lines.clone().filter(|line| line.change == Change::Add).count();
    (added, lines.filter(|line| line.change == Change::Del).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(hunks: &[Hunk]) -> Vec<String> {
        hunks
            .iter()
            .flatten()
            .map(|line| {
                let sign = match line.change {
                    Change::Same => ' ',
                    Change::Add => '+',
                    Change::Del => '-',
                };
                let n = line.new.or(line.old).unwrap_or(0);
                format!("{n}{sign}{}", line.text)
            })
            .collect()
    }

    #[test]
    fn a_changed_line_shows_removed_then_added_with_its_changed_word_lit() {
        let old = "pub fn add(left: u64, right: u64) -> u64 {\n    left - right\n}\n";
        let new = "pub fn add(left: u64, right: u64) -> u64 {\n    left + right\n}\n";
        let hunks = diff(Some(old), new, 3);
        assert_eq!(shown(&hunks), ["1 pub fn add(left: u64, right: u64) -> u64 {", "2-    left - right", "2+    left + right", "3 }"]);
        let lines: Vec<&Line> = hunks.iter().flatten().collect();
        assert_eq!(&lines[1].text[lines[1].lit[0].clone()], "-");
        assert_eq!(&lines[2].text[lines[2].lit[0].clone()], "+");
        assert_eq!(counts(&hunks), (1, 1));
    }

    #[test]
    fn far_apart_changes_are_hunks_with_their_context_and_numbers() {
        let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 3\n", "line three\n").replace("line 25\n", "").replace("line 30\n", "line 30\nline 31\n");
        let hunks = diff(Some(&old), &new, 3);
        assert_eq!(hunks.len(), 2, "{:#?}", shown(&hunks));
        assert_eq!(shown(&hunks[..1]), ["1 line 1", "2 line 2", "3-line 3", "3+line three", "4 line 4", "5 line 5", "6 line 6"]);
        // The removal and the addition at the end share one hunk: they are
        // within twice the context (3) of each other.
        let second = shown(&hunks[1..2]);
        assert_eq!(second.first().map(String::as_str), Some("22 line 22"));
        assert!(second.contains(&"25-line 25".to_owned()) && second.contains(&"30+line 31".to_owned()), "{second:#?}");
        // Lines unlike each other light no words.
        assert!(hunks[0][2].lit.is_empty() || &hunks[0][2].text[hunks[0][2].lit[0].clone()] == "3");
    }

    #[test]
    fn a_new_file_is_all_added_and_identical_texts_have_no_hunks() {
        let hunks = diff(None, "a\nb\n", 3);
        assert_eq!(shown(&hunks), ["1+a", "2+b"]);
        assert!(diff(Some("same\n"), "same\n", 3).is_empty());
        assert_eq!(shown(&diff(Some("a\n"), "", 3)), ["1-a"]);
    }
}
