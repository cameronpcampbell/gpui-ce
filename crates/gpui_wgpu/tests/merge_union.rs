//! Headless coverage for union merge decoration.
#![cfg(feature = "test-support")]

use gpui::{BorderStyle, Corners, DevicePixels, Edges, Quad, ScaledPixels, Scene, Size};
use gpui_ce_wgpu::WgpuHeadlessRenderer;

mod merge_support;

mod merge_tests {
    use super::merge_support::{TARGET, bounds, full_mask, render, source};
    use super::*;
    use gpui::{
        MergeMemberId, MergePhase, point, rgb, size, test::assert_singleton_merge_matches_ordinary,
    };
    use image::RgbaImage;
    use std::env;

    fn union_member(scene: &mut Scene, quad: Quad) -> MergeMemberId {
        scene.register_union_box(quad, quad.bounds.into()).unwrap()
    }

    fn union_paint(scene: &mut Scene, quad: Quad) {
        let member = union_member(scene, quad);
        scene.paint_merge_phase(member, MergePhase::Fill);
        scene.paint_merge_phase(member, MergePhase::Border);
    }

    fn render_pair(
        renderer: &mut WgpuHeadlessRenderer,
        target: Size<DevicePixels>,
        first: Quad,
        second: Quad,
    ) -> RgbaImage {
        let mut scene = Scene::default();
        union_paint(&mut scene, first);
        union_paint(&mut scene, second);

        render(renderer, &mut scene, target)
    }

    #[test]
    fn singletons_match_ordinary_two_phase_corner_and_border_coverage() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let origin = point(ScaledPixels(20.25), ScaledPixels(20.5));

        assert_singleton_merge_matches_ordinary(&mut renderer, origin, union_member);
    }

    #[test]
    fn union_removes_shared_borders_and_preserves_fill_layers() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];

        for (case, style, dash_length, dash_gap, outer_sample) in [
            ("solid", BorderStyle::Solid, 2.0, 1.0, green),
            ("dash too long", BorderStyle::Dashed, 8.0, 4.0, green),
            ("dash fits", BorderStyle::Dashed, 2.0, 1.0, red),
        ] {
            let mut scene = Scene::default();

            let quad = Quad {
                background: rgb(0xff0000).into(),
                border_color: rgb(0x00ff00).into(),
                border_widths: Edges::all(ScaledPixels(4.0)),
                border_style: style,
                border_dashed_length: dash_length,
                border_dashed_gap: dash_gap,
                ..source(20.0)
            };

            union_paint(&mut scene, quad);
            union_paint(
                &mut scene,
                Quad {
                    bounds: bounds(50.0, 20.0, 30.0, 40.0),
                    ..quad
                },
            );

            let image = render(&mut renderer, &mut scene, TARGET);
            assert_eq!(scene.merge_components.len(), 1);
            assert_eq!(image.get_pixel(24, 21).0, green, "{case}");
            assert_eq!(image.get_pixel(32, 21).0, outer_sample, "{case}");

            for x in 46..54 {
                assert_eq!(image.get_pixel(x, 40).0, red, "{case}, x {x}");
            }
        }

        let image = render_pair(&mut renderer, TARGET, source(20.0), source(35.0));
        assert!(image.get_pixel(25, 40).0[0].abs_diff(128) <= 2);
        assert!(image.get_pixel(40, 40).0[0].abs_diff(192) <= 2);
    }

    #[test]
    fn union_exposed_border_survives_a_later_overlapping_fill() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        let first = Quad {
            bounds: bounds(20.0, 20.0, 60.0, 50.0),
            background: gpui::rgb(0xff0000).into(),
            border_color: gpui::rgb(0x00ff00).into(),
            border_widths: Edges::all(ScaledPixels(10.0)),
            ..source(20.0)
        };

        let image = render_pair(
            &mut renderer,
            TARGET,
            first,
            Quad {
                bounds: bounds(40.0, 22.0, 20.0, 30.0),
                background: gpui::rgb(0x0000ff).into(),
                ..source(20.0)
            },
        );

        assert_eq!(image.get_pixel(50, 25).0, [0, 255, 0, 255]);
        assert_eq!(image.get_pixel(50, 35).0, [0, 0, 255, 255]);
    }

    #[test]
    fn union_touching_step_adds_a_single_owned_interior_patch() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        let image = render_pair(
            &mut renderer,
            TARGET,
            Quad {
                bounds: bounds(20.0, 10.0, 50.0, 40.0),
                corner_radii: Corners::all(ScaledPixels(20.0)),
                background: gpui::rgb(0xff0000).into(),
                ..source(20.0)
            },
            Quad {
                bounds: bounds(20.0, 50.0, 90.0, 40.0),
                corner_radii: Corners::all(ScaledPixels(20.0)),
                background: gpui::rgb(0x0000ff).into(),
                ..source(20.0)
            },
        );

        assert_eq!(image.get_pixel(73, 47).0, [255, 0, 0, 255]);
        let patch_edge = image.get_pixel(87, 49).0;
        assert!(patch_edge[0] > 20 && patch_edge[2] == 0, "{patch_edge:?}");
        assert_eq!(image.get_pixel(80, 40).0, [0, 0, 0, 255]);
        assert_eq!(image.get_pixel(22, 52).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(22, 47).0, [255, 0, 0, 255]);
    }

    #[test]
    fn union_short_corners_preserve_the_bottom_border_width() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        let cases = [
            (
                "consumed corner",
                size(DevicePixels(320), DevicePixels(220)),
                bounds(157.0, 79.0, 155.0, 125.0),
                bounds(20.0, 82.0, 155.0, 125.0),
                32.0,
                [1.0, 8.0],
                [(169, 192), (160, 203)],
            ),
            (
                "remaining rounded corner",
                size(DevicePixels(700), DevicePixels(430)),
                bounds(100.0, 150.0, 310.0, 250.0),
                bounds(380.0, 170.0, 310.0, 250.0),
                64.0,
                [2.0, 16.0],
                [(395, 385), (405, 412)],
            ),
        ];

        for (name, target, first, second, radius, widths, samples) in cases {
            let blue = Quad {
                bounds: first,
                content_mask: full_mask(target),
                background: rgb(0x4488ff).into(),
                border_color: rgb(0xffffff).into(),
                border_widths: Edges::all(ScaledPixels(widths[0])),
                corner_radii: Corners::all(ScaledPixels(radius)),
                corner_smoothing: 0.6,
                ..source(20.0)
            };

            let image = render_pair(
                &mut renderer,
                target,
                blue,
                Quad {
                    bounds: second,
                    background: rgb(0xff8844).into(),
                    border_widths: Edges::all(ScaledPixels(widths[1])),
                    ..blue
                },
            );

            for ((x, y), expected) in samples.into_iter().zip([[255, 136, 68, 255], [255; 4]]) {
                assert_eq!(image.get_pixel(x, y).0, expected, "{name}, ({x}, {y})");
            }
        }
    }

    #[test]
    fn union_keeps_the_child_joined_when_a_sibling_overlaps() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let mut scene = Scene::default();
        let target = Size {
            width: DevicePixels(680),
            height: DevicePixels(380),
        };

        let parent = Quad {
            bounds: bounds(52.0, 84.0, 310.0, 250.0),
            content_mask: full_mask(target),
            background: rgb(0x4488ff).into(),
            border_color: rgb(0xffffff).into(),
            border_widths: Edges::all(ScaledPixels(2.0)),
            corner_radii: Corners::all(ScaledPixels(64.0)),
            corner_smoothing: 0.6,
            ..source(20.0)
        };

        let parent_member = union_member(&mut scene, parent);
        scene.paint_merge_phase(parent_member, MergePhase::Fill);

        union_paint(
            &mut scene,
            Quad {
                bounds: bounds(290.0, 110.0, 104.0, 72.0),
                background: rgb(0x44bb99).into(),
                border_widths: Edges::all(ScaledPixels(4.0)),
                corner_radii: Corners::all(ScaledPixels(24.0)),
                ..parent
            },
        );

        scene.paint_merge_phase(parent_member, MergePhase::Border);

        union_paint(
            &mut scene,
            Quad {
                bounds: bounds(332.0, 103.0, 310.0, 250.0),
                background: rgb(0xff8844).into(),
                border_widths: Edges::all(ScaledPixels(16.0)),
                ..parent
            },
        );

        let image = render(&mut renderer, &mut scene, target);
        assert_eq!(image.get_pixel(320, 111).0, [68, 187, 153, 255]);
        assert_eq!(image.get_pixel(335, 240).0, [255, 136, 68, 255]);
    }

    #[test]
    fn union_consumed_borders_cover_the_entire_inner_region() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        for smoothing in [0.0, 0.6] {
            let quad = Quad {
                bounds: bounds(20.0, 20.0, 60.0, 60.0),
                background: gpui::rgb(0xff0000).into(),
                border_color: gpui::rgb(0x00ff00).into(),
                border_widths: Edges::all(ScaledPixels(80.0)),
                corner_radii: Corners::all(ScaledPixels(12.0)),
                corner_smoothing: smoothing,
                ..source(20.0)
            };

            let image = render_pair(
                &mut renderer,
                TARGET,
                quad,
                Quad {
                    background: gpui::transparent_black().into(),
                    ..quad
                },
            );

            for y in 34..66 {
                for x in 34..66 {
                    assert_eq!(
                        image.get_pixel(x, y).0,
                        [0, 255, 0, 255],
                        "{smoothing}, {x}, {y}"
                    );
                }
            }
        }
    }

    #[test]
    fn union_sharp_overlap_caps_follow_border_paint_order() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();

        for rounded in [false, true] {
            let (target, vertical_bounds, horizontal_bounds, widths, radius, smoothing) = if rounded
            {
                (
                    size(DevicePixels(560), DevicePixels(365)),
                    bounds(244.0, 29.0, 310.0, 250.0),
                    bounds(14.0, 103.0, 310.0, 250.0),
                    [2.0, 16.0],
                    64.0,
                    0.6,
                )
            } else {
                (
                    TARGET,
                    bounds(60.0, 10.0, 50.0, 60.0),
                    bounds(20.0, 30.0, 65.0, 60.0),
                    [3.0, 8.0],
                    0.0,
                    0.0,
                )
            };

            let vertical = Quad {
                bounds: vertical_bounds,
                content_mask: full_mask(target),
                background: rgb(0x333333).into(),
                border_color: rgb(0xff0000).into(),
                border_widths: Edges::all(ScaledPixels(widths[0])),
                corner_radii: Corners::all(ScaledPixels(radius)),
                corner_smoothing: smoothing,
                ..Default::default()
            };

            let horizontal = Quad {
                bounds: horizontal_bounds,
                border_color: rgb(0x0000ff).into(),
                border_widths: Edges::all(ScaledPixels(widths[1])),
                ..vertical
            };

            let cap_x = vertical_bounds.origin.x.0 as u32;
            let cap_y = horizontal_bounds.origin.y.0 as u32;

            for (first, second, expected) in [
                (vertical, horizontal, [0, 0, 255, 255]),
                (horizontal, vertical, [255, 0, 0, 255]),
            ] {
                let image = render_pair(&mut renderer, target, first, second);

                for y in cap_y..cap_y + widths[1] as u32 {
                    for x in cap_x..cap_x + widths[0] as u32 {
                        assert_eq!(
                            image.get_pixel(x, y).0,
                            expected,
                            "rounded {rounded}, ({x}, {y})"
                        );
                    }
                }

                if rounded {
                    continue;
                }

                assert_eq!(image.get_pixel(61, 29).0, [255, 0, 0, 255]);
                assert_eq!(image.get_pixel(59, 34).0, [0, 0, 255, 255]);
                assert_eq!(image.get_pixel(63, 34).0, [51, 51, 51, 255]);
                assert_eq!(image.get_pixel(61, 38).0, [51, 51, 51, 255]);
            }
        }
    }

    fn render_step(
        renderer: &mut WgpuHeadlessRenderer,
        target: Size<DevicePixels>,
        [width, height, radius]: [f32; 3],
        scale: f32,
        smoothing: f32,
        lower_style: BorderStyle,
    ) -> RgbaImage {
        let upper_bounds = bounds(
            20.0 * scale,
            (60.0 - height) * scale,
            width * scale,
            height * scale,
        );
        let lower_bounds = bounds(20.0 * scale, 60.0 * scale, 160.0 * scale, 65.0 * scale);

        let upper = Quad {
            bounds: upper_bounds,
            content_mask: full_mask(target),
            background: rgb(0x843a36).into(),
            corner_radii: Corners::all(ScaledPixels(radius * scale))
                .clamp_radii_for_quad_size(upper_bounds.size),
            corner_smoothing: smoothing,
            border_color: rgb(0xd4df52).into(),
            border_widths: Edges::all(ScaledPixels(2.0 * scale)),
            ..Default::default()
        };

        render_pair(
            renderer,
            target,
            upper,
            Quad {
                bounds: lower_bounds,
                background: rgb(0x397068).into(),
                corner_radii: Corners::all(ScaledPixels(32.0 * scale))
                    .clamp_radii_for_quad_size(lower_bounds.size),
                border_style: lower_style,
                ..upper
            },
        )
    }

    fn assert_step_pixel(image: &RgbaImage, x: u32, y: u32, expected: [u8; 4], case: &str) {
        let actual = image.get_pixel(x, y).0;

        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 1),
            "{case}, ({x}, {y}): {actual:?}, expected {expected:?}",
        );
    }

    #[test]
    fn union_stepped_borders_preserve_fill_and_ledge_width() {
        let mut renderer = WgpuHeadlessRenderer::new().unwrap();
        let border = [212, 223, 82, 255];

        for height in [50.0, 28.0] {
            let image = render_step(
                &mut renderer,
                TARGET,
                [100.0, height, 32.0],
                1.0,
                0.6,
                BorderStyle::Solid,
            );

            let case = format!("height {height}");

            for (x, y, expected) in [
                (113, 52, [132, 58, 54, 255]),
                (127, 65, [57, 112, 104, 255]),
                (119, 52, border),
            ] {
                assert_step_pixel(&image, x, y, expected, &case);
            }
        }

        for scale in [1.0, 2.0] {
            let target = size(
                DevicePixels((310.0 * scale) as i32),
                DevicePixels((140.0 * scale) as i32),
            );

            for smoothing in [0.0, 0.6, 1.0] {
                for (dashed, style) in [(false, BorderStyle::Solid), (true, BorderStyle::Dashed)] {
                    let image = render_step(
                        &mut renderer,
                        target,
                        [150.0, 50.0, 25.0],
                        scale,
                        smoothing,
                        style,
                    );

                    if env::var_os("GPUI_SAVE_HEADLESS_TESTS").is_some() {
                        let case_idx =
                            (scale * 100.0 + smoothing * 10.0) as usize * 2 + usize::from(dashed);

                        review_image(&image, case_idx);
                    }

                    let case = format!("scale {scale}, smoothing {smoothing}, dashed {dashed}");

                    for y in (52.0 * scale) as u32..(60.0 * scale) as u32 {
                        for x in (168.0 * scale) as u32..(170.0 * scale) as u32 {
                            assert_step_pixel(&image, x, y, border, &case);
                        }
                    }
                }
            }
        }
    }

    fn review_image(image: &image::RgbaImage, case_idx: usize) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("merge-material-{case_idx}.ppm"));
        let mut bytes = format!("P6\n{} {}\n255\n", image.width(), image.height()).into_bytes();

        for pixel in image.pixels() {
            bytes.extend_from_slice(&pixel.0[..3]);
        }

        std::fs::write(&path, bytes).unwrap();

        path
    }
}
