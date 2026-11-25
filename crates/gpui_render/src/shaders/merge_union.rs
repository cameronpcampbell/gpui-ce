//! Union silhouettes, source paints, and exterior border ownership.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::corner_smoothing::*;
    use super::super::merge_common::*;
    use super::super::quad::*;
    use wgsl_rs::std::*;

    pub const MERGE_BEHAVIOR_UNION: u32 = 1u32;
    pub const UNION_TILE_SIZE: f32 = 32.0;
    pub const NO_UNION_PATCH: u32 = 0xffffffffu32;

    pub fn union_tile(grid_start: u32, position: Vec2f) -> u32 {
        if grid_start == 0u32 {
            return 0u32;
        }

        let origin = merge_vector(grid_start, 0u32).xy();
        let relative = max((position - origin) / UNION_TILE_SIZE, vec2f(0.0, 0.0));
        let columns = merge_word(grid_start, 2u32);
        let rows = merge_word(grid_start, 3u32);
        let column = min(relative.x as u32, columns - 1u32);
        let row = min(relative.y as u32, rows - 1u32);

        return grid_start + 1u32 + (row * columns + column) * 2u32;
    }

    pub fn union_tile_range(grid_start: u32, tile: u32, word: u32, total: u32) -> Vec2u {
        if tile == 0u32 {
            return vec2u(0u32, total);
        }

        return vec2u(
            grid_start + merge_word(tile, word),
            merge_word(tile, word + 1u32),
        );
    }

    pub fn union_item(range: Vec2u, idx: u32) -> u32 {
        if range.x == 0u32 {
            return idx;
        }

        return merge_word(range.x, idx);
    }

    pub fn union_rectangle_contains(origin: Vec2f, payload_start: u32, position: Vec2f) -> bool {
        let relative = position - origin;
        let maximum = merge_vector(payload_start, 0u32).xy();

        return relative.x >= 0.0
            && relative.y >= 0.0
            && position.x < maximum.x
            && position.y < maximum.y;
    }

    pub fn union_patch_owner(start: u32, range: Vec2u, position: Vec2f) -> u32 {
        let mut idx = 0u32;

        while idx < range.y {
            let base = start + union_item(range, idx) * 3u32;
            let vertex = merge_vector(base, 0u32);
            let axes = merge_vector(base + 1u32, 0u32);
            let data = merge_vector(base + 2u32, 0u32);
            let delta = position - vertex.xy();
            let local = vec2f(-dot(delta, vertex.zw()), dot(delta, axes.xy()));

            if local.x >= 0.0 && local.y >= 0.0 && local.x <= axes.z && local.y <= axes.w {
                let params =
                    figma_corner_params(data.x, axes.z, axes.w, figma_smoothing_factors(data.y));
                let distance = figma_corner_signed_distance(-local, params).distance;

                // The reflected profile fills the part excluded by an exterior corner.
                if distance >= -PIXEL_ANTIALIAS_RADIUS {
                    return merge_word(base + 2u32, 2u32);
                }
            }

            idx += 1u32;
        }

        return NO_UNION_PATCH;
    }

    pub fn union_band_sample(position: Vec2f, outer: Vec4f, inner: Vec4f) -> f32 {
        let mut sample = InsetDistance {
            distance: 1.0e30,
            inside: false,
        };
        sample = inset_segment_sample(sample, position, outer.xy(), outer.zw());
        sample = inset_segment_sample(sample, position, outer.zw(), inner.zw());
        sample = inset_segment_sample(sample, position, inner.zw(), inner.xy());
        sample = inset_segment_sample(sample, position, inner.xy(), outer.xy());

        return field_safe_inner_border_signed_distance(sample);
    }

    pub fn union_dash(source: MergeGpuRecord, position: f32, side: u32, velocity: f32) -> f32 {
        if source.quad.border_style != BorderStyle::Dashed {
            return 1.0;
        }

        let period = dash_period_per_border_width(source.quad);

        if velocity <= 0.0 || period <= 0.0 {
            return 1.0;
        }

        let dash = DashPosition {
            position,
            perimeter: merge_float(source.payload_start + 1u32, side),
            velocity,
        };

        let dash_length = max(source.quad.border_dashed_length, 0.0) / period;
        let unrounded = Corners::is_zero(source.quad.corner_radii);

        return fitted_dash_coverage(dash, dash_length, unrounded);
    }

    pub fn union_color(
        source: MergeGpuRecord,
        position: Vec2f,
        mask: ContentMask,
        alpha: f32,
        border: bool,
    ) -> Vec4f {
        if is_clipped(clip_distances(position, mask.bounds)) {
            return transparent();
        }

        return blend_color(
            merge_paint(source, position, border),
            alpha * ContentMask::alpha(mask, position),
        );
    }

    pub fn evaluate_union(input: MergeVarying, emitter: MergeGpuRecord, border: bool) -> Vec4f {
        let position = input.position.xy();
        let mask = emitter.quad.content_mask;

        if emitter.component_count == 1u32 {
            let prepared = merge_corners(emitter);

            let coverage = ordinary_quad_coverage_with_fill_power(
                emitter.quad,
                position,
                prepared,
                merge_fill_power(emitter),
            );

            let mut alpha = coverage.x;

            if !border && emitter.quad.corner_smoothing <= 0.0 {
                let mut fill_quad = emitter.quad;
                fill_quad.border_widths = Edges {
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                };
                let geometry = quad_geometry(fill_quad, position);

                if is_unaffected_background(geometry) {
                    alpha = 1.0;
                }
            }

            if border {
                alpha = coverage.y;

                if emitter.quad.border_style == BorderStyle::Dashed {
                    let quad = emitter.quad;
                    let geometry = quad_geometry(quad, position);

                    if quad.corner_smoothing > 0.0 {
                        let sample = smoothed_quad_sample(quad, position, prepared);
                        let widths =
                            quad_border_widths(quad, geometry.center_to_point, sample.corner);
                        let inset = straight_inner_corner(quad, geometry.center_to_point, widths);
                        alpha *= smoothed_dashed_border_alpha(
                            quad,
                            geometry,
                            sample,
                            prepared,
                            smoothed_corner_lengths(quad, prepared),
                            widths,
                            inset,
                        );
                    } else {
                        alpha *= dashed_border_alpha(quad, geometry);
                    }
                }
            }

            return union_color(emitter, position, mask, alpha, border);
        }

        let mut contour = InsetDistance {
            distance: 1.0e30,
            inside: false,
        };
        let mut band_coverage = 0.0;
        let mut boundary_inside = false;
        let mut boundary_distance = 1.0e30;
        let mut boundary_source = input.source_idx;
        let mut boundary_side = 0u32;
        let mut dash_position = 0.0;
        let mut dash_sample_velocity = 0.0;
        let mut band_owner = input.source_idx;
        let mut band_owner_order = 0u32;
        let mut nearest_source = input.source_idx;
        let mut nearest_distance = 1.0e30;
        let mut idx = 0u32;
        let segment_start = merge_word(emitter.payload_start, 2u32);
        let segment_count = merge_word(emitter.payload_start, 3u32);

        let grid_start = merge_word(emitter.payload_start, 10u32);
        let tile = union_tile(grid_start, position);
        let edges = union_tile_range(grid_start, tile, 0u32, segment_count);

        if tile != 0u32 {
            let crossings = union_tile_range(grid_start, tile, 2u32, 0u32);
            let mut crossing_idx = 0u32;

            while crossing_idx < crossings.y {
                let base = segment_start + union_item(crossings, crossing_idx) * 4u32;
                let outer = merge_vector(base, 0u32);

                contour.inside =
                    contour.inside != inset_crosses_ray(position, outer.xy(), outer.zw());

                crossing_idx += 1u32;
            }
        }

        while idx < edges.y {
            let base = segment_start + union_item(edges, idx) * 4u32;
            let outer = merge_vector(base, 0u32);
            let source_idx = merge_word(base + 2u32, 0u32);
            let side = merge_word(base + 2u32, 1u32);
            let distance = segment_distance(position, outer.xy(), outer.zw());
            contour.distance = min(contour.distance, distance);

            if tile == 0u32 {
                contour.inside =
                    contour.inside != inset_crosses_ray(position, outer.xy(), outer.zw());
            }

            if distance < nearest_distance
                || (distance == nearest_distance && source_idx > nearest_source)
            {
                nearest_distance = distance;
                nearest_source = source_idx;
            }

            if border {
                let source_base = source_idx * MERGE_RECORD_CELLS;
                let mut band = 1.0e30;

                if merge_float(source_base, MERGE_BORDER_WIDTHS_WORD + side) > 0.0 {
                    let band_outer = merge_vector(base + 3u32, 0u32);
                    let inner = merge_vector(base + 1u32, 0u32);
                    band = union_band_sample(position, band_outer, inner);
                }

                band_coverage += antialiased_coverage(band);
                let border_order = merge_word(source_base, MERGE_BORDER_ORDER_WORD);

                if band <= 0.0 && border_order > band_owner_order {
                    band_owner = source_idx;
                    band_owner_order = border_order;
                }

                let band_inside = band <= 0.0;

                if band <= 0.5
                    && ((band_inside && !boundary_inside)
                        || (band_inside == boundary_inside
                            && (distance < boundary_distance
                                || (distance == boundary_distance
                                    && source_idx >= boundary_source))))
                {
                    boundary_inside = band_inside;
                    boundary_distance = distance;
                    boundary_source = source_idx;
                    boundary_side = side;
                    let delta = outer.zw() - outer.xy();
                    let ratio = clamp(
                        dot(position - outer.xy(), delta) / max(dot(delta, delta), 0.000001),
                        0.0,
                        1.0,
                    );
                    let dash_length = merge_float(base + 2u32, 3u32);
                    dash_position = merge_float(base + 2u32, 2u32) + ratio * dash_length;
                    dash_sample_velocity = abs(dash_length) / max(length(delta), 0.000001);
                }
            }

            idx += 1u32;
        }

        let distance = field_safe_inner_border_signed_distance(contour);
        // Derivatives execute before the varying ownership and clipping decisions.
        let outer_alpha = antialiased_coverage(distance);
        let mut alpha = outer_alpha;
        let mut material = emitter;
        let mut owner = input.source_idx;
        let mut order = 0u32;

        if border {
            // Adjacent bands share caps. Sum their coverage before painting once so
            // those internal caps cannot fade a seam into the border.
            alpha = min(outer_alpha, min(band_coverage, 1.0));

            if alpha <= 0.0 {
                return transparent();
            }

            material = merge_source(boundary_source);
            let band_paints_later = band_owner_order > material.border_order;
            owner = select(boundary_source, band_owner, band_paints_later);
            order = max(material.border_order, band_owner_order);
        }

        let raw_support =
            union_rectangle_contains(emitter.quad.bounds.origin, emitter.payload_start, position);
        let mut raw_union = raw_support;
        let mut member_idx = 0u32;

        let members = union_tile_range(grid_start, tile, 4u32, emitter.component_count);

        while member_idx < members.y && (border || !raw_union) {
            let candidate_idx = emitter.component_start + union_item(members, member_idx);
            let candidate_base = candidate_idx * MERGE_RECORD_CELLS;
            let origin = merge_vector(candidate_base, MERGE_BOUNDS_WORD).xy();
            let payload_start = merge_word(candidate_base, MERGE_PAYLOAD_START_WORD);

            if union_rectangle_contains(origin, payload_start, position) {
                raw_union = true;

                let border_order = merge_word(candidate_base, MERGE_BORDER_ORDER_WORD);

                if border && border_order > order {
                    owner = candidate_idx;
                    order = border_order;
                }
            }

            member_idx += 1u32;
        }

        let mut patch_owner = NO_UNION_PATCH;

        if !raw_union {
            let patch_start = merge_word(emitter.payload_start, 8u32);
            let patch_count = merge_word(emitter.payload_start, 9u32);
            let patches = union_tile_range(grid_start, tile, 6u32, patch_count);
            patch_owner = union_patch_owner(patch_start, patches, position);

            if border
                && patch_owner != NO_UNION_PATCH
                && merge_word(patch_owner * MERGE_RECORD_CELLS, MERGE_BORDER_ORDER_WORD) > order
            {
                owner = patch_owner;
            }
        }

        if border {
            if owner != input.source_idx {
                return transparent();
            }

            alpha *= union_dash(material, dash_position, boundary_side, dash_sample_velocity);
        } else if !raw_support && patch_owner != input.source_idx {
            let extension = !raw_union
                && patch_owner == NO_UNION_PATCH
                && distance >= -0.5
                && nearest_source == input.source_idx;

            if !extension {
                return transparent();
            }
        }

        return union_color(material, position, mask, alpha, border);
    }
}

pub use source::*;
