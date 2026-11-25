//! Liquid fields, contours, and weighted materials.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::corner_smoothing::*;
    use super::super::merge_common::*;
    use super::super::quad::*;
    use wgsl_rs::std::*;

    pub fn liquid_paint(source_idx: u32, position: Vec2f, border: bool) -> Vec4f {
        return premultiply(merge_paint(source_idx, position, border), 1.0);
    }

    pub fn liquid_output(material: Vec4f, coverage: f32, fade: f32) -> Vec4f {
        if material.w <= 0.0 {
            return transparent();
        }

        let straight = vec4f(
            material.x / material.w,
            material.y / material.w,
            material.z / material.w,
            material.w,
        );

        return blend_color(straight, coverage * fade);
    }

    pub const MERGE_BEHAVIOR_LIQUID: u32 = 2u32;
    pub const LIQUID_TILE_SIZE: f32 = 32.0;
    pub const LIQUID_GRID_WORD: u32 = 71u32;
    pub const MERGE_PARALLEL_INSET: u32 = 0xffffffffu32;
    pub const MERGE_CIRCULAR_INSET: u32 = 0xfffffffeu32;
    pub const MIN_FIELD_BAND: f32 = 0.00001;

    #[derive(Clone, Copy, Wgsl)]
    pub struct LiquidFields {
        pub fields: Vec2f,
        pub owner: u32,
        pub active_count: u32,
        pub minimum_distance: f32,
        pub radius: f32,
        pub shell_idx: u32,
        pub shell_distance: f32,
    }

    #[derive(Clone, Copy, Wgsl)]
    pub struct LiquidGeometry {
        pub base: u32,
        pub payload: u32,
        pub bounds: Bounds,
        pub reach: f32,
    }

    #[derive(Clone, Copy, Wgsl)]
    pub struct LiquidContourSample {
        pub distance: f32,
        pub normal: Vec2f,
    }

    #[derive(Clone, Copy, Wgsl)]
    pub struct LiquidContours {
        pub outer: LiquidContourSample,
        pub inner: LiquidContourSample,
    }

    pub fn liquid_geometry(member_idx: u32) -> LiquidGeometry {
        let base = member_idx * MERGE_RECORD_CELLS;
        let payload = merge_word(base, MERGE_PAYLOAD_START_WORD);

        return LiquidGeometry {
            base,
            payload,
            bounds: merge_bounds(base, MERGE_BOUNDS_WORD),
            reach: merge_float(payload, 14u32),
        };
    }

    pub fn liquid_contour(
        start: u32,
        count: u32,
        position: Vec2f,
        with_normals: bool,
    ) -> LiquidContourSample {
        let mut inside = false;
        let mut nearest_squared = 1.0e30;
        let mut nearest_delta = vec2f(0.0, 0.0);
        let mut nearest_tangent = vec2f(0.0, 0.0);
        let mut idx = 0u32;

        while idx < count {
            let segment = merge_vector(start + idx, 0u32);
            let delta = segment_delta(position, segment.xy(), segment.zw());
            let squared = dot(delta, delta);

            if squared < nearest_squared
                || (with_normals
                    && squared == 0.0
                    && nearest_squared == 0.0
                    && dot(nearest_tangent, nearest_tangent) == 0.0)
            {
                nearest_squared = squared;

                if with_normals {
                    nearest_delta = delta;
                    nearest_tangent = segment.zw() - segment.xy();
                }
            }

            inside = inside != inset_crosses_ray(position, segment.xy(), segment.zw());
            idx += 1u32;
        }

        let distance = sqrt(nearest_squared);
        let sign = select(1.0, -1.0, inside);
        let mut normal = vec2f(0.0, 0.0);

        if with_normals {
            if distance > 0.0 {
                normal = nearest_delta * (sign / distance);
            } else {
                let perpendicular = vec2f(nearest_tangent.y, -nearest_tangent.x);

                if dot(perpendicular, perpendicular) > 0.0 {
                    normal = normalize(perpendicular);
                }
            }
        }

        return LiquidContourSample {
            distance: distance * sign,
            normal,
        };
    }

    pub fn liquid_box_normal(relative: Vec2f, delta: Vec2f, outside: Vec2f) -> Vec2f {
        let axes = vec2f(
            select(-1.0, 1.0, relative.x >= 0.0),
            select(-1.0, 1.0, relative.y >= 0.0),
        );

        if dot(outside, outside) > 0.0 {
            return axes * normalize(outside);
        }

        return select(vec2f(0.0, axes.y), vec2f(axes.x, 0.0), delta.x >= delta.y);
    }

    pub fn liquid_direct_inset(quad: Quad, corners: PreparedCorners) -> u32 {
        let widths = quad.border_widths;
        let radii = quad.corner_radii;
        let width = widths.top;
        let maximum_radius = min(quad.bounds.size.x, quad.bounds.size.y) / 2.0;
        let circular = has_inner_contour(quad)
            && width > 0.0
            && width == widths.right
            && width == widths.bottom
            && width == widths.left
            && radii.top_left >= width
            && radii.top_right >= width
            && radii.bottom_right >= width
            && radii.bottom_left >= width
            && radii.top_left <= maximum_radius
            && radii.top_right <= maximum_radius
            && radii.bottom_right <= maximum_radius
            && radii.bottom_left <= maximum_radius;

        if !circular {
            return 0u32;
        }

        if quad.corner_smoothing <= 0.0 {
            return MERGE_CIRCULAR_INSET;
        }

        if corners.superellipse_power == 0.0
            && width <= radii.top_left * 0.5
            && radii.top_left == radii.top_right
            && radii.top_left == radii.bottom_right
            && radii.top_left == radii.bottom_left
        {
            return MERGE_PARALLEL_INSET;
        }

        return 0u32;
    }

    pub fn liquid_circular_inset(
        bounds: Bounds,
        radii: Corners,
        width: f32,
        position: Vec2f,
        with_normals: bool,
    ) -> LiquidContourSample {
        let inset_bounds = Bounds {
            origin: bounds.origin + vec2f(width, width),
            size: bounds.size - vec2f(2.0 * width, 2.0 * width),
        };

        let inset_radii = Corners {
            top_left: radii.top_left - width,
            top_right: radii.top_right - width,
            bottom_right: radii.bottom_right - width,
            bottom_left: radii.bottom_left - width,
        };

        let relative = position - Bounds::center(inset_bounds);
        let radius = pick_corner_radius(relative, inset_radii);
        let delta = abs(relative) - Bounds::half_size(inset_bounds) + radius;
        let outside = max(delta, vec2f(0.0, 0.0));

        let mut normal = vec2f(0.0, 0.0);

        if with_normals {
            normal = liquid_box_normal(relative, delta, outside);
        }

        return LiquidContourSample {
            distance: length(outside) + min(max(delta.x, delta.y), 0.0) - radius,
            normal,
        };
    }

    pub fn liquid_radii(base: u32) -> Corners {
        let radii = merge_vector(base, 52u32);

        return Corners {
            top_left: radii.x,
            top_right: radii.y,
            bottom_right: radii.z,
            bottom_left: radii.w,
        };
    }

    pub fn liquid_outer_sample(
        source: LiquidGeometry,
        position: Vec2f,
        with_normals: bool,
    ) -> LiquidContourSample {
        let outer_count = merge_word(source.payload, 19u32);

        if outer_count > 0u32 {
            return liquid_contour(
                merge_word(source.payload, 18u32),
                outer_count,
                position,
                with_normals,
            );
        }

        let corners = merge_corners_at(source.payload);
        let radii = liquid_radii(source.base);

        if corners.superellipse_power > 0.0 || corners.smoothing_factors.x <= 0.0 {
            let relative = position - Bounds::center(source.bounds);
            let radius = pick_corner_radius(relative, radii);
            let delta = abs(relative) - Bounds::half_size(source.bounds) + radius;
            let mut distance = 0.0;

            if corners.superellipse_power > 0.0 {
                // A contour smaller than the preparation grid can have no segments.
                distance = normalized_superellipse_signed_distance(
                    position,
                    source.bounds,
                    radii,
                    merge_float(source.base, 60u32),
                    corners.horizontal_reaches,
                    corners.superellipse_power,
                );
            } else {
                distance = rounded_rectangle_signed_distance_from_corner(delta, radius);
            }

            let mut normal = vec2f(0.0, 0.0);

            if with_normals {
                normal = liquid_box_normal(relative, delta, max(delta, vec2f(0.0, 0.0)));
            }

            return LiquidContourSample { distance, normal };
        }

        let sample = figma_smooth_rectangle_sample(
            position,
            source.bounds,
            radii,
            corners.horizontal_reaches,
            corners.vertical_reaches,
            corners.smoothing_factors,
        )
        .signed_distance;

        return LiquidContourSample {
            distance: sample.distance,
            normal: sample.normal,
        };
    }

    pub fn liquid_contours(
        source: LiquidGeometry,
        position: Vec2f,
        include_inner: bool,
        with_normals: bool,
    ) -> LiquidContours {
        let reach = source.reach;

        let inactive = LiquidContourSample {
            distance: reach,
            normal: vec2f(0.0, 0.0),
        };

        let relative = max(
            source.bounds.origin - position,
            position - source.bounds.origin - source.bounds.size,
        );

        if max(relative.x, relative.y) >= reach {
            return LiquidContours {
                outer: inactive,
                inner: inactive,
            };
        }

        let outer = liquid_outer_sample(source, position, with_normals);

        if !include_inner {
            return LiquidContours {
                outer,
                inner: inactive,
            };
        }

        let widths = merge_vector(source.base, MERGE_BORDER_WIDTHS_WORD);

        if widths.x == 0.0 && widths.y == 0.0 && widths.z == 0.0 && widths.w == 0.0 {
            return LiquidContours {
                outer,
                inner: outer,
            };
        }

        let inner_count = merge_word(source.payload, 17u32);

        if inner_count == MERGE_PARALLEL_INSET {
            return LiquidContours {
                outer,
                inner: LiquidContourSample {
                    distance: outer.distance + widths.x,
                    normal: outer.normal,
                },
            };
        }

        let mut inner = inactive;

        if inner_count > 0u32 && outer.distance < reach {
            if inner_count == MERGE_CIRCULAR_INSET {
                inner = liquid_circular_inset(
                    source.bounds,
                    liquid_radii(source.base),
                    widths.x,
                    position,
                    with_normals,
                );
            } else {
                inner = liquid_contour(
                    merge_word(source.payload, 16u32),
                    inner_count,
                    position,
                    with_normals,
                );
            }
        }

        return LiquidContours { outer, inner };
    }

    pub fn liquid_distances(source: LiquidGeometry, position: Vec2f, include_inner: bool) -> Vec2f {
        let contours = liquid_contours(source, position, include_inner, false);

        return vec2f(contours.outer.distance, contours.inner.distance);
    }

    pub fn liquid_members_at(base: u32, count: u32, position: Vec2f) -> Vec2u {
        let grid_start = merge_word(base, LIQUID_GRID_WORD);

        if grid_start == 0u32 {
            return vec2u(0u32, count);
        }

        let origin = merge_vector(grid_start, 0u32).xy();
        let relative = (position - origin) / LIQUID_TILE_SIZE;
        let columns = merge_word(grid_start, 2u32);
        let rows = merge_word(grid_start, 3u32);

        // A derivative helper lane can extend beyond the grid.
        if relative.x < 0.0
            || relative.y < 0.0
            || relative.x >= columns as f32
            || relative.y >= rows as f32
        {
            return vec2u(0u32, count);
        }

        let tile = grid_start + 1u32 + relative.y as u32 * columns + relative.x as u32;

        return vec2u(grid_start + merge_word(tile, 0u32), merge_word(tile, 1u32));
    }

    pub fn sample_liquid_fields(
        component_start: u32,
        members: Vec2u,
        source_idx: u32,
        position: Vec2f,
        include_inner: bool,
    ) -> LiquidFields {
        let mut totals = vec2f(0.0, 0.0);
        let mut peaks = vec2f(0.0, 0.0);
        let mut second_peaks = vec2f(0.0, 0.0);
        let mut outer_normals = vec2f(0.0, 0.0);
        let mut inner_normals = vec2f(0.0, 0.0);
        let mut owner = source_idx;
        let mut owner_distance = 1.0e30;
        let mut minimum_distance = 1.0e30;
        let mut radius_sum = 0.0;
        let mut maximum_radius = 0.0;
        let mut active_count = 0u32;
        let mut shell_idx = source_idx;
        let mut shell_distance = 1.0e30;
        let mut local_idx = 0u32;

        while local_idx < members.y {
            let member_idx = component_start + merge_range_item(members, local_idx);
            let member = liquid_geometry(member_idx);
            let contours = liquid_contours(member, position, include_inner, members.y > 1u32);
            let distance = contours.outer.distance;
            let potential = liquid_potential(distance, member.reach);
            let inner = liquid_potential(contours.inner.distance, member.reach);
            let potentials = vec2f(potential, inner);
            totals += potentials;
            second_peaks = max(second_peaks, min(peaks, potentials));
            peaks = max(peaks, potentials);
            outer_normals += potential * contours.outer.normal;
            inner_normals += inner * contours.inner.normal;

            if potential > 0.0 {
                active_count += 1u32;

                if prefers_owner(distance, member_idx >= owner, owner_distance) {
                    owner = member_idx;
                    owner_distance = distance;
                }

                minimum_distance = min(minimum_distance, distance);
                let radius = merge_float(member.payload, 15u32);
                radius_sum += (potential / totals.x) * (radius - radius_sum);
                maximum_radius = max(maximum_radius, radius);

                if include_inner
                    && shell_potential(potential, inner) > 0.0
                    && (distance < shell_distance
                        || (distance == shell_distance && member_idx >= shell_idx))
                {
                    shell_idx = member_idx;
                    shell_distance = distance;
                }
            }

            local_idx += 1u32;
        }

        let mut fields = peaks;

        if active_count > 1u32 {
            fields = vec2f(
                liquid_contour_field(peaks.x, second_peaks.x, totals.x, outer_normals),
                liquid_contour_field(peaks.y, second_peaks.y, totals.y, inner_normals),
            );
        }

        return LiquidFields {
            fields,
            owner,
            active_count,
            minimum_distance,
            radius: min(radius_sum, maximum_radius),
            shell_idx,
            shell_distance,
        };
    }

    pub fn liquid_contour_field(
        peak: f32,
        second_peak: f32,
        total: f32,
        weighted_normals: Vec2f,
    ) -> f32 {
        let cancellation = max(0.0, total - length(weighted_normals));
        let bridge = min(0.5 * cancellation, second_peak);
        let width = 1.5 * bridge;

        if width <= 0.0 {
            return peak;
        }

        // Round the switch between the two strongest contours in proportion to how
        // much their normals cancel. Fully opposing contours still add to their sum.
        let difference = peak - second_peak;
        let resultant = difference + 2.0 * (second_peak - bridge);
        let falloff = max(
            vec2f(0.0, 0.0),
            vec2f(1.0, 1.0) - vec2f(difference, resultant) / width,
        );

        let rounding = 0.25 * width * (falloff.x * falloff.x - falloff.y * falloff.y);

        // Extra cancellation from several directions can close a pocket at a junction.
        let bridge_limit = peak + 0.5 * second_peak;

        return peak + min(bridge_limit, 0.5 * cancellation) + rounding;
    }

    pub fn liquid_coverage(
        source_idx: u32,
        position: Vec2f,
        sample: LiquidFields,
        derivative_width: Vec2f,
    ) -> Vec2f {
        let mut coverage = contour_coverages(
            sample.fields.x,
            sample.fields.y,
            derivative_width.x,
            derivative_width.y,
        );

        if sample.active_count == 1u32 {
            let emitter = merge_source(source_idx);

            coverage = ordinary_quad_coverage_with_fill_power(
                merge_quad(source_idx),
                position,
                merge_corners(emitter),
                merge_fill_power(emitter),
            );
        }

        return coverage;
    }

    pub fn liquid_component_material(
        component_start: u32,
        members: Vec2u,
        source_idx: u32,
        position: Vec2f,
        sample: LiquidFields,
        border: bool,
    ) -> Vec4f {
        let radius = sample.radius;

        if border && sample.shell_distance >= 1.0e30 {
            return transparent();
        }

        if radius <= 0.0 || sample.active_count == 1u32 {
            if border {
                return liquid_paint(sample.shell_idx, position, true);
            }

            return liquid_paint(source_idx, position, false);
        }

        let mut maximum_log = -1.0e30;

        if border {
            let mut local_idx = 0u32;

            while local_idx < members.y {
                let member_idx = component_start + merge_range_item(members, local_idx);
                let member = liquid_geometry(member_idx);
                let distance = liquid_distances(member, position, true);
                let potential = liquid_potential(distance.x, member.reach);
                let shell = shell_potential(potential, liquid_potential(distance.y, member.reach));

                if shell > 0.0 {
                    maximum_log = max(
                        maximum_log,
                        border_log_weight(shell, distance.x, sample.shell_distance, radius),
                    );
                }

                local_idx += 1u32;
            }
        }

        let mut material = transparent();
        let mut nearest_material = transparent();
        let mut normalization = 0.0;
        let mut remaining = 1.0;
        let mut local_idx = members.y;

        while local_idx > 0u32 && (border || remaining > 0.0) {
            local_idx -= 1u32;
            let member_idx = component_start + merge_range_item(members, local_idx);
            let member = liquid_geometry(member_idx);
            let distance = liquid_distances(member, position, border);
            let potential = liquid_potential(distance.x, member.reach);

            if potential <= 0.0 {
                continue;
            }

            if border {
                let shell = shell_potential(potential, liquid_potential(distance.y, member.reach));

                if shell <= 0.0 {
                    continue;
                }

                let weight =
                    exp(
                        border_log_weight(shell, distance.x, sample.shell_distance, radius)
                            - maximum_log,
                    );

                if weight > 0.0 {
                    material += liquid_paint(member_idx, position, true) * weight;
                    normalization += weight;
                }
            } else {
                let strength = interior_strength(distance.x, radius);
                let contribution = remaining * strength;
                let weight =
                    nearest_fill_weight(potential, distance.x, sample.minimum_distance, radius);

                if contribution > 0.0 || weight > 0.0 {
                    let paint = liquid_paint(member_idx, position, false);
                    material += paint * contribution;
                    nearest_material += paint * weight;
                }

                normalization += weight;
                remaining *= 1.0 - strength;
            }
        }

        if border && normalization > 0.0 {
            material /= normalization;
        } else if !border && normalization > 0.0 && remaining > 0.0 {
            material += nearest_material * (remaining / normalization);
        }

        return material;
    }

    pub fn liquid_potential(distance: f32, reach: f32) -> f32 {
        if reach <= 0.0 {
            return 0.0;
        }

        let influence = max(0.0, 1.0 - max(distance, -reach) / reach);

        return influence * influence;
    }

    pub fn field_coverage_with_width(field: f32, derivative_width: f32) -> f32 {
        if field <= 0.0 {
            return 0.0;
        }

        let band = max(derivative_width, MIN_FIELD_BAND);

        return saturate(0.5 + (field - 1.0) / band);
    }

    pub fn field_coverage(field: f32) -> f32 {
        let derivative_width = fwidth(field);

        return field_coverage_with_width(field, derivative_width);
    }

    pub fn contour_coverages(outer: f32, inner: f32, outer_width: f32, inner_width: f32) -> Vec2f {
        let outer_coverage = field_coverage_with_width(outer, outer_width);
        let inner_coverage = min(
            outer_coverage,
            field_coverage_with_width(inner, inner_width),
        );

        return vec2f(outer_coverage, max(0.0, outer_coverage - inner_coverage));
    }

    pub fn prefers_owner(distance: f32, later: bool, previous_distance: f32) -> bool {
        if distance <= 0.0 && previous_distance <= 0.0 {
            return later;
        }

        if distance <= 0.0 || previous_distance <= 0.0 {
            return distance <= 0.0;
        }

        return distance < previous_distance || (distance == previous_distance && later);
    }

    pub fn nearest_fill_weight(
        potential: f32,
        distance: f32,
        minimum_distance: f32,
        radius: f32,
    ) -> f32 {
        if radius <= 0.0 || potential <= 0.0 {
            return 0.0;
        }

        let weight = max(0.0, 1.0 - (distance - minimum_distance) / radius);

        return potential * weight * weight;
    }

    pub fn interior_strength(distance: f32, radius: f32) -> f32 {
        if radius <= 0.0 {
            return 0.0;
        }

        // Normalize first so arbitrarily small positive radii remain well-defined.
        let ratio = saturate(-distance / radius);

        return ratio * ratio * (3.0 - 2.0 * ratio);
    }

    pub fn shell_potential(outer: f32, inner: f32) -> f32 {
        return max(0.0, outer - inner);
    }

    pub fn border_log_weight(
        shell: f32,
        distance: f32,
        minimum_shell_distance: f32,
        radius: f32,
    ) -> f32 {
        return log(shell) - (distance - minimum_shell_distance) / radius;
    }

    pub fn evaluate_liquid(
        input: MergeVarying,
        component_start: u32,
        members: Vec2u,
        sample: LiquidFields,
        derivative_width: Vec2f,
        border: bool,
    ) -> Vec4f {
        let position = input.position.xy();

        if sample.owner != input.source_idx || sample.active_count == 0u32 {
            return transparent();
        }

        let coverage = liquid_coverage(input.source_idx, position, sample, derivative_width);
        let mut alpha = coverage.x;

        if border {
            alpha = coverage.y;
        }

        if alpha <= 0.0 {
            return transparent();
        }

        let mask = merge_content_mask(input.source_idx * MERGE_RECORD_CELLS);

        if is_clipped(clip_distances(position, mask.bounds)) {
            return transparent();
        }

        let material = liquid_component_material(
            component_start,
            members,
            input.source_idx,
            position,
            sample,
            border,
        );

        return liquid_output(material, alpha, ContentMask::alpha(mask, position));
    }
}

pub use source::*;
