//! Rectangle outlines with source provenance. All coordinates precede clipping.

use crate::merge::{MergeComponentUpload, pack_corners, pack_floats, pack_segment};
use crate::shaders::{
    common::{BorderStyle as ShaderBorderStyle, Bounds, Corners, Edges},
    corner_smoothing::{
        FigmaCornerParams, PreparedCorners, corner_values, figma_corner_length,
        figma_corner_params, figma_corner_progress, figma_corner_signed_distance,
        figma_cubic_point, figma_smoothing_factors, prepare_corners,
    },
    merge::MergeCell,
    quad::{
        DashPosition, Quad as ShaderQuad, RoundedDashLayout, prepare_quad_corners, quad_geometry,
        rounded_dash_layout, segment_distance, smoothed_corner_lengths, smoothed_dash_layout,
        straight_dash_position,
    },
};
use gpui::{BorderStyle, Bounds as LayoutBounds, MergeComponent, MergeRecord, ScaledPixels, point};
use inset::CornerInset;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    mem,
    ops::Range,
};
use wgsl_rs::std::{Vec2f, Vec4f, dot, length, max, min, vec2f, vec4u};

#[path = "union_inset.rs"]
mod inset;

#[path = "union_tiles.rs"]
mod tiles;

const SEGMENT_CELLS: usize = 4;
const SOURCE_PAYLOAD_CELLS: usize = 3;
const PROFILE_CACHE_SIZE: usize = 256;
const MAX_CACHED_PROFILE_POINTS: usize = 128;

/// The outline and border can have different endpoints at a square join.
#[derive(Clone, Copy, Debug)]
pub(super) struct Segment {
    pub start: Vec2f,
    pub end: Vec2f,
    band_start: Vec2f,
    band_end: Vec2f,
    pub inner_start: Vec2f,
    pub inner_end: Vec2f,
    pub source: usize,
    pub side: usize,
    pub prefix: f32,
    pub dash_length: f32,
    // Retain analytic tangent sides so sharp joins do not inherit a curve inset.
    corner_sides: Option<(usize, usize)>,
}

impl Segment {
    fn coverage_bounds(self) -> (Vec2f, Vec2f) {
        let mut lower = min(self.start, self.end);
        let mut upper = max(self.start, self.end);

        for endpoint in [
            self.band_start,
            self.band_end,
            self.inner_start,
            self.inner_end,
        ] {
            lower = min(lower, endpoint);
            upper = max(upper, endpoint);
        }

        (lower, upper)
    }
}

#[derive(Clone, Copy)]
struct Span {
    start: Vec2f,
    end: Vec2f,
    source: usize,
    side: usize,
}

impl Span {
    fn length(self) -> f32 {
        length(self.end - self.start)
    }

    fn tangent(self) -> Vec2f {
        [
            vec2f(1.0, 0.0),
            vec2f(0.0, 1.0),
            vec2f(-1.0, 0.0),
            vec2f(0.0, -1.0),
        ][self.side]
    }
}

#[derive(Clone, Copy, Default)]
struct Corner {
    incoming: Vec2f,
    outgoing: Vec2f,
    radius: f32,
    horizontal: f32,
    vertical: f32,
    smoothing: f32,
    scale: f32,
    source: usize,
    interior: bool,
}

#[derive(Default)]
struct CornerProfile {
    key: Option<[u32; 7]>,
    outer: Vec<Vec2f>,
    inner: Vec<Vec2f>,
}

impl CornerProfile {
    fn prepare(
        &mut self,
        key: [u32; 7],
        inset: &CornerInset,
        smoothing: f32,
        maximum_points: usize,
    ) -> bool {
        if self.key == Some(key) && self.outer.len() <= maximum_points {
            return true;
        }

        self.key = None;
        self.outer.clear();

        if !corner_curve(&mut self.outer, inset.params, smoothing, maximum_points) {
            return false;
        }

        inset.prepare_profile(&self.outer, &mut self.inner);
        self.key = Some(key);

        true
    }
}

/// Retains scratch buffers and translation-independent corner profiles across frames.
#[derive(Default)]
pub(super) struct PreparedUnion {
    segments: Vec<Segment>,
    // The incoming span identifies each reflected fill patch.
    patches: Vec<usize>,
    raster_bounds: Vec<LayoutBounds<ScaledPixels>>,
    coverage_bounds: Vec<LayoutBounds<ScaledPixels>>,
    spans: Vec<Span>,
    endpoints: Vec<(f32, f32)>,
    next: Vec<usize>,
    span_starts: HashMap<[u32; 2], [Option<usize>; 4]>,
    corners: Vec<Corner>,
    ring: Vec<usize>,
    visited: Vec<bool>,
    profiles: Vec<CornerProfile>,
    large_profile: CornerProfile,
    dashes: Vec<SourceDash>,
    pending_tiles: Vec<(Range<usize>, Vec<MergeCell>)>,
    pending_tile_cells: usize,
}

fn vertices(record: &MergeRecord) -> [Vec2f; 4] {
    let bounds = record.candidate_bounds;
    let minimum = vec2f(bounds.minimum.x.0, bounds.minimum.y.0);
    let maximum = vec2f(bounds.maximum.x.0, bounds.maximum.y.0);

    [
        minimum,
        vec2f(maximum.x, minimum.y),
        maximum,
        vec2f(minimum.x, maximum.y),
    ]
}

fn cross(first: Vec2f, second: Vec2f) -> f32 {
    first.x * second.y - first.y * second.x
}

fn direction(start: Vec2f, end: Vec2f) -> Vec2f {
    let delta = end - start;

    delta / length(delta)
}

fn side_width(record: &MergeRecord, side: usize) -> f32 {
    let widths = record.source.quad.border_widths;

    [widths.top.0, widths.right.0, widths.bottom.0, widths.left.0][side]
}

impl PreparedUnion {
    pub fn prepare(
        &mut self,
        records: &[MergeRecord],
        source_start: usize,
        maximum_cells: usize,
    ) -> bool {
        self.segments.clear();
        self.patches.clear();
        self.spans.clear();
        self.raster_bounds.clear();
        self.dashes.clear();

        // Each rectangle can split every edge twice. Bound both the work and upload first.
        let maximum_spans = records
            .len()
            .saturating_mul(records.len().saturating_mul(2).saturating_add(1))
            .saturating_mul(4);

        if maximum_spans > maximum_cells.saturating_mul(1024) {
            return false;
        }

        let maximum_segments = maximum_cells / SEGMENT_CELLS;

        self.raster_bounds
            .extend(records.iter().map(|record| record.source.raster_bounds));

        for (source, record) in records.iter().enumerate() {
            let corners = vertices(record);

            for side in 0usize..4 {
                let horizontal = side.is_multiple_of(2);
                let project = |point: Vec2f| {
                    if horizontal {
                        point
                    } else {
                        vec2f(point.y, point.x)
                    }
                };

                let start = project(corners[side]);
                let end = project(corners[(side + 1) % 4]);
                let lower = start.x.min(end.x);
                let upper = start.x.max(end.x);
                let outward_negative = side == 0 || side == 3;

                self.endpoints.clear();
                self.endpoints.extend([(lower, lower), (upper, lower)]);
                let mut covered_until = lower;

                for (neighbor_idx, neighbor) in records.iter().enumerate() {
                    let bounds = neighbor.candidate_bounds;

                    let [minimum, maximum] = [bounds.minimum, bounds.maximum]
                        .map(|point| project(vec2f(point.x.0, point.y.0)));

                    if minimum.x >= upper || maximum.x <= lower {
                        continue;
                    }

                    let outward = if outward_negative {
                        minimum.y
                    } else {
                        maximum.y
                    };

                    // Keep every split along the side. A coincident outward edge belongs
                    // to the later source.
                    let covers = (minimum.y..=maximum.y).contains(&start.y)
                        && (outward != start.y || neighbor_idx > source);

                    let reach = if covers { maximum.x } else { lower };

                    if minimum.x > lower {
                        self.endpoints.push((minimum.x, reach));
                    } else {
                        covered_until = covered_until.max(reach);
                    }

                    if maximum.x < upper {
                        self.endpoints.push((maximum.x, lower));
                    }
                }

                self.endpoints
                    .sort_unstable_by(|first, second| first.0.total_cmp(&second.0));

                let splits = self.endpoints.chunk_by(|first, second| first.0 == second.0);

                for (split, next) in splits.clone().zip(splits.skip(1)) {
                    let (lower, upper) = (split[0].0, next[0].0);

                    // All coverage ends are split points, so a cover reaching past
                    // this endpoint hides the whole interval.
                    for &(_coordinate, reach) in split {
                        covered_until = covered_until.max(reach);
                    }

                    if lower < covered_until {
                        continue;
                    }

                    let [first, last] = if start.x < end.x {
                        [lower, upper]
                    } else {
                        [upper, lower]
                    };

                    if self.spans.len() >= maximum_segments {
                        return false;
                    }

                    self.spans.push(Span {
                        start: project(vec2f(first, start.y)),
                        end: project(vec2f(last, start.y)),
                        source,
                        side,
                    });
                }
            }
        }

        if !self.link_rings() {
            return false;
        }

        self.dashes.extend(records.iter().map(SourceDash::new));
        self.prepare_corners(records);
        self.fit_corners(records);

        for first in 0..self.spans.len() {
            if self.visited[first] {
                continue;
            }

            self.ring.clear();
            let mut current = first;

            loop {
                self.visited[current] = true;
                self.ring.push(current);
                current = self.next[current];

                if current == first {
                    break;
                }
            }

            let segment_start = self.segments.len();

            for ring_idx in 0..self.ring.len() {
                // A heavily subdivided corner can exhaust the budget mid-ring.
                if self.segments.len() + self.patches.len() > maximum_segments {
                    return false;
                }

                let idx = self.ring[ring_idx];
                let span = self.spans[idx];
                let next_corner = self.corners[self.next[idx]];
                let preceding = &self.ring[..ring_idx];
                let following = &self.ring[ring_idx + 1..];
                let around_ring = following.iter().chain(preceding);

                let (Some(start_trim), Some(end_trim)) = (
                    self.straight_trim(around_ring.clone().rev(), false),
                    self.straight_trim(around_ring, true),
                ) else {
                    return false;
                };

                let span_length = span.length();
                let start_trim = start_trim.clamp(0.0, span_length);
                let end_trim = end_trim.clamp(0.0, span_length - start_trim);
                let start = span.start + span.tangent() * start_trim;
                let end = span.end - span.tangent() * end_trim;
                let dash = self.dashes[span.source].at(span.side, start);

                Self::push_segment(
                    &mut self.segments,
                    start,
                    end,
                    span.source + source_start,
                    span.side,
                    dash.position,
                    length(end - start) * dash.velocity,
                );

                if next_corner.scale <= 0.0 || next_corner.radius <= 0.0 {
                    continue;
                }

                let radius = next_corner.radius * next_corner.scale;
                let horizontal = next_corner.horizontal * next_corner.scale;
                let vertical = next_corner.vertical * next_corner.scale;

                let params = figma_corner_params(
                    radius,
                    horizontal,
                    vertical,
                    figma_smoothing_factors(next_corner.smoothing),
                );

                let outgoing = self.spans[self.next[idx]];
                let dashed = records[span.source].source.quad.border_style == BorderStyle::Dashed
                    || records[outgoing.source].source.quad.border_style == BorderStyle::Dashed;

                let curve_length = if dashed {
                    figma_corner_length(params)
                } else {
                    0.0
                };

                let inset = CornerInset {
                    params,
                    widths: vec2f(
                        side_width(&records[outgoing.source], outgoing.side),
                        side_width(&records[span.source], span.side),
                    ),
                    interior: next_corner.interior,
                };

                let key = [
                    radius.to_bits(),
                    horizontal.to_bits(),
                    vertical.to_bits(),
                    next_corner.smoothing.to_bits(),
                    inset.widths.x.to_bits(),
                    inset.widths.y.to_bits(),
                    u32::from(inset.interior),
                ];

                let mut hasher = DefaultHasher::new();
                key.hash(&mut hasher);
                let profile_idx = hasher.finish() as usize % PROFILE_CACHE_SIZE;

                self.profiles
                    .resize_with(PROFILE_CACHE_SIZE, CornerProfile::default);
                let profile = &mut self.profiles[profile_idx];

                let profile = if profile.prepare(
                    key,
                    &inset,
                    next_corner.smoothing,
                    maximum_segments.min(MAX_CACHED_PROFILE_POINTS),
                ) {
                    profile
                } else if self.large_profile.prepare(
                    key,
                    &inset,
                    next_corner.smoothing,
                    maximum_segments,
                ) {
                    &mut self.large_profile
                } else {
                    return false;
                };

                let to_world = |point: Vec2f| {
                    span.end - next_corner.incoming * point.x + next_corner.outgoing * point.y
                };

                let incoming_dash = self.dashes[span.source]
                    .at(span.side, span.end - next_corner.incoming * horizontal);

                let outgoing_dash = self.dashes[outgoing.source]
                    .at(outgoing.side, span.end + next_corner.outgoing * vertical);

                let mut progress = if dashed {
                    arc_progress(params, profile.outer[0], curve_length)
                } else {
                    0.0
                };

                let profiles = profile
                    .outer
                    .array_windows()
                    .zip(profile.inner.array_windows());

                for (&[lower, upper], &[inner_start, inner_end]) in profiles {
                    let next_progress = if dashed {
                        arc_progress(params, upper, curve_length)
                    } else {
                        0.0
                    };

                    let (source, dash, distance) = if lower.x + upper.x >= lower.y + upper.y {
                        (span, incoming_dash, progress)
                    } else {
                        (outgoing, outgoing_dash, progress - curve_length)
                    };

                    if let Some(segment) = Self::push_segment(
                        &mut self.segments,
                        to_world(lower),
                        to_world(upper),
                        source.source + source_start,
                        source.side,
                        dash.position + distance * dash.velocity,
                        (next_progress - progress) * dash.velocity,
                    ) {
                        segment.inner_start = to_world(inner_start);
                        segment.inner_end = to_world(inner_end);
                        segment.corner_sides = Some((span.side, outgoing.side));
                    }

                    progress = next_progress;
                }

                if next_corner.interior {
                    self.patches.push(idx);
                }
            }

            // Reserve four cells for each patch, as for each segment.
            if self.segments.len() + self.patches.len() > maximum_segments {
                return false;
            }

            self.prepare_bands(records, source_start, segment_start);
        }

        let finite = self.segments.iter().all(|segment| {
            [
                segment.start,
                segment.end,
                segment.band_start,
                segment.band_end,
                segment.inner_start,
                segment.inner_end,
            ]
            .iter()
            .all(|point| point.x.is_finite() && point.y.is_finite())
        });

        if finite {
            self.tighten_raster_bounds(records, source_start);
        }

        finite
    }

    fn tighten_raster_bounds(&mut self, records: &[MergeRecord], source_start: usize) {
        let to_point = |vector: Vec2f| point(ScaledPixels(vector.x), ScaledPixels(vector.y));
        self.coverage_bounds.clear();

        self.coverage_bounds.extend(records.iter().map(|record| {
            let bounds = record.candidate_bounds;

            let minimum = bounds.minimum.min(&record.source.quad.bounds.origin);

            LayoutBounds::from_corners(minimum, bounds.maximum)
        }));

        // Outside its rectangle, a source can paint its own contour fringe, bands, and patches.
        for segment in &self.segments {
            let (lower, upper) = segment.coverage_bounds();
            let bounds = LayoutBounds::from_corners(to_point(lower), to_point(upper));
            let coverage = &mut self.coverage_bounds[segment.source - source_start];
            *coverage = coverage.union(&bounds);
        }

        for &idx in &self.patches {
            let corner = self.corners[self.next[idx]];
            let bounds = support_box(self.spans[idx].end, corner);
            let maximum = bounds.bottom_right();

            let bounds = LayoutBounds::from_corners(
                to_point(vec2f(bounds.origin.x, bounds.origin.y)),
                to_point(vec2f(maximum.x, maximum.y)),
            );

            let coverage = &mut self.coverage_bounds[corner.source];
            *coverage = coverage.union(&bounds);
        }

        for (raster, coverage) in self.raster_bounds.iter_mut().zip(&self.coverage_bounds) {
            *raster = raster.intersect(&coverage.dilate(ScaledPixels(1.0)));
        }
    }

    fn straight_trim<'a>(
        &self,
        spans: impl Iterator<Item = &'a usize>,
        forward: bool,
    ) -> Option<f32> {
        let mut distance = 0.0;

        for &idx in spans {
            // The offset starts at the next span's near end in either direction.
            let corner = self.corners[if forward { idx } else { self.next[idx] }];

            if corner.incoming != Vec2f::default() {
                let reach = if forward {
                    corner.horizontal
                } else {
                    corner.vertical
                };

                return Some(reach * corner.scale - distance);
            }

            distance += self.spans[idx].length();
        }

        None
    }

    fn push_segment(
        segments: &mut Vec<Segment>,
        start: Vec2f,
        end: Vec2f,
        source: usize,
        side: usize,
        prefix: f32,
        dash_length: f32,
    ) -> Option<&mut Segment> {
        let length = length(end - start);

        if length <= 0.000001 {
            return None;
        }

        segments.push(Segment {
            start,
            end,
            band_start: start,
            band_end: end,
            inner_start: start,
            inner_end: end,
            source,
            side,
            prefix,
            dash_length,
            corner_sides: None,
        });

        segments.last_mut()
    }

    fn link_rings(&mut self) -> bool {
        self.next.clear();
        self.visited.clear();
        self.visited.resize(self.spans.len(), false);

        let point_key = |point: Vec2f| {
            [point.x, point.y].map(|coordinate| {
                if coordinate == 0.0 {
                    0
                } else {
                    coordinate.to_bits()
                }
            })
        };

        self.span_starts.clear();

        for (idx, span) in self.spans.iter().enumerate() {
            self.span_starts.entry(point_key(span.start)).or_default()[span.side]
                .get_or_insert(idx);
        }

        for span in &self.spans {
            let Some(starts) = self.span_starts.get(&point_key(span.end)) else {
                return false;
            };

            // Sides advance clockwise. Prefer right, straight, left, then back.
            let next = [1, 0, 3, 2]
                .into_iter()
                .find_map(|turn| starts[(span.side + turn) % 4]);

            let Some(idx) = next else {
                return false;
            };

            // Every span must have exactly one predecessor, including at point contacts.
            if mem::replace(&mut self.visited[idx], true) {
                return false;
            }

            self.next.push(idx);
        }

        self.visited.fill(false);

        true
    }

    fn prepare_corners(&mut self, records: &[MergeRecord]) {
        self.corners.clear();
        self.corners.resize(self.spans.len(), Corner::default());

        for (idx, incoming) in self.spans.iter().enumerate() {
            let next = self.next[idx];
            let outgoing = self.spans[next];
            let incoming_direction = incoming.tangent();
            let outgoing_direction = outgoing.tangent();
            let turn = cross(incoming_direction, outgoing_direction);

            if turn == 0.0 {
                continue;
            }

            let incoming_corner = (incoming.side + 1) % 4;
            let outgoing_corner = outgoing.side;
            let incoming_endpoint = vertices(&records[incoming.source])[incoming_corner];
            let outgoing_endpoint = vertices(&records[outgoing.source])[outgoing_corner];
            let incoming_distance = length(incoming_endpoint - incoming.end);
            let outgoing_distance = length(outgoing_endpoint - incoming.end);

            // The nearest original endpoint wins, then the later source ordinal.
            let (source, corner_idx) = if incoming_distance < outgoing_distance
                || (incoming_distance == outgoing_distance
                    && records[incoming.source].ordinal > records[outgoing.source].ordinal)
            {
                (incoming.source, incoming_corner)
            } else {
                (outgoing.source, outgoing_corner)
            };

            let quad = records[source].source.quad;
            let radii: Corners = quad.corner_radii.into();
            let prepared = prepare_corners(
                vec2f(quad.bounds.size.width.0, quad.bounds.size.height.0),
                radii,
                quad.corner_smoothing,
                false,
            );
            let reaches = [
                prepared.horizontal_reaches[corner_idx],
                prepared.vertical_reaches[corner_idx],
            ];

            let [horizontal, vertical] = if incoming.side.is_multiple_of(2) {
                reaches
            } else {
                [reaches[1], reaches[0]]
            };

            let radius = corner_values(radii)[corner_idx]
                .min(horizontal)
                .min(vertical);

            self.corners[next] = Corner {
                incoming: incoming_direction,
                outgoing: outgoing_direction,
                radius,
                horizontal,
                vertical,
                smoothing: quad.corner_smoothing,
                scale: if radius > 0.0 { 1.0 } else { 0.0 },
                source,
                interior: turn < 0.0,
            };
        }
    }

    fn fit_corners(&mut self, records: &[MergeRecord]) {
        for interior in [false, true] {
            for idx in 0..self.spans.len() {
                let first = self.corners[idx];

                if first.incoming == Vec2f::default() {
                    continue;
                }

                let mut next = self.next[idx];
                let mut run_length = self.spans[idx].length();

                while self.corners[next].incoming == Vec2f::default() {
                    run_length += self.spans[next].length();
                    next = self.next[next];
                }

                let second = self.corners[next];

                // Keep a straight end for a square cap when the convex corner
                // would otherwise use the entire run up to the inward turn.
                if !interior && first.interior != second.interior {
                    run_length = (run_length - 1.0 / 64.0).max(0.0);
                }

                let mut fixed = 0.0;
                let mut requested = 0.0;
                let reaches = [
                    first.vertical * first.scale,
                    second.horizontal * second.scale,
                ];

                for (corner, reach) in [first, second].into_iter().zip(reaches) {
                    if corner.interior == interior {
                        requested += reach;
                    } else if interior {
                        fixed += reach;
                    }
                }

                if requested <= 0.0 {
                    continue;
                }

                let factor = ((run_length - fixed).max(0.0) / requested).min(1.0);

                for corner_idx in [idx, next] {
                    let corner = &mut self.corners[corner_idx];

                    if corner.interior == interior {
                        corner.scale *= factor;
                    }
                }
            }
        }

        // A conservative support box cannot cross another boundary or corner support.
        for incoming_idx in 0..self.spans.len() {
            let idx = self.next[incoming_idx];
            let corner = self.corners[idx];

            if !corner.interior {
                continue;
            }

            let incoming = self.spans[incoming_idx];
            let outgoing = self.spans[idx];

            let width = side_width(&records[incoming.source], incoming.side)
                .max(side_width(&records[outgoing.source], outgoing.side));

            let mut safe = false;

            for _attempt in 0..24 {
                let corner = self.corners[idx];
                let vertex = self.spans[idx].start;
                let support = support_box(vertex, corner);

                let boundary_conflict = self.spans.iter().any(|span| {
                    span.start != vertex
                        && span.end != vertex
                        && segment_crosses_box(*span, support)
                });

                let corner_conflict = self.spans.iter().zip(&self.corners).enumerate().any(
                    |(other_idx, (span, other))| {
                        idx != other_idx
                            && other.scale != 0.0
                            && support.intersects(&support_box(span.start, *other))
                    },
                );

                if !boundary_conflict && !corner_conflict {
                    safe = true;

                    break;
                }

                self.corners[idx].scale *= 0.5;
            }

            // Keep a sharp join if clearance fitting leaves less room than the border needs.
            if !safe || corner.horizontal.min(corner.vertical) * self.corners[idx].scale < width {
                self.corners[idx].scale = 0.0;
            }
        }
    }

    fn prepare_bands(&mut self, records: &[MergeRecord], source_start: usize, first: usize) {
        for segment in &mut self.segments[first..] {
            if segment.corner_sides.is_some() {
                continue;
            }

            let tangent = direction(segment.start, segment.end);
            let width = side_width(&records[segment.source - source_start], segment.side);
            let inset = vec2f(-tangent.y, tangent.x) * width;
            segment.inner_start = segment.start + inset;
            segment.inner_end = segment.end + inset;
        }

        let count = self.segments.len() - first;

        for local_idx in 0..count {
            let idx = first + local_idx;
            let previous = first + (local_idx + count - 1) % count;
            let next = first + (local_idx + 1) % count;
            let current = self.segments[idx];
            let prior = self.segments[previous];
            let following = self.segments[next];

            if current.corner_sides.is_some() {
                continue;
            }

            let inner_start = match prior.corner_sides {
                Some((_incoming, outgoing)) if outgoing == current.side => prior.inner_end,
                _ => current.inner_start,
            };

            let inner_end = match following.corner_sides {
                Some((incoming, _outgoing)) if incoming == current.side => following.inner_start,
                _ => current.inner_end,
            };

            // Both corner joins can consume the same straight band.
            if dot(inner_end - inner_start, current.end - current.start) >= 0.0 {
                self.segments[idx].inner_start = inner_start;
                self.segments[idx].inner_end = inner_end;
            }

            if prior.corner_sides.is_none()
                && prior.source != current.source
                && prior.end == current.start
                && cross(prior.end - prior.start, current.end - current.start) < 0.0
            {
                self.extend_overlap_border(records, source_start, previous, idx);
            }
        }
    }

    fn extend_overlap_border(
        &mut self,
        records: &[MergeRecord],
        source_start: usize,
        previous_idx: usize,
        current_idx: usize,
    ) {
        let previous = self.segments[previous_idx];
        let current = self.segments[current_idx];
        let previous_source = previous.source - source_start;
        let current_source = current.source - source_start;
        let previous_record = &records[previous_source];
        let current_record = &records[current_source];
        let previous_bounds = previous_record.candidate_bounds;
        let current_bounds = current_record.candidate_bounds;

        let minimum = previous_bounds.minimum.max(&current_bounds.minimum);
        let maximum = previous_bounds.maximum.min(&current_bounds.maximum);

        if minimum.x >= maximum.x
            || minimum.y >= maximum.y
            || side_width(previous_record, previous.side) <= 0.0
            || side_width(current_record, current.side) <= 0.0
        {
            return;
        }

        let previous_order = (previous_record.border_order, previous_record.ordinal);
        let current_order = (current_record.border_order, current_record.ordinal);

        let (source, outer, inner) = if previous_order > current_order {
            let extension = current.inner_start - current.start;
            let segment = &mut self.segments[previous_idx];
            segment.band_end += extension;
            segment.inner_end += extension;

            (previous_source, segment.band_end, segment.inner_end)
        } else {
            let extension = previous.inner_end - previous.end;
            let segment = &mut self.segments[current_idx];
            segment.band_start += extension;
            segment.inner_start += extension;

            (current_source, segment.band_start, segment.inner_start)
        };

        let to_point = |vector: Vec2f| point(ScaledPixels(vector.x), ScaledPixels(vector.y));
        let cap =
            LayoutBounds::from_corners(to_point(min(outer, inner)), to_point(max(outer, inner)))
                .dilate(ScaledPixels(1.0));

        self.raster_bounds[source] = self.raster_bounds[source].union(&cap);
    }
}

fn support_box(vertex: Vec2f, corner: Corner) -> LayoutBounds<f32> {
    let diagonal = vertex - corner.incoming * (corner.horizontal * corner.scale)
        + corner.outgoing * (corner.vertical * corner.scale);
    let minimum = min(vertex, diagonal);
    let maximum = max(vertex, diagonal);

    LayoutBounds::from_corners(point(minimum.x, minimum.y), point(maximum.x, maximum.y))
}

fn segment_crosses_box(span: Span, bounds: LayoutBounds<f32>) -> bool {
    let lower = min(span.start, span.end);
    let upper = max(span.start, span.end);
    let maximum = bounds.bottom_right();

    lower.x < maximum.x
        && lower.y < maximum.y
        && upper.x > bounds.origin.x
        && upper.y > bounds.origin.y
}

fn source_quad(record: &MergeRecord) -> ShaderQuad {
    let quad = record.source.quad;

    ShaderQuad {
        order: quad.order,
        border_style: if quad.border_style == BorderStyle::Dashed {
            ShaderBorderStyle::Dashed
        } else {
            ShaderBorderStyle::Solid
        },
        border_dashed_length: quad.border_dashed_length,
        border_dashed_gap: quad.border_dashed_gap,
        bounds: quad.bounds.into(),
        content_mask: quad.content_mask.into(),
        background: quad.background.into(),
        border_color: quad.border_color.into(),
        corner_radii: quad.corner_radii.into(),
        border_widths: quad.border_widths.into(),
        corner_smoothing: quad.corner_smoothing,
        padding: 0,
    }
}

enum SourceDash {
    Solid,
    Straight {
        origin: Vec2f,
        sides: [DashPosition; 4],
    },
    Rounded {
        origin: Vec2f,
        corners: PreparedCorners,
        layout: RoundedDashLayout,
    },
}

impl SourceDash {
    fn new(record: &MergeRecord) -> Self {
        if record.source.quad.border_style != BorderStyle::Dashed {
            return Self::Solid;
        }

        let quad = source_quad(record);
        let origin = quad.bounds.origin;

        if Corners::is_zero(quad.corner_radii) {
            let center = Bounds::center(quad.bounds);

            let positions = [
                vec2f(center.x, origin.y),
                vec2f(origin.x + quad.bounds.size.x, center.y),
                vec2f(center.x, origin.y + quad.bounds.size.y),
                vec2f(origin.x, center.y),
            ];

            let sides = positions
                .map(|position| straight_dash_position(quad, quad_geometry(quad, position)));

            return Self::Straight { origin, sides };
        }

        let corners = prepare_quad_corners(quad, false);

        let layout = if quad.corner_smoothing > 0.0 {
            smoothed_dash_layout(quad, corners, smoothed_corner_lengths(quad, corners))
        } else {
            rounded_dash_layout(quad)
        };

        Self::Rounded {
            origin,
            corners,
            layout,
        }
    }

    fn at(&self, side: usize, position: Vec2f) -> DashPosition {
        match *self {
            Self::Solid => DashPosition {
                position: 0.0,
                velocity: 0.0,
                perimeter: 0.0,
            },
            Self::Straight { origin, sides } => {
                let point = position - origin;
                let dash = sides[side];

                let coordinate = if side.is_multiple_of(2) {
                    point.x
                } else {
                    point.y
                };

                DashPosition {
                    position: coordinate * dash.velocity,
                    velocity: if side >= 2 {
                        -dash.velocity
                    } else {
                        dash.velocity
                    },
                    perimeter: dash.perimeter,
                }
            }
            Self::Rounded {
                origin,
                corners,
                layout,
            } => {
                let point = position - origin;
                let velocities = layout.side_velocities;

                let (position, velocity) = match side {
                    0 => (
                        (point.x - corners.horizontal_reaches.x) * velocities.top,
                        velocities.top,
                    ),
                    1 => (
                        layout.right_start
                            + (point.y - corners.vertical_reaches.y) * velocities.right,
                        velocities.right,
                    ),
                    2 => (
                        layout.bottom_left_start
                            - (point.x - corners.horizontal_reaches.w) * velocities.bottom,
                        velocities.bottom,
                    ),
                    _ => (
                        layout.top_left_start
                            - (point.y - corners.vertical_reaches.x) * velocities.left,
                        velocities.left,
                    ),
                };

                DashPosition {
                    position,
                    velocity,
                    perimeter: layout.perimeter,
                }
            }
        }
    }
}

fn arc_progress(params: FigmaCornerParams, point: Vec2f, total: f32) -> f32 {
    if point.y <= 0.000001 {
        return 0.0;
    }

    if point.x <= 0.000001 {
        return total;
    }

    figma_corner_progress(params, figma_corner_signed_distance(-point, params), total)
}

fn corner_curve(
    points: &mut Vec<Vec2f>,
    params: FigmaCornerParams,
    smoothing: f32,
    maximum_points: usize,
) -> bool {
    if smoothing > 0.0
        && !append_profile(points, maximum_points, |ratio| {
            let point = figma_cubic_point(params.horizontal, params.c, params.d, ratio);

            vec2f(params.horizontal.p - point.x, point.y)
        })
    {
        return false;
    }

    let center = vec2f(params.horizontal.p - params.radius, params.radius);

    let join = vec2f(
        params.horizontal.a + params.horizontal.b + params.c,
        params.d,
    );

    let delta = join - center;
    let initial = delta.y.atan2(delta.x);

    if !append_profile(points, maximum_points, |ratio| {
        let angle = initial + params.arc_sweep * ratio;
        let point = center + vec2f(angle.cos(), angle.sin()) * params.radius;

        vec2f(params.horizontal.p - point.x, point.y)
    }) {
        return false;
    }

    smoothing <= 0.0
        || append_profile(points, maximum_points, |ratio| {
            let point = figma_cubic_point(params.vertical, params.c, params.d, 1.0 - ratio);

            vec2f(point.y, params.vertical.p - point.x)
        })
}

fn append_profile(
    points: &mut Vec<Vec2f>,
    maximum_points: usize,
    evaluate: impl Fn(f32) -> Vec2f,
) -> bool {
    if points.len() >= maximum_points {
        return false;
    }

    let start = evaluate(0.0);
    let end = evaluate(1.0);
    points.push(start);

    subdivide_profile(
        points,
        maximum_points,
        &evaluate,
        (0.0, 1.0),
        (start, end),
        0,
    )
}

fn subdivide_profile(
    points: &mut Vec<Vec2f>,
    maximum_points: usize,
    evaluate: &impl Fn(f32) -> Vec2f,
    interval: (f32, f32),
    endpoints: (Vec2f, Vec2f),
    depth: usize,
) -> bool {
    if points.len() >= maximum_points {
        return false;
    }

    let (lower, upper) = interval;
    let (start, end) = endpoints;
    let middle = (lower + upper) * 0.5;
    let midpoint = evaluate(middle);

    let error = [
        evaluate((lower + middle) * 0.5),
        midpoint,
        evaluate((middle + upper) * 0.5),
    ]
    .into_iter()
    .try_fold(0.0_f32, |error, point| {
        let distance = segment_distance(point, start, end);

        distance.is_finite().then_some(error.max(distance))
    });

    let Some(error) = error else {
        return false;
    };

    if error <= 0.0625 {
        points.push(end);

        return true;
    }

    if depth >= 24 {
        return false;
    }

    subdivide_profile(
        points,
        maximum_points,
        evaluate,
        (lower, middle),
        (start, midpoint),
        depth + 1,
    ) && subdivide_profile(
        points,
        maximum_points,
        evaluate,
        (middle, upper),
        (midpoint, end),
        depth + 1,
    )
}

impl PreparedUnion {
    pub(super) fn append_tile_indices(&mut self, cells: &mut Vec<MergeCell>, maximum_cells: usize) {
        for (payloads, mut index) in self.pending_tiles.drain(..) {
            let grid_start = cells.len();

            if index.len() > maximum_cells - grid_start {
                continue;
            }

            cells.append(&mut index);

            for payload in payloads.step_by(SOURCE_PAYLOAD_CELLS) {
                let words = cells[payload + 2].words;
                cells[payload + 2].words = vec4u(words.x, words.y, grid_start as u32, words.w);
            }
        }

        self.pending_tile_cells = 0;
    }

    pub(super) fn pack(
        &mut self,
        component: &MergeComponent,
        records: &[MergeRecord],
        upload: &mut MergeComponentUpload<'_>,
    ) -> Option<()> {
        if let [record] = records {
            let quad = source_quad(record);
            let has_widths = !Edges::is_zero(quad.border_widths);
            let solid = quad.border_style == ShaderBorderStyle::Solid;
            let corners = prepare_quad_corners(quad, solid && !has_widths);
            let fill_power = if solid && has_widths {
                prepare_quad_corners(quad, true).superellipse_power
            } else {
                corners.superellipse_power
            };

            let payload_start = upload.append(pack_corners(corners, fill_power))?;

            return upload.write_source(record.source.quad.bounds, Some(payload_start));
        }

        let source_cells = records.len().checked_mul(SOURCE_PAYLOAD_CELLS)?;
        let available = upload.remaining_cells().checked_sub(source_cells)?;

        if !self.prepare(records, component.records.start, available) {
            return None;
        }

        let segment_start = upload.append(self.segments.iter().flat_map(|segment| {
            [
                pack_segment(segment.start, segment.end),
                pack_segment(segment.inner_start, segment.inner_end),
                MergeCell {
                    words: vec4u(
                        segment.source as u32,
                        segment.side as u32,
                        segment.prefix.to_bits(),
                        segment.dash_length.to_bits(),
                    ),
                },
                pack_segment(segment.band_start, segment.band_end),
            ]
        }))?;

        let patch_start = upload.append(self.patches.iter().flat_map(|&idx| {
            let vertex = self.spans[idx].end;
            let corner = self.corners[self.next[idx]];
            let reaches = vec2f(corner.horizontal, corner.vertical) * corner.scale;

            [
                pack_segment(vertex, corner.incoming),
                pack_segment(corner.outgoing, reaches),
                MergeCell {
                    words: vec4u(
                        (corner.radius * corner.scale).to_bits(),
                        corner.smoothing.to_bits(),
                        (corner.source + component.records.start) as u32,
                        0,
                    ),
                },
            ]
        }))?;

        let payload_start = upload.position();

        for ((record, raster_bounds), dash) in
            records.iter().zip(&self.raster_bounds).zip(&self.dashes)
        {
            let maximum = record.candidate_bounds.maximum;
            let origin = record.source.quad.bounds.origin;
            let position = vec2f(origin.x.0, origin.y.0);

            let perimeter = [0, 1, 2, 3].map(|side| dash.at(side, position).perimeter);

            let payload: [MergeCell; SOURCE_PAYLOAD_CELLS] = [
                MergeCell {
                    words: vec4u(
                        maximum.x.0.to_bits(),
                        maximum.y.0.to_bits(),
                        segment_start,
                        self.segments.len() as u32,
                    ),
                },
                pack_floats(Vec4f::from_array(perimeter)),
                MergeCell {
                    words: vec4u(patch_start, self.patches.len() as u32, 0, 0),
                },
            ];

            let payload_start = upload.append(payload)?;
            upload.write_source(*raster_bounds, Some(payload_start))?;
        }

        // Stage optional indices until every component has received its regular payload.
        let index_budget = upload
            .remaining_cells()
            .min(tiles::MAX_SCENE_INDEX_CELLS.saturating_sub(self.pending_tile_cells));

        if let Some(index) = tiles::prepare(self, records, index_budget) {
            self.pending_tile_cells += index.len();
            self.pending_tiles
                .push((payload_start..upload.position(), index));
        }

        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::{CELL_BYTES, HEADER_CELLS, MergeTable, testing::MERGE_TEST_LOCK};
    use crate::shaders::common::{GLOBALS, GlobalUniforms, ShaderBool};
    use crate::shaders::merge::{
        MERGE_CELLS, MergeVarying, evaluate_merge, merge_quad, merge_source, merge_word,
    };
    use crate::shaders::quad::rounded_dash_position;
    use gpui::{
        Bounds as LayoutBounds, Corners as LayoutCorners, Edges as LayoutEdges, Quad,
        ScaledMergeBox, ScaledPixels, point, rgb, size,
    };
    use gpui::{ContentMask, MergePhase, Scene, rgba};
    use std::collections::HashSet;
    use wgsl_rs::std::{RuntimeArray, vec4f};

    fn record(x: f32, y: f32, width: f32, height: f32, ordinal: u64) -> MergeRecord {
        let bounds = LayoutBounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        );

        MergeRecord {
            source: ScaledMergeBox {
                quad: Quad {
                    bounds,
                    background: rgb(0x843a36).into(),
                    border_widths: LayoutEdges::all(ScaledPixels(2.0)),
                    ..Default::default()
                },
                raster_bounds: bounds,
            },
            candidate_bounds: bounds.into(),
            parameters: Default::default(),
            ordinal,
            border_order: ordinal as u32,
        }
    }

    fn rounded(mut record: MergeRecord, radius: f32, smoothing: f32, width: f32) -> MergeRecord {
        let quad = &mut record.source.quad;

        quad.corner_radii =
            LayoutCorners::all(ScaledPixels(radius)).clamp_radii_for_quad_size(quad.bounds.size);

        quad.corner_smoothing = smoothing;
        quad.border_widths = LayoutEdges::all(ScaledPixels(width));

        record
    }

    fn corner_at(prepared: &PreparedUnion, vertex: Vec2f) -> Corner {
        let idx = prepared
            .spans
            .iter()
            .position(|span| span.start == vertex)
            .unwrap();

        prepared.corners[idx]
    }

    fn outline_measurements(prepared: &PreparedUnion) -> (f32, f32) {
        let perimeter = prepared
            .segments
            .iter()
            .map(|segment| length(segment.end - segment.start))
            .sum();

        let area = prepared
            .segments
            .iter()
            .map(|segment| cross(segment.start, segment.end) * 0.5)
            .sum();

        (perimeter, area)
    }

    fn winding(prepared: &PreparedUnion, point: Vec2f) -> i32 {
        let mut winding = 0;

        for segment in &prepared.segments {
            if segment.start.y <= point.y
                && segment.end.y > point.y
                && cross(segment.end - segment.start, point - segment.start) > 0.0
            {
                winding += 1;
            }

            if segment.start.y > point.y
                && segment.end.y <= point.y
                && cross(segment.end - segment.start, point - segment.start) < 0.0
            {
                winding -= 1;
            }
        }

        winding
    }

    #[test]
    fn rectangle_outlines_keep_only_exposed_spans_and_preserve_winding() {
        let square = [0.0, 0.0, 20.0, 20.0];
        let identical = [square; 2];
        let contained = [square, [5.0, 5.0, 10.0, 10.0]];
        let overlap = [[0.0, 10.0, 30.0, 10.0], [10.0, 0.0, 10.0, 30.0]];
        let edge_contact = [square, [20.0, 5.0, 10.0, 10.0]];

        let hole = [
            [0.0, 0.0, 30.0, 10.0],
            [0.0, 20.0, 30.0, 10.0],
            [0.0, 10.0, 10.0, 10.0],
            [20.0, 10.0, 10.0, 10.0],
        ];

        let point_contact = [
            [0.0, 0.0, 10.0, 10.0],
            [10.0, 10.0, 10.0, 10.0],
            [0.0, -10.0, 10.0, 10.0],
            [10.0, -10.0, 10.0, 10.0],
            [20.0, -10.0, 10.0, 10.0],
            [20.0, 0.0, 10.0, 10.0],
            [20.0, 10.0, 10.0, 10.0],
        ];

        let hole_samples = [(15.0, 15.0, 0), (5.0, 15.0, 1)];
        let contact_samples = [(15.0, 5.0, 0), (5.0, 5.0, 1), (15.0, 15.0, 1)];
        let no_samples = &[] as &[_];

        let cases = [
            ("identical", identical.as_slice(), (80.0, 400.0), no_samples),
            ("containment", &contained, (80.0, 400.0), no_samples),
            ("overlap", &overlap, (120.0, 500.0), no_samples),
            ("edge contact", &edge_contact, (100.0, 500.0), no_samples),
            ("hole", &hole, (160.0, 800.0), &hole_samples),
            (
                "point contact",
                &point_contact,
                (160.0, 700.0),
                &contact_samples,
            ),
        ];

        let mut prepared = PreparedUnion::default();

        for (name, rectangles, measurements, samples) in cases {
            let records: Vec<_> = rectangles
                .iter()
                .enumerate()
                .map(|(idx, &[x, y, width, height])| record(x, y, width, height, idx as u64))
                .collect();

            assert!(prepared.prepare(&records, 7, 100_000), "{name}");
            assert_eq!(outline_measurements(&prepared), measurements, "{name}");

            let mut unique = HashSet::new();

            for segment in &prepared.segments {
                let endpoints =
                    [segment.start, segment.end].map(|point| point.to_array().map(f32::to_bits));

                assert!(unique.insert(endpoints), "{name}: {segment:?}");
            }

            for &(x, y, expected) in samples {
                let actual = winding(&prepared, vec2f(x, y));
                assert_eq!(actual, expected, "{name}: ({x}, {y})");
            }

            if name == "identical" {
                assert!(prepared.segments.iter().all(|segment| segment.source == 8));
            }

            if name == "point contact" {
                let contact = vec2f(10.0, 10.0);

                let right_turns = prepared
                    .spans
                    .iter()
                    .zip(&prepared.next)
                    .filter(|&(span, &idx)| {
                        span.end == contact && prepared.spans[idx].side == (span.side + 1) % 4
                    })
                    .count();

                assert_eq!(right_turns, 2, "{name}");
            }
        }
    }

    #[test]
    fn contour_has_unit_winding_in_the_parent_child_overlap() {
        let mut prepared = PreparedUnion::default();

        for offset in [18.0, 18.5, 19.0, 19.5, 20.0] {
            let records = [
                rounded(record(52.0, 84.0, 310.0, 250.0, 0), 64.0, 0.6, 2.0),
                rounded(record(290.0, 110.0, 104.0, 72.0, 1), 24.0, 0.6, 4.0),
                rounded(
                    record(332.0, 84.0 + offset, 310.0, 250.0, 2),
                    64.0,
                    0.6,
                    16.0,
                ),
            ];

            assert!(prepared.prepare(&records, 0, 100_000), "offset {offset}");
            assert_eq!(
                winding(&prepared, vec2f(355.0, 140.0)),
                1,
                "offset {offset}"
            );
        }
    }

    #[test]
    fn interior_reaches_yield_to_surviving_exterior_corners() {
        let records = [
            record(0.0, 0.0, 40.0, 80.0, 0),
            record(0.0, 25.0, 80.0, 40.0, 1),
        ]
        .map(|record| rounded(record, 10.0, 1.0, 2.0));

        let mut prepared = PreparedUnion::default();
        assert!(prepared.prepare(&records, 0, 100_000));

        let exterior = corner_at(&prepared, vec2f(40.0, 0.0));
        assert!(!exterior.interior);
        assert_eq!(exterior.vertical * exterior.scale, 20.0);

        let interior = corner_at(&prepared, vec2f(40.0, 25.0));
        assert!(interior.interior);
        assert!(interior.horizontal * interior.scale <= 5.0);

        for &idx in &prepared.patches {
            let corner = prepared.corners[prepared.next[idx]];
            let reaches = vec2f(corner.horizontal, corner.vertical) * corner.scale;
            assert!(reaches.x.is_finite() && reaches.y.is_finite());
            assert!(reaches.x > 0.0 && reaches.y > 0.0);
        }
    }

    #[test]
    fn reference_patch_rotates_and_reflects_with_the_outline() {
        let transforms = [
            [1.0, 0.0, 0.0, 1.0],
            [0.0, -1.0, 1.0, 0.0],
            [-1.0, 0.0, 0.0, -1.0],
            [0.0, 1.0, -1.0, 0.0],
            [-1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 1.0, 0.0],
            [1.0, 0.0, 0.0, -1.0],
            [0.0, -1.0, -1.0, 0.0],
        ];

        let mut baseline: Option<(f32, f32)> = None;

        for transform in transforms {
            let map = |point: Vec2f| {
                vec2f(
                    transform[0] * point.x + transform[1] * point.y + 100.0,
                    transform[2] * point.x + transform[3] * point.y + 100.0,
                )
            };

            let original = [
                record(0.0, 0.0, 40.0, 30.0, 0),
                record(0.0, 30.0, 80.0, 30.0, 1),
            ];

            let records = original.map(|original| {
                // These transforms preserve axis alignment, so opposite corners bound the box.
                let [first, _, opposite, _] = vertices(&original).map(map);
                let minimum = min(first, opposite);
                let dimensions = max(first, opposite) - minimum;

                let transformed = record(
                    minimum.x,
                    minimum.y,
                    dimensions.x,
                    dimensions.y,
                    original.ordinal,
                );

                rounded(transformed, 10.0, 0.5, 2.0)
            });

            let mut prepared = PreparedUnion::default();
            assert!(prepared.prepare(&records, 0, 100_000));
            assert_eq!(prepared.patches.len(), 1);
            let idx = prepared.patches[0];
            let corner = prepared.corners[prepared.next[idx]];
            assert_eq!(prepared.spans[idx].end, map(vec2f(40.0, 30.0)));
            assert_eq!(corner.source, 0);
            assert!(corner.horizontal.max(corner.vertical) * corner.scale <= 15.0);
            let measurements = outline_measurements(&prepared);

            if let Some((perimeter, area)) = baseline {
                assert!((measurements.0 - perimeter).abs() < 0.01);
                assert!((measurements.1 - area).abs() < 0.1);
            } else {
                baseline = Some(measurements);
            }
        }
    }

    #[test]
    fn displaced_corner_ties_use_the_later_source() {
        let records = [
            rounded(record(0.0, 10.0, 30.0, 10.0, 0), 2.0, 0.0, 2.0),
            rounded(record(10.0, 0.0, 10.0, 30.0, 1), 3.0, 0.75, 2.0),
        ];

        let mut prepared = PreparedUnion::default();
        assert!(prepared.prepare(&records, 0, 100_000));

        let corner = corner_at(&prepared, vec2f(20.0, 10.0));
        assert!(corner.interior);
        assert_eq!(corner.source, 1);
        assert_eq!(corner.radius, 3.0);
        assert_eq!(corner.smoothing, 0.75);
    }

    #[test]
    fn retained_dash_coordinates_match_the_original_rounded_perimeter() {
        let mut original = rounded(record(0.0, 0.0, 100.0, 80.0, 0), 12.0, 0.0, 2.0);
        original.source.quad.border_style = BorderStyle::Dashed;
        original.source.quad.border_dashed_length = 6.0;
        original.source.quad.border_dashed_gap = 3.0;

        original.source.quad.border_widths = LayoutEdges {
            top: ScaledPixels(2.0),
            right: ScaledPixels(3.0),
            bottom: ScaledPixels(4.0),
            left: ScaledPixels(5.0),
        };

        let positions = [
            vec2f(50.0, 0.0),
            vec2f(100.0, 40.0),
            vec2f(50.0, 80.0),
            vec2f(0.0, 40.0),
        ];
        let quad = source_quad(&original);

        let dash = SourceDash::new(&original);

        for (side, position) in positions.into_iter().enumerate() {
            let expected = rounded_dash_position(quad, quad_geometry(quad, position));
            let actual = dash.at(side, position);
            assert!((actual.position - expected.position).abs() < 0.00001);
            assert!((actual.perimeter - expected.perimeter).abs() < 0.00001);
            assert!((actual.velocity - expected.velocity).abs() < 0.00001);
        }

        for smoothing in [0.0, 0.6] {
            original.source.quad.corner_smoothing = smoothing;
            let dash = SourceDash::new(&original);
            let before_gap = dash.at(0, vec2f(25.0, 0.0));
            let after_gap = dash.at(0, vec2f(75.0, 0.0));
            assert!(
                (after_gap.position - before_gap.position - 50.0 * before_gap.velocity).abs()
                    < 0.00001
            );
            assert_eq!(before_gap.perimeter, after_gap.perimeter);
        }
    }

    #[test]
    fn corner_subdivision_bounds_error_and_rejects_unusable_profiles() {
        let mut points = Vec::new();

        for radius in [0.2, 20.0, 2000.0] {
            for smoothing in [0.0, 0.6] {
                points.clear();
                let reach = radius * (1.0 + smoothing);

                let params =
                    figma_corner_params(radius, reach, reach, figma_smoothing_factors(smoothing));

                assert!(corner_curve(&mut points, params, smoothing, 100_000));

                for pair in points.windows(2) {
                    let middle = (pair[0] + pair[1]) * 0.5;
                    let distance = figma_corner_signed_distance(-middle, params).distance;
                    assert!(distance.abs() <= 0.08, "{radius}, {smoothing}: {distance}");
                }
            }
        }

        points.clear();

        let params = figma_corner_params(2000.0, 3200.0, 3200.0, figma_smoothing_factors(0.6));

        assert!(!corner_curve(&mut points, params, 0.6, 4));
        assert!(points.len() <= 4);

        points.clear();

        assert!(!append_profile(&mut points, 100, |ratio| {
            vec2f(ratio, if ratio == 0.25 { f32::NAN } else { 0.0 })
        }));
    }

    #[test]
    fn short_ledges_preserve_straight_border_width_at_sharp_joins() {
        for scale in [1.0, 1.3, 2.0] {
            for smoothing in [0.0, 0.6, 1.0] {
                for width in [127.0, 150.0, 159.0] {
                    let records = [
                        record(0.0, 0.0, width * scale, 50.0 * scale, 0),
                        record(0.0, 50.0 * scale, 160.0 * scale, 65.0 * scale, 1),
                    ]
                    .map(|record| rounded(record, 32.0 * scale, smoothing, 2.0 * scale));

                    let mut prepared = PreparedUnion::default();
                    assert!(prepared.prepare(&records, 0, 100_000));
                    let vertex = vec2f(width * scale, 50.0 * scale);
                    assert!(
                        prepared
                            .patches
                            .iter()
                            .all(|&idx| prepared.spans[idx].end != vertex)
                    );

                    let border = prepared
                        .segments
                        .iter()
                        .find(|segment| {
                            segment.source == 0 && segment.side == 1 && segment.end == vertex
                        })
                        .unwrap();

                    assert!(
                        (border.end.x - border.inner_end.x - 2.0 * scale).abs() < 0.001,
                        "width {width}, smoothing {smoothing}, scale {scale}: {border:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn indexed_union_matches_the_full_scan() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();

        GLOBALS.set(GlobalUniforms {
            viewport_size: vec2f(180.0, 160.0),
            premultiplied_alpha: ShaderBool::Enabled,
            padding: 0,
        });

        for style in [BorderStyle::Solid, BorderStyle::Dashed] {
            let mut scene = Scene::default();

            // The four outer boxes enclose a hole. The fifth adds overlapping paint
            // and an inward corner where the border widths disagree.
            let boxes = [
                (-10.25, -15.0, 140.0, 35.5),
                (-10.25, 20.5, 26.0, 70.0),
                (97.75, 20.5, 32.0, 70.0),
                (-10.25, 90.5, 140.0, 37.0),
                (6.25, 7.0, 42.0, 34.0),
            ];

            for (idx, (x, y, width, height)) in boxes.into_iter().enumerate() {
                let record = record(x, y, width, height, idx as u64);
                let mut quad = rounded(record, 12.0, 0.6, 4.0 + idx as f32).source.quad;
                quad.border_style = style;
                quad.border_dashed_length = 2.0;
                quad.border_dashed_gap = 1.0;
                quad.background = rgba(0x6ac3f880).into();
                quad.border_color = rgba(0xff8844c0).into();

                quad.content_mask = ContentMask {
                    bounds: LayoutBounds::from_corners(
                        point(ScaledPixels(-32.0), ScaledPixels(-28.0)),
                        point(ScaledPixels(135.0), ScaledPixels(140.0)),
                    ),
                    ..Default::default()
                };

                let member = scene.register_union_box(quad, quad.bounds.into()).unwrap();
                scene.paint_merge_phase(member, MergePhase::Fill);
                scene.paint_merge_phase(member, MergePhase::Border);
            }

            scene.finish();
            assert_eq!(scene.merge_components.len(), 1);
            let mut table = MergeTable::default();
            table.prepare(&scene, 1024 * 1024);
            MERGE_CELLS.set(RuntimeArray {
                data: table.cells.clone(),
            });

            let index_start = merge_word(merge_source(0).payload_start, 10u32) as usize;
            assert!(index_start > 0);

            let mut samples = Vec::new();

            for (idx, record) in scene.merge_records.iter().enumerate() {
                let bounds = record.source.raster_bounds;
                let maximum = bounds.bottom_right();
                let columns = bounds.origin.x.0.floor() as i32..maximum.x.0.ceil() as i32;
                let rows = bounds.origin.y.0.floor() as i32..maximum.y.0.ceil() as i32;

                for y in rows.step_by(5) {
                    samples.extend(columns.clone().step_by(5).map(|x| MergeVarying {
                        position: vec4f(x as f32 + 0.5, y as f32 + 0.5, 0.0, 1.0),
                        source_idx: idx as u32,
                    }));
                }
            }

            let evaluate = |input| [false, true].map(|border| evaluate_merge(input, border));
            let indexed: Vec<_> = samples.iter().copied().map(evaluate).collect();

            let unindexed_cells = index_start + table.union.patches.len();
            table.union.profiles.clear();
            table.prepare(&scene, unindexed_cells * CELL_BYTES);
            assert!((0..scene.merge_records.len()).all(|idx| !table.falls_back(idx)));
            MERGE_CELLS.set(RuntimeArray {
                data: table.cells.clone(),
            });
            assert_eq!(merge_word(merge_source(0).payload_start, 10u32), 0);

            for (input, expected) in samples.into_iter().zip(indexed) {
                let actual = evaluate(input);

                assert_eq!(
                    actual, expected,
                    "{style:?}, position {:?}, source {}",
                    input.position, input.source_idx,
                );

                let idx = input.source_idx as usize;
                let position = point(
                    ScaledPixels(input.position.x),
                    ScaledPixels(input.position.y),
                );
                let old_raster = scene.merge_records[idx].source.raster_bounds;
                let tight_raster = table.union.raster_bounds[idx];

                if old_raster.contains(&position) && !tight_raster.contains(&position) {
                    assert_eq!(actual.map(|color| color.w), [0.0, 0.0]);
                }
            }
        }
    }

    #[test]
    fn union_geometry_retries_after_exceeding_the_upload_budget() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();
        let mut scene = Scene::default();

        for (idx, x) in [0.0, 20.0, 200.0, 220.0].into_iter().enumerate() {
            let (radius, smoothing) = [(5.0, 0.6), (5.0, 0.0), (0.0, 0.0), (0.0, 0.0)][idx];
            let record = record(x, 10.0, 20.0, 20.0, idx as u64);
            let mut quad = rounded(record, radius, smoothing, 2.0).source.quad;
            quad.border_style = BorderStyle::Dashed;
            quad.border_widths.right = ScaledPixels(if idx == 0 { 3.0 } else { 2.0 });

            quad.content_mask = ContentMask {
                bounds: LayoutBounds::new(
                    point(ScaledPixels(-100.0), ScaledPixels(-100.0)),
                    size(ScaledPixels(2000.0), ScaledPixels(2000.0)),
                ),
                ..Default::default()
            };

            let member = scene.register_union_box(quad, quad.bounds.into()).unwrap();

            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
        }

        scene.finish();
        assert_eq!(scene.merge_components.len(), 2);
        let mut table = MergeTable::default();

        let header_cells = scene.merge_records.len() * HEADER_CELLS;
        let header_bytes = header_cells * CELL_BYTES;
        let minimum_budget = header_bytes + (2 * SOURCE_PAYLOAD_CELLS + 1) * CELL_BYTES;
        let square_union_budget = header_bytes + 512;

        table.prepare(&scene, minimum_budget);
        assert!((0..4).all(|idx| table.falls_back(idx)));
        assert!(table.union.segments.is_empty());

        table.prepare(&scene, square_union_budget);
        assert!(table.falls_back(0) && table.falls_back(1));
        assert!(!table.falls_back(2) && !table.falls_back(3));
        assert_eq!(outline_measurements(&table.union), (120.0, 800.0));
        assert!(table.byte_len() <= square_union_budget);
        let segment_count = table.union.segments.len() as u32;

        MERGE_CELLS.set(RuntimeArray { data: table.cells });
        let later = merge_source(2);

        assert_eq!(merge_quad(2).border_style, ShaderBorderStyle::Dashed);
        assert_eq!(merge_word(later.payload_start, 2), header_cells as u32);
        assert_eq!(merge_word(later.payload_start, 3), segment_count);
    }
}
