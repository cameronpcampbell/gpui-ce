use crate::{
    Bounds, CandidateOverlap, MergeBehaviorId, MergeBounds, MergeMemberId, MergeSourceOptions,
    Quad, ScaledMergeBox, ScaledPixels, Scene,
    scene::merge::{normalize_smoothing, positive},
};

/// Identifies sources prepared by the union merge behavior.
pub const UNION_MERGE_BEHAVIOR: MergeBehaviorId = MergeBehaviorId(1);

/// Prepare scene registration with exact layout endpoints and conservative raster bounds.
pub fn prepare_union_merge_box(
    mut quad: Quad,
    bounds: MergeBounds,
) -> (ScaledMergeBox, MergeSourceOptions) {
    quad.bounds = Bounds::from_corners(bounds.minimum, bounds.maximum);

    let radius = quad.corner_radii.map(|value| positive(*value)).max();
    let width = quad.border_widths.map(|value| positive(*value)).max();
    let smoothing = normalize_smoothing(quad.corner_smoothing);
    let allowance = (radius * (1.0 + smoothing)).max(width);

    let source = ScaledMergeBox {
        raster_bounds: quad.bounds.dilate(allowance + ScaledPixels(1.0)),
        quad,
    };

    let options = MergeSourceOptions {
        behavior: UNION_MERGE_BEHAVIOR,
        candidate_bounds: Some(bounds),
        connects: union_connected,
        ..Default::default()
    };

    (source, options)
}

fn union_connected(first: MergeBounds, second: MergeBounds) -> bool {
    let minimum = first.minimum.max(&second.minimum);
    let maximum = first.maximum.min(&second.maximum);

    maximum.x >= minimum.x && maximum.y >= minimum.y && maximum != minimum
}

impl Scene {
    /// Register a union source using exact scaled layout endpoints.
    pub fn register_union_box(&mut self, quad: Quad, bounds: MergeBounds) -> Option<MergeMemberId> {
        let (source, options) = prepare_union_merge_box(quad, bounds);

        self.register_merge_box_with_overlap(source, options, Some(CandidateOverlap::Closed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BorderStyle, ContentMask, Corners, Edges, MergePhase, point, rgb,
        scene::merge::tests::{assert_merge_output_eq, component_ordinals},
        size,
    };

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn source(box_bounds: Bounds<ScaledPixels>) -> Quad {
        Quad {
            bounds: box_bounds,
            content_mask: ContentMask {
                bounds: bounds(1.0, 1.0, 18.0, 18.0),
                ..Default::default()
            },
            background: rgb(0xff0000).into(),
            ..Default::default()
        }
    }

    fn paint(scene: &mut Scene, quad: Quad, bounds: MergeBounds) {
        let member = scene.register_union_box(quad, bounds).unwrap();
        scene.paint_merge_phase(member, MergePhase::Fill);
    }

    #[test]
    fn union_contact_uses_exact_layout_endpoints() {
        let edge = 20.125;
        let first_bounds = bounds(0.0, 0.0, edge, edge);
        let first = source(bounds(0.0, 0.0, 20.124, 20.124));

        let cases = [
            ("gap", bounds(edge + 0.01, 0.0, 20.0, 20.0), 2),
            ("right edge", bounds(edge, 0.0, 20.0, edge), 1),
            ("bottom edge", bounds(0.0, edge, edge, 20.0), 1),
            ("partial edge", bounds(edge, 10.0, 20.0, 20.0), 1),
            ("overlap", bounds(10.0, 10.0, 20.0, 20.0), 1),
            ("corner only", bounds(edge, edge, 20.0, 20.0), 2),
            ("identical", first_bounds, 1),
            ("containment", bounds(5.0, 5.0, 5.0, 5.0), 1),
        ];

        for (name, second_bounds, expected_components) in cases {
            let mut scene = Scene::default();
            let mut second = source(second_bounds);
            second.corner_radii = Corners::all(ScaledPixels(100.0));
            second.corner_smoothing = 1.0;
            paint(&mut scene, first, first_bounds.into());
            paint(&mut scene, second, second_bounds.into());
            scene.finish();

            assert_eq!(scene.merge_components.len(), expected_components, "{name}");

            assert_eq!(
                scene.merge_records[0].source.quad.bounds, first_bounds,
                "{name}"
            );

            assert_eq!(
                scene.merge_records[1].candidate_bounds,
                second_bounds.into(),
                "{name}"
            );
        }
    }

    #[test]
    fn union_sweep_preserves_chain_and_corner_contacts_on_both_axes() {
        let mut contact: MergeBounds = bounds(0.0, 0.0, 2.0, 2.0).into();
        contact.minimum.y = ScaledPixels(-0.0);

        let mut preceding: MergeBounds = bounds(0.0, -2.0, 2.0, 2.0).into();
        preceding.maximum.y = ScaledPixels(0.0);

        let contacts = [
            bounds(0.0, 2.0, 2.0, 2.0).into(),
            bounds(2.0, 4.0, 2.0, 2.0).into(),
            preceding,
            contact,
        ];

        for count in [4, 128] {
            for transpose in [false, true] {
                let build = |optimized| {
                    let mut scene = Scene::default();

                    for idx in 0..count {
                        let mut rect = contacts
                            .get(idx)
                            .copied()
                            .unwrap_or_else(|| bounds(0.0, idx as f32 * 5.0, 2.0, 2.0).into());

                        if transpose {
                            std::mem::swap(&mut rect.minimum.x, &mut rect.minimum.y);
                            std::mem::swap(&mut rect.maximum.x, &mut rect.maximum.y);
                        }

                        let mut quad = source(Bounds::from_corners(rect.minimum, rect.maximum));
                        quad.content_mask.bounds = bounds(-5.0, -5.0, 650.0, 650.0);

                        let member = if optimized {
                            scene.register_union_box(quad, rect)
                        } else {
                            let (source, options) = prepare_union_merge_box(quad, rect);

                            scene.register_merge_box_with_options(source, options)
                        }
                        .unwrap();

                        scene.paint_merge_phase(member, MergePhase::Fill);
                        scene.paint_merge_phase(member, MergePhase::Border);
                    }

                    scene.finish();

                    scene
                };

                let optimized = build(true);
                let legacy = build(false);
                assert_merge_output_eq(&optimized, &legacy);
                assert_eq!(
                    optimized.merge_candidate_overlap(&optimized.merge_records[0]),
                    Some(CandidateOverlap::Closed)
                );

                let mut expected = vec![vec![0, 2, 3], vec![1]];
                expected.extend((4..count as u64).map(|ordinal| vec![ordinal]));
                assert_eq!(component_ordinals(&optimized), expected);
            }
        }
    }

    #[test]
    fn union_id_with_custom_callback_keeps_the_legacy_sweep() {
        let mut scene = Scene::default();
        let first = source(bounds(2.0, 2.0, 4.0, 4.0));
        paint(&mut scene, first, first.bounds.into());

        let second = source(bounds(3.0, 10.0, 4.0, 4.0));
        let (source, mut options) = prepare_union_merge_box(second, second.bounds.into());
        options.connects = |_, _| true;

        let member = scene
            .register_merge_box_with_options(source, options)
            .unwrap();
        scene.paint_merge_phase(member, MergePhase::Fill);
        scene.finish();

        assert_eq!(component_ordinals(&scene), [vec![0, 1]]);
    }

    #[test]
    fn union_raster_padding_uses_the_larger_of_border_width_and_smoothed_radius() {
        let bounds = bounds(0.0, 0.0, 20.0, 20.0);

        let mut quad = Quad {
            border_widths: Edges::horizontal(ScaledPixels(4.0)),
            corner_radii: Corners {
                top_left: ScaledPixels(f32::NAN),
                bottom_right: ScaledPixels(3.0),
                ..Default::default()
            },
            ..Default::default()
        };

        for (smoothing, padding) in [(f32::INFINITY, 5.0), (0.5, 5.5), (2.0, 7.0)] {
            quad.corner_smoothing = smoothing;
            let (source, _options) = prepare_union_merge_box(quad, bounds.into());

            assert_eq!(
                source.raster_bounds,
                bounds.dilate(ScaledPixels(padding)),
                "smoothing {smoothing}"
            );
        }
    }

    #[test]
    fn union_groups_mixed_border_styles_separately_from_default_sources() {
        let mut scene = Scene::default();
        let mut quad = source(bounds(0.0, 0.0, 20.0, 20.0));
        paint(&mut scene, quad, quad.bounds.into());

        let member = scene
            .register_merge_box(ScaledMergeBox {
                raster_bounds: quad.bounds,
                quad,
            })
            .unwrap();

        scene.paint_merge_phase(member, MergePhase::Fill);
        quad.border_style = BorderStyle::Dashed;
        paint(&mut scene, quad, quad.bounds.into());
        scene.finish();

        assert_eq!(scene.merge_components.len(), 2);
        assert_eq!(scene.merge_components[0].behavior, UNION_MERGE_BEHAVIOR);
        assert_eq!(scene.merge_components[0].records, 0..2);

        assert_eq!(
            scene.merge_components[1].behavior,
            MergeBehaviorId::default()
        );

        assert_eq!(scene.merge_components[1].records, 2..3);
    }
}
