//! Lane numbers in OSM connectivity relations run left to right in travel order.
//! They describe movements. Only direct, ordered continuations locate a strip of asphalt.
use crate::{Direction, PartKind, RoadSegment};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Connectivity {
    nodes: BTreeMap<i64, Vec<Movement>>,
}

#[derive(Debug)]
struct Movement {
    from: i64,
    to: i64,
    // Zero-based lane indices. Parenthesised targets require a lane change.
    direct: Vec<(u8, u8)>,
    counts: [usize; 2],
}

fn lane(s: &str) -> Option<u8> {
    s.trim().parse::<u8>().ok()?.checked_sub(1)
}

impl Movement {
    fn parse(from: i64, to: i64, text: &str) -> Option<Self> {
        let mut direct = Vec::new();
        let mut counts = [0; 2];
        for field in text.split('|') {
            let (source, targets) = field.split_once(':')?;
            let a = lane(source)?;
            counts[0] = counts[0].max(usize::from(a) + 1);
            for target in targets.split(',').map(str::trim) {
                let change = target.strip_prefix('(').and_then(|v| v.strip_suffix(')'));
                let b = lane(change.unwrap_or(target))?;
                counts[1] = counts[1].max(usize::from(b) + 1);
                if change.is_none() {
                    direct.push((a, b));
                }
            }
        }
        direct.sort_unstable();
        direct.dedup();
        Some(Self {
            from,
            to,
            direct,
            counts,
        })
    }

    /// All trunk lanes are reached in order, with at least one source
    /// serving consecutive targets. No crossing or skipped source.
    fn fans_out(&self, n: usize, total: usize) -> bool {
        n < total
            && self.counts == [n, total]
            && self.direct.len() == total
            && self.direct.first().is_some_and(|p| p.0 == 0)
            && self
                .direct
                .last()
                .is_some_and(|p| usize::from(p.0) + 1 == n)
            && self
                .direct
                .iter()
                .enumerate()
                .all(|(i, &(_, b))| usize::from(b) == i)
            && self.direct.windows(2).all(|p| p[1].0 - p[0].0 <= 1)
    }

    /// The branch must have one direct continuation per lane. A repeated target
    /// or a skipped lane cannot be drawn as a continuous bundle of dividers.
    fn start(&self, total: usize, n: usize, split: bool) -> Option<usize> {
        let limits = if split { [total, n] } else { [n, total] };
        if self.counts[0] > limits[0] || self.counts[1] > limits[1] || self.direct.len() != n {
            return None;
        }
        let &(a, b) = self.direct.first()?;
        let first = usize::from(if split { a } else { b });
        for (i, &(x, y)) in self.direct.iter().enumerate() {
            let pair = if split { (x, y) } else { (y, x) };
            if (usize::from(pair.0), usize::from(pair.1)) != (first + i, i) {
                return None;
            }
        }
        // The junction looks outwards along the trunk. At a split that is
        // opposite to the driver's direction.
        Some(if split { total - first - n } else { first })
    }
}

/// First lane of each branch on the trunk, indexed by input arm.
#[derive(Debug)]
pub(super) struct Groups {
    pub trunk: usize,
    pub starts: Vec<usize>,
    /// One incoming lane can fan out across several trunk lanes.
    pub fan: Option<usize>,
}

impl Connectivity {
    /// Record a single via-node movement. Unsupported syntax (including shared
    /// centre lanes) leaves the junction to the geometric fallback.
    pub fn insert(&mut self, via: i64, from: i64, to: i64, text: &str) -> bool {
        let Some(movement) = Movement::parse(from, to, text) else {
            return false;
        };
        self.nodes.entry(via).or_default().push(movement);
        true
    }

    pub(super) fn at_nodes(
        &self,
        ends: &crate::network::Ends,
        segments: &[RoadSegment<'_>],
        way: &impl Fn(usize) -> i64,
    ) -> BTreeMap<i64, Groups> {
        if self.nodes.is_empty() {
            return BTreeMap::new();
        }
        ends.iter()
            .filter_map(|(&node, arms)| self.groups(node, arms, segments, way).map(|g| (node, g)))
            .collect()
    }

    fn groups(
        &self,
        node: i64,
        arms: &[(usize, usize)],
        segments: &[RoadSegment<'_>],
        way: &impl Fn(usize) -> i64,
    ) -> Option<Groups> {
        if arms.len() < 3 {
            return None;
        }
        let movements = self.nodes.get(&node)?;
        let mut roads = Vec::with_capacity(arms.len());
        for &(i, end) in arms {
            let s = segments[i].section;
            let dir = s.oneway()?;
            if s.parts.iter().any(|p| p.kind == PartKind::Turn) {
                return None;
            }
            let id = way(i);
            if roads.iter().any(|&(other, _, _)| other == id) {
                return None;
            }
            roads.push((id, (end == 0) == (dir == Direction::Forward), s.lanes(dir)));
        }
        let trunk = roads
            .iter()
            .position(|a| roads.iter().filter(|b| b.1 == a.1).count() == 1)?;
        let (id, leaves, total) = roads[trunk];
        let mut starts = vec![0; arms.len()];
        let mut fan = None;
        for (j, &(other, _, count)) in roads.iter().enumerate() {
            if j == trunk {
                continue;
            }
            let pair = if leaves { (other, id) } else { (id, other) };
            let mut matching = movements.iter().filter(|m| (m.from, m.to) == pair);
            let first = matching.next()?;
            if let Some(start) = first.start(total, count, !leaves) {
                if matching.any(|m| m.start(total, count, !leaves) != Some(start)) {
                    return None;
                }
                starts[j] = start;
            } else if leaves
                && arms.len() == 3
                && fan.is_none()
                && first.fans_out(count, total)
                && matching.all(|m| m.direct == first.direct && m.counts == first.counts)
            {
                fan = Some(j);
            } else {
                return None;
            }
        }
        Some(Groups { trunk, starts, fan })
    }
}
