//! Packed merge uploads shared by the native and downlevel renderers.

use crate::shaders::{
    corner_smoothing::PreparedCorners,
    interface::{bytes_of, slice_as_bytes},
    merge::{
        MERGE_BEHAVIOR_WORD, MERGE_BORDER_ORDER_WORD, MERGE_COMPONENT_START_WORD,
        MERGE_PAYLOAD_START_WORD, MERGE_RASTER_BOUNDS_WORD, MERGE_RECORD_CELLS, MergeCell,
    },
};
use gpui::{
    Bounds, LIQUID_MERGE_BEHAVIOR, MergeComponent, MergeGpuRecord, MergeRecord, ScaledPixels,
    Scene, UNION_MERGE_BEHAVIOR,
};
use std::mem::offset_of;
use wgsl_rs::std::{Vec2f, Vec4f, Vec4u, bitcast_vec4u, vec4f, vec4u};

mod liquid;
mod union;

const CELL_BYTES: usize = size_of::<MergeCell>();
const HEADER_CELLS: usize = MERGE_RECORD_CELLS as usize;
const _: () = {
    assert!(HEADER_CELLS * CELL_BYTES == size_of::<MergeGpuRecord>());
    assert!(offset_of!(MergeGpuRecord, quad) == 0);
    assert!(offset_of!(MergeGpuRecord, raster_bounds) == MERGE_RASTER_BOUNDS_WORD as usize * 4);
    assert!(offset_of!(MergeGpuRecord, component_start) == MERGE_COMPONENT_START_WORD as usize * 4);
    assert!(
        offset_of!(MergeGpuRecord, component_count)
            == (MERGE_COMPONENT_START_WORD + 1) as usize * 4
    );
    assert!(offset_of!(MergeGpuRecord, behavior) == MERGE_BEHAVIOR_WORD as usize * 4);
    assert!(offset_of!(MergeGpuRecord, payload_start) == MERGE_PAYLOAD_START_WORD as usize * 4);
    assert!(offset_of!(MergeGpuRecord, border_order) == MERGE_BORDER_ORDER_WORD as usize * 4);
};

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

/// A retained whole-scene table. Addresses remain relative to the whole scene.
#[derive(Default)]
pub struct MergeTable {
    /// Numeric cells uploaded at binding zero. All indices are table-relative.
    pub cells: Vec<MergeCell>,
    fallback: Vec<bool>,
    liquid: liquid::LiquidState,
    union: union::PreparedUnion,
    #[cfg(feature = "test-support")]
    liquid_tiles_disabled_for_test: bool,
}

impl MergeTable {
    #[cfg(feature = "test-support")]
    pub fn disable_liquid_tiles_for_test(&mut self, disabled: bool) {
        self.liquid_tiles_disabled_for_test = disabled;
    }

    /// Prepares supported components and retains ordinary decoration for the rest.
    pub fn prepare(&mut self, scene: &Scene, maximum_bytes: usize) {
        let mut liquid = std::mem::take(&mut self.liquid);
        let mut union = std::mem::take(&mut self.union);
        liquid.begin_frame(scene.merge_records.len());

        self.prepare_with(
            scene,
            maximum_bytes,
            |component, records, upload| match component.behavior {
                LIQUID_MERGE_BEHAVIOR => liquid.prepare(component, records, upload, maximum_bytes),
                UNION_MERGE_BEHAVIOR => union.pack(component, records, upload),
                _ => None,
            },
        );

        let maximum_cells = (maximum_bytes / CELL_BYTES).min(u32::MAX as usize);
        union.append_tile_indices(&mut self.cells, maximum_cells);
        #[cfg(feature = "test-support")]
        let maximum_cells = if self.liquid_tiles_disabled_for_test {
            self.cells.len()
        } else {
            maximum_cells
        };

        liquid.append_tile_indices(&mut self.cells, maximum_cells);

        self.liquid = liquid;
        self.union = union;
    }

    /// Prepares the whole-scene upload, keeping source indices stable across fallback.
    /// The callback returns `None` for any component it cannot prepare in full.
    pub fn prepare_with(
        &mut self,
        scene: &Scene,
        maximum_bytes: usize,
        mut prepare: impl FnMut(
            &MergeComponent,
            &[MergeRecord],
            &mut MergeComponentUpload<'_>,
        ) -> Option<()>,
    ) {
        self.cells.clear();
        self.fallback.clear();
        self.fallback.resize(scene.merge_records.len(), true);
        let maximum_cells = (maximum_bytes / CELL_BYTES).min(u32::MAX as usize);
        let header_cells = scene.merge_records.len().saturating_mul(HEADER_CELLS);

        if header_cells > maximum_cells {
            return;
        }

        let empty = MergeCell {
            words: vec4u(0, 0, 0, 0),
        };

        self.cells.resize(header_cells, empty);

        for component in &scene.merge_components {
            let records = &scene.merge_records[component.records.clone()];
            let payload_start = self.cells.len();

            let mut upload = MergeComponentUpload {
                cells: &mut self.cells,
                component,
                records,
                maximum_cells,
                payload_start,
                written: 0,
            };

            if prepare(component, records, &mut upload).is_some() && upload.written == records.len()
            {
                self.fallback[component.records.clone()].fill(false);

                continue;
            }

            let written = upload.written;
            let header_start = component.records.start * HEADER_CELLS;
            let header_end = header_start + written * HEADER_CELLS;
            self.cells.truncate(payload_start);
            self.cells[header_start..header_end].fill(empty);
        }

        if self.fallback.iter().all(|fallback| *fallback) {
            self.cells.clear();
        }
    }

    /// Whether a source's entire component uses ordinary decoration.
    pub fn falls_back(&self, source_idx: usize) -> bool {
        self.fallback[source_idx]
    }

    /// Bytes reserved and uploaded for this frame.
    pub fn byte_len(&self) -> usize {
        slice_as_bytes(&self.cells).len()
    }
}

/// Bounded writer for one component's source headers and behavior data.
pub struct MergeComponentUpload<'a> {
    cells: &'a mut Vec<MergeCell>,
    component: &'a MergeComponent,
    records: &'a [MergeRecord],
    maximum_cells: usize,
    payload_start: usize,
    written: usize,
}

impl MergeComponentUpload<'_> {
    fn position(&self) -> usize {
        self.cells.len()
    }

    /// Cells still available for payload data in the whole-scene upload.
    pub fn remaining_cells(&self) -> usize {
        self.maximum_cells - self.cells.len()
    }

    /// Appends payload data and returns its absolute cell index if it fits.
    pub fn append(&mut self, cells: impl IntoIterator<Item = MergeCell>) -> Option<u32> {
        let mut cells = cells.into_iter().fuse();
        let remaining = self.remaining_cells();

        if cells.size_hint().0 > remaining {
            return None;
        }

        let start = self.cells.len();
        self.cells.extend(cells.by_ref().take(remaining));

        if cells.next().is_some() {
            self.cells.truncate(start);

            return None;
        }

        Some(start as u32)
    }

    /// Writes the next source header in component order. A payload index must
    /// point to a cell already written by this component.
    pub fn write_source(
        &mut self,
        raster_bounds: Bounds<ScaledPixels>,
        payload_start: Option<u32>,
    ) -> Option<()> {
        let record = self.records.get(self.written)?;

        if payload_start
            .is_some_and(|idx| !(self.payload_start..self.cells.len()).contains(&(idx as usize)))
        {
            return None;
        }

        let header = MergeGpuRecord {
            quad: record.source.quad,
            raster_bounds,
            component_start: self.component.records.start as u32,
            component_count: self.records.len() as u32,
            behavior: self.component.behavior.0,
            payload_start: payload_start.unwrap_or(0),
            border_order: record.border_order,
            padding: 0,
        };

        let record_idx = self.component.records.start + self.written;
        let start = record_idx * HEADER_CELLS;
        let cells = &mut self.cells[start..start + HEADER_CELLS];

        for (cell, chunk) in cells
            .iter_mut()
            .zip(bytes_of(&header).as_chunks::<CELL_BYTES>().0)
        {
            let words: [[u8; 4]; 4] = chunk.as_chunks::<4>().0.try_into().unwrap();
            cell.words = Vec4u::from_array(words.map(u32::from_ne_bytes));
        }

        self.written += 1;

        Some(())
    }
}

fn pack_floats(value: Vec4f) -> MergeCell {
    MergeCell {
        words: bitcast_vec4u(value),
    }
}

fn pack_segment(start: Vec2f, end: Vec2f) -> MergeCell {
    pack_floats(vec4f(start.x, start.y, end.x, end.y))
}

fn pack_corners(corners: PreparedCorners, fill_power: f32) -> [MergeCell; 4] {
    [
        pack_floats(corners.horizontal_reaches),
        pack_floats(corners.vertical_reaches),
        pack_floats(corners.smoothing_factors),
        pack_floats(vec4f(corners.superellipse_power, fill_power, 0.0, 0.0)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::testing::MERGE_TEST_LOCK;
    use crate::shaders::merge::{
        MERGE_BEHAVIOR_LIQUID, MERGE_BEHAVIOR_UNION, MERGE_CELLS, merge_source, merge_word,
    };
    use gpui::{
        BorderStyle, ContentMask, MergeBehaviorId, MergePhase, MergeSourceOptions, Quad,
        ScaledMergeBox, point, rgb, size,
    };
    use wgsl_rs::std::RuntimeArray;

    fn scene_with_two_components() -> Scene {
        let mut scene = Scene::default();
        let options = MergeSourceOptions {
            behavior: MergeBehaviorId(7),
            ..Default::default()
        };

        for x in [0.0, 12.0, 200.0, 212.0] {
            let quad = Quad {
                bounds: Bounds::new(
                    point(ScaledPixels(x), ScaledPixels(0.0)),
                    size(ScaledPixels(20.0), ScaledPixels(20.0)),
                ),
                content_mask: ContentMask {
                    bounds: Bounds::new(
                        point(ScaledPixels(-100.0), ScaledPixels(-100.0)),
                        size(ScaledPixels(400.0), ScaledPixels(400.0)),
                    ),
                    ..Default::default()
                },
                background: rgb(0xff0000).into(),
                ..Default::default()
            };

            let member = scene
                .register_merge_box_with_options(
                    ScaledMergeBox {
                        quad,
                        raster_bounds: quad.bounds.dilate(ScaledPixels(25.0)),
                    },
                    options.clone(),
                )
                .unwrap();

            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
        }

        scene.finish();
        assert_eq!(scene.merge_components.len(), 2);

        scene
    }

    #[test]
    fn mixed_behaviors_prepare_and_fall_back_as_complete_components() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();
        let mut scene = Scene::default();

        let quad = Quad {
            bounds: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(20.0), ScaledPixels(20.0)),
            ),
            content_mask: ContentMask {
                bounds: Bounds::new(
                    point(ScaledPixels(-100.0), ScaledPixels(-100.0)),
                    size(ScaledPixels(400.0), ScaledPixels(400.0)),
                ),
                ..Default::default()
            },
            background: rgb(0xff0000).into(),
            ..Default::default()
        };

        for (behavior, offset, style) in [
            (UNION_MERGE_BEHAVIOR, 0.0, BorderStyle::Dashed),
            (LIQUID_MERGE_BEHAVIOR, 0.0, BorderStyle::Solid),
            (LIQUID_MERGE_BEHAVIOR, 200.0, BorderStyle::Dashed),
            (LIQUID_MERGE_BEHAVIOR, 212.0, BorderStyle::Solid),
            (MergeBehaviorId::default(), 0.0, BorderStyle::Solid),
        ] {
            let mut quad = quad;
            quad.bounds.origin.x = ScaledPixels(offset);
            quad.border_style = style;

            let member = match behavior {
                UNION_MERGE_BEHAVIOR => scene.register_union_box(quad, quad.bounds.into()),
                LIQUID_MERGE_BEHAVIOR => {
                    scene.register_liquid_box(quad, ScaledPixels(8.0), ScaledPixels(24.0))
                }
                _ => scene.register_merge_box(ScaledMergeBox {
                    quad,
                    raster_bounds: quad.bounds,
                }),
            }
            .unwrap();

            scene.paint_merge_phase(member, MergePhase::Fill);
            scene.paint_merge_phase(member, MergePhase::Border);
        }

        scene.finish();
        assert_eq!(scene.merge_components.len(), 4);
        let mut table = MergeTable::default();
        table.prepare(&scene, 1024 * 1024);
        assert!(!table.cells.is_empty());
        assert!(!table.falls_back(0));
        assert!(!table.falls_back(1));
        assert!(table.falls_back(2));
        assert!(table.falls_back(3));
        assert!(table.falls_back(4));
        MERGE_CELLS.set(RuntimeArray { data: table.cells });
        assert_eq!(merge_source(0).behavior, MERGE_BEHAVIOR_UNION);
        assert_eq!(merge_source(1).behavior, MERGE_BEHAVIOR_LIQUID);
    }

    #[test]
    fn unavailable_behaviors_fall_back_as_complete_components() {
        let mut scene = scene_with_two_components();
        let mut table = MergeTable::default();
        let header_bytes = scene.merge_records.len() * size_of::<MergeGpuRecord>();

        for maximum_bytes in [header_bytes, usize::MAX] {
            table.prepare(&scene, maximum_bytes);
            assert!(table.cells.is_empty(), "limit: {maximum_bytes}");
            assert!(
                (0..4).all(|idx| table.falls_back(idx)),
                "limit: {maximum_bytes}"
            );
        }

        scene.clear();
        scene.finish();
        table.prepare(&scene, 4096);
        assert!(table.cells.is_empty());
        assert!(table.fallback.is_empty());
    }

    #[test]
    fn component_upload_rolls_back_partial_writes_and_keeps_source_indices() {
        let _guard = MERGE_TEST_LOCK.lock().unwrap();
        let scene = scene_with_two_components();
        let mut table = MergeTable::default();
        let header_cells = scene.merge_records.len() * HEADER_CELLS;
        let header_bytes = header_cells * CELL_BYTES;

        table.prepare_with(&scene, header_bytes - 1, |_, _, _| {
            panic!("source headers did not fit")
        });

        assert_eq!(table.byte_len(), 0);
        assert!((0..4).all(|idx| table.falls_back(idx)));

        table.prepare_with(
            &scene,
            header_bytes + CELL_BYTES,
            |component, records, upload| {
                let marker = MergeCell {
                    words: vec4u(component.records.start as u32 + 1, 0, 0, 0),
                };

                assert!(
                    upload
                        .append([marker; 2].into_iter().filter(|_| true))
                        .is_none()
                );

                let payload_start = upload.append([marker])?;
                assert_eq!(payload_start as usize, header_cells);
                upload.write_source(records[0].source.raster_bounds, Some(payload_start))?;

                if component.records.start == 0 {
                    upload.append([marker])?;
                }

                upload.write_source(records[1].source.raster_bounds, Some(payload_start))
            },
        );

        assert_eq!(table.byte_len(), header_bytes + CELL_BYTES);
        assert!((0..2).all(|idx| table.falls_back(idx)));
        assert!((2..4).all(|idx| !table.falls_back(idx)));
        MERGE_CELLS.set(RuntimeArray { data: table.cells });
        assert_eq!(merge_source(0).component_count, 0);

        for idx in 2..4 {
            let decoded = merge_source(idx);
            assert_eq!(decoded.component_start, 2);
            assert_eq!(decoded.component_count, 2);
            assert_eq!(decoded.behavior, scene.merge_components[1].behavior.0);
            assert_eq!(
                decoded.border_order,
                scene.merge_records[idx as usize].border_order
            );
            assert_eq!(decoded.payload_start as usize, header_cells);
            assert_eq!(merge_word(decoded.payload_start, 0), 3);
        }
    }
}
