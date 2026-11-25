use crate::{
    CandidateOverlap, MergeBehaviorId, MergeMemberId, MergeRecord, MergeSourceOptions, Quad,
    ScaledMergeBox, ScaledPixels, Scene, scene::merge::positive,
};
use smallvec::smallvec;

/// Identifies sources prepared by the liquid merge behavior.
pub const LIQUID_MERGE_BEHAVIOR: MergeBehaviorId = MergeBehaviorId(2);

/// Scaled field parameters for a liquid merge source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiquidMergeParameters {
    /// Radius used to smooth the join between sources.
    pub blend_radius: ScaledPixels,
    /// Maximum distance at which a source can influence the field.
    pub reach: ScaledPixels,
}

impl LiquidMergeParameters {
    /// Decode the parameters attached to a liquid merge record.
    pub fn from_record(record: &MergeRecord) -> Option<Self> {
        let [blend_radius, reach] = record.parameters.as_slice() else {
            return None;
        };

        Some(Self {
            blend_radius: ScaledPixels(f32::from_bits(*blend_radius)),
            reach: ScaledPixels(f32::from_bits(*reach)),
        })
    }
}

/// Prepare scene registration for a liquid source and its expanded field bounds.
pub fn prepare_liquid_merge_box(
    quad: Quad,
    blend_radius: ScaledPixels,
    reach: ScaledPixels,
) -> (ScaledMergeBox, MergeSourceOptions) {
    let blend_radius = positive(blend_radius);
    let reach = positive(reach);

    let source = ScaledMergeBox {
        raster_bounds: quad.bounds.dilate(reach + ScaledPixels(1.0)),
        quad,
    };

    let options = MergeSourceOptions {
        behavior: LIQUID_MERGE_BEHAVIOR,
        parameters: smallvec![blend_radius.0.to_bits(), reach.0.to_bits()],
        ..Default::default()
    };

    (source, options)
}

impl Scene {
    /// Register a liquid source using device-pixel parameters.
    pub fn register_liquid_box(
        &mut self,
        quad: Quad,
        blend_radius: ScaledPixels,
        reach: ScaledPixels,
    ) -> Option<MergeMemberId> {
        let (source, options) = prepare_liquid_merge_box(quad, blend_radius, reach);

        self.register_merge_box_with_overlap(source, options, Some(CandidateOverlap::Strict))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::merge::tests::{assert_merge_output_eq, component_ordinals};
    use crate::{BorderStyle, Bounds, ContentMask, Edges, MergePhase, point, rgb, size};

    #[test]
    fn liquid_coverage_uses_sanitized_field_parameters() {
        for (requested, expected) in [
            (-1.0, 0.0),
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (0.0, 0.0),
            (24.0, 24.0),
        ] {
            let mut scene = Scene::default();

            let quad = Quad {
                bounds: Bounds::new(
                    point(ScaledPixels(0.0), ScaledPixels(0.0)),
                    size(ScaledPixels(20.0), ScaledPixels(20.0)),
                ),
                content_mask: ContentMask {
                    bounds: Bounds::new(
                        point(ScaledPixels(-10.0), ScaledPixels(-10.0)),
                        size(ScaledPixels(100.0), ScaledPixels(100.0)),
                    ),
                    ..Default::default()
                },
                background: rgb(0xff0000).into(),
                ..Default::default()
            };

            let member = scene
                .register_liquid_box(quad, ScaledPixels(requested), ScaledPixels(requested))
                .unwrap();

            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
            scene.finish();
            let record = &scene.merge_records[0];

            assert_eq!(
                LiquidMergeParameters::from_record(record),
                Some(LiquidMergeParameters {
                    blend_radius: ScaledPixels(expected),
                    reach: ScaledPixels(expected),
                })
            );

            let raster_bounds = quad.bounds.dilate(ScaledPixels(expected + 1.0));
            assert_eq!(record.source.raster_bounds, raster_bounds);

            assert_eq!(
                record.candidate_bounds,
                raster_bounds.intersect(&quad.content_mask.bounds).into()
            );
        }
    }

    #[test]
    fn liquid_candidates_preserve_components_at_expanded_edges() {
        let sources = [
            (20.0, 20.0, 4.0),
            (20.0, 120.0, 4.0),
            (53.0, 20.0, 8.0),
            (86.0, 20.0, 4.0),
            (54.0, 120.0, 8.0),
            (20.0, 220.0, 4.0),
            (55.0, 220.0, 8.0),
            (20.0, 320.0, 4.0),
            (53.0, 353.0, 8.0),
            (-2.0, 440.0, 0.0),
            (27.0, 440.0, 8.0),
        ];

        for extra in [0, 64] {
            let build = |optimized| {
                let mut scene = Scene::default();

                let sources = sources
                    .into_iter()
                    .chain((0..extra).map(|idx| (20.0, 520.0 + 60.0 * idx as f32, 4.0)));

                for (idx, (x, y, reach)) in sources.enumerate() {
                    let mut quad = Quad {
                        bounds: Bounds::new(
                            point(ScaledPixels(x), ScaledPixels(y)),
                            size(ScaledPixels(20.0), ScaledPixels(20.0)),
                        ),
                        content_mask: ContentMask {
                            bounds: Bounds::new(
                                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                                size(ScaledPixels(120.0), ScaledPixels(5000.0)),
                            ),
                            ..Default::default()
                        },
                        background: rgb(0xff0000).into(),
                        ..Default::default()
                    };

                    if idx == 10 {
                        quad.border_style = BorderStyle::Dashed;
                        quad.border_widths = Edges::all(ScaledPixels(1.0));
                        quad.border_color = rgb(0xffffff).into();
                    }

                    let blend_radius = ScaledPixels(2.0);
                    let reach = ScaledPixels(reach);

                    let member = if optimized {
                        scene.register_liquid_box(quad, blend_radius, reach)
                    } else {
                        let (source, options) = prepare_liquid_merge_box(quad, blend_radius, reach);
                        assert!(options.candidate_bounds.is_none());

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

            for record in &optimized.merge_records {
                assert_eq!(
                    optimized.merge_candidate_overlap(record),
                    Some(CandidateOverlap::Strict)
                );
            }

            for record in &legacy.merge_records {
                assert_eq!(legacy.merge_candidate_overlap(record), None);
            }

            let ordinals = component_ordinals(&optimized);

            assert_eq!(
                &ordinals[..7],
                [
                    vec![0, 2, 3],
                    vec![1],
                    vec![4],
                    vec![5],
                    vec![6],
                    vec![7, 8],
                    vec![9, 10],
                ]
            );

            assert_eq!(ordinals.len(), 7 + extra);

            let clipped = &optimized.merge_records[9];
            assert_eq!(clipped.ordinal, 9);
            assert_eq!(clipped.source.raster_bounds.origin.x, ScaledPixels(-3.0));
            assert_eq!(clipped.candidate_bounds.minimum.x, ScaledPixels(0.0));
        }
    }
}
