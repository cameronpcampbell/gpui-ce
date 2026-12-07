//! Test support for GPUI.
//!
//! GPUI provides first-class support for testing, which includes a macro to run test that rely on having a context,
//! and a test implementation of the `ForegroundExecutor` and `BackgroundExecutor` which ensure that your tests run
//! deterministically even in the face of arbitrary parallelism.
//!
//! The output of the `gpui::test` macro is understood by other rust test runners, so you can use it with `cargo test`
//! or `cargo-nextest`, or another runner of your choice.
//!
//! To make it possible to test collaborative user interfaces (like Zed) you can ask for as many different contexts
//! as you need.
//!
//! ## Example
//!
//! ```
//! use gpui;
//!
//! #[gpui::test]
//! async fn test_example(cx: &TestAppContext) {
//!   assert!(true)
//! }
//!
//! #[gpui::test]
//! async fn test_collaboration_example(cx_a: &TestAppContext, cx_b: &TestAppContext) {
//!   assert!(true)
//! }
//! ```
use crate::{
    Background, BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, Entity,
    FilterBoundary, MergeMemberId, MergePhase, PlatformHeadlessRenderer, Point, PrimitiveBatch,
    Quad, RenderCommand, ScaledFilter, ScaledMergeBox, ScaledPixels, Scene, Subscription,
    TestAppContext, TestDispatcher, hsla, point, rgba, size,
};
use futures::StreamExt as _;
use image::RgbaImage;
use proptest::prelude::{Just, Strategy, any};
use std::{
    array::from_fn,
    env, fmt,
    panic::{self, RefUnwindSafe, UnwindSafe},
    pin::Pin,
};

/// Strategy injected into `#[gpui::property_test]` tests to control the seed
/// given to the scheduler. Doesn't shrink, since all scheduler seeds are
/// equivalent in complexity. If `$SEED` is set, it always uses that value.
///
/// Note: this function is not intended to be used directly. Rather, it is
/// public so that it can be used from the `property_test` macro.
pub fn seed_strategy() -> impl Strategy<Value = u64> {
    match std::env::var("SEED") {
        Ok(val) => Just(val.parse().unwrap()).boxed(),
        Err(_) => any::<u64>().no_shrink().boxed(),
    }
}

/// Applies a fixed RNG seed to a proptest config so that case generation
/// is deterministic. Uses `$SEED` if set, otherwise defaults to `0`.
/// This bridges the GPUI `SEED` env var to proptest's RNG seed, so that
/// a single variable controls both the scheduler seed and case generation.
///
/// Note: this function is not intended to be used directly. Rather, it is
/// public so that it can be used from the `property_test` macro.
pub fn apply_seed_to_proptest_config(
    mut config: proptest::test_runner::Config,
) -> proptest::test_runner::Config {
    let seed = env::var("SEED")
        .ok()
        .and_then(|val| val.parse::<u64>().ok())
        .unwrap_or(0);
    config.rng_seed = proptest::test_runner::RngSeed::Fixed(seed);
    config
}

/// Similar to [`run_test`], but only runs the callback once, allowing
/// [`FnOnce`] callbacks. This is intended for use with the
/// `gpui::property_test` macro and generally should not be used directly.
///
/// Doesn't support many features of [`run_test`], since these are provided by
/// proptest.
pub fn run_test_once<R>(
    seed: u64,
    test_fn: Box<dyn UnwindSafe + FnOnce(TestDispatcher) -> R>,
) -> R {
    let result = panic::catch_unwind(|| {
        let dispatcher = TestDispatcher::new(seed);
        let scheduler = dispatcher.scheduler().clone();
        let res = test_fn(dispatcher);
        scheduler.end_test();
        res
    });

    match result {
        Ok(r) => r,
        Err(e) => panic::resume_unwind(e),
    }
}

/// Run the given test function with the configured parameters.
/// This is intended for use with the `gpui::test` macro
/// and generally should not be used directly.
pub fn run_test(
    num_iterations: usize,
    explicit_seeds: &[u64],
    max_retries: usize,
    test_fn: &mut (dyn RefUnwindSafe + Fn(TestDispatcher, u64)),
    on_fail_fn: Option<fn()>,
) {
    let (seeds, is_multiple_runs) = calculate_seeds(num_iterations as u64, explicit_seeds);

    for seed in seeds {
        let mut attempt = 0;
        loop {
            if is_multiple_runs {
                eprintln!("seed = {seed}");
            }
            let result = panic::catch_unwind(|| {
                let dispatcher = TestDispatcher::new(seed);
                let scheduler = dispatcher.scheduler().clone();
                test_fn(dispatcher, seed);
                scheduler.end_test();
            });

            match result {
                Ok(_) => break,
                Err(error) => {
                    if attempt < max_retries {
                        println!("attempt {} failed, retrying", attempt);
                        attempt += 1;
                        // The panic payload might itself trigger an unwind on drop:
                        // https://doc.rust-lang.org/std/panic/fn.catch_unwind.html#notes
                        std::mem::forget(error);
                    } else {
                        if is_multiple_runs {
                            eprintln!("failing seed: {seed}");
                            eprintln!(
                                "You can rerun from this seed by setting the environmental variable SEED to {seed}"
                            );
                        }
                        if let Some(on_fail_fn) = on_fail_fn {
                            on_fail_fn()
                        }
                        panic::resume_unwind(error);
                    }
                }
            }
        }
    }
}

fn calculate_seeds(
    iterations: u64,
    explicit_seeds: &[u64],
) -> (impl Iterator<Item = u64> + '_, bool) {
    let iterations = env::var("ITERATIONS")
        .ok()
        .map(|var| var.parse().expect("invalid ITERATIONS variable"))
        .unwrap_or(iterations);

    let env_num = env::var("SEED")
        .map(|seed| seed.parse().expect("invalid SEED variable as integer"))
        .ok();

    let empty_range = || 0..0;

    let iter = {
        let env_range = if let Some(env_num) = env_num {
            env_num..env_num + 1
        } else {
            empty_range()
        };

        // if `iterations` is 1 and !(`explicit_seeds` is non-empty || `SEED` is set), then add     the run `0`
        // if `iterations` is 1 and  (`explicit_seeds` is non-empty || `SEED` is set), then discard the run `0`
        // if `iterations` isn't 1 and `SEED` is set, do `SEED..SEED+iterations`
        // otherwise, do `0..iterations`
        let iterations_range = match (iterations, env_num) {
            (1, None) if explicit_seeds.is_empty() => 0..1,
            (1, None) | (1, Some(_)) => empty_range(),
            (iterations, Some(env)) => env..env + iterations,
            (iterations, None) => 0..iterations,
        };

        // if `SEED` is set, ignore `explicit_seeds`
        let explicit_seeds = if env_num.is_some() {
            &[]
        } else {
            explicit_seeds
        };

        env_range
            .chain(iterations_range)
            .chain(explicit_seeds.iter().copied())
    };
    let is_multiple_runs = iter.clone().nth(1).is_some();
    (iter, is_multiple_runs)
}

/// A test struct for converting an observation callback into a stream.
pub struct Observation<T> {
    rx: Pin<Box<async_channel::Receiver<T>>>,
    _subscription: Subscription,
}

impl<T: 'static> futures::Stream for Observation<T> {
    type Item = T;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.rx.poll_next_unpin(cx)
    }
}

/// observe returns a stream of the change events from the given `Entity`
pub fn observe<T: 'static>(entity: &Entity<T>, cx: &mut TestAppContext) -> Observation<()> {
    let (tx, rx) = async_channel::unbounded();
    let _subscription = cx.update(|cx| {
        cx.observe(entity, move |_, _| {
            let _ = gpui::block_on(tx.send(()));
        })
    });
    let rx = Box::pin(rx);

    Observation { rx, _subscription }
}

/// Builds three merge components whose source records interleave across draw batches.
/// An optional blur also isolates the sources in a half-opacity filter target.
pub fn interleaved_merge_scene(
    source: Quad,
    component_spacing: f32,
    member_spacing: f32,
    background: Background,
    blur: Option<ScaledPixels>,
) -> Scene {
    interleaved_merge_scene_with(
        source,
        component_spacing,
        member_spacing,
        background,
        blur,
        |scene, quad| {
            scene
                .register_merge_box(ScaledMergeBox {
                    quad,
                    raster_bounds: quad.bounds.dilate(ScaledPixels(25.0)),
                })
                .unwrap()
        },
    )
}

/// Builds the interleaved fixture with a caller-provided registration function.
/// Choose spacing that keeps the two sources in each component connected.
pub fn interleaved_merge_scene_with(
    source: Quad,
    component_spacing: f32,
    member_spacing: f32,
    background: Background,
    blur: Option<ScaledPixels>,
    mut register: impl FnMut(&mut Scene, Quad) -> MergeMemberId,
) -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(Quad {
        bounds: source.content_mask.bounds,
        content_mask: source.content_mask,
        background,
        ..Default::default()
    });

    let boundary = blur.map(|blur| FilterBoundary {
        order: 0,
        bounds: source.content_mask.bounds,
        content_mask: source.content_mask,
        corner_radii: Corners::default(),
        corner_smoothing: 0.0,
        filters: (blur.0 > 0.0)
            .then_some(ScaledFilter::Blur(blur))
            .into_iter()
            .collect(),
        opacity: 0.5,
        is_start: true,
    });

    if let Some(boundary) = &boundary {
        scene.insert_primitive(boundary.clone());
    }

    let components: [[MergeMemberId; 2]; 3] = from_fn(|component_idx| {
        scene.begin_merge_node();

        let members = from_fn(|member_idx| {
            let mut quad = source;

            quad.bounds.origin.x += ScaledPixels(
                component_idx as f32 * component_spacing + member_idx as f32 * member_spacing,
            );

            if component_idx == 2 {
                quad.corner_smoothing = 0.0;
            }

            scene.begin_merge_node();

            let member = register(&mut scene, quad);

            scene.end_merge_node();

            member
        });

        scene.end_merge_node();

        members
    });

    for member_idx in 0..2 {
        for component in &components {
            let member = component[member_idx];
            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
        }
    }

    if let Some(boundary) = boundary {
        scene.insert_primitive(FilterBoundary {
            is_start: false,
            ..boundary
        });
    }

    scene.finish();
    assert_eq!(scene.merge_components[1].records, 2..4);
    assert_eq!(scene.merge_components[2].records, 4..6);
    assert_eq!(scene.merge_draws[2].record_index, 2);

    scene
}

/// Replaces merge draws with ordinary quads for renderer fallback comparisons.
pub fn ordinary_merge_fallback(scene: &Scene) -> Scene {
    let mut ordinary = Scene::default();

    for command in scene.render_commands() {
        match command {
            RenderCommand::Batch(PrimitiveBatch::Quads { range, .. }) => {
                for quad in &scene.quads[range.clone()] {
                    ordinary.insert_primitive(*quad);
                }
            }

            RenderCommand::Batch(PrimitiveBatch::Merge { range, .. }) => {
                for draw in &scene.merge_draws[range.clone()] {
                    ordinary.insert_primitive(draw.quad);
                }
            }

            RenderCommand::BeginFilter { boundary_index, .. }
            | RenderCommand::EndFilter {
                closing_boundary_index: boundary_index,
                ..
            } => {
                ordinary.insert_primitive(scene.filter_boundaries[*boundary_index].clone());
            }

            _ => panic!("unsupported command in merge fallback fixture: {command:?}"),
        }
    }

    ordinary.finish();

    ordinary
}

/// Checks that interleaved merge phases match ordinary decoration on a headless renderer.
#[track_caller]
pub fn assert_interleaved_merge_fallback(renderer: &mut impl PlatformHeadlessRenderer) {
    let target = size(DevicePixels(310), DevicePixels(100));

    let quad = Quad {
        bounds: Bounds::new(
            point(ScaledPixels(20.0), ScaledPixels(25.0)),
            size(ScaledPixels(20.0), ScaledPixels(30.0)),
        ),
        content_mask: ContentMask {
            bounds: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(310.0), ScaledPixels(100.0)),
            ),
            ..Default::default()
        },
        background: hsla(0.6, 0.8, 0.5, 0.7).into(),
        border_color: hsla(0.0, 0.8, 0.5, 0.8).into(),
        border_widths: Edges::all(ScaledPixels(2.0)),
        border_style: BorderStyle::Dashed,
        corner_radii: Corners::all(ScaledPixels(6.0)),
        corner_smoothing: 0.6,
        ..Default::default()
    };

    for blur in [None, Some(ScaledPixels(0.0)), Some(ScaledPixels(2.0))] {
        let scene =
            interleaved_merge_scene(quad, 100.0, 12.0, hsla(0.0, 0.0, 0.1, 1.0).into(), blur);

        let ordinary = ordinary_merge_fallback(&scene);
        let expected = renderer.render_scene_to_image(&ordinary, target).unwrap();
        let actual = renderer.render_scene_to_image(&scene, target).unwrap();
        assert_rgba_images_close(&actual, &expected, 0, format_args!("blur: {blur:?}"));
    }
}

/// Compares a registered singleton's fill and border to ordinary two-phase decoration.
#[track_caller]
pub fn assert_singleton_merge_matches_ordinary(
    renderer: &mut impl PlatformHeadlessRenderer,
    origin: Point<ScaledPixels>,
    mut register: impl FnMut(&mut Scene, Quad) -> MergeMemberId,
) {
    let target = size(DevicePixels(310), DevicePixels(100));
    let content_mask = ContentMask {
        bounds: Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            size(ScaledPixels(310.0), ScaledPixels(100.0)),
        ),
        ..Default::default()
    };

    for corner_smoothing in [0.0, 0.6] {
        for border_style in [BorderStyle::Solid, BorderStyle::Dashed] {
            let quad = Quad {
                bounds: Bounds::new(origin, size(ScaledPixels(42.0), ScaledPixels(36.0))),
                content_mask,
                corner_smoothing,
                corner_radii: Corners::all(ScaledPixels(10.0)),
                border_widths: Edges {
                    top: ScaledPixels(0.4),
                    right: ScaledPixels(4.0),
                    bottom: ScaledPixels(2.0),
                    left: ScaledPixels(0.0),
                },
                border_style,
                border_dashed_length: 6.0,
                border_dashed_gap: 3.0,
                background: rgba(0xff000080).into(),
                border_color: rgba(0x0080ff80).into(),
                ..Default::default()
            };

            let mut scene = Scene::default();
            let member = register(&mut scene, quad);
            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
            scene.finish();

            let ordinary = ordinary_merge_fallback(&scene);
            let expected = renderer.render_scene_to_image(&ordinary, target).unwrap();
            let actual = renderer.render_scene_to_image(&scene, target).unwrap();

            assert_rgba_images_close(
                &actual,
                &expected,
                3,
                format_args!("smoothing {corner_smoothing}, {border_style:?}"),
            );
        }
    }
}

/// Checks dimensions and the maximum allowed difference in each RGBA channel.
#[track_caller]
pub fn assert_rgba_images_close(
    actual: &RgbaImage,
    expected: &RgbaImage,
    tolerance: u8,
    context: fmt::Arguments<'_>,
) {
    assert_eq!(actual.dimensions(), expected.dimensions(), "{context}");

    for ((x, y, actual), expected) in actual.enumerate_pixels().zip(expected.pixels()) {
        assert!(
            actual
                .0
                .into_iter()
                .zip(expected.0)
                .all(|(actual, expected)| actual.abs_diff(expected) <= tolerance),
            "{context}, pixel ({x}, {y}): {actual:?} versus {expected:?}",
        );
    }
}
