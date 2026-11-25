use super::{DrawOrder, PaintOperation, Quad, Scene};
use crate::{Bounds, ContentMask, Edges, Point, ScaledPixels};
use itertools::Itertools;
use smallvec::SmallVec;
use std::{
    collections::HashMap,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_SCENE_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Semantic source data. Geometry stays separate from expanded raster coverage.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct ScaledMergeBox {
    pub quad: Quad,
    /// Unclipped conservative coverage, including geometry expansion and antialiasing.
    pub raster_bounds: Bounds<ScaledPixels>,
}

/// Identifies the behavior shared by sources that can belong to the same component.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct MergeBehaviorId(pub u32);

/// Conservative bounds for finding neighbors, with endpoints retained exactly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MergeBounds {
    /// Upper left endpoint.
    pub minimum: Point<ScaledPixels>,
    /// Lower right endpoint.
    pub maximum: Point<ScaledPixels>,
}

impl From<Bounds<ScaledPixels>> for MergeBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            minimum: bounds.origin,
            maximum: bounds.bottom_right(),
        }
    }
}

impl MergeBounds {
    fn is_finite_nonempty(self) -> bool {
        self.minimum.x.0.is_finite()
            && self.minimum.y.0.is_finite()
            && self.maximum.x.0.is_finite()
            && self.maximum.y.0.is_finite()
            && self.minimum.x.0 < self.maximum.x.0
            && self.minimum.y.0 < self.maximum.y.0
    }

    fn intersects(self, other: Self) -> bool {
        self.minimum.x < other.maximum.x
            && self.maximum.x > other.minimum.x
            && self.minimum.y < other.maximum.y
            && self.maximum.y > other.minimum.y
    }
}

// Behavior branches opt in when their connection rule implies overlap on both axes.
#[allow(
    dead_code,
    reason = "Behavior branches select the policy at registration"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandidateOverlap {
    Closed,
    Strict,
}

impl CandidateOverlap {
    fn reaches(self, end: ScaledPixels, start: ScaledPixels) -> bool {
        match self {
            Self::Closed => end.0 >= start.0,
            Self::Strict => end > start,
        }
    }
}

/// Behavior-specific input for a merge source.
#[derive(Clone)]
pub struct MergeSourceOptions {
    /// Sources with this ID share the same connection rule.
    pub behavior: MergeBehaviorId,
    /// Bounds for the connection rule. When absent, use clipped raster coverage.
    pub candidate_bounds: Option<MergeBounds>,
    /// Symmetric connection rule for candidates whose horizontal ranges overlap or touch.
    pub connects: fn(MergeBounds, MergeBounds) -> bool,
    /// Per-source parameters encoded by the behavior and preserved during scene replay.
    pub parameters: SmallVec<[u32; 4]>,
}

impl Default for MergeSourceOptions {
    fn default() -> Self {
        Self {
            behavior: MergeBehaviorId::default(),
            candidate_bounds: None,
            connects: MergeBounds::intersects,
            parameters: SmallVec::new(),
        }
    }
}

/// A source token valid only in the scene generation that registered it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct MergeMemberId {
    generation: u64,
    idx: usize,
}

/// The two positions occupied by a merge box in the paint stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MergePhase {
    /// Paint before inset shadows and children.
    Fill,
    /// Paint after children.
    Border,
}

/// One source in component order, independent of descriptor sorting.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct MergeRecord {
    pub source: ScaledMergeBox,
    /// Endpoints used to find this source's neighbors.
    pub candidate_bounds: MergeBounds,
    /// Per-source parameters encoded by the component's behavior.
    pub parameters: SmallVec<[u32; 4]>,
    pub ordinal: u64,
    pub border_order: DrawOrder,
}

/// Numeric source header in the packed renderer table.
#[repr(C)]
#[derive(Clone, Copy)]
#[expect(missing_docs)]
pub struct MergeGpuRecord {
    pub quad: Quad,
    pub raster_bounds: Bounds<ScaledPixels>,
    pub component_start: u32,
    pub component_count: u32,
    pub behavior: u32,
    /// First cell of the behavior's data, or zero if the source has no payload.
    pub payload_start: u32,
    pub border_order: DrawOrder,
    #[doc(hidden)]
    pub padding: u32,
}

/// A group of compatible sources connected by a shared rule.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct MergeComponent {
    pub behavior: MergeBehaviorId,
    pub records: Range<usize>,
}

/// A phase descriptor in draw order. Record indices address component-ordered storage.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct MergeDraw {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    /// Unclipped expanded coverage, separate from geometry and ordering bounds.
    pub raster_bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub member: usize,
    pub record_index: usize,
    pub component_index: usize,
    pub phase: MergePhase,
    /// Ordinary decoration retained for complete-component fallback.
    pub quad: Quad,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct MergeDomainKey {
    behavior: MergeBehaviorId,
    isolation: u64,
    clip: usize,
    overlay_epoch: u64,
}

#[derive(Clone)]
struct MergeMember {
    source: ScaledMergeBox,
    options: MergeSourceOptions,
    overlap: Option<CandidateOverlap>,
    node: usize,
    domain: MergeDomainKey,
    coverage: Bounds<ScaledPixels>,
    visible: bool,
}

impl MergeMember {
    fn candidate_bounds(&self) -> MergeBounds {
        self.options
            .candidate_bounds
            .unwrap_or_else(|| self.coverage.into())
    }
}

pub(super) struct MergeState {
    generation: u64,
    nodes: Vec<usize>,
    node_stack: Vec<usize>,
    replay_nodes: HashMap<(u64, usize), usize>,
    members: Vec<MergeMember>,
    masks: Vec<ContentMask<ScaledPixels>>,
    isolation_stack: Vec<(u64, bool)>,
    next_isolation: u64,
    overlay_epoch: u64,
    replay_members: HashMap<MergeMemberId, MergeMemberId>,
    pub(super) normal_ordering: bool,
}

impl Default for MergeState {
    fn default() -> Self {
        Self {
            generation: NEXT_SCENE_GENERATION.fetch_add(1, Ordering::Relaxed),
            nodes: Vec::new(),
            node_stack: Vec::new(),
            replay_nodes: HashMap::new(),
            members: Vec::new(),
            masks: Vec::new(),
            isolation_stack: Vec::new(),
            next_isolation: 0,
            overlay_epoch: 0,
            replay_members: HashMap::new(),
            normal_ordering: false,
        }
    }
}

impl MergeState {
    pub(super) fn clear(&mut self) {
        self.generation = NEXT_SCENE_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.nodes.clear();
        self.node_stack.clear();
        self.replay_nodes.clear();
        self.members.clear();
        self.masks.clear();
        self.isolation_stack.clear();
        self.next_isolation = 0;
        self.overlay_epoch = 0;
        self.replay_members.clear();
        self.normal_ordering = false;
    }

    pub(super) fn filter_boundary(&mut self, is_start: bool, opacity: f32) {
        if is_start {
            self.next_isolation += 1;
            let (_, visible) = self.current_isolation();

            self.isolation_stack
                .push((self.next_isolation, visible && opacity > 0.0));
        } else {
            self.isolation_stack.pop();
        }
    }

    fn current_isolation(&self) -> (u64, bool) {
        self.isolation_stack.last().copied().unwrap_or((0, true))
    }

    fn current_node(&self) -> usize {
        self.node_stack.last().copied().unwrap_or(0)
    }

    fn new_node(&mut self, parent: usize) -> usize {
        self.nodes.push(parent);

        self.nodes.len()
    }

    fn nodes_can_merge(&self, first: usize, second: usize) -> bool {
        let parent = |node: usize| node.checked_sub(1).map_or(0, |idx| self.nodes[idx]);
        let first_parent = parent(first);
        let second_parent = parent(second);

        first == second
            || first_parent == second_parent
            || first_parent == second
            || second_parent == first
    }

    pub(super) fn advance_epoch(&mut self) {
        self.overlay_epoch += 1;
    }
}

pub(super) fn positive(value: ScaledPixels) -> ScaledPixels {
    if value.0.is_finite() && value.0 > 0.0 {
        return value;
    }

    ScaledPixels(0.0)
}

pub(super) fn normalize_smoothing(value: f32) -> f32 {
    if value.is_finite() {
        return value.clamp(0.0, 1.0);
    }

    0.0
}

fn finite_bounds(bounds: &Bounds<ScaledPixels>) -> bool {
    [
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        bounds.size.height,
        bounds.right(),
        bounds.bottom(),
    ]
    .iter()
    .all(|value| value.0.is_finite())
}

impl ScaledMergeBox {
    fn sanitize(&mut self) -> bool {
        if !finite_bounds(&self.quad.bounds)
            || self.quad.bounds.is_empty()
            || !finite_bounds(&self.quad.content_mask.bounds)
            || !finite_bounds(&self.raster_bounds)
            || self.raster_bounds.is_empty()
            || self.raster_bounds.origin.x > self.quad.bounds.origin.x
            || self.raster_bounds.origin.y > self.quad.bounds.origin.y
            || self.raster_bounds.right() < self.quad.bounds.right()
            || self.raster_bounds.bottom() < self.quad.bounds.bottom()
        {
            return false;
        }

        self.quad.border_widths = self.quad.border_widths.map(|value| positive(*value));
        self.quad.corner_radii = self.quad.corner_radii.map(|value| positive(*value));
        self.quad.content_mask.fade_out = self
            .quad
            .content_mask
            .fade_out
            .map(|value| positive(*value));

        self.quad.corner_smoothing = normalize_smoothing(self.quad.corner_smoothing);

        let visible_fill = !self.quad.background.is_transparent();
        let visible_border = !self.quad.border_color.is_transparent()
            && self.quad.border_widths.any(|width| width.0 > 0.0);

        visible_fill || visible_border
    }

    fn coverage(&self) -> Bounds<ScaledPixels> {
        self.raster_bounds.intersect(&self.quad.content_mask.bounds)
    }
}

fn component_root(parents: &mut [usize], mut member_idx: usize) -> usize {
    while parents[member_idx] != member_idx {
        parents[member_idx] = parents[parents[member_idx]];
        member_idx = parents[member_idx];
    }

    member_idx
}

fn join_components(parents: &mut [usize], first_idx: usize, second_idx: usize) -> bool {
    let first_root = component_root(parents, first_idx);
    let second_root = component_root(parents, second_idx);
    parents[first_root.max(second_root)] = first_root.min(second_root);

    first_root != second_root
}

#[derive(Clone, Copy)]
struct SweepMember {
    idx: usize,
    bounds: MergeBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn project(self, bounds: MergeBounds) -> (ScaledPixels, ScaledPixels) {
        match self {
            Self::X => (bounds.minimum.x, bounds.maximum.x),
            Self::Y => (bounds.minimum.y, bounds.maximum.y),
        }
    }

    fn select(members: &[SweepMember]) -> Self {
        const MIN_ADAPTIVE_MEMBERS: usize = 64;

        if members.len() < MIN_ADAPTIVE_MEMBERS {
            return Self::X;
        }

        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut length_x = 0.0;
        let mut length_y = 0.0;

        for member in members {
            let start_x = f64::from(member.bounds.minimum.x.0);
            let start_y = f64::from(member.bounds.minimum.y.0);
            let end_x = f64::from(member.bounds.maximum.x.0);
            let end_y = f64::from(member.bounds.maximum.y.0);

            min_x = min_x.min(start_x);
            min_y = min_y.min(start_y);
            max_x = max_x.max(end_x);
            max_y = max_y.max(end_y);
            length_x += end_x - start_x;
            length_y += end_y - start_y;
        }

        if length_y / (max_y - min_y) < length_x / (max_x - min_x) {
            Self::Y
        } else {
            Self::X
        }
    }
}

#[derive(Default)]
struct CandidateSweep {
    ordered: Vec<SweepMember>,
    active: Vec<SweepMember>,
    legacy_active: Vec<usize>,
    stats: SweepStats,
}

#[derive(Debug, Default)]
struct SweepStats {
    expiry_entries: usize,
    pair_visits: usize,
    callbacks: usize,
    joins: usize,
}

impl CandidateSweep {
    fn prepare(&mut self, state: &MergeState, members: &[usize]) -> Option<CandidateOverlap> {
        let overlap = state.members[members[0]].overlap?;
        self.ordered.clear();
        self.ordered.reserve(members.len());

        for &idx in members {
            let member = &state.members[idx];
            let bounds = member.candidate_bounds();

            if member.overlap != Some(overlap) || !bounds.is_finite_nonempty() {
                return None;
            }

            self.ordered.push(SweepMember { idx, bounds });
        }

        Some(overlap)
    }

    fn run<const COUNT: bool>(
        &mut self,
        state: &MergeState,
        members: &mut [usize],
        parents: &mut [usize],
    ) {
        if members.len() < 2 {
            return;
        }

        let Some(overlap) = self.prepare(state, members) else {
            self.sweep_legacy::<COUNT>(state, members, parents);

            return;
        };

        // Resolve the axis and endpoint comparison before scanning the active list.
        match (Axis::select(&self.ordered), overlap) {
            (Axis::X, CandidateOverlap::Closed) => {
                self.sweep_overlap::<COUNT, false, false>(state, parents)
            }
            (Axis::X, CandidateOverlap::Strict) => {
                self.sweep_overlap::<COUNT, false, true>(state, parents)
            }
            (Axis::Y, CandidateOverlap::Closed) => {
                self.sweep_overlap::<COUNT, true, false>(state, parents)
            }
            (Axis::Y, CandidateOverlap::Strict) => {
                self.sweep_overlap::<COUNT, true, true>(state, parents)
            }
        }
    }

    fn sweep_legacy<const COUNT: bool>(
        &mut self,
        state: &MergeState,
        members: &mut [usize],
        parents: &mut [usize],
    ) {
        members.sort_unstable_by_key(|&idx| state.members[idx].candidate_bounds().minimum.x);
        self.legacy_active.clear();

        for &member_idx in members.iter() {
            let member = &state.members[member_idx];
            let bounds = member.candidate_bounds();

            if COUNT {
                self.stats.expiry_entries += self.legacy_active.len();
            }

            self.legacy_active.retain(|&candidate_idx| {
                let candidate = state.members[candidate_idx].candidate_bounds();

                candidate.maximum.x.0 >= bounds.minimum.x.0
            });

            if COUNT {
                self.stats.pair_visits += self.legacy_active.len();
            }

            for &candidate_idx in &self.legacy_active {
                let candidate = &state.members[candidate_idx];

                if !state.nodes_can_merge(member.node, candidate.node) {
                    continue;
                }

                if COUNT {
                    self.stats.callbacks += 1;
                }

                if (member.options.connects)(bounds, candidate.candidate_bounds()) {
                    let joined = join_components(parents, member_idx, candidate_idx);

                    if COUNT {
                        self.stats.joins += usize::from(joined);
                    }
                }
            }

            self.legacy_active.push(member_idx);
        }
    }

    fn sweep_overlap<const COUNT: bool, const SWEEP_Y: bool, const STRICT: bool>(
        &mut self,
        state: &MergeState,
        parents: &mut [usize],
    ) {
        let (axis, cross_axis) = if SWEEP_Y {
            (Axis::Y, Axis::X)
        } else {
            (Axis::X, Axis::Y)
        };

        let overlap = if STRICT {
            CandidateOverlap::Strict
        } else {
            CandidateOverlap::Closed
        };

        self.ordered
            .sort_unstable_by_key(|member| axis.project(member.bounds).0);

        self.active.clear();

        for current in self.ordered.iter().copied() {
            let (start, _) = axis.project(current.bounds);
            let (cross_start, cross_end) = cross_axis.project(current.bounds);
            let member = &state.members[current.idx];

            if COUNT {
                self.stats.expiry_entries += self.active.len();
            }

            self.active
                .retain(|candidate| overlap.reaches(axis.project(candidate.bounds).1, start));

            if COUNT {
                self.stats.pair_visits += self.active.len();
            }

            for candidate in self.active.iter().copied() {
                let (other_start, other_end) = cross_axis.project(candidate.bounds);

                if !overlap.reaches(other_end, cross_start)
                    || !overlap.reaches(cross_end, other_start)
                {
                    continue;
                }

                let other = &state.members[candidate.idx];

                if !state.nodes_can_merge(member.node, other.node) {
                    continue;
                }

                if COUNT {
                    self.stats.callbacks += 1;
                }

                if (member.options.connects)(current.bounds, candidate.bounds) {
                    let joined = join_components(parents, current.idx, candidate.idx);

                    if COUNT {
                        self.stats.joins += usize::from(joined);
                    }
                }
            }

            self.active.push(current);
        }
    }
}

impl Scene {
    pub(crate) fn begin_merge_node(&mut self) {
        let node = self.merge.new_node(self.merge.current_node());
        self.merge.node_stack.push(node);

        self.paint_operations
            .push(PaintOperation::BeginMergeNode(node));
    }

    pub(crate) fn end_merge_node(&mut self) {
        let node = self.merge.node_stack.pop().expect("unbalanced merge nodes");

        self.paint_operations
            .push(PaintOperation::EndMergeNode(node));
    }

    pub(super) fn replay_begin_merge_node(&mut self, original: usize, previous: &Scene) {
        let node = self.replay_merge_node(original, previous, false);
        self.merge.node_stack.push(node);

        self.paint_operations
            .push(PaintOperation::BeginMergeNode(node));
    }

    pub(super) fn replay_end_merge_node(&mut self, original: usize, previous: &Scene) {
        if let Some(node) = self
            .merge
            .replay_nodes
            .get(&(previous.merge.generation, original))
            && self.merge.node_stack.last() == Some(node)
        {
            self.end_merge_node();
        }
    }

    fn replay_merge_node(
        &mut self,
        original: usize,
        previous: &Scene,
        restore_ancestors: bool,
    ) -> usize {
        if original == 0 {
            return self.merge.current_node();
        }

        let key = (previous.merge.generation, original);

        if let Some(node) = self.merge.replay_nodes.get(&key) {
            return *node;
        }

        // Balanced cached subtrees attach to the current parent at their begin marker.
        // A phase-only replay instead restores missing ancestors from the old scene.
        let parent = if restore_ancestors {
            self.replay_merge_node(previous.merge.nodes[original - 1], previous, true)
        } else {
            self.merge.current_node()
        };

        let node = self.merge.new_node(parent);
        self.merge.replay_nodes.insert(key, node);

        node
    }

    /// Advance the interaction epoch at a deferred overlay boundary without changing draw order.
    pub fn advance_merge_overlay_epoch(&mut self) {
        self.is_finished = false;
        self.merge.advance_epoch();
        self.paint_operations
            .push(PaintOperation::AdvanceMergeOverlayEpoch);
    }

    /// Register one logical source. Empty and undecorated boxes have no merge phases.
    /// Invisible targets retain semantic sources for cached replay and skip draw compilation.
    pub fn register_merge_box(&mut self, source: ScaledMergeBox) -> Option<MergeMemberId> {
        self.register_merge_box_with_options(source, MergeSourceOptions::default())
    }

    /// Register a source with its behavior ID, connection rule, and parameters.
    pub fn register_merge_box_with_options(
        &mut self,
        source: ScaledMergeBox,
        options: MergeSourceOptions,
    ) -> Option<MergeMemberId> {
        self.register_merge_box_with_overlap(source, options, None)
    }

    pub(crate) fn register_merge_box_with_overlap(
        &mut self,
        mut source: ScaledMergeBox,
        options: MergeSourceOptions,
        overlap: Option<CandidateOverlap>,
    ) -> Option<MergeMemberId> {
        if !source.sanitize() {
            return None;
        }

        let coverage = source.coverage();

        if coverage.is_empty()
            || options
                .candidate_bounds
                .is_some_and(|bounds| !bounds.is_finite_nonempty())
        {
            return None;
        }

        // Forced layer orders cannot account for expanded coverage. Replay prior ordinary
        // operations once, then use normal bounds ordering throughout this merge scene.
        if !self.merge.normal_ordering {
            self.use_normal_layer_ordering();
        }

        self.is_finished = false;
        let mask = source.quad.content_mask;
        let clip = match self
            .merge
            .masks
            .iter()
            .position(|existing| *existing == mask)
        {
            Some(clip) => clip,
            None => {
                self.merge.masks.push(mask);

                self.merge.masks.len() - 1
            }
        };
        let member = MergeMemberId {
            generation: self.merge.generation,
            idx: self.merge.members.len(),
        };

        let (isolation, visible) = self.merge.current_isolation();

        let domain = MergeDomainKey {
            behavior: options.behavior,
            isolation,
            clip,
            overlay_epoch: self.merge.overlay_epoch,
        };

        self.merge.members.push(MergeMember {
            source,
            options,
            overlap,
            node: self.merge.current_node(),
            domain,
            coverage,
            visible,
        });

        self.paint_operations
            .push(PaintOperation::RegisterMerge(member));

        Some(member)
    }

    #[cfg(test)]
    pub(crate) fn merge_candidate_overlap(&self, record: &MergeRecord) -> Option<CandidateOverlap> {
        self.merge.members[record.ordinal as usize].overlap
    }

    /// Submit a phase using expanded coverage for spatial ordering.
    pub fn paint_merge_phase(&mut self, member: MergeMemberId, phase: MergePhase) {
        assert_eq!(
            member.generation, self.merge.generation,
            "stale merge member token"
        );

        let source = &self.merge.members[member.idx].source;
        let coverage = self.merge.members[member.idx].coverage;
        self.is_finished = false;
        let order = self.primitive_bounds.insert_above_all(coverage);
        self.primitive_bounds.set_order_floor(order + 1);
        let mut quad = source.quad;
        quad.order = order;

        match phase {
            MergePhase::Fill => {
                quad.border_widths = Edges::default();
                quad.border_color = quad.background.opacity(0.0);
            }

            MergePhase::Border => quad.background = quad.border_color.opacity(0.0),
        }

        let draw = MergeDraw {
            order,
            bounds: coverage,
            raster_bounds: source.raster_bounds,
            content_mask: source.quad.content_mask,
            member: member.idx,
            record_index: 0,
            component_index: 0,
            phase,
            quad,
        };

        if self.merge.members[member.idx].visible {
            self.merge_draws.push(draw);
        }

        // Resolve the source by member ID even when a cached range starts after registration.
        self.paint_operations
            .push(PaintOperation::MergePhase { member, phase });
    }

    pub(super) fn replay_merge_member(
        &mut self,
        original: MergeMemberId,
        previous: &Scene,
    ) -> Option<MergeMemberId> {
        if let Some(member) = self.merge.replay_members.get(&original) {
            return Some(*member);
        }

        let previous_member = &previous.merge.members[original.idx];
        let node = self.replay_merge_node(previous_member.node, previous, true);

        let member = self.register_merge_box_with_overlap(
            previous_member.source.clone(),
            previous_member.options.clone(),
            previous_member.overlap,
        )?;

        self.merge.members[member.idx].node = node;
        self.merge.replay_members.insert(original, member);

        Some(member)
    }

    fn use_normal_layer_ordering(&mut self) {
        // The first merge source rebuilds spatial ordering, while active box identities
        // and cached subtree mappings must survive unchanged.
        assert!(self.merge.members.is_empty());
        let operations = std::mem::take(&mut self.paint_operations);
        let mut state = std::mem::take(&mut self.merge);
        self.clear();
        state.isolation_stack.clear();
        state.next_isolation = 0;
        state.overlay_epoch = 0;
        state.normal_ordering = true;
        self.merge = state;

        let previous = Scene::default();

        for operation in operations {
            match operation {
                PaintOperation::BeginMergeNode(_) | PaintOperation::EndMergeNode(_) => {
                    self.paint_operations.push(operation);
                }

                _ => self.replay_operation(&operation, &previous),
            }
        }
    }

    pub(super) fn finish_merge(&mut self) {
        self.merge_records.clear();
        self.merge_components.clear();
        let member_count = self.merge.members.len();
        let mut border_orders = vec![None; member_count];

        for draw in &self.merge_draws {
            let order = border_orders[draw.member].get_or_insert(0);

            if draw.phase == MergePhase::Border {
                *order = (*order).max(draw.order);
            }
        }

        let mut parents: Vec<_> = (0..member_count).collect();
        let mut domains: HashMap<&MergeDomainKey, Vec<usize>> = HashMap::new();
        let drawn_members = || border_orders.iter().positions(Option::is_some);

        for member_idx in drawn_members() {
            let domain = &self.merge.members[member_idx].domain;
            domains.entry(domain).or_default().push(member_idx);
        }

        let mut sweep = CandidateSweep::default();

        for members in domains.values_mut() {
            sweep.run::<false>(&self.merge, members, &mut parents);
        }

        let mut connected = vec![Vec::new(); member_count];

        for member_idx in drawn_members() {
            let root = component_root(&mut parents, member_idx);
            connected[root].push(member_idx);
        }

        let mut draw_indices = vec![(0, 0); member_count];

        for component_members in connected.into_iter().filter(|members| !members.is_empty()) {
            let component_idx = self.merge_components.len();
            let records_start = self.merge_records.len();
            let behavior = self.merge.members[component_members[0]].options.behavior;

            for source_idx in component_members {
                let member = &self.merge.members[source_idx];
                draw_indices[source_idx] = (self.merge_records.len(), component_idx);

                self.merge_records.push(MergeRecord {
                    source: member.source.clone(),
                    candidate_bounds: member.candidate_bounds(),
                    parameters: member.options.parameters.clone(),
                    ordinal: source_idx as u64,
                    border_order: border_orders[source_idx].unwrap(),
                });
            }

            self.merge_components.push(MergeComponent {
                behavior,
                records: records_start..self.merge_records.len(),
            });
        }

        for draw in &mut self.merge_draws {
            (draw.record_index, draw.component_index) = draw_indices[draw.member];
        }

        self.merge_draws.sort_by_key(|draw| draw.order);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        Corners, FilterBoundary, LIQUID_MERGE_BEHAVIOR, point, prepare_liquid_merge_box,
        prepare_union_merge_box, rgb, size,
    };
    use std::{cell::RefCell, hint::black_box, time::Instant};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn source(x: f32) -> ScaledMergeBox {
        ScaledMergeBox {
            quad: Quad {
                bounds: bounds(x, 0.0, 20.0, 20.0),
                content_mask: ContentMask {
                    bounds: bounds(-100.0, -100.0, 1000.0, 1000.0),
                    ..Default::default()
                },
                background: rgb(0xff0000).into(),
                ..Default::default()
            },
            raster_bounds: bounds(x, 0.0, 20.0, 20.0).dilate(ScaledPixels(25.0)),
        }
    }

    fn paint(scene: &mut Scene, source: ScaledMergeBox) -> MergeMemberId {
        paint_with_overlap(scene, source, None)
    }

    fn paint_with_overlap(
        scene: &mut Scene,
        source: ScaledMergeBox,
        overlap: Option<CandidateOverlap>,
    ) -> MergeMemberId {
        let member = scene
            .register_merge_box_with_overlap(source, MergeSourceOptions::default(), overlap)
            .unwrap();

        paint_both_phases(scene, member);

        member
    }

    fn paint_both_phases(scene: &mut Scene, member: MergeMemberId) {
        scene.paint_merge_phase(member, MergePhase::Fill);
        scene.paint_merge_phase(member, MergePhase::Border);
    }

    fn source_at(rect: Bounds<ScaledPixels>, mask: Bounds<ScaledPixels>) -> ScaledMergeBox {
        let mut source = source(0.0);
        source.quad.bounds = rect;
        source.quad.content_mask.bounds = mask;
        source.raster_bounds = rect;

        source
    }

    fn edge_or_area(first: MergeBounds, second: MergeBounds) -> bool {
        let minimum = first.minimum.max(&second.minimum);
        let maximum = first.maximum.min(&second.maximum);

        maximum.x >= minimum.x && maximum.y >= minimum.y && maximum != minimum
    }

    pub(in crate::scene) fn component_ordinals(scene: &Scene) -> Vec<Vec<u64>> {
        scene
            .merge_components
            .iter()
            .map(|component| {
                scene.merge_records[component.records.clone()]
                    .iter()
                    .map(|record| record.ordinal)
                    .collect()
            })
            .collect()
    }

    pub(in crate::scene) fn assert_merge_output_eq(actual: &Scene, expected: &Scene) {
        assert_eq!(component_ordinals(actual), component_ordinals(expected));

        let draw_indices = |scene: &Scene| {
            scene
                .merge_draws
                .iter()
                .map(|draw| {
                    (
                        draw.member,
                        draw.record_index,
                        draw.component_index,
                        draw.phase,
                        draw.order,
                    )
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(draw_indices(actual), draw_indices(expected));
        assert_eq!(actual.render_commands(), expected.render_commands());
    }

    fn boundary(scene: &mut Scene, is_start: bool, opacity: f32) {
        scene.insert_primitive(FilterBoundary {
            bounds: bounds(-100.0, -100.0, 1000.0, 1000.0),
            content_mask: source(0.0).quad.content_mask,
            corner_radii: Corners::default(),
            corner_smoothing: 0.0,
            filters: Default::default(),
            order: 0,
            opacity,
            is_start,
        });
    }

    #[test]
    fn candidate_axes_preserve_components_and_draw_indices() {
        for axis in [Axis::X, Axis::Y] {
            for overlap in [CandidateOverlap::Closed, CandidateOverlap::Strict] {
                let build = |policy| {
                    let mut scene = Scene::default();
                    let mask = bounds(-10.0, -10.0, 400.0, 400.0);

                    let rects = [
                        (0.0, -2.0, 2.0, 2.0),
                        (3.0, 3.0, 2.0, 2.0),
                        (0.0, -0.0, 2.0, 2.0),
                        (1.0, 1.0, 2.0, 2.0),
                        (0.0, 5.0, 2.0, 2.0),
                        (0.0, 7.0, 2.0, 2.0),
                        (-2.0, 20.0, 2.0, 2.0),
                        (-0.0, 20.0, 2.0, 2.0),
                    ];

                    let rects = rects
                        .into_iter()
                        .chain((5..64).map(|idx| (0.0, idx as f32 * 5.0, 2.0, 2.0)));

                    for (x, y, width, height) in rects {
                        let rect = match axis {
                            Axis::X => bounds(y, x, height, width),
                            Axis::Y => bounds(x, y, width, height),
                        };

                        let options = MergeSourceOptions {
                            candidate_bounds: Some(rect.into()),
                            connects: match overlap {
                                CandidateOverlap::Closed => edge_or_area,
                                CandidateOverlap::Strict => MergeBounds::intersects,
                            },
                            ..Default::default()
                        };

                        let member = scene
                            .register_merge_box_with_overlap(source_at(rect, mask), options, policy)
                            .unwrap();

                        paint_both_phases(&mut scene, member);
                    }

                    // An undrawn public member must neither appear in records nor disable pruning.
                    scene
                        .register_merge_box(source_at(bounds(0.0, 0.0, 2.0, 2.0), mask))
                        .unwrap();
                    scene.finish();

                    scene
                };

                let optimized = build(Some(overlap));
                let legacy = build(None);
                assert_merge_output_eq(&optimized, &legacy);

                let members: Vec<_> = (0..optimized.merge_records.len()).collect();
                let mut sweep = CandidateSweep::default();
                assert_eq!(sweep.prepare(&optimized.merge, &members), Some(overlap));
                assert_eq!(Axis::select(&sweep.ordered), axis);

                let ordinals = component_ordinals(&optimized);

                // +0.0 is greater than -0.0 in ScaledPixels ordering on either axis.
                assert!(ordinals.contains(&vec![6, 7]));

                let expected = match overlap {
                    CandidateOverlap::Closed => [vec![0, 2, 3], vec![1], vec![4, 5]],
                    CandidateOverlap::Strict => [vec![0, 2, 3], vec![1], vec![4]],
                };

                assert_eq!(&ordinals[..3], &expected);
            }
        }
    }

    #[test]
    fn public_mixed_policy_and_invalid_domains_keep_legacy_callback_order() {
        thread_local! {
            static CALLS: RefCell<Vec<(f32, f32)>> = const { RefCell::new(Vec::new()) };
        }

        let strict = Some(CandidateOverlap::Strict);
        let closed = Some(CandidateOverlap::Closed);

        for (policies, invalid) in [
            ([None; 4], false),
            ([strict, None, strict, strict], false),
            ([strict, closed, strict, strict], false),
            ([strict; 4], true),
        ] {
            let mut scene = Scene::default();
            let mask = bounds(-10.0, -10.0, 100.0, 100.0);

            for (idx, (x, policy)) in [10.0, 0.0, 5.0, 21.0].into_iter().zip(policies).enumerate() {
                let rect = bounds(x, idx as f32 * 10.0, 10.0, 2.0);

                let options = MergeSourceOptions {
                    behavior: LIQUID_MERGE_BEHAVIOR,
                    connects: |first, second| {
                        CALLS.with_borrow_mut(|calls| {
                            calls.push((first.minimum.x.0, second.minimum.x.0));
                        });

                        true
                    },
                    ..Default::default()
                };

                let source = source_at(rect, mask);

                let member = match policy {
                    Some(_) => scene.register_merge_box_with_overlap(source, options, policy),
                    None => scene.register_merge_box_with_options(source, options),
                }
                .unwrap();

                paint_both_phases(&mut scene, member);
            }

            if invalid {
                scene.merge.members[3].coverage.size.height = ScaledPixels(0.0);
            }

            scene.finish();

            assert_eq!(
                CALLS.with(|calls| calls.take()),
                [(5.0, 0.0), (10.0, 0.0), (10.0, 5.0)]
            );

            assert_eq!(component_ordinals(&scene), [vec![0, 1, 2], vec![3]]);
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum SweepLayout {
        Column,
        UnionColumn,
        Row,
        Grid,
        Chain,
        LongThin,
        Dense,
        Unrelated,
        ParentChild,
    }

    fn record_sweep_layout(scene: &mut Scene, layout: SweepLayout, count: usize, optimized: bool) {
        let span = count as f32 * 80.0;
        let mask = bounds(-30.0, -30.0, span + 60.0, span + 60.0);
        let columns = (count as f32).sqrt().ceil() as usize;

        for idx in 0..count {
            let offset = idx as f32 * 80.0;

            let rect = match layout {
                SweepLayout::UnionColumn => bounds(0.0, idx as f32 * 5.0, 2.0, 2.0),
                SweepLayout::Column => bounds(0.0, offset, 20.0, 20.0),
                SweepLayout::Row => bounds(offset, 0.0, 20.0, 20.0),
                SweepLayout::Chain => bounds(idx as f32 * 60.0, 0.0, 20.0, 20.0),
                SweepLayout::LongThin if idx == 0 => bounds(0.0, 0.0, span, 20.0),
                SweepLayout::Grid | SweepLayout::LongThin => bounds(
                    (idx % columns) as f32 * 80.0,
                    (idx / columns) as f32 * 80.0,
                    20.0,
                    20.0,
                ),
                SweepLayout::Dense | SweepLayout::Unrelated | SweepLayout::ParentChild => {
                    bounds(0.0, 0.0, 20.0, 20.0)
                }
            };

            match layout {
                SweepLayout::Unrelated => {
                    scene.begin_merge_node();
                    scene.begin_merge_node();
                }
                SweepLayout::ParentChild => scene.begin_merge_node(),
                _ => {}
            }

            let quad = source_at(rect, mask).quad;
            let blend_radius = ScaledPixels(8.0);
            let reach = ScaledPixels(24.0);

            let member = match (matches!(layout, SweepLayout::UnionColumn), optimized) {
                (true, true) => scene.register_union_box(quad, rect.into()),
                (true, false) => {
                    let (source, options) = prepare_union_merge_box(quad, rect.into());

                    scene.register_merge_box_with_options(source, options)
                }
                (false, true) => scene.register_liquid_box(quad, blend_radius, reach),
                (false, false) => {
                    let (source, options) = prepare_liquid_merge_box(quad, blend_radius, reach);

                    scene.register_merge_box_with_options(source, options)
                }
            }
            .unwrap();

            paint_both_phases(scene, member);

            match layout {
                SweepLayout::Unrelated => {
                    scene.end_merge_node();
                    scene.end_merge_node();
                }
                SweepLayout::ParentChild if idx % 2 == 1 => {
                    scene.end_merge_node();
                    scene.end_merge_node();
                }
                _ => {}
            }
        }
    }

    #[test]
    #[ignore = "CPU benchmark, run in release mode"]
    fn benchmark_candidate_sweep() {
        const SAMPLES: usize = 21;

        let mut scenes = [Scene::default(), Scene::default()];

        println!("layout,members,policy,compile_us,expiry_entries,pair_visits,callbacks,joins");

        for count in [32, 128, 512, 2048] {
            for layout in [
                SweepLayout::Column,
                SweepLayout::UnionColumn,
                SweepLayout::Row,
                SweepLayout::Grid,
                SweepLayout::Chain,
                SweepLayout::LongThin,
                SweepLayout::Dense,
                SweepLayout::Unrelated,
                SweepLayout::ParentChild,
            ] {
                let mut timings = [Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES)];

                for sample_idx in 0..=SAMPLES {
                    for offset in 0..scenes.len() {
                        let idx = (sample_idx + offset) % scenes.len();
                        let scene = &mut scenes[idx];
                        scene.clear();
                        record_sweep_layout(scene, layout, count, idx == 1);

                        let start = Instant::now();
                        scene.finish();
                        let elapsed = start.elapsed();
                        black_box(scene.render_commands());

                        if sample_idx > 0 {
                            timings[idx].push(elapsed);
                        }
                    }
                }

                assert_merge_output_eq(&scenes[0], &scenes[1]);

                for (idx, (scene, times)) in scenes.iter().zip(&mut timings).enumerate() {
                    times.sort_unstable();
                    let median_us = times[SAMPLES / 2].as_secs_f64() * 1_000_000.0;
                    let policy = if idx == 0 { "legacy" } else { "adaptive" };

                    let mut members: Vec<_> = (0..count).collect();
                    let mut parents = members.clone();
                    let mut sweep = CandidateSweep::default();
                    sweep.run::<true>(&scene.merge, &mut members, &mut parents);

                    let SweepStats {
                        expiry_entries,
                        pair_visits,
                        callbacks,
                        joins,
                    } = sweep.stats;

                    if matches!(layout, SweepLayout::Column | SweepLayout::UnionColumn)
                        && count >= 128
                    {
                        let expected_pairs = if idx == 0 { count * (count - 1) / 2 } else { 0 };
                        assert_eq!(pair_visits, expected_pairs);
                        assert_eq!(callbacks, expected_pairs);

                        if idx == 1 {
                            assert_eq!(expiry_entries, count - 1);
                        }
                    }

                    println!(
                        "{layout:?},{count},{policy},{median_us:.2},{expiry_entries},{pair_visits},{callbacks},{joins}"
                    );
                }
            }
        }
    }

    #[test]
    fn expanded_merge_coverage_interrupts_layer_batching() {
        let mut scene = Scene::default();
        scene.push_layer(bounds(0.0, 0.0, 100.0, 20.0));
        scene.insert_primitive(source(60.0).quad);
        paint(&mut scene, source(20.0));
        scene.insert_primitive(source(25.0).quad);
        scene.pop_layer();
        scene.finish();

        let draws = &scene.merge_draws;
        assert!(scene.quads[0].order < draws[0].order);
        assert!(draws[1].order < scene.quads[1].order);

        assert_eq!(
            scene.merge_records[0].source.quad.bounds,
            source(20.0).quad.bounds
        );

        assert_eq!(draws[0].bounds, source(20.0).coverage());
        assert!(scene.layer_stack.is_empty());
    }

    #[test]
    fn related_nodes_and_equal_masks_preserve_component_and_descriptor_order() {
        let mut scene = Scene::default();
        let mut first = source(0.0);
        first.quad.content_mask.fade_out.top = ScaledPixels(f32::NAN);
        let mut second = source(20.0);
        second.quad.content_mask.fade_out.top = ScaledPixels(-5.0);
        scene.begin_merge_node();
        paint(&mut scene, first);
        scene.end_merge_node();
        scene.begin_merge_node();
        scene.begin_merge_node();
        paint(&mut scene, source(0.0));
        scene.end_merge_node();
        scene.end_merge_node();
        scene.begin_merge_node();
        paint(&mut scene, second);
        scene.end_merge_node();
        scene.finish();

        let requirements = scene.render_plan().requirements();
        assert_eq!(requirements.merge_record_count, 3);
        assert_eq!(requirements.merge_component_count, 2);
        assert_eq!(requirements.merge_draw_count, 6);
        assert_eq!(scene.merge_components[0].records, 0..2);
        assert_eq!(scene.merge_components[1].records, 2..3);
        assert_eq!(
            scene
                .merge_records
                .iter()
                .map(|record| record.ordinal)
                .collect::<Vec<_>>(),
            vec![0, 2, 1]
        );
        assert_eq!(
            scene
                .merge_draws
                .iter()
                .map(|draw| draw.record_index)
                .collect::<Vec<_>>(),
            vec![0, 0, 2, 2, 1, 1]
        );

        for draw in &scene.merge_draws {
            let component = &scene.merge_components[draw.component_index];
            assert!(component.records.contains(&draw.record_index));
            assert_eq!(
                scene.merge_records[draw.record_index].source.quad.bounds,
                draw.quad.bounds
            );
        }
    }

    #[test]
    fn clip_targets_and_overlay_epochs_are_distinct_domains() {
        let mut scene = Scene::default();
        let overlap = Some(CandidateOverlap::Strict);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        let mut clipped = source(0.0);
        clipped.quad.content_mask.bounds.size.width = ScaledPixels(500.0);
        paint_with_overlap(&mut scene, clipped, overlap);
        let mut faded = source(0.0);
        faded.quad.content_mask.fade_out.top = ScaledPixels(10.0);
        paint_with_overlap(&mut scene, faded, overlap);
        boundary(&mut scene, true, 0.5);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        boundary(&mut scene, true, 0.5);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        boundary(&mut scene, false, 0.5);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        boundary(&mut scene, false, 0.5);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        boundary(&mut scene, true, 0.5);
        paint_with_overlap(&mut scene, source(0.0), overlap);
        boundary(&mut scene, false, 0.5);
        let main_order = scene.merge_draws.last().unwrap().order;
        scene.raise_order_floor();
        paint_with_overlap(&mut scene, source(0.0), overlap);
        scene.finish();

        assert_eq!(scene.merge_components.len(), 7);
        assert_eq!(scene.merge_components[0].records.len(), 2);
        assert_eq!(scene.merge_components[3].records.len(), 2);
        assert!(scene.merge_draws[scene.merge_draws.len() - 2].order > main_order);

        let mut replayed = Scene::default();
        replayed.replay(0..scene.len(), &scene);
        replayed.finish();
        assert_eq!(replayed.merge_components.len(), 7);
        assert_eq!(replayed.render_commands(), scene.render_commands());
        assert!(replayed.merge.isolation_stack.is_empty());
        assert_merge_output_eq(&replayed, &scene);

        for member in &mut replayed.merge.members {
            member.overlap = None;
        }

        replayed.finish();
        assert_merge_output_eq(&replayed, &scene);

        let mut another_window = Scene::default();
        let other_member = paint(&mut another_window, source(0.0));
        another_window.finish();
        assert_ne!(other_member.generation, scene.merge.generation);
        assert_eq!(another_window.merge_components.len(), 1);
    }

    #[test]
    fn border_only_sources_and_clipped_coverage_remain_visible() {
        let mut scene = Scene::default();
        let mut border_only = source(0.0);
        border_only.quad.background = border_only.quad.background.opacity(0.0);
        border_only.quad.border_color = rgb(0xffffff).into();
        border_only.quad.border_widths.top = ScaledPixels(0.35);
        paint(&mut scene, border_only);
        let mut outside = source(-30.0);
        outside.quad.content_mask.bounds = bounds(0.0, 0.0, 50.0, 50.0);

        assert!(
            outside
                .quad
                .bounds
                .intersect(&outside.quad.content_mask.bounds)
                .is_empty()
        );

        paint(&mut scene, outside);
        scene.finish();
        assert_eq!(scene.merge_records.len(), 2);

        assert_eq!(
            scene.merge_records[0].source.quad.border_widths.top,
            ScaledPixels(0.35)
        );

        assert_eq!(scene.merge_draws.len(), 4);
    }

    #[test]
    fn phase_only_replay_restores_missing_ancestors_across_frames() {
        let mut previous = Scene::default();
        let mut phase_indices = Vec::new();

        for _branch in 0..2 {
            previous.begin_merge_node();
            previous.begin_merge_node();
            let member = previous.register_merge_box(source(0.0)).unwrap();
            phase_indices.push(previous.len());
            previous.paint_merge_phase(member, MergePhase::Fill);
            previous.end_merge_node();
            previous.end_merge_node();
        }

        previous.finish();
        let mut current = Scene::default();

        for phase_idx in phase_indices {
            current.replay(phase_idx..phase_idx + 1, &previous);
        }

        current.finish();
        assert_eq!(current.merge_records.len(), 2);
        assert_eq!(current.merge_components.len(), 2);
        assert!(current.merge.node_stack.is_empty());
        let mut next = Scene::default();
        next.replay(0..current.len(), &current);
        next.finish();
        assert_eq!(next.merge_components.len(), 2);
        assert_eq!(next.render_commands(), current.render_commands());
        assert!(next.merge.node_stack.is_empty());
    }

    #[test]
    fn split_replay_rebuilds_indices_and_joins_fresh_neighbors() {
        let mut previous = Scene::default();
        let overlap = Some(CandidateOverlap::Strict);
        paint_with_overlap(&mut previous, source(0.0), overlap);
        let end_first = previous.len();
        paint_with_overlap(&mut previous, source(200.0), overlap);
        previous.finish();

        let mut current = Scene::default();
        paint_with_overlap(&mut current, source(500.0), overlap);
        // Replay only a fill marker, with its registration in a different range.
        current.replay(1..2, &previous);
        current.replay(0..1, &previous);
        current.replay(2..end_first, &previous);
        paint_with_overlap(&mut current, source(20.0), overlap);
        current.finish();

        assert_eq!(current.merge_records.len(), 3);
        assert_eq!(current.merge_components.len(), 2);
        assert_eq!(current.merge_components[1].records, 1..3);
        assert_eq!(current.merge_draws[2].record_index, 1);
        assert_eq!(current.merge_draws[3].record_index, 1);
        assert_ne!(current.merge.generation, previous.merge.generation);
        assert_eq!(current.merge.members[1].overlap, overlap);

        let mut legacy = Scene::default();
        legacy.replay(0..current.len(), &current);

        for member in &mut legacy.merge.members {
            member.overlap = None;
        }

        legacy.finish();
        assert_merge_output_eq(&current, &legacy);

        let records_before = current
            .merge_records
            .iter()
            .map(|record| record.source.quad.bounds)
            .collect::<Vec<_>>();

        current.finish();
        assert_eq!(
            records_before,
            current
                .merge_records
                .iter()
                .map(|record| record.source.quad.bounds)
                .collect::<Vec<_>>()
        );

        current.clear();
        current.replay(end_first..previous.len(), &previous);
        current.finish();
        assert_eq!(current.merge_records.len(), 1);
        assert_eq!(current.merge_draws[0].record_index, 0);
        assert_eq!(
            current.merge_records[0].source.quad.bounds,
            source(200.0).quad.bounds
        );
    }

    #[test]
    fn invisible_cached_sources_activate_in_the_current_opacity_target() {
        let mut previous = Scene::default();
        boundary(&mut previous, true, 0.0);
        boundary(&mut previous, true, 1.0);
        let start = previous.len();
        paint(&mut previous, source(0.0));
        let end = previous.len();
        boundary(&mut previous, false, 1.0);
        boundary(&mut previous, false, 0.0);
        previous.finish();
        assert!(previous.merge_records.is_empty());
        assert!(previous.merge_draws.is_empty());

        let mut current = Scene::default();
        boundary(&mut current, true, 0.5);
        current.replay(start..end, &previous);
        boundary(&mut current, false, 0.5);
        current.finish();
        assert_eq!(current.merge_records.len(), 1);
        assert_eq!(current.merge_draws.len(), 2);
    }

    #[test]
    fn candidate_groups_follow_supplied_coverage_transitively() {
        for (positions, padding, expected) in [
            (&[0.0, 30.0][..], 0.0, vec![1, 1]),
            (&[0.0, 30.0][..], 25.0, vec![2]),
            (&[0.0, 80.0][..], 25.0, vec![1, 1]),
            (&[0.0, 80.0, 40.0][..], 25.0, vec![3]),
        ] {
            let mut scene = Scene::default();

            for &position in positions {
                let mut source = source(position);
                source.raster_bounds = source.quad.bounds.dilate(ScaledPixels(padding));
                let coverage = source.raster_bounds;
                paint(&mut scene, source);
                assert_eq!(scene.merge_draws.last().unwrap().raster_bounds, coverage);
            }

            scene.finish();

            let actual: Vec<_> = scene
                .merge_components
                .iter()
                .map(|component| component.records.len())
                .collect();

            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn replay_keeps_candidate_endpoints_and_behavior_parameters() {
        let mut previous = Scene::default();
        let mut current = Scene::default();
        let mut first = source(-30.0);
        let second = source(0.1);

        let first_bounds = MergeBounds {
            minimum: first.quad.bounds.origin,
            maximum: point(second.quad.bounds.origin.x, first.quad.bounds.bottom()),
        };

        first.quad.bounds = Bounds::from_corners(first_bounds.minimum, first_bounds.maximum);
        assert_ne!(first.quad.bounds.right(), first_bounds.maximum.x);

        let options = MergeSourceOptions {
            behavior: MergeBehaviorId(1),
            candidate_bounds: Some(first_bounds),
            connects: |first, second| {
                (first.minimum.x == second.maximum.x || first.maximum.x == second.minimum.x)
                    && first.minimum.y < second.maximum.y
                    && first.maximum.y > second.minimum.y
            },
            parameters: SmallVec::from_slice(&[17, 42]),
        };

        let first_member = previous
            .register_merge_box_with_options(first, options.clone())
            .unwrap();

        let start = previous.len();
        previous.paint_merge_phase(first_member, MergePhase::Fill);
        previous.paint_merge_phase(first_member, MergePhase::Border);
        previous.finish();
        current.replay(start..previous.len(), &previous);

        let second_options = MergeSourceOptions {
            candidate_bounds: Some(second.quad.bounds.into()),
            parameters: SmallVec::new(),
            ..options
        };

        for behavior in [MergeBehaviorId(1), MergeBehaviorId(2)] {
            let member = current
                .register_merge_box_with_options(
                    second.clone(),
                    MergeSourceOptions {
                        behavior,
                        ..second_options.clone()
                    },
                )
                .unwrap();

            current.paint_merge_phase(member, MergePhase::Fill);
        }

        current.finish();
        assert_eq!(current.merge_records[0].candidate_bounds, first_bounds);
        assert_eq!(current.merge_records[0].parameters.as_slice(), &[17, 42]);
        assert_eq!(current.merge_components.len(), 2);
        assert_eq!(current.merge_components[0].behavior, MergeBehaviorId(1));
        assert_eq!(current.merge_components[0].records, 0..2);
        assert_eq!(current.merge_components[1].behavior, MergeBehaviorId(2));
        assert_eq!(current.merge_components[1].records, 2..3);
    }

    #[test]
    fn nested_phases_keep_children_between_fill_and_border() {
        let mut scene = Scene::default();
        scene.begin_merge_node();
        let parent = scene.register_merge_box(source(0.0)).unwrap();
        scene.paint_merge_phase(parent, MergePhase::Fill);
        scene.begin_merge_node();
        let child = scene.register_merge_box(source(10.0)).unwrap();
        scene.paint_merge_phase(child, MergePhase::Fill);
        scene.insert_primitive(source(15.0).quad);
        scene.paint_merge_phase(child, MergePhase::Border);
        scene.end_merge_node();
        scene.paint_merge_phase(parent, MergePhase::Border);
        scene.end_merge_node();
        scene.finish();

        let phases: Vec<_> = scene
            .merge_draws
            .iter()
            .map(|draw| (draw.member, draw.phase))
            .collect();

        assert_eq!(
            phases,
            [
                (0, MergePhase::Fill),
                (1, MergePhase::Fill),
                (1, MergePhase::Border),
                (0, MergePhase::Border),
            ]
        );

        assert_eq!(scene.merge_components[0].records, 0..2);
        assert!(scene.merge_draws[1].order < scene.quads[0].order);
        assert!(scene.quads[0].order < scene.merge_draws[2].order);
        assert!(scene.merge_records[0].border_order > scene.merge_records[1].border_order);
    }

    #[test]
    #[should_panic(expected = "stale merge member token")]
    fn cleared_scene_rejects_previous_member_tokens() {
        let mut scene = Scene::default();
        let member = paint(&mut scene, source(0.0));
        scene.clear();
        scene.paint_merge_phase(member, MergePhase::Fill);
    }

    #[test]
    fn source_validation_rejects_invalid_geometry_and_sanitizes_numeric_styles() {
        let mut scene = Scene::default();

        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            let mut invalid = source(value);
            invalid.quad.bounds.size.width = ScaledPixels(f32::MAX);
            assert!(scene.register_merge_box(invalid).is_none(), "x = {value}");

            let mut invalid = source(0.0);
            invalid.raster_bounds.origin.x = ScaledPixels(value);
            invalid.raster_bounds.size.width = ScaledPixels(value);
            assert!(
                scene.register_merge_box(invalid).is_none(),
                "coverage = {value}"
            );
        }

        let mut undersized = source(0.0);
        undersized.raster_bounds = bounds(1.0, 0.0, 20.0, 20.0);
        assert!(scene.register_merge_box(undersized).is_none());

        let mut empty = source(0.0);
        empty.quad.bounds.size.width = ScaledPixels(0.0);
        assert!(scene.register_merge_box(empty).is_none());
        let mut undecorated = source(0.0);
        undecorated.quad.background = undecorated.quad.background.opacity(0.0);
        assert!(scene.register_merge_box(undecorated).is_none());

        for (requested, expected) in [
            (-5.0, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NAN, 0.0),
            (0.0, 0.0),
            (0.35, 0.35),
            (24.0, 24.0),
            (f32::MAX, f32::MAX),
        ] {
            scene.clear();
            let mut authored = source(0.0);
            authored.quad.border_widths = Edges::all(ScaledPixels(requested));
            authored.quad.corner_radii = Corners::all(ScaledPixels(f32::NAN));
            authored.quad.corner_smoothing = f32::NAN;
            paint(&mut scene, authored);
            scene.finish();
            let sanitized = &scene.merge_records[0].source;

            assert_eq!(
                sanitized.quad.border_widths,
                Edges::all(ScaledPixels(expected))
            );

            assert_eq!(sanitized.quad.corner_radii, Corners::default());
            assert_eq!(sanitized.quad.corner_smoothing, 0.0);
        }
    }
}
