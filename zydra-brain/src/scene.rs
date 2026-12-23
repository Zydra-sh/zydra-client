// SPDX-License-Identifier: AGPL-3.0-only
//! The graph in space: each note a point, its size from its links, its
//! colour from its keyword cluster; a force layout (d3-force's model:
//! many-body repulsion, link springs, velocity decay, a cooling alpha) with
//! a pull towards each note's cluster, so keywords gather into clouds
//! instead of one hairball.

use std::collections::HashMap;

use zydra_agentd::graph::{Graph, Kind};

/// Keyword clouds, at most.
const MAX_CLUSTERS: usize = 8;
/// The agent's touch counts as recent this long (seconds).
pub const RECENT: i64 = 3 * 24 * 3600;
/// The layout stops below this alpha.
const ALPHA_MIN: f32 = 0.002;
const ALPHA_DECAY: f32 = 0.0228;
const VELOCITY_DECAY: f32 = 0.4;
/// Many-body strength (negative: notes push each other apart).
const CHARGE: f32 = -45.0;
/// The springs' rest length within a cloud and across clouds.
const NEAR: f32 = 16.0;
const FAR: f32 = 34.0;
/// How hard a note is pulled to its cloud's place (the agent's notes to
/// the middle), and a note of no cloud to the middle.
const ANCHOR: f32 = 0.12;
const LOOSE: f32 = 0.012;

/// The desktop's colours: its terminal's background, text and first eight
/// palette entries (what the desktop's dark look uses when the terminal
/// doesn't say).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub ansi: [[u8; 3]; 8],
}

impl Palette {
    /// The desktop's dark look (as ZPKM's Emacs views draw it).
    pub const DARK: Self = Self {
        bg: [0x16, 0x1a, 0x24],
        fg: [0xe1, 0xe5, 0xef],
        ansi: [[0x16, 0x1a, 0x24], [0xda, 0x48, 0x4b], [0x78, 0xc8, 0x82], [0xd6, 0xac, 0x5c], [0x7a, 0xa2, 0xeb], [0x9a, 0x6d, 0xcd], [0x31, 0x9d, 0xab], [0xe1, 0xe5, 0xef]],
    };

    /// The desktop's accent (palette blue), the agent's colour here.
    pub fn accent(&self) -> [f32; 3] {
        unit(self.ansi[4])
    }

    /// The keyword clouds' colours, in order: Zydra's calm brand set
    /// (brand/README.md: purple, crema, foam, roast, with a muted teal, sage,
    /// rose and lavender grey beside them), not the terminal's saturated
    /// palette; the accent stays the agent's.
    fn cloud(&self, index: usize) -> [f32; 3] {
        CLOUDS[index % CLOUDS.len()].map(|c| f32::from(c) / 255.0)
    }

    /// Notes of no cloud.
    fn plain(&self) -> [f32; 3] {
        mix(unit(self.bg), unit(self.fg), 0.55)
    }
}

pub fn unit(rgb: [u8; 3]) -> [f32; 3] {
    rgb.map(|c| f32::from(c) / 255.0)
}

pub fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// The keyword clouds' colours (see `Palette::cloud`).
const CLOUDS: [[u8; 3]; 8] = [
    [0xa9, 0xa1, 0xe1], // purple
    [0xb0, 0x79, 0x3f], // crema
    [0x6f, 0xa3, 0xa6], // muted teal
    [0xe2, 0xcd, 0xad], // foam
    [0x8f, 0xae, 0x8f], // sage
    [0xa0, 0x72, 0x52], // roast, lightened for a dark canvas
    [0xbd, 0x86, 0x88], // dusty rose
    [0x9a, 0x94, 0xb0], // lavender grey
];

pub struct Cluster {
    pub name: String,
    pub color: [f32; 3],
    pub count: usize,
}

pub struct Node {
    pub pos: [f32; 3],
    vel: [f32; 3],
    /// Radius in world units.
    pub size: f32,
    pub color: [f32; 3],
    pub cluster: Option<usize>,
    /// Where the layout pulls it, and how hard.
    home: [f32; 3],
    pull: f32,
    /// The agent touched it recently (or wrote it then).
    pub fresh: bool,
}

pub struct Scene {
    pub graph: Graph,
    pub nodes: Vec<Node>,
    pub clusters: Vec<Cluster>,
    /// Each note's linked notes.
    pub neighbours: Vec<Vec<u32>>,
    /// Notes by links, most first: who gets a label.
    pub ranked: Vec<u32>,
    alpha: f32,
    /// Springs' rest lengths and strengths, and the end's share (d3's bias).
    springs: Vec<(u32, u32, f32, f32, f32)>,
}

/// A number from `seed` in [0, 1) (SplitMix64).
fn random(seed: &mut u64) -> f32 {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// A point in the unit ball, from `seed`.
fn in_ball(seed: &mut u64) -> [f32; 3] {
    loop {
        let p = [random(seed) * 2.0 - 1.0, random(seed) * 2.0 - 1.0, random(seed) * 2.0 - 1.0];
        if p[0] * p[0] + p[1] * p[1] + p[2] * p[2] <= 1.0 {
            return p;
        }
    }
}

fn seed_of(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

impl Scene {
    pub fn new(graph: Graph, palette: &Palette, now: i64) -> Self {
        let n = graph.notes.len();
        // Clouds: the commonest main keywords (a note's first, in Denote's
        // order) of the notes the person wrote.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for note in graph.notes.iter().filter(|note| !note.agent) {
            if let Some(tag) = note.tags.first() {
                *counts.entry(tag.as_str()).or_default() += 1;
            }
        }
        let least = 3.max(n / 60);
        let mut common: Vec<(&str, usize)> = counts.into_iter().filter(|(_, count)| *count >= least).collect();
        common.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        common.truncate(MAX_CLUSTERS);
        let mut clusters: Vec<Cluster> = common.iter().enumerate().map(|(index, (name, _))| Cluster { name: (*name).to_owned(), color: palette.cloud(index), count: 0 }).collect();
        // Each cloud has its place on a sphere round the middle; the
        // agent's notes hold the middle and reach out into the clouds.
        let reach = 11.0 * (n as f32).sqrt().max(6.0);
        let centres: Vec<[f32; 3]> = (0..clusters.len()).map(|index| fibonacci(index, clusters.len(), reach)).collect();
        let mut nodes = Vec::with_capacity(n);
        for note in &graph.notes {
            let cluster = if note.agent { None } else { note.tags.iter().find_map(|tag| clusters.iter().position(|cluster| &cluster.name == tag)) };
            if let Some(cluster) = cluster {
                clusters[cluster].count += 1;
            }
            let fresh = note.touched.is_some_and(|touched| now - touched < RECENT);
            let color = if note.agent { palette.accent() } else { cluster.map_or_else(|| palette.plain(), |cluster| clusters[cluster].color) };
            let mut seed = seed_of(&note.id);
            let ball = in_ball(&mut seed);
            let (home, pull) = match cluster {
                Some(cluster) => (centres[cluster], ANCHOR),
                None if note.agent => ([0.0; 3], ANCHOR),
                None => ([0.0; 3], LOOSE),
            };
            let pos = [0, 1, 2].map(|axis| home[axis] + ball[axis] * reach * 0.25);
            nodes.push(Node { pos, vel: [0.0; 3], home, pull, size: 1.0 + 0.55 * (note.degree as f32).sqrt(), color, cluster, fresh });
        }
        let mut neighbours = vec![Vec::new(); n];
        let mut count = vec![0u32; n];
        for link in &graph.links {
            neighbours[link.from].push(link.to as u32);
            neighbours[link.to].push(link.from as u32);
            count[link.from] += 1;
            count[link.to] += 1;
        }
        let springs = graph
            .links
            .iter()
            .map(|link| {
                let (a, b) = (link.from, link.to);
                let same = nodes[a].cluster.is_some() && nodes[a].cluster == nodes[b].cluster;
                let length = if same || link.kind == Kind::Agent { NEAR } else { FAR };
                // Links across clouds pull less, so the clouds stay apart.
                let strength = if same { 1.0 } else { 0.25 } / count[a].min(count[b]).max(1) as f32;
                let bias = count[a] as f32 / (count[a] + count[b]).max(1) as f32;
                (a as u32, b as u32, length, strength, bias)
            })
            .collect();
        let mut ranked: Vec<u32> = (0..n as u32).collect();
        ranked.sort_by(|a, b| graph.notes[*b as usize].degree.cmp(&graph.notes[*a as usize].degree).then(a.cmp(b)));
        Self { graph, nodes, clusters, neighbours, ranked, alpha: 1.0, springs }
    }

    /// The layout still moves.
    pub fn settling(&self) -> bool {
        self.alpha >= ALPHA_MIN
    }

    /// One step of the layout.
    pub fn tick(&mut self) {
        if !self.settling() {
            return;
        }
        let alpha = self.alpha;
        let n = self.nodes.len();
        // Many-body, every pair: structure of arrays so the inner loop
        // vectorises; threads past a few hundred notes.
        let xs: Vec<f32> = self.nodes.iter().map(|node| node.pos[0]).collect();
        let ys: Vec<f32> = self.nodes.iter().map(|node| node.pos[1]).collect();
        let zs: Vec<f32> = self.nodes.iter().map(|node| node.pos[2]).collect();
        let mut push = vec![[0.0f32; 3]; n];
        let strength = CHARGE * alpha;
        let body = |range: std::ops::Range<usize>, out: &mut [[f32; 3]]| {
            for (slot, i) in out.iter_mut().zip(range) {
                let (x, y, z) = (xs[i], ys[i], zs[i]);
                let (mut fx, mut fy, mut fz) = (0.0f32, 0.0f32, 0.0f32);
                for j in 0..n {
                    let (dx, dy, dz) = (xs[j] - x, ys[j] - y, zs[j] - z);
                    let l2 = (dx * dx + dy * dy + dz * dz).max(4.0);
                    let w = if j == i { 0.0 } else { strength / l2 };
                    fx += dx * w;
                    fy += dy * w;
                    fz += dz * w;
                }
                *slot = [fx, fy, fz];
            }
        };
        let threads = if n < 400 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) };
        if threads == 1 {
            body(0..n, &mut push);
        } else {
            let chunk = n.div_ceil(threads);
            std::thread::scope(|scope| {
                for (index, out) in push.chunks_mut(chunk).enumerate() {
                    let body = &body;
                    scope.spawn(move || body(index * chunk..index * chunk + out.len(), out));
                }
            });
        }
        for (node, push) in self.nodes.iter_mut().zip(&push) {
            for axis in 0..3 {
                node.vel[axis] += push[axis];
            }
        }
        // Springs.
        for &(a, b, length, strength, bias) in &self.springs {
            let (a, b) = (a as usize, b as usize);
            let pa = self.nodes[a].pos;
            let pb = self.nodes[b].pos;
            let d = [pb[0] + self.nodes[b].vel[0] - pa[0] - self.nodes[a].vel[0], pb[1] + self.nodes[b].vel[1] - pa[1] - self.nodes[a].vel[1], pb[2] + self.nodes[b].vel[2] - pa[2] - self.nodes[a].vel[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-3);
            let f = (l - length) / l * alpha * strength;
            for axis in 0..3 {
                self.nodes[b].vel[axis] -= d[axis] * f * bias;
                self.nodes[a].vel[axis] += d[axis] * f * (1.0 - bias);
            }
        }
        // Each note to its cloud's place.
        for node in &mut self.nodes {
            for axis in 0..3 {
                node.vel[axis] += (node.home[axis] - node.pos[axis]) * node.pull * alpha;
            }
        }
        let mut mean = [0.0f32; 3];
        for node in &mut self.nodes {
            for axis in 0..3 {
                node.vel[axis] *= 1.0 - VELOCITY_DECAY;
                node.pos[axis] += node.vel[axis];
                mean[axis] += node.pos[axis];
            }
        }
        if n > 0 {
            let mean = mean.map(|sum| sum / n as f32);
            for node in &mut self.nodes {
                for axis in 0..3 {
                    node.pos[axis] -= mean[axis];
                }
            }
        }
        self.alpha += (0.0 - self.alpha) * ALPHA_DECAY;
    }

    /// Runs the layout to rest.
    pub fn settle(&mut self) {
        while self.settling() {
            self.tick();
        }
    }

    /// The radius holding most notes (the 95th percentile of distances from
    /// the middle), for framing.
    pub fn extent(&self) -> f32 {
        let mut distances: Vec<f32> = self.nodes.iter().map(|node| (node.pos[0].powi(2) + node.pos[1].powi(2) + node.pos[2].powi(2)).sqrt()).collect();
        if distances.is_empty() {
            return 50.0;
        }
        distances.sort_by(f32::total_cmp);
        distances[(distances.len() * 90 / 100).min(distances.len() - 1)].max(30.0)
    }

    /// The middle of `cluster`'s notes.
    #[cfg(test)]
    pub fn middle(&self, cluster: usize) -> [f32; 3] {
        let mut sum = [0.0f32; 3];
        let mut count = 0;
        for node in self.nodes.iter().filter(|node| node.cluster == Some(cluster)) {
            for axis in 0..3 {
                sum[axis] += node.pos[axis];
            }
            count += 1;
        }
        sum.map(|v| v / count.max(1) as f32)
    }
}

/// Point `index` of `count` spread evenly on a sphere of `radius`.
fn fibonacci(index: usize, count: usize, radius: f32) -> [f32; 3] {
    if count <= 1 {
        return [0.0; 3];
    }
    let y = 1.0 - 2.0 * (index as f32 + 0.5) / count as f32;
    let r = (1.0 - y * y).sqrt();
    let theta = index as f32 * 2.399_963;
    [r * theta.cos() * radius, y * radius * 0.7, r * theta.sin() * radius]
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_agentd::graph::{Link, Node as Note};

    fn note(id: usize, tags: &[&str], degree: usize, agent: bool, touched: Option<i64>) -> Note {
        Note { id: format!("20261201T{id:06}"), title: format!("Note {id}"), tags: tags.iter().map(|tag| (*tag).to_owned()).collect(), file: String::new(), degree, agent, touched }
    }

    /// Common main keywords become clouds with their own colours, a note joins
    /// its first keyword's cloud, the agent's notes take the accent and
    /// only recent touches count as fresh; the layout settles with the
    /// clouds apart.
    #[test]
    fn clouds_colours_and_a_settled_layout() {
        let mut notes = Vec::new();
        for id in 0..12 {
            notes.push(note(id, if id < 6 { &["books", "ideas"] } else { &["garden"] }, 1, false, None));
        }
        notes.push(note(20, &["feed", "books"], 2, true, Some(1_000)));
        notes.push(note(21, &["rare"], 0, false, Some(1)));
        let links = (0..5).map(|i| Link { from: i, to: i + 1, kind: Kind::Denote }).chain((6..11).map(|i| Link { from: i, to: i + 1, kind: Kind::Denote })).collect();
        let graph = Graph { notes, links, missing: Vec::new() };
        let palette = Palette::DARK;
        let mut scene = Scene::new(graph, &palette, 1_000 + RECENT - 1);
        let names: Vec<&str> = scene.clusters.iter().map(|cluster| cluster.name.as_str()).collect();
        assert_eq!(names, ["books", "garden"], "clouds come from main (first) keywords");
        assert_eq!(scene.nodes[0].cluster, Some(0));
        assert_eq!(scene.nodes[7].cluster, Some(1));
        assert_eq!(scene.nodes[13].cluster, None, "rare keywords make no cloud");
        assert_eq!(scene.nodes[12].color, palette.accent());
        assert!(scene.nodes[12].fresh && !scene.nodes[13].fresh);
        assert_ne!(scene.clusters[0].color, scene.clusters[1].color);
        scene.settle();
        let apart = {
            let (a, b) = (scene.middle(0), scene.middle(1));
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
        };
        let spread = (0..6).map(|i| {
            let (p, m) = (scene.nodes[i].pos, scene.middle(0));
            ((p[0] - m[0]).powi(2) + (p[1] - m[1]).powi(2) + (p[2] - m[2]).powi(2)).sqrt()
        });
        assert!(spread.clone().all(|d| d < apart), "a cloud's notes sit closer to its middle than the clouds to each other: {apart} vs {:?}", spread.collect::<Vec<_>>());
        assert!(scene.nodes.iter().all(|node| node.pos.iter().all(|v| v.is_finite())));
    }
}
