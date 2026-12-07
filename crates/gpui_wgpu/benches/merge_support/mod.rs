use gpui::{
    Bounds, ContentMask, Corners, DevicePixels, Edges, MergeMemberId, MergePhase, Quad,
    ScaledPixels, Scene, Size, checkerboard, pattern_slash, point, rgba, size,
};
use gpui_ce_wgpu::{WgpuContext, WgpuDeviceRequirements, WgpuHeadlessRenderer, wgpu};
use gpui_render::merge::MergeTable;
use std::{
    env,
    hint::black_box,
    time::{Duration, Instant},
};

const MAXIMUM_TABLE_BYTES: usize = 128 * 1024 * 1024;

pub struct MergeBenchmark<'a> {
    pub label: &'a str,
    pub register: &'a dyn Fn(&mut Scene, Quad, f32) -> MergeMemberId,
    pub prepare: fn(&mut MergeTable, &Scene, usize),
    pub expect_fallback: bool,
    pub estimate_visits: Option<fn(&MergeTable, &Scene) -> f64>,
    pub expect_distant_separate: bool,
}

#[derive(Clone, Copy, Debug)]
enum Layout {
    Nearby,
    Distant,
    Chain,
    Dense,
    Cached,
    Drag,
    Example,
    Tiles,
    SparseColumn,
    Ledge,
}

impl Layout {
    fn quad(self, idx: usize, scale: f32) -> Quad {
        let (x, y, width, height, radius, border) = match self {
            Self::Example => [
                (180., 55., 155., 125., 32., 1.),
                (344., 65., 155., 125., 32., 8.),
                (24., 350., 350., 130., 32., 4.),
                (234., 380., 180., 80., 32., 8.),
            ][idx],
            Self::Drag => {
                let columns = if idx < 25 { 5 } else { 10 };
                let (x, y) = if idx < 25 {
                    ((idx % columns) as f32 * 150., (idx / columns) as f32 * 140.)
                } else {
                    let tile_idx = idx - 25;
                    (
                        (tile_idx % columns) as f32 * 150.,
                        (5 + tile_idx / columns) as f32 * 140.,
                    )
                };

                (
                    x,
                    y,
                    110. + (idx * 37 % 65) as f32,
                    85. + (idx * 23 % 65) as f32,
                    32.,
                    2.,
                )
            }
            Self::Ledge => [
                (20., 20., 150., 100., 32., 2.),
                (20., 120., 180., 60., 32., 2.),
            ][idx],
            Self::SparseColumn => (0., idx as f32 * 5., 20., 2., 0., 0.),
            _ => {
                let (x, y) = match self {
                    Self::Tiles => ((idx % 16) as f32 * 20., (idx / 16) as f32 * 18.),
                    Self::Distant => ((idx % 16) as f32 * 78., (idx / 16) as f32 * 78.),
                    Self::Chain => (idx as f32 * 9., 140.),
                    Self::Dense => ((idx % 8) as f32 * 2., (idx / 8) as f32 * 2.),
                    _ => ((idx % 16) as f32 * 24., (idx / 16) as f32 * 24.),
                };

                (x, y, 20., 18., 4., (1 + idx % 3) as f32)
            }
        };

        let background = match self {
            Self::Dense if idx.is_multiple_of(2) => checkerboard(rgba(0x4488ff80), 4. * scale),
            Self::Dense => pattern_slash(rgba(0xff884480), scale, 4. * scale),
            _ => rgba(0x4488ff80).into(),
        };

        Quad {
            bounds: Bounds::new(
                point(
                    ScaledPixels((x + 30.) * scale),
                    ScaledPixels((y + 30.) * scale),
                ),
                size(ScaledPixels(width * scale), ScaledPixels(height * scale)),
            ),
            content_mask: ContentMask {
                bounds: Bounds::new(
                    point(ScaledPixels(0.), ScaledPixels(0.)),
                    if matches!(self, Self::Drag) {
                        size(ScaledPixels(1600. * scale), ScaledPixels(1880. * scale))
                    } else {
                        size(ScaledPixels(1280. * scale), ScaledPixels(720. * scale))
                    },
                ),
                ..Default::default()
            },
            background,
            border_color: rgba(0xffffffb0).into(),
            border_widths: Edges::all(ScaledPixels(border * scale)),
            corner_radii: Corners::all(ScaledPixels(radius * scale)),
            corner_smoothing: if matches!(self, Self::Dense | Self::Example | Self::Drag) {
                0.6
            } else {
                0.
            },
            ..Default::default()
        }
    }
}

fn paint(scene: &mut Scene, quad: Quad, scale: f32, merge: Option<&MergeBenchmark>) {
    if let Some(merge) = merge {
        let member = (merge.register)(scene, quad, scale);
        scene.paint_merge_phase(member, MergePhase::Fill);
        scene.paint_merge_phase(member, MergePhase::Border);

        return;
    }

    scene.insert_primitive(Quad {
        border_widths: Edges::default(),
        border_color: quad.border_color.opacity(0.),
        ..quad
    });

    scene.insert_primitive(Quad {
        background: quad.background.opacity(0.),
        ..quad
    });
}

fn measure(
    renderer: &mut WgpuHeadlessRenderer,
    layout: Layout,
    quads: &[Quad],
    scale: f32,
    target: Size<DevicePixels>,
    samples: usize,
    merge: Option<&MergeBenchmark>,
) -> anyhow::Result<()> {
    let static_count = if matches!(layout, Layout::Cached) {
        quads.len().saturating_sub(1)
    } else {
        0
    };

    let (static_quads, dynamic_quads) = quads.split_at(static_count);
    let mut cached = Scene::default();

    for quad in static_quads {
        paint(&mut cached, *quad, scale, merge);
    }

    cached.finish();

    let mut scene = Scene::default();
    let mut table = MergeTable::default();

    let prepare_table = merge
        .map(|merge| merge.prepare)
        .unwrap_or(MergeTable::prepare);

    let mut totals = [0.; 5];
    let mut cold_prepare = Duration::ZERO;
    let mut frame_times = Vec::with_capacity(samples);
    let mut gpu_times = Vec::with_capacity(samples);

    // The first frame warms pipelines, geometry preparation, and retained buffers.
    for sample_idx in 0..=samples {
        scene.clear();
        let start = Instant::now();
        let frame_start = start;

        if !static_quads.is_empty() {
            scene.replay(0..cached.len(), &cached);
        }

        for (idx, quad) in dynamic_quads.iter().enumerate() {
            let mut quad = *quad;

            if !static_quads.is_empty() {
                quad.bounds.origin.x += ScaledPixels(sample_idx as f32 * 0.25 * scale);
            }

            if matches!(layout, Layout::Drag) && idx == 0 {
                let offset = (sample_idx * 23 % 1200) as f32;
                quad.bounds.origin.x += ScaledPixels(offset.min(1200. - offset) * scale);
            }

            paint(&mut scene, quad, scale, merge);
        }

        let record = start.elapsed();
        let start = Instant::now();
        scene.finish();
        let compile = start.elapsed();
        let start = Instant::now();
        prepare_table(&mut table, &scene, MAXIMUM_TABLE_BYTES);
        let prepare = start.elapsed();

        let start = Instant::now();
        renderer.render_scene_and_wait(&scene, target)?;
        let wait = start.elapsed();
        let frame = frame_start.elapsed().saturating_sub(prepare);

        let gpu = if quads.is_empty() {
            Duration::ZERO
        } else {
            renderer.measure_gpu_time(&scene, target)?
        };

        if sample_idx == 0 {
            cold_prepare = prepare;

            continue;
        }

        frame_times.push(frame);
        gpu_times.push(gpu);

        for (total, elapsed) in totals.iter_mut().zip([record, compile, prepare, wait, gpu]) {
            *total += elapsed.as_secs_f64() * 1e6 / samples as f64;
        }
    }

    let count = quads.len();

    if let Some(merge) = merge {
        assert_eq!(scene.merge_records.len(), count);
        assert_eq!(scene.merge_draws.len(), count * 2);
        assert!((0..count).all(|idx| table.falls_back(idx) == merge.expect_fallback));

        if merge.expect_distant_separate && matches!(layout, Layout::Distant) {
            assert_eq!(scene.merge_components.len(), count);
        }
    } else {
        assert_eq!(table.byte_len(), 0);
    }

    let (mut raster_pixels, mut visits) = (0., 0.);

    for draw in &scene.merge_draws {
        let area = f64::from(draw.bounds.size.width.0) * f64::from(draw.bounds.size.height.0);
        raster_pixels += area;
        visits += area * scene.merge_components[draw.component_index].records.len() as f64;
    }

    if let Some(estimate_visits) = merge.and_then(|merge| merge.estimate_visits) {
        visits = estimate_visits(&table, &scene);
    }

    let gpu_time = if quads.is_empty() {
        String::from("NA")
    } else {
        format!("{:.2}", totals[4])
    };

    let label = merge.map_or("None", |merge| merge.label);
    frame_times.sort_unstable();
    gpu_times.sort_unstable();

    let p50 = (samples - 1) / 2;
    let p95 = samples - samples / 20 - 1;
    let micros = |duration: Duration| duration.as_secs_f64() * 1e6;

    println!(
        "{layout:?},{count},{scale},{label},{},{},{},{raster_pixels:.0},{visits:.0},{:.2},{:.2},{:.2},{:.2},{:.2},{gpu_time},{:.2},{:.2},{:.2}",
        scene.merge_components.len(),
        scene.render_plan().requirements().instance_batch_count,
        table.byte_len(),
        totals[0],
        totals[1],
        cold_prepare.as_secs_f64() * 1e6,
        totals[2],
        totals[3],
        micros(frame_times[p50]),
        micros(frame_times[p95]),
        micros(gpu_times[p95]),
    );

    black_box(&table);

    Ok(())
}

pub fn run(merge: MergeBenchmark) -> anyhow::Result<()> {
    let smoke = env::args().any(|argument| argument == "--test");

    let samples = if smoke {
        1
    } else {
        env::var("GPUI_MERGE_SAMPLES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(5usize)
            .max(1)
    };

    let context = WgpuContext::new_headless(Some(&WgpuDeviceRequirements {
        features: wgpu::Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))?;

    let adapter = context.adapter.get_info();

    eprintln!(
        "machine={} arch={} os={} adapter={} backend={:?} driver={} {} samples={samples}",
        env::var("HOSTNAME").unwrap_or_default(),
        env::consts::ARCH,
        env::consts::OS,
        adapter.name,
        adapter.backend,
        adapter.driver,
        adapter.driver_info
    );

    let mut renderer = WgpuHeadlessRenderer::with_context(&context)?;

    println!(
        "layout,count,scale,mode,components,draws,source_bytes,raster_pixels,component_visits,record_us,compile_us,cold_prepare_us,prepare_us,frame_wait_us,gpu_us,frame_p50_us,frame_p95_us,gpu_p95_us"
    );

    let workloads = [
        (Layout::Nearby, 0),
        (Layout::Nearby, 2),
        (Layout::Nearby, 8),
        (Layout::Nearby, 32),
        (Layout::Nearby, 128),
        (Layout::Distant, 128),
        (Layout::Chain, 128),
        (Layout::Dense, 32),
        (Layout::Cached, 32),
        (Layout::Drag, 25),
        (Layout::Drag, 100),
        (Layout::Example, 4),
        (Layout::Tiles, 128),
        (Layout::SparseColumn, 128),
        (Layout::Ledge, 2),
    ];

    for scale in [1., 2.] {
        for (layout, count) in workloads {
            if env::var("GPUI_MERGE_LAYOUT").is_ok_and(|selected| selected != format!("{layout:?}"))
            {
                continue;
            }

            let (width, height) = match layout {
                Layout::Drag if count > 25 => (1600., 1880.),
                Layout::Drag => (1280., 820.),
                _ => (1280., 720.),
            };

            let target = size(
                DevicePixels((width * scale) as i32),
                DevicePixels((height * scale) as i32),
            );

            let quads: Vec<_> = (0..count).map(|idx| layout.quad(idx, scale)).collect();
            measure(&mut renderer, layout, &quads, scale, target, samples, None)?;
            measure(
                &mut renderer,
                layout,
                &quads,
                scale,
                target,
                samples,
                Some(&merge),
            )?;
        }
    }

    Ok(())
}
