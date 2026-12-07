//! Liquid source preparation and its retained per-source geometry cache.

use crate::merge::{HEADER_CELLS, MergeComponentUpload, pack_corners, pack_segment};
use crate::shaders::merge::{LIQUID_GRID_WORD, MergeCell};
use geometry::PreparedLiquidGeometry;
use gpui::{
    BorderStyle, Corners, Edges, LiquidMergeParameters, MergeComponent, MergeRecord, Quad,
    ScaledPixels, Size,
};
use std::{mem::offset_of, ops::Range};
use wgsl_rs::std::{vec2f, vec4u};

#[path = "geometry.rs"]
mod geometry;

#[path = "liquid_tiles.rs"]
mod tiles;

const _: () = assert!(
    LIQUID_GRID_WORD as usize * size_of::<u32>() == offset_of!(gpui::MergeGpuRecord, padding)
);

#[derive(Default)]
pub(super) struct LiquidState {
    prepared: Vec<Option<CachedSource>>,
    pending_tiles: Vec<(Range<usize>, Vec<MergeCell>)>,
    pending_tile_cells: usize,
}

impl LiquidState {
    pub(super) fn begin_frame(&mut self, source_count: usize) {
        self.prepared.resize_with(source_count, || None);
    }
}

#[derive(PartialEq)]
struct GeometryKey {
    size: Size<ScaledPixels>,
    radii: Corners<ScaledPixels>,
    widths: Edges<ScaledPixels>,
    smoothing: f32,
}

struct CachedSource {
    key: GeometryKey,
    geometry: PreparedLiquidGeometry,
}

impl LiquidState {
    pub(super) fn prepare(
        &mut self,
        component: &MergeComponent,
        records: &[MergeRecord],
        upload: &mut MergeComponentUpload<'_>,
        maximum_bytes: usize,
    ) -> Option<()> {
        if records
            .iter()
            .any(|record| record.source.quad.border_style == BorderStyle::Dashed)
        {
            return None;
        }

        for (record_idx, record) in component.records.clone().zip(records) {
            let parameters = LiquidMergeParameters::from_record(record)?;
            let quad = &record.source.quad;

            if parameters.reach.0 <= 0.0 || !contour_preparation_fits(quad, maximum_bytes) {
                return None;
            }

            let key = GeometryKey {
                size: quad.bounds.size,
                radii: quad.corner_radii,
                widths: quad.border_widths,
                smoothing: quad.corner_smoothing,
            };

            let cached = &mut self.prepared[record_idx];

            if cached.as_ref().is_none_or(|cached| cached.key != key) {
                *cached = Some(CachedSource {
                    key,
                    geometry: PreparedLiquidGeometry::new(quad),
                });
            }

            let prepared = &cached.as_ref().unwrap().geometry;
            let translation = vec2f(quad.bounds.origin.x.0, quad.bounds.origin.y.0);
            let inner_count = prepared.inset_contour.len();
            let outer_count = prepared.outer_contour.len();

            let inner_start = upload.append(
                prepared
                    .inset_contour
                    .iter()
                    .chain(&prepared.outer_contour)
                    .map(|segment| {
                        pack_segment(segment.start + translation, segment.end + translation)
                    }),
            )?;

            let outer_start = inner_start + inner_count as u32;
            let inner_count = if prepared.direct_inset == 0 {
                inner_count as u32
            } else {
                prepared.direct_inset
            };

            let [horizontal, vertical, smoothing, mut powers] =
                pack_corners(prepared.corners, prepared.fill_power);

            powers.words.z = parameters.reach.0.to_bits();
            powers.words.w = parameters.blend_radius.0.to_bits();

            let contours = MergeCell {
                words: vec4u(inner_start, inner_count, outer_start, outer_count as u32),
            };

            let payload_start =
                upload.append([horizontal, vertical, smoothing, powers, contours])?;
            upload.write_source(record.source.raster_bounds, Some(payload_start))?;
        }

        let index_budget = upload
            .remaining_cells()
            .min(tiles::MAX_SCENE_CELLS.saturating_sub(self.pending_tile_cells));

        if let Some(index) = tiles::prepare(records, index_budget) {
            self.pending_tile_cells += index.len();
            self.pending_tiles.push((component.records.clone(), index));
        }

        Some(())
    }

    pub(super) fn append_tile_indices(&mut self, cells: &mut Vec<MergeCell>, maximum_cells: usize) {
        for (records, mut index) in self.pending_tiles.drain(..) {
            let grid_start = cells.len();

            if index.len() > maximum_cells - grid_start {
                continue;
            }

            cells.append(&mut index);

            for source_idx in records {
                let grid_word = LIQUID_GRID_WORD as usize;
                cells[source_idx * HEADER_CELLS + grid_word / 4].words[grid_word % 4] =
                    grid_start as u32;
            }
        }

        self.pending_tile_cells = 0;
    }
}

fn contour_preparation_fits(quad: &Quad, maximum_bytes: usize) -> bool {
    let radii = quad.corner_radii;
    let has_radii = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ]
    .iter()
    .any(|radius| radius.0 > 0.0);

    let needs_contour =
        has_radii && (quad.corner_smoothing > 0.0 || quad.border_widths.any(|width| width.0 > 0.0));

    if !needs_contour {
        return true;
    }

    // Bound contour preparation before float-to-integer conversion or allocation.
    let columns = (f64::from(quad.bounds.size.width.0) * 8.0).ceil() + 3.0;
    let rows = (f64::from(quad.bounds.size.height.0) * 8.0).ceil() + 3.0;

    columns * rows <= (maximum_bytes / std::mem::size_of::<f32>()) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::testing::MERGE_TEST_LOCK;
    use crate::merge::{CELL_BYTES, MergeTable};
    use crate::shaders::{
        common::{Paint, paint_color, premultiply, prepare_paint},
        merge::{
            MERGE_CELLS, MERGE_RECORD_CELLS, liquid_component_material, liquid_distances,
            liquid_geometry, liquid_members_at, liquid_paint, merge_float, merge_quad,
            merge_source, merge_word, sample_liquid_fields,
        },
    };
    use gpui::{Bounds, ContentMask, MergePhase, Scene, point, prepare_liquid_merge_box, size};
    use wgsl_rs::std::{RuntimeArray, Vec2f, vec2u};

    fn quad(source_idx: usize) -> Quad {
        Quad {
            bounds: Bounds::new(
                point(ScaledPixels(source_idx as f32 * 2.0), ScaledPixels(10.0)),
                size(ScaledPixels(24.0), ScaledPixels(20.0)),
            ),
            content_mask: ContentMask {
                bounds: Bounds::new(
                    point(ScaledPixels(-100.0), ScaledPixels(-100.0)),
                    size(ScaledPixels(2000.0), ScaledPixels(2000.0)),
                ),
                ..Default::default()
            },
            background: gpui::rgb(0x5599ff).into(),
            border_color: gpui::rgba(0xff000080).into(),
            border_widths: Edges {
                right: ScaledPixels(if source_idx == 0 { 3.0 } else { 2.0 }),
                ..Edges::all(ScaledPixels(2.0))
            },
            corner_radii: Corners::all(ScaledPixels(5.0)),
            corner_smoothing: if source_idx.is_multiple_of(2) {
                0.6
            } else {
                0.0
            },
            ..Default::default()
        }
    }

    fn scene(quads: impl IntoIterator<Item = Quad>) -> Scene {
        let mut scene = Scene::default();

        for (source_idx, quad) in quads.into_iter().enumerate() {
            let member = scene
                .register_liquid_box(quad, ScaledPixels(source_idx as f32), ScaledPixels(24.0))
                .unwrap();

            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
        }

        scene.finish();

        scene
    }

    fn assert_paints(source_idx: u32, source: Quad, position: Vec2f) {
        for (border, background) in [(false, source.background), (true, source.border_color)] {
            let paint = Paint::new(background.into(), source.bounds.into());
            let expected = premultiply(paint_color(paint, position, prepare_paint(paint)), 1.0);

            assert_eq!(liquid_paint(source_idx, position, border), expected);
        }
    }

    #[test]
    fn packed_headers_paints_and_complete_component_limits() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();
        let mut scene = scene((0..40).map(quad));
        let mut table = MergeTable::default();
        table.prepare(&scene, 16 * 1024 * 1024);
        assert_eq!(scene.merge_components.len(), 1);
        assert!(!table.falls_back(39));

        MERGE_CELLS.set(RuntimeArray {
            data: table.cells.clone(),
        });

        for source_idx in [0, 1, 39] {
            let decoded = merge_source(source_idx);
            let source = scene.merge_records[source_idx as usize].source.quad;
            let quad = merge_quad(source_idx);
            assert_eq!(decoded.component_start, 0);
            assert_eq!(decoded.component_count, 40);
            assert_eq!(merge_float(decoded.payload_start, 15), source_idx as f32);
            assert_eq!(liquid_geometry(source_idx).reach, 24.0);
            assert_eq!(quad.bounds.origin.x, source.bounds.origin.x.0);
            assert_eq!(quad.bounds.origin.y, source.bounds.origin.y.0);

            for position in [vec2f(-2.0, 8.0), vec2f(20.0, 16.0), vec2f(90.0, 35.0)] {
                assert_paints(source_idx, source, position);
            }
        }

        let capacity = table.cells.capacity();
        table.prepare(&scene, 16 * 1024 * 1024);
        assert_eq!(table.cells.capacity(), capacity);
        assert_eq!(table.byte_len(), table.cells.len() * 16);

        for maximum in [
            scene.merge_records.len() * MERGE_RECORD_CELLS as usize * 16,
            0,
        ] {
            table.prepare(&scene, maximum);
            assert!((0..40).all(|source_idx| table.falls_back(source_idx)));
            assert!(table.cells.is_empty());
        }

        scene.merge_records[0].source.quad.bounds.size.width = ScaledPixels(f32::MAX);
        table.prepare(&scene, 16 * 1024 * 1024);
        assert!(table.cells.is_empty());
        assert!((0..40).all(|source_idx| table.falls_back(source_idx)));
        table.prepare(&Scene::default(), 0);
        assert!(table.cells.is_empty());
    }

    #[test]
    fn tile_ranges_preserve_fields_and_materials_at_boundaries_and_under_budget_pressure() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();

        let mut scene = scene((0..13).map(|source_idx| {
            let mut quad = quad(source_idx);
            quad.bounds.origin.x = ScaledPixels(source_idx as f32 * 32.0 - 32.25);
            quad.background = gpui::rgba(0x5599ff80).into();

            if source_idx == 12 {
                quad.bounds.origin.y = ScaledPixels(512.0);
            }

            quad
        }));

        assert_eq!(scene.merge_components.len(), 2);
        let mut table = MergeTable::default();
        table.prepare(&scene, 16 * 1024 * 1024);

        MERGE_CELLS.set(RuntimeArray {
            data: table.cells.clone(),
        });

        let grid = merge_word(0, LIQUID_GRID_WORD) as usize;
        assert!(grid > 0);
        let emitter = merge_source(0);
        let full = vec2u(0, emitter.component_count);
        assert_eq!(liquid_members_at(0, full.y, vec2f(-1000.0, 32.0)), full);

        for x in (-2..=12).map(|tile| tile as f32 * 32.0) {
            for offset in [-0.5, 0.0, 0.5] {
                for y in [9.5, 10.0, 12.5, 16.5] {
                    let position = vec2f(x + offset, y);
                    let members = liquid_members_at(0, full.y, position);

                    let sample = |members| {
                        let fields = sample_liquid_fields(
                            emitter.component_start,
                            members,
                            0,
                            position,
                            true,
                        );

                        let material = [false, true].map(|border| {
                            liquid_component_material(
                                emitter.component_start,
                                members,
                                fields.owner,
                                position,
                                fields,
                                border,
                            )
                        });

                        (fields.fields, fields.owner, fields.active_count, material)
                    };

                    assert_eq!(sample(members), sample(full), "position {position:?}");
                }
            }
        }

        for record in &mut scene.merge_records {
            let quad = &mut record.source.quad;
            quad.corner_radii = Corners::default();
            quad.corner_smoothing = 0.0;
            quad.border_widths = Edges::default();
        }

        let grid = scene.merge_records.len() * (HEADER_CELLS + 5);
        table.prepare(&scene, grid * CELL_BYTES);
        assert_eq!(table.cells.len(), grid);
        assert!((0..13).all(|source_idx| !table.falls_back(source_idx)));
        assert_eq!(table.cells[HEADER_CELLS - 1].words.w, 0);
    }

    #[test]
    fn movement_and_paint_changes_reuse_geometry_and_upload_current_values() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();
        let mut scene = scene([quad(0)]);
        let mut table = MergeTable::default();
        table.prepare(&scene, 16 * 1024 * 1024);

        let contour = &table.liquid.prepared[0]
            .as_ref()
            .unwrap()
            .geometry
            .inset_contour;
        assert!(!contour.is_empty());
        let contour = contour.as_ptr();

        let positions = [vec2f(12.0, 5.0), vec2f(20.0, 15.0), vec2f(30.0, 25.0)];

        MERGE_CELLS.set(RuntimeArray {
            data: table.cells.clone(),
        });

        let distances =
            positions.map(|position| liquid_distances(liquid_geometry(0), position, true));
        let record = &mut scene.merge_records[0];
        let source = &mut record.source;
        source.quad.bounds.origin.x += ScaledPixels(13.25);
        source.quad.bounds.origin.y += ScaledPixels(-2.5);
        source.quad.background = gpui::rgb(0x44ff88).into();
        source.quad.border_color = gpui::rgb(0xff8800).into();
        let (_, options) =
            prepare_liquid_merge_box(source.quad, ScaledPixels(32.0), ScaledPixels(24.0));
        record.parameters = options.parameters;
        table.prepare(&scene, 16 * 1024 * 1024);

        let prepared = table.liquid.prepared[0].as_ref().unwrap();
        assert_eq!(prepared.geometry.inset_contour.as_ptr(), contour);

        MERGE_CELLS.set(RuntimeArray { data: table.cells });
        let decoded = merge_source(0);
        assert_eq!(merge_float(decoded.payload_start, 15), 32.0);
        assert_eq!(merge_quad(0).bounds.origin, vec2f(13.25, 7.5));

        assert_paints(0, scene.merge_records[0].source.quad, vec2f(25.0, 15.0));

        for (position, expected) in positions.into_iter().zip(distances) {
            let actual = liquid_distances(liquid_geometry(0), position + vec2f(13.25, -2.5), true);
            assert!((actual.x - expected.x).abs() < 0.0001);
            assert!((actual.y - expected.y).abs() < 0.0001);
        }
    }

    #[test]
    fn example_sized_sources_need_only_fixed_payloads() {
        for scale in [1.0, 2.0] {
            for smoothing in [0.0, 0.6, 1.0] {
                let scene = scene(
                    [
                        (180.0, 55.0, 155.0, 125.0, 1.0),
                        (344.0, 65.0, 155.0, 125.0, 8.0),
                        (24.0, 350.0, 350.0, 130.0, 4.0),
                        (234.0, 380.0, 180.0, 80.0, 8.0),
                    ]
                    .map(|(x, y, width, height, border)| Quad {
                        bounds: Bounds::new(
                            point(ScaledPixels(x * scale), ScaledPixels(y * scale)),
                            size(ScaledPixels(width * scale), ScaledPixels(height * scale)),
                        ),
                        border_widths: Edges::all(ScaledPixels(border * scale)),
                        corner_radii: Corners::all(ScaledPixels(32.0 * scale)),
                        corner_smoothing: smoothing,
                        ..quad(0)
                    }),
                );

                let mut table = MergeTable::default();
                table.prepare(&scene, 128 * 1024 * 1024);
                assert_eq!(scene.merge_components.len(), 2);
                assert_eq!(table.cells.len(), 4 * (MERGE_RECORD_CELLS as usize + 5));
                assert!((0..4).all(|source_idx| !table.falls_back(source_idx)));
            }
        }
    }
}
