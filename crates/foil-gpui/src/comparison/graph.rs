use std::{cmp::Reverse, collections::HashMap, ops::RangeInclusive};

use foil_project::session::versions::{Branch, BranchId, CheckpointId, VersionBook};
use gpui_kit::{
    BorderStyle, Bounds, IntoElement, PathBuilder, Pixels, Styled as _, Window, canvas, fill,
    outline, point, px,
};

use crate::theme::{Palette, unit};

/// Further simultaneous branches share the last lane. Every row also names its branch.
const MAX_LANES: usize = 6;
const LANE_WIDTH: f32 = 12.;
const GUTTER_INSET: f32 = 8.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Item {
    Branch(BranchId),
    Checkpoint(CheckpointId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Row {
    pub item: Item,
    pub lane: u8,
    /// A line from the top edge to the mark.
    pub above: bool,
    /// A line from the mark to the bottom edge.
    pub below: bool,
    /// Lanes that cross the whole row, one bit each.
    pub through: u8,
    /// Lanes that reach the mark from the top edge: branches that start here.
    pub forks: u8,
    /// Lanes that the mark reaches at the bottom edge: branches merged here.
    pub merges: u8,
}

/// The rows of the History list, newest first, with the lines that connect them.
pub(super) struct Graph {
    pub rows: Vec<Row>,
    pub lanes: u8,
    active: (u8, RangeInclusive<usize>),
}

#[derive(Clone, Copy)]
pub(super) enum Mark {
    Square,
    Filled,
    Hollow,
}

impl Graph {
    pub(super) fn new(book: &VersionBook) -> Self {
        let branches: Vec<&Branch> = book.branches().collect();
        let index = |id: BranchId| {
            branches
                .binary_search_by_key(&id, |branch| branch.id())
                .ok()
        };

        // A branch row sits right above the newest checkpoint that uses the branch. After a
        // merge that is the merge itself, so its line never crosses the merged working copy.
        let mut anchors: Vec<_> = branches
            .iter()
            .map(|branch| (branch.base(), false))
            .collect();
        let mut merged: HashMap<CheckpointId, Vec<usize>> = HashMap::new();
        for checkpoint in book.checkpoints() {
            let id = checkpoint.id();
            let own = index(checkpoint.branch());
            let sources: Vec<_> = book
                .merge_parents(id)
                .into_iter()
                .filter_map(|id| index(book.checkpoint(id)?.branch()))
                .filter(|&source| Some(source) != own)
                .collect();
            for &source in &sources {
                anchors[source] = (Some(id), false);
            }
            if let Some(own) = own {
                anchors[own] = (Some(id), true);
            }
            if !sources.is_empty() {
                merged.insert(id, sources);
            }
        }
        let mut order: Vec<usize> = (0..branches.len()).collect();
        order.sort_by_key(|&ix| {
            let (anchor, own) = anchors[ix];
            (anchor.is_some(), Reverse(anchor), own, Reverse(ix))
        });

        let count = branches.len() + book.checkpoints().len();
        let mut items = Vec::with_capacity(count);
        let mut spans = vec![(0, 0); branches.len()];
        let mut positions = HashMap::with_capacity(book.checkpoints().len());
        let mut next = order.iter().copied().peekable();
        let mut open = |items: &mut Vec<_>, spans: &mut [(usize, usize)], anchor| {
            while let Some(ix) = next.next_if(|&ix| anchors[ix].0 == anchor) {
                spans[ix] = (items.len(), items.len());
                items.push((Item::Branch(branches[ix].id()), Some(ix)));
            }
        };
        open(&mut items, &mut spans, None);
        for checkpoint in book.checkpoints().rev() {
            let id = checkpoint.id();
            open(&mut items, &mut spans, Some(id));
            let own = index(checkpoint.branch());
            if let Some(own) = own {
                spans[own].1 = items.len();
            }
            positions.insert(id, items.len());
            items.push((Item::Checkpoint(id), own));
        }
        for (span, branch) in spans.iter_mut().zip(&branches) {
            if let Some(&base) = branch.base().and_then(|base| positions.get(&base)) {
                span.1 = base;
            }
        }

        let root = branches.iter().position(|branch| branch.base().is_none());
        let mut lanes = vec![0; branches.len()];
        // The first row that each lane can be used from again.
        let mut free = [0; MAX_LANES];
        for &ix in order.iter().filter(|&&ix| Some(ix) != root) {
            let (start, end) = spans[ix];
            let lane = (1..MAX_LANES)
                .find(|&lane| free[lane] <= start)
                .unwrap_or(MAX_LANES - 1);
            free[lane] = free[lane].max(end + 1);
            lanes[ix] = lane as u8;
        }

        let mut rows: Vec<_> = items
            .iter()
            .map(|&(item, own)| Row {
                item,
                lane: own.map_or(0, |own| lanes[own]),
                above: false,
                below: false,
                through: 0,
                forks: 0,
                merges: 0,
            })
            .collect();
        for (ix, &(start, end)) in spans.iter().enumerate() {
            let lane = 1 << lanes[ix];
            for at in start..=end {
                let row = &mut rows[at];
                if items[at].1 == Some(ix) {
                    row.above = at > start;
                    row.below = at < end;
                } else if at == end {
                    row.forks |= lane;
                } else {
                    row.through |= lane;
                }
            }
        }
        for (id, sources) in &merged {
            for &source in sources {
                rows[positions[id]].merges |= 1 << lanes[source];
            }
        }
        let active = index(book.active_branch()).unwrap_or_default();
        Self {
            rows,
            lanes: lanes.iter().max().map_or(1, |lane| lane + 1),
            active: (lanes[active], spans[active].0..=spans[active].1),
        }
    }

    pub(super) fn position(&self, item: Item) -> Option<usize> {
        self.rows.iter().position(|row| row.item == item)
    }

    /// Draws the lines beside one row. The row's text carries the same facts.
    pub(super) fn gutter(&self, ix: usize, mark: Mark, p: Palette) -> impl IntoElement + use<> {
        let row = self.rows[ix];
        let active = self.active.1.contains(&ix).then_some(self.active.0);
        // The active branch ends on the row of its base, whose mark is another branch's.
        let active_mark = active == Some(row.lane) && row.forks & (1 << row.lane) == 0;
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| row.paint(bounds, mark, active, active_mark, p, window),
        )
        .flex_none()
        .w(unit(LANE_WIDTH * f32::from(self.lanes) + GUTTER_INSET))
        .h_full()
    }
}

fn bits(lanes: u8) -> impl Iterator<Item = u8> {
    (0..MAX_LANES as u8).filter(move |lane| lanes & (1 << lane) != 0)
}

impl Row {
    fn paint(
        self,
        bounds: Bounds<Pixels>,
        mark: Mark,
        active: Option<u8>,
        active_mark: bool,
        p: Palette,
        window: &mut Window,
    ) {
        let rem = window.rem_size();
        let line = px(1.);
        let x =
            |lane: u8| bounds.left() + unit(LANE_WIDTH * (f32::from(lane) + 0.5)).to_pixels(rem);
        let color = |lane| {
            if active == Some(lane) {
                p.accent
            } else {
                p.secondary
            }
        };
        let vertical = |lane: u8, top: Pixels, bottom: Pixels, window: &mut Window| {
            window.paint_quad(fill(
                Bounds::from_corners(
                    point(x(lane) - line / 2., top),
                    point(x(lane) + line / 2., bottom),
                ),
                color(lane),
            ));
        };
        let center = point(x(self.lane), bounds.center().y);
        let radius = unit(if matches!(mark, Mark::Hollow) { 3. } else { 4. }).to_pixels(rem);

        for lane in bits(self.through) {
            vertical(lane, bounds.top(), bounds.bottom(), window);
        }
        if self.above {
            vertical(self.lane, bounds.top(), center.y - radius, window);
        }
        if self.below {
            vertical(self.lane, center.y + radius, bounds.bottom(), window);
        }
        for (lanes, edge) in [(self.forks, bounds.top()), (self.merges, bounds.bottom())] {
            for lane in bits(lanes) {
                if lane == self.lane {
                    let (top, bottom) = if edge < center.y {
                        (edge, center.y - radius)
                    } else {
                        (center.y + radius, edge)
                    };
                    vertical(lane, top, bottom, window);
                    continue;
                }
                let side = if lane > self.lane { radius } else { -radius };
                let mut path = PathBuilder::stroke(line);
                path.move_to(point(x(lane), edge));
                path.curve_to(point(center.x + side, center.y), point(x(lane), center.y));
                if let Ok(path) = path.build() {
                    window.paint_path(path, color(lane));
                }
            }
        }

        let color = if active_mark { p.accent } else { p.secondary };
        let shape = Bounds::from_corners(
            point(center.x - radius, center.y - radius),
            point(center.x + radius, center.y + radius),
        );
        window.paint_quad(match mark {
            Mark::Square => outline(shape, color, BorderStyle::Solid),
            Mark::Filled => fill(shape, color).corner_radii(radius),
            Mark::Hollow => outline(shape, color, BorderStyle::Solid).corner_radii(radius),
        });
    }
}

#[cfg(test)]
mod tests {
    use foil_project::session::{
        Command, Session,
        versions::{VersionFrom, VersionOp, VersionReason},
    };

    use super::*;

    fn commit(session: &mut Session, op: VersionOp) {
        let transition = session.prepare_version(op).unwrap();
        session.commit_version(transition).unwrap();
    }

    fn checkpoint(session: &mut Session, label: &str) -> CheckpointId {
        commit(
            session,
            VersionOp::Checkpoint {
                label: label.into(),
                reason: VersionReason::Manual,
            },
        );
        session.versions().checkpoints().next_back().unwrap().id()
    }

    fn branch(session: &mut Session, name: &str, from: CheckpointId, switch: bool) -> BranchId {
        commit(
            session,
            VersionOp::CreateBranch {
                name: name.into(),
                from: VersionFrom::Checkpoint(from),
                switch,
            },
        );
        session.versions().branches().next_back().unwrap().id()
    }

    fn merge(session: &mut Session, branch: BranchId) -> CheckpointId {
        let plan = session.merge_request(branch).unwrap().plan().unwrap();
        commit(session, VersionOp::Merge(Box::new(plan)));
        session.versions().checkpoints().next_back().unwrap().id()
    }

    fn row(graph: &Graph, item: Item) -> (usize, Row) {
        let ix = graph.position(item).unwrap();
        (ix, graph.rows[ix])
    }

    /// Every line that leaves a row must arrive in the next one.
    fn assert_connected(graph: &Graph) {
        for pair in graph.rows.windows(2) {
            let down = pair[0].through
                | pair[0].merges
                | if pair[0].below { 1 << pair[0].lane } else { 0 };
            let up =
                pair[1].through | pair[1].forks | if pair[1].above { 1 << pair[1].lane } else { 0 };
            assert_eq!(down, up, "{pair:?}");
        }
        let last = graph.rows.last().unwrap();
        assert!(!last.below && last.through | last.merges == 0);
    }

    #[test]
    fn a_new_project_shows_its_only_working_copy() {
        let session = Session::empty();
        let graph = Graph::new(session.versions());
        let main = session.versions().active_branch();
        assert_eq!(graph.rows.len(), 1);
        assert_eq!(graph.lanes, 1);
        let (_, row) = row(&graph, Item::Branch(main));
        assert!(row.lane == 0 && !row.above && !row.below);
    }

    #[test]
    fn a_branch_leaves_its_base_and_returns_in_the_merge() {
        let mut session = Session::empty();
        let main = session.versions().active_branch();
        let base = checkpoint(&mut session, "Base");
        let alternate = branch(&mut session, "Alternate", base, true);
        session.execute(Command::SetTempo(96)).unwrap();
        let louder = checkpoint(&mut session, "Faster");
        commit(&mut session, VersionOp::Switch(main));

        let graph = Graph::new(session.versions());
        assert_connected(&graph);
        let (fork, at_base) = row(&graph, Item::Checkpoint(base));
        assert_eq!(at_base.forks, 1 << 1);
        assert!(row(&graph, Item::Branch(alternate)).0 < row(&graph, Item::Checkpoint(louder)).0);
        assert!(row(&graph, Item::Branch(main)).0 < fork);

        let merged = merge(&mut session, alternate);
        let graph = Graph::new(session.versions());
        assert_connected(&graph);
        assert_eq!(graph.lanes, 2);
        let (at, row_merged) = row(&graph, Item::Checkpoint(merged));
        assert_eq!((row_merged.lane, row_merged.merges), (0, 1 << 1));
        // The merged working copy stays above the merge.
        let (alternate, row_alternate) = row(&graph, Item::Branch(alternate));
        assert!(alternate < at);
        assert_eq!(row_alternate.lane, 1);
        assert_eq!(row(&graph, Item::Branch(main)).0, at - 1);
        assert_eq!(row(&graph, Item::Checkpoint(louder)).1.lane, 1);
    }

    #[test]
    fn a_branch_without_checkpoints_of_its_own_has_a_row() {
        let mut session = Session::empty();
        let base = checkpoint(&mut session, "Base");
        let idle = branch(&mut session, "Idle", base, false);
        checkpoint(&mut session, "Later");
        let graph = Graph::new(session.versions());
        assert_connected(&graph);
        let (at, row_idle) = row(&graph, Item::Branch(idle));
        assert!(row_idle.below && !row_idle.above);
        assert_eq!(row(&graph, Item::Checkpoint(base)).0, at + 1);
    }

    #[test]
    fn finished_lanes_are_used_again() {
        let mut session = Session::empty();
        let first = checkpoint(&mut session, "First");
        let older = branch(&mut session, "Older", first, false);
        let second = checkpoint(&mut session, "Second");
        let newer = branch(&mut session, "Newer", second, false);
        let graph = Graph::new(session.versions());
        assert_connected(&graph);
        assert_eq!(graph.lanes, 2);
        assert_eq!(row(&graph, Item::Branch(older)).1.lane, 1);
        assert_eq!(row(&graph, Item::Branch(newer)).1.lane, 1);
    }

    #[test]
    fn many_simultaneous_branches_stay_within_the_lane_limit() {
        let mut session = Session::empty();
        let base = checkpoint(&mut session, "Base");
        let branches: Vec<_> = (0..8)
            .map(|ix| branch(&mut session, &format!("Take {ix}"), base, false))
            .collect();
        checkpoint(&mut session, "Later");
        let graph = Graph::new(session.versions());
        assert_eq!(usize::from(graph.lanes), MAX_LANES);
        assert_eq!(graph.rows.len(), branches.len() + 1 + 2);
        assert!(
            branches
                .iter()
                .all(|&id| usize::from(row(&graph, Item::Branch(id)).1.lane) < MAX_LANES)
        );
        // Newer branches come first, right above their base.
        let at = |id| row(&graph, Item::Branch(id)).0;
        assert!(branches.windows(2).all(|pair| at(pair[1]) < at(pair[0])));
        assert_eq!(row(&graph, Item::Checkpoint(base)).0, at(branches[0]) + 1);
    }
}
