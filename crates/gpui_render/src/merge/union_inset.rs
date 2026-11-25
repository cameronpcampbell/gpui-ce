//! Place canonical inset samples on a union corner, reflecting concave turns.

use crate::shaders::{
    corner_smoothing::{
        FIGMA_SEGMENT_STRAIGHT, FigmaCornerParams, FigmaRectangleSample,
        figma_corner_signed_distance,
    },
    quad::{QuadGeometry, inner_border_signed_distance, smoothed_inner_border_distance},
};
use wgsl_rs::std::{Vec2f, dot, length, vec2f};

pub(super) struct CornerInset {
    pub params: FigmaCornerParams,
    pub widths: Vec2f,
    pub interior: bool,
}

impl CornerInset {
    pub fn prepare_profile(&self, profile: &[Vec2f], points: &mut Vec<Vec2f>) {
        points.clear();
        points.extend(profile.iter().map_while(|&point| self.point(point)));

        if points.len() == profile.len() {
            return;
        }

        // Refit the whole inner profile when a normal misses the local inset.
        // The two tangents still meet their straight bands at the requested offsets.
        let reach = vec2f(self.params.horizontal.p, self.params.vertical.p);
        let inset = if self.interior {
            -self.widths
        } else {
            self.widths
        };

        let inner_reach = vec2f((reach.x - inset.x).max(0.0), (reach.y - inset.y).max(0.0));

        points.clear();
        points.extend(profile.iter().map(|point| {
            let ratio = vec2f(
                (point.x / reach.x).clamp(0.0, 1.0),
                (point.y / reach.y).clamp(0.0, 1.0),
            );

            inset + ratio * inner_reach
        }));
    }

    fn point(&self, profile: Vec2f) -> Option<Vec2f> {
        if self.widths.x == 0.0 && self.widths.y == 0.0 {
            return Some(profile);
        }

        if !self.interior
            && (self.widths.x >= self.params.horizontal.p
                || self.widths.y >= self.params.vertical.p)
        {
            // The inset reaches a straight side. Project onto the two offset sides
            // so the corner and its adjoining bands share the same inner endpoints.
            return Some(vec2f(
                profile.x.max(self.widths.x),
                profile.y.max(self.widths.y),
            ));
        }

        let sample = figma_corner_signed_distance(-profile, self.params);

        let normal = if self.interior {
            -sample.normal
        } else {
            sample.normal
        };

        let mut minimum = 0.0;
        let mut maximum = length(self.widths) * 2.0 + self.params.radius;
        let upper = self.value(profile + normal * maximum);

        if !upper.is_finite() || upper < 0.0 {
            return None;
        }

        for _attempt in 0..24 {
            let distance = (minimum + maximum) * 0.5;
            let value = self.value(profile + normal * distance);

            if !value.is_finite() {
                return None;
            }

            if value >= 0.0 {
                maximum = distance;
            } else {
                minimum = distance;
            }
        }

        let point = profile + normal * maximum;

        // A convex normal can hit the perpendicular inset edge beyond its tangent.
        if !self.interior
            && (point.x > self.params.horizontal.p.next_up()
                || point.y > self.params.vertical.p.next_up())
        {
            return None;
        }

        Some(point)
    }

    fn value(&self, point: Vec2f) -> f32 {
        let mut sample = figma_corner_signed_distance(-point, self.params);

        if self.params.smoothing > 0.0 {
            if self.interior && sample.segment == FIGMA_SEGMENT_STRAIGHT {
                return sample.distance - dot(sample.normal, self.widths);
            }

            let inset = if self.interior {
                sample.distance = -sample.distance;
                sample.normal = -sample.normal;

                point + self.widths
            } else {
                -point + self.widths
            };

            return smoothed_inner_border_distance(
                FigmaRectangleSample {
                    signed_distance: sample,
                    corner: 0,
                },
                self.widths,
                inset,
            );
        }

        let widths = if self.interior {
            -self.widths
        } else {
            self.widths
        };

        let geometry = QuadGeometry {
            point,
            center_to_point: Vec2f::default(),
            corner_radius: self.params.radius,
            corner_center_to_point: vec2f(self.params.radius, self.params.radius) - point,
            reduced_border: widths,
            straight_border_inner_corner_to_point: -point + widths,
            near_rounded_corner: true,
            unrounded: false,
        };

        let distance = inner_border_signed_distance(geometry, sample.distance);

        if self.interior { -distance } else { distance }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shaders::corner_smoothing::{figma_corner_params, figma_smoothing_factors};

    fn corner_inset(
        radius: f32,
        reach: Vec2f,
        widths: Vec2f,
        smoothing: f32,
        interior: bool,
    ) -> CornerInset {
        CornerInset {
            params: figma_corner_params(
                radius,
                reach.x,
                reach.y,
                figma_smoothing_factors(smoothing),
            ),
            widths,
            interior,
        }
    }

    #[test]
    fn reflected_tangents_use_their_own_border_widths() {
        for smoothing in [0.0, 0.6, 1.0] {
            let reach = 10.0 * (1.0 + smoothing);
            let inset = corner_inset(10.0, vec2f(reach, reach), vec2f(2.0, 6.0), smoothing, true);

            for (outer, expected) in [
                (vec2f(reach, 0.0), vec2f(reach, -6.0)),
                (vec2f(0.0, reach), vec2f(-2.0, reach)),
            ] {
                let actual = inset.point(outer).unwrap();

                assert!(
                    length(actual - expected) < 0.001,
                    "{smoothing}, {outer:?}: {actual:?}"
                );
            }
        }
    }

    #[test]
    fn asymmetric_insets_find_the_inner_contour() {
        let outer = vec2f(10.0 - 50.0_f32.sqrt(), 10.0 - 50.0_f32.sqrt());

        for (interior, expected) in [(false, 6.4222913), (true, 0.4)] {
            let inset = corner_inset(10.0, vec2f(10.0, 10.0), vec2f(2.0, 6.0), 0.0, interior);
            let point = inset.point(outer).unwrap();

            assert!(
                point
                    .to_array()
                    .into_iter()
                    .all(|axis| (axis - expected).abs() < 0.001),
                "circular inset, interior {interior}: {point:?}"
            );
        }

        for (smoothing, interior) in [(0.0, false), (0.0, true), (0.6, false), (0.6, true)] {
            let inset = corner_inset(
                10.0,
                vec2f(16.0, 16.0),
                vec2f(20.0, 30.0),
                smoothing,
                interior,
            );
            let point = inset.point(outer).unwrap();
            assert!(point.x.is_finite() && point.y.is_finite());

            assert!(
                inset.value(point).abs() < 0.001,
                "wide inset, smoothing {smoothing}, interior {interior}: {point:?}"
            );
        }
    }

    #[test]
    fn consumed_insets_follow_the_offset_straight_sides() {
        for smoothing in [0.0, 0.6, 1.0] {
            let inset = corner_inset(3.0, vec2f(3.0, 12.0), vec2f(8.0, 4.0), smoothing, false);

            assert_eq!(
                inset.point(vec2f(3.0, 0.0)),
                Some(vec2f(8.0, 4.0)),
                "{smoothing}"
            );

            assert_eq!(
                inset.point(vec2f(0.0, 12.0)),
                Some(vec2f(8.0, 12.0)),
                "{smoothing}"
            );
        }
    }
}
