//! Headless coverage for liquid merge decoration.
#![cfg(feature = "test-support")]

use gpui::{
    BorderStyle, ColorSpace, Corners, Edges, PlatformHeadlessRenderer, Quad, ScaledPixels, Scene,
    checkerboard, linear_color_stop, linear_gradient,
};
use gpui_ce_wgpu::WgpuHeadlessRenderer;

mod merge_support;

mod merge_tests {
    use super::merge_support::{TARGET, bounds, full_mask, render, source};
    use super::*;
    use gpui::test::ordinary_merge_fallback;
    use gpui::{MergeMemberId, MergePhase, pattern_slash};
    use gpui::{point, test::assert_singleton_merge_matches_ordinary};
    use gpui_render::merge::testing::PreparedLiquidComponent;
    use gpui_render::shaders::merge::contour_coverages;
    use wgsl_rs::std::{abs, vec2f, vec4f};

    fn review_image(image: &image::RgbaImage, case_idx: usize) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("merge-material-{case_idx}.ppm"));
        let mut bytes = format!("P6\n{} {}\n255\n", image.width(), image.height()).into_bytes();

        for pixel in image.pixels() {
            bytes.extend_from_slice(&pixel.0[..3]);
        }

        std::fs::write(&path, bytes).unwrap();

        path
    }

    fn register(scene: &mut Scene, quad: Quad, radius: f32) -> MergeMemberId {
        scene
            .register_liquid_box(quad, ScaledPixels(radius), ScaledPixels(24.0))
            .unwrap()
    }

    fn paint(scene: &mut Scene, quad: Quad) {
        let member = register(scene, quad, 8.0);
        scene.paint_merge_phase(member, MergePhase::Fill);
        scene.paint_merge_phase(member, MergePhase::Border);
    }

    #[test]
    fn bridges_and_overlaps_emit_one_translucent_material_per_domain() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut scene = Scene::default();
        paint(&mut scene, source(20.0));
        // Interleave another component so source indices differ from draw positions.
        paint(&mut scene, source(200.0));
        paint(&mut scene, source(60.0));
        paint(&mut scene, source(25.0));
        let image = render(&mut renderer, &mut scene, TARGET);
        let inside = image.get_pixel(35, 40).0;
        let bridge = image.get_pixel(55, 40).0;
        assert!((inside[0] as i32 - 128).abs() <= 2, "overlap {inside:?}");
        assert!((bridge[0] as i32 - 128).abs() <= 2, "bridge {bridge:?}");
        assert_eq!(image.get_pixel(100, 40).0, [0, 0, 0, 255]);

        for use_overlay_epoch in [false, true] {
            let mut separate = Scene::default();
            paint(&mut separate, source(20.0));
            let mut quad = source(25.0);

            if use_overlay_epoch {
                separate.advance_merge_overlay_epoch();
            } else {
                quad.content_mask.bounds.size.width = ScaledPixels(200.0);
            }

            paint(&mut separate, quad);
            let image = render(&mut renderer, &mut separate, TARGET);

            assert!(
                image.get_pixel(35, 40).0[0].abs_diff(192) <= 2,
                "overlay epoch {use_overlay_epoch}"
            );
        }
    }

    #[test]
    fn singletons_match_ordinary_two_phase_corner_and_border_coverage() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let origin = point(ScaledPixels(20.0), ScaledPixels(20.0));

        assert_singleton_merge_matches_ordinary(&mut renderer, origin, |scene, quad| {
            register(scene, quad, 8.0)
        });
    }

    #[test]
    fn stacked_and_aligned_liquid_edges_keep_their_outline_and_border() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        for smoothing in [0.0, 0.6, 1.0] {
            let mut first = source(20.0);
            first.bounds = bounds(20.0, 20.0, 100.0, 60.0);
            first.background = gpui::rgb(0xff0000).into();
            first.border_color = gpui::rgb(0x00ff00).into();
            first.border_widths = Edges::all(ScaledPixels(3.0));
            first.corner_radii = Corners::all(ScaledPixels(12.0));
            first.corner_smoothing = smoothing;

            for second_x in [None, Some(20.0), Some(80.0)] {
                let mut scene = Scene::default();
                paint(&mut scene, first);

                if let Some(second_x) = second_x {
                    paint(
                        &mut scene,
                        Quad {
                            bounds: bounds(second_x, 20.0, 100.0, 60.0),
                            ..first
                        },
                    );
                }

                let image = render(&mut renderer, &mut scene, TARGET);

                // Both shapes have a flat edge at x = 100 even when offset.
                for (x, y, channel, covered) in [
                    (100, 19, 1, false),
                    (100, 20, 1, true),
                    (100, 22, 1, true),
                    (100, 23, 1, false),
                    (100, 23, 0, true),
                    (100, 80, 1, false),
                    (100, 79, 1, true),
                    (100, 77, 1, true),
                    (100, 76, 1, false),
                ] {
                    let value = image.get_pixel(x, y).0[channel];
                    assert_eq!(
                        value >= 128,
                        covered,
                        "smoothing {smoothing}, second x {second_x:?}, ({x}, {y}), channel {channel}: {value}",
                    );
                }
            }
        }
    }

    #[test]
    fn three_way_join_closes_the_small_pocket_between_overlapping_divs() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        for (offset, expected) in [(28.0, [255, 0, 0, 255]), (36.0, [0, 0, 0, 255])] {
            let mut scene = Scene::default();
            let horizontal = offset * 3.0_f32.sqrt() * 0.5;

            for (x, y) in [
                (100.5, 50.5 - offset),
                (100.5 - horizontal, 50.5 + offset * 0.5),
                (100.5 + horizontal, 50.5 + offset * 0.5),
            ] {
                paint(
                    &mut scene,
                    Quad {
                        bounds: bounds(x - 25.0, y - 25.0, 50.0, 50.0),
                        background: gpui::rgb(0xff0000).into(),
                        border_color: gpui::rgb(0x00ff00).into(),
                        border_widths: Edges::all(ScaledPixels(5.0)),
                        corner_radii: Corners::all(ScaledPixels(25.0)),
                        ..source(x)
                    },
                );
            }

            let image = render(&mut renderer, &mut scene, TARGET);
            assert_eq!(image.get_pixel(100, 50).0, expected, "offset {offset}");
        }
    }

    #[test]
    fn joined_materials_and_borders_match_reference_samples() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut oklab = None;

        for case_idx in 0..13 {
            let mut scene = Scene::default();
            let mut first = source(20.0);
            first.corner_radii = Corners {
                top_left: ScaledPixels(12.0),
                top_right: ScaledPixels(0.0),
                bottom_right: ScaledPixels(8.0),
                bottom_left: ScaledPixels(3.0),
            };
            first.border_widths = Edges::all(ScaledPixels(1.0));
            first.border_color = gpui::rgba(0x00ff00b0).into();
            first.corner_smoothing = [0.0, 0.6, 1.0][case_idx % 3];
            let mut second = Quad {
                bounds: bounds(58.0, 24.0, 36.0, 40.0),
                background: gpui::rgba(0x0088ff80).into(),
                border_widths: Edges::all(ScaledPixels(8.0)),
                corner_radii: Corners::all(ScaledPixels(10.0)),
                ..first
            };

            match case_idx {
                1 => first.border_widths = Default::default(),
                2 => second.border_color = second.border_color.opacity(0.0),
                3 => first.background = first.background.opacity(0.0),
                4 | 12 => {
                    first.background = checkerboard(gpui::rgba(0xff000080), 5.0);
                    second.background = pattern_slash(gpui::rgba(0x0088ff80), 2.0, 6.0);

                    if case_idx == 12 {
                        first.border_color = first.background;
                        second.border_color = second.background;
                    }
                }
                5 => {
                    second.bounds = bounds(28.0, 28.0, 12.0, 20.0);
                    second.corner_radii = Corners::all(ScaledPixels(4.0));
                    second.border_widths = Edges::all(ScaledPixels(1.0));
                }
                6 | 11 => {
                    first.corner_smoothing = 0.0;
                    second.corner_smoothing = 0.0;
                    first.border_widths = Edges {
                        top: ScaledPixels(0.0),
                        right: ScaledPixels(8.0),
                        bottom: ScaledPixels(2.0),
                        left: ScaledPixels(1.0),
                    };
                    second.background = linear_gradient(
                        90.0,
                        linear_color_stop(gpui::rgba(0x0000ff80), 0.0),
                        linear_color_stop(gpui::rgba(0x00ff0000), 1.0),
                    )
                    .color_space(if case_idx == 6 {
                        ColorSpace::Oklab
                    } else {
                        ColorSpace::Srgb
                    });
                }
                7 => second.border_widths = Edges::all(ScaledPixels(40.0)),
                8 => {
                    first.corner_smoothing = 0.0;
                    second.corner_smoothing = 0.0;
                    first.corner_radii = Corners::all(ScaledPixels(10.0));
                }
                9 | 10 => {
                    first.bounds = bounds(20.0, 20.0, 40.0, 40.0);
                    second.bounds = bounds(56.0, 20.0, 40.0, 40.0);
                    first.corner_radii = Corners::all(ScaledPixels(16.0));
                    second.corner_radii = first.corner_radii;
                    first.corner_smoothing = if case_idx == 9 { 0.6 } else { 1.0 };
                    second.corner_smoothing = first.corner_smoothing;
                }
                _else => {}
            }

            for (source_idx, quad) in [first, second].into_iter().enumerate() {
                let radius = if case_idx == 0 {
                    0.0
                } else {
                    source_idx as f32 * 16.0
                };

                let member = register(&mut scene, quad, radius);
                scene.paint_merge_phase(member, MergePhase::Fill);
                scene.paint_merge_phase(member, MergePhase::Border);
            }

            if case_idx == 0 {
                paint(
                    &mut scene,
                    Quad {
                        bounds: bounds(40.0, 64.0, 30.0, 24.0),
                        ..first
                    },
                );
            }

            let image = render(&mut renderer, &mut scene, TARGET);
            let prepared = PreparedLiquidComponent::new(&scene);

            if case_idx == 6 {
                oklab = Some(image.get_pixel(80, 40).0);
            }

            if case_idx == 11 {
                assert_ne!(Some(image.get_pixel(80, 40).0), oklab);
            }

            if std::env::var_os("GPUI_LIQUID_REVIEW").is_some() {
                review_image(&image, case_idx);
            }

            for y in (6..94).step_by(3) {
                for x in (6..118).step_by(3) {
                    let position = vec2f(x as f32 + 0.5, y as f32 + 0.5);
                    let mut sample = prepared.sample(0, position);

                    for channel_idx in 0usize..4 {
                        assert!(sample.fill[channel_idx].is_finite());
                        assert!(sample.border[channel_idx].is_finite());
                    }

                    if sample.active_count > 1 {
                        let horizontal = prepared.fields(
                            0,
                            position + vec2f(if x % 2 == 0 { 1.0 } else { -1.0 }, 0.0),
                        );
                        let vertical = prepared.fields(
                            0,
                            position + vec2f(0.0, if y % 2 == 0 { 1.0 } else { -1.0 }),
                        );
                        let derivative =
                            abs(horizontal - sample.fields) + abs(vertical - sample.fields);
                        sample.coverage = contour_coverages(
                            sample.fields.x,
                            sample.fields.y,
                            derivative.x,
                            derivative.y,
                        );
                    }

                    let mut expected = vec4f(0.0, 0.0, 0.0, 1.0);

                    for draw in &scene.merge_draws {
                        let record = &scene.merge_records[draw.record_index];
                        let above = sample.phase(record, position, draw.phase);
                        expected = above + expected * (1.0 - above.w);
                    }

                    let expected = [expected.x, expected.y, expected.z, expected.w]
                        .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8);
                    let actual = image.get_pixel(x, y).0;
                    let tolerance = 4;

                    if actual
                        .iter()
                        .zip(expected)
                        .any(|(actual, expected)| actual.abs_diff(expected) > tolerance)
                    {
                        let path = review_image(&image, case_idx);
                        panic!(
                            "case {case_idx} at ({x}, {y}): {actual:?} versus {expected:?}, fields {:?}, coverage {:?}, border {:?}, review {}",
                            sample.fields,
                            sample.coverage,
                            sample.border,
                            path.display()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn moving_cached_sources_join_separate_and_cross_ownership_without_alpha_popping() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut cached = Scene::default();
        paint(&mut cached, source(30.0));
        cached.finish();
        let mut previous: Option<u8> = None;
        let mut maximum = 0;
        let mut minimum = 255;

        for frame_idx in 0..2401 {
            let x = 92.0 - frame_idx as f32 * 0.02;
            let mut scene = Scene::default();
            scene.replay(0..cached.len(), &cached);
            paint(&mut scene, source(x));
            let image = render(&mut renderer, &mut scene, TARGET);
            let pixel = image.get_pixel(69, 40).0;
            maximum = maximum.max(pixel[0]);
            minimum = minimum.min(pixel[0]);

            if let Some(previous) = previous {
                assert!(
                    pixel[0].abs_diff(previous) <= 20,
                    "frame {frame_idx}: {previous} -> {pixel:?}"
                );
            }

            assert!(
                pixel[0] <= 130,
                "repeated alpha at frame {frame_idx}: {pixel:?}"
            );
            previous = Some(pixel[0]);
        }

        assert_eq!(minimum, 0);
        assert!((maximum as i32 - 128).abs() <= 2);
    }

    #[test]
    fn clip_fades_and_fallback_preserve_ordinary_output() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut clipped = Scene::default();
        let mut quad = source(-24.0);
        quad.content_mask.bounds = bounds(10.0, 0.0, 90.0, 100.0);
        quad.content_mask.fade_out.left = ScaledPixels(8.0);
        paint(&mut clipped, quad);
        paint(
            &mut clipped,
            Quad {
                bounds: bounds(14.0, 20.0, 30.0, 40.0),
                ..quad
            },
        );
        let image = render(&mut renderer, &mut clipped, TARGET);
        assert_eq!(image.get_pixel(9, 40).0, [0, 0, 0, 255]);
        assert!(image.get_pixel(11, 40).0[0] > 0);
        assert!(image.get_pixel(11, 40).0[0] < image.get_pixel(18, 40).0[0]);

        let dashed = Quad {
            border_style: BorderStyle::Dashed,
            border_widths: Edges::all(ScaledPixels(2.0)),
            border_color: gpui::white().into(),
            border_dashed_length: 3.0,
            border_dashed_gap: 2.0,
            ..source(20.0)
        };

        for (quad, reach) in [(dashed, 24.0), (source(20.0), 0.0)] {
            let mut fallback = Scene::default();

            let member = fallback
                .register_liquid_box(quad, ScaledPixels(8.0), ScaledPixels(reach))
                .unwrap();

            fallback.paint_merge_phase(member, MergePhase::Fill);
            fallback.paint_merge_phase(member, MergePhase::Border);
            paint(&mut fallback, source(60.0));
            fallback.finish();
            assert_eq!(fallback.merge_components.len(), 1);
            assert_eq!(fallback.merge_components[0].records.len(), 2);

            let expected = renderer
                .render_scene_to_image(&ordinary_merge_fallback(&fallback), TARGET)
                .unwrap();

            let actual = renderer.render_scene_to_image(&fallback, TARGET).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(actual.get_pixel(55, 40).0, [0, 0, 0, 255]);
        }
    }

    #[test]
    fn nested_content_keeps_painter_order_between_merge_phases() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut scene = Scene::default();
        let parent = register(
            &mut scene,
            Quad {
                bounds: bounds(20.0, 10.0, 90.0, 75.0),
                background: gpui::rgb(0xff0000).into(),
                border_widths: Edges::all(ScaledPixels(2.0)),
                border_color: gpui::white().into(),
                ..source(20.0)
            },
            0.0,
        );

        scene.paint_merge_phase(parent, MergePhase::Fill);

        let child = register(
            &mut scene,
            Quad {
                bounds: bounds(40.0, 25.0, 45.0, 40.0),
                background: gpui::rgb(0x0000ff).into(),
                border_widths: Edges::all(ScaledPixels(8.0)),
                border_color: gpui::rgb(0x00ff00).into(),
                ..source(20.0)
            },
            0.0,
        );

        scene.paint_merge_phase(child, MergePhase::Fill);

        scene.insert_primitive(Quad {
            bounds: bounds(52.0, 36.0, 10.0, 10.0),
            background: gpui::white().into(),
            ..source(20.0)
        });

        scene.paint_merge_phase(child, MergePhase::Border);
        scene.paint_merge_phase(parent, MergePhase::Border);
        let image = render(&mut renderer, &mut scene, TARGET);
        assert_eq!(image.get_pixel(57, 41).0, [255, 255, 255, 255]);
    }

    #[test]
    fn ordinary_frames_stay_identical_after_merge_clear_and_reuse() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut ordinary = Scene::default();

        ordinary.insert_primitive(Quad {
            bounds: full_mask(TARGET).bounds,
            content_mask: full_mask(TARGET),
            background: checkerboard(gpui::rgb(0x445588), 8.0),
            ..Default::default()
        });

        ordinary.insert_primitive(source(20.0));
        let expected = render(&mut renderer, &mut ordinary, TARGET);
        let mut reused = Scene::default();
        paint(&mut reused, source(20.0));
        paint(&mut reused, source(60.0));
        render(&mut renderer, &mut reused, TARGET);
        reused.clear();
        reused.replay(0..ordinary.len(), &ordinary);
        reused.finish();
        let actual = renderer.render_scene_to_image(&reused, TARGET).unwrap();
        assert_eq!(actual, expected);
    }
}
