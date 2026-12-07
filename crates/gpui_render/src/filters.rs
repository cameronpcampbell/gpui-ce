//! Ordered texture passes shared by the GPU backends.

use crate::blur::{
    BlurAxis, BlurKernel, BlurUniforms, DownsampleMode, FilterCompositeClip,
    FilterCompositeParameters, GAUSSIAN_CUTOFF_STANDARD_DEVIATIONS, ScissorRectangle,
    downsampled_dimension,
};

use gpui::{ScaledFilter, ScaledPixels};
use smallvec::SmallVec;
use wgsl_rs::std::vec2f;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(missing_docs)]
pub enum FilterTexture {
    Source,
    Destination,
    BlurPing,
    BlurPong,
    Scratch(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(missing_docs)]
pub enum FilterPipeline {
    Sample,
    Blur,
    Composite,
    SmoothedComposite,
}

impl FilterPipeline {
    /// Whether this pass blends into the destination instead of replacing scratch pixels.
    pub fn is_composite(self) -> bool {
        matches!(self, Self::Composite | Self::SmoothedComposite)
    }
}

#[expect(missing_docs)]
pub struct FilterPass {
    pub source: FilterTexture,
    pub target: FilterTexture,
    pub pipeline: FilterPipeline,
    pub uniforms: BlurUniforms,
    pub scissor: ScissorRectangle,
    pub target_size: [u32; 2],
}

/// Plan each effect in declaration order, then apply clipping and opacity once.
pub fn filter_passes(
    filters: &[ScaledFilter],
    parameters: FilterCompositeParameters,
    full_size: [u32; 2],
) -> SmallVec<[FilterPass; 8]> {
    let mut filters = filters
        .iter()
        .filter(|filter| !filter.is_identity())
        .peekable();
    let mut passes = SmallVec::new();

    if filters.peek().is_none() && matches!(parameters.clip, FilterCompositeClip::RoundedBounds) {
        return passes;
    }

    let padding = filters.clone().fold(0.0_f32, |padding, filter| {
        let extra = match filter {
            ScaledFilter::Blur(radius) => GAUSSIAN_CUTOFF_STANDARD_DEVIATIONS * radius.0,
            // Round outward so bilinear samples survive at fractional channel offsets.
            ScaledFilter::ChromaticAberration(offset) => {
                offset.x.0.abs().max(offset.y.0.abs()).ceil()
            }
        };

        (padding + extra).min(full_size[0].max(full_size[1]) as f32 * 2.0)
    });

    let full_scissor =
        ScissorRectangle::for_bounds(parameters.bounds, padding, full_size[0], full_size[1]);

    if full_scissor.is_empty() {
        return passes;
    }

    let blur_size = full_size.map(downsampled_dimension);
    let full_dimensions = full_size.map(|dimension| dimension as f32);
    let blur_dimensions = blur_size.map(|dimension| dimension as f32);
    let blur_scissor = ScissorRectangle::for_blurred_bounds(
        parameters.bounds,
        padding,
        full_size[0],
        full_size[1],
    );
    let mut current = FilterTexture::Source;
    let mut scratch_idx = 0;
    let mut source_dimensions = full_dimensions;

    while let Some(filter) = filters.next() {
        let (pipeline, uniforms) = match filter {
            ScaledFilter::Blur(radius) => {
                let kernel = BlurKernel::for_radius(radius.0).expect("non-identity blur");
                passes.push(FilterPass {
                    source: current,
                    target: FilterTexture::BlurPing,
                    pipeline: FilterPipeline::Sample,
                    uniforms: BlurUniforms::downsample(full_dimensions, blur_dimensions),
                    scissor: blur_scissor,
                    target_size: blur_size,
                });

                for (axis, source, target) in [
                    (
                        BlurAxis::Horizontal,
                        FilterTexture::BlurPing,
                        FilterTexture::BlurPong,
                    ),
                    (
                        BlurAxis::Vertical,
                        FilterTexture::BlurPong,
                        FilterTexture::BlurPing,
                    ),
                ] {
                    passes.push(FilterPass {
                        source,
                        target,
                        pipeline: FilterPipeline::Blur,
                        uniforms: BlurUniforms::gaussian(axis, blur_dimensions, kernel),
                        scissor: blur_scissor,
                        target_size: blur_size,
                    });
                }

                current = FilterTexture::BlurPing;

                if filters.peek().is_none() {
                    source_dimensions = blur_dimensions;

                    break;
                }

                (FilterPipeline::Sample, BlurUniforms::copy(full_dimensions))
            }
            ScaledFilter::ChromaticAberration(offset) => (
                FilterPipeline::Sample,
                BlurUniforms {
                    direction: vec2f(
                        offset.x.0 / full_dimensions[0],
                        offset.y.0 / full_dimensions[1],
                    ),
                    downsample_mode: DownsampleMode::ChromaticAberration,
                    ..BlurUniforms::copy(full_dimensions)
                },
            ),
        };

        let target = FilterTexture::Scratch(scratch_idx);
        passes.push(FilterPass {
            source: current,
            target,
            pipeline,
            uniforms,
            scissor: full_scissor,
            target_size: full_size,
        });

        current = target;
        scratch_idx = 1 - scratch_idx;
    }

    let bounds = match parameters.clip {
        FilterCompositeClip::RoundedBounds => parameters.bounds,
        FilterCompositeClip::ContentShape => parameters.bounds.dilate(ScaledPixels(padding)),
    };

    passes.push(FilterPass {
        source: current,
        target: FilterTexture::Destination,
        pipeline: if parameters.corner_smoothing > 0.0 {
            FilterPipeline::SmoothedComposite
        } else {
            FilterPipeline::Composite
        },
        uniforms: BlurUniforms::composite(
            bounds,
            parameters.content_mask,
            parameters.corner_radii,
            parameters.corner_smoothing,
            parameters.opacity,
            parameters.clip,
            source_dimensions,
            full_dimensions,
        ),
        scissor: full_scissor,
        target_size: full_size,
    });

    passes
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{BackdropFilter, Bounds, ContentMask, Corners, FilterBoundary, Scene, point, size};

    fn parameters(clip: FilterCompositeClip) -> FilterCompositeParameters {
        let bounds = Bounds::new(
            point(ScaledPixels(16.0), ScaledPixels(12.0)),
            size(ScaledPixels(8.0), ScaledPixels(8.0)),
        );

        FilterCompositeParameters {
            bounds,
            content_mask: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(65.0), ScaledPixels(49.0)),
            ),
            corner_radii: Corners::all(ScaledPixels(2.0)),
            corner_smoothing: 0.6,
            opacity: 0.5,
            clip,
        }
    }

    #[test]
    fn pass_plans_match_scene_resources_for_ordered_chains() {
        let choices = [
            ScaledFilter::Blur(ScaledPixels(2.0)),
            ScaledFilter::ChromaticAberration(point(ScaledPixels(-3.0), ScaledPixels(0.5))),
            ScaledFilter::Blur(ScaledPixels(0.0)),
            ScaledFilter::ChromaticAberration(point(ScaledPixels(f32::NAN), ScaledPixels(1.0))),
        ];

        for combination in 0..64 {
            let filters = (0..3)
                .map(|idx| choices[(combination >> (idx * 2)) & 3])
                .collect::<SmallVec<[_; 4]>>();

            for clip in [
                FilterCompositeClip::ContentShape,
                FilterCompositeClip::RoundedBounds,
            ] {
                let parameters = parameters(clip);
                let passes = filter_passes(&filters, parameters, [65, 49]);
                let mut scene = Scene::default();
                let mask = ContentMask {
                    bounds: parameters.content_mask,
                    ..Default::default()
                };

                if matches!(clip, FilterCompositeClip::ContentShape) {
                    let boundary = FilterBoundary {
                        order: 0,
                        bounds: parameters.bounds,
                        content_mask: mask,
                        corner_radii: parameters.corner_radii,
                        corner_smoothing: parameters.corner_smoothing,
                        filters: filters.clone(),
                        opacity: 1.0,
                        is_start: true,
                    };

                    scene.insert_primitive(boundary.clone());
                    scene.insert_primitive(FilterBoundary {
                        is_start: false,
                        ..boundary
                    });
                } else {
                    scene.insert_primitive(BackdropFilter {
                        bounds: parameters.bounds,
                        content_mask: mask,
                        filters: filters.clone(),
                        ..Default::default()
                    });
                }

                scene.finish();
                let requirements = scene.render_plan().requirements();
                assert_eq!(passes.len(), requirements.filter_pass_count);

                for pass in &passes {
                    assert_ne!(pass.source, pass.target);

                    for texture in [pass.source, pass.target] {
                        if let FilterTexture::Scratch(idx) = texture {
                            assert!(idx < requirements.filter_scratch_target_count);
                        }

                        if matches!(texture, FilterTexture::BlurPing | FilterTexture::BlurPong) {
                            assert!(requirements.uses_blur_target);
                        }
                    }

                    if !pass.pipeline.is_composite() {
                        assert_eq!(pass.uniforms.opacity, 0.0);
                    }
                }

                if let Some(last) = passes.last() {
                    assert!(last.pipeline.is_composite());
                    assert_eq!(last.uniforms.opacity, 0.5);
                }
            }
        }
    }

    #[test]
    fn filter_passes_preserve_resolution_order_and_accumulated_bounds() {
        let parameters = parameters(FilterCompositeClip::ContentShape);
        let filters = [
            ScaledFilter::Blur(ScaledPixels(2.0)),
            ScaledFilter::ChromaticAberration(point(ScaledPixels(-3.0), ScaledPixels(0.5))),
        ];
        let passes = filter_passes(&filters, parameters, [65, 49]);
        let pipelines = passes.iter().map(|pass| pass.pipeline).collect::<Vec<_>>();
        assert_eq!(
            pipelines,
            [
                FilterPipeline::Sample,
                FilterPipeline::Blur,
                FilterPipeline::Blur,
                FilterPipeline::Sample,
                FilterPipeline::Sample,
                FilterPipeline::SmoothedComposite,
            ]
        );
        assert_eq!(passes[0].target_size, [33, 25]);
        assert_eq!(passes[4].target_size, [65, 49]);
        assert_eq!(
            passes[4].uniforms.downsample_mode,
            DownsampleMode::ChromaticAberration
        );
        assert_eq!(passes[4].uniforms.direction, vec2f(-3.0 / 65.0, 0.5 / 49.0));
        assert_eq!(passes[5].uniforms.bounds.origin, vec2f(7.0, 3.0));
        assert_eq!(passes[5].uniforms.bounds.size, vec2f(26.0, 26.0));

        let single_blur = filter_passes(&filters[..1], parameters, [65, 49]);
        assert_eq!(single_blur.len(), 4);
        assert_eq!(single_blur[3].source, FilterTexture::BlurPing);
    }
}
