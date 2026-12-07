//! Optional tile lists for finite-reach Liquid sources.

use crate::shaders::merge::{LIQUID_TILE_SIZE, MergeCell};
use gpui::{LiquidMergeParameters, MergeRecord};
use wgsl_rs::std::vec4u;

const MIN_MEMBERS: usize = 8;
const MAX_TILES: usize = 16_384;
const MAX_COMPONENT_CELLS: usize = 65_536;
pub(super) const MAX_SCENE_CELLS: usize = 131_072;

// Within this coordinate range, one device pixel covers the rounding error in
// both the shader's reach test and its tile lookup.
const MAX_COORDINATE: f32 = 1_048_576.0;

struct TileBounds {
    minimum: [i32; 2],
    maximum: [i32; 2],
}

impl TileBounds {
    fn for_record(record: &MergeRecord) -> Option<Self> {
        let bounds = record.source.quad.bounds;
        let reach = LiquidMergeParameters::from_record(record)?.reach.0;
        let origin = [bounds.origin.x.0, bounds.origin.y.0];
        let size = [bounds.size.width.0, bounds.size.height.0];

        if size.into_iter().any(|value| value < 0.0)
            || origin
                .into_iter()
                .chain(size)
                .chain([reach])
                .any(|value| !(value.abs() <= MAX_COORDINATE))
        {
            return None;
        }

        let minimum = origin.map(|coord| coord - reach - 1.0);

        let maximum = [
            origin[0] + size[0] + reach + 1.0,
            origin[1] + size[1] + reach + 1.0,
        ];

        let tile = |coord: f32| (coord / LIQUID_TILE_SIZE).floor() as i32;

        Some(Self {
            minimum: minimum.map(tile),
            maximum: maximum.map(tile),
        })
    }

    fn indices(&self, origin: [i32; 2], columns: usize) -> impl Iterator<Item = usize> + '_ {
        let first = (self.minimum[0] - origin[0]) as usize;
        let last = (self.maximum[0] - origin[0]) as usize;

        (self.minimum[1]..=self.maximum[1]).flat_map(move |row| {
            let offset = 1 + (row - origin[1]) as usize * columns;

            offset + first..=offset + last
        })
    }
}

pub(super) fn prepare(records: &[MergeRecord], maximum_cells: usize) -> Option<Vec<MergeCell>> {
    if records.len() < MIN_MEMBERS {
        return None;
    }

    let maximum_cells = maximum_cells.min(MAX_COMPONENT_CELLS);
    let mut origin = [i32::MAX; 2];
    let mut end = [i32::MIN; 2];
    let mut supports = Vec::with_capacity(records.len());

    for record in records {
        let bounds = TileBounds::for_record(record)?;

        for axis in 0..2 {
            origin[axis] = origin[axis].min(bounds.minimum[axis]);
            end[axis] = end[axis].max(bounds.maximum[axis]);
        }

        supports.push(bounds);
    }

    let columns = (end[0] - origin[0] + 1) as usize;
    let rows = (end[1] - origin[1] + 1) as usize;
    let count = columns.checked_mul(rows)?;

    if !(2..=MAX_TILES).contains(&count) || count + 1 >= maximum_cells {
        return None;
    }

    let empty = MergeCell {
        words: vec4u(0, 0, 0, 0),
    };

    let mut cells = vec![empty; count + 1];

    cells[0].words = vec4u(
        (origin[0] as f32 * LIQUID_TILE_SIZE).to_bits(),
        (origin[1] as f32 * LIQUID_TILE_SIZE).to_bits(),
        columns as u32,
        rows as u32,
    );

    let mut references_left = (maximum_cells - cells.len()) * 4;

    for bounds in &supports {
        let width = (bounds.maximum[0] - bounds.minimum[0] + 1) as usize;
        let height = (bounds.maximum[1] - bounds.minimum[1] + 1) as usize;
        references_left = references_left.checked_sub(width * height)?;

        for tile_idx in bounds.indices(origin, columns) {
            cells[tile_idx].words.y += 1;
        }
    }

    let mut full_visits = 0u64;
    let mut indexed_visits = 0u64;
    let mut next_cell = cells.len();

    for tile in &mut cells[1..] {
        let members = tile.words.y as usize;
        // Use support overlap as a proxy for overdraw. Empty tiles add no visits.
        full_visits += members as u64 * records.len() as u64;
        indexed_visits += members as u64 * members as u64;
        tile.words.x = next_cell as u32;
        next_cell += members.div_ceil(4);
    }

    if next_cell > maximum_cells || indexed_visits > full_visits - full_visits / 4 {
        return None;
    }

    cells.resize(next_cell, empty);

    for (source_idx, bounds) in supports.iter().enumerate() {
        for tile_idx in bounds.indices(origin, columns) {
            let tile = &mut cells[tile_idx].words;
            let list_idx = tile.z as usize;
            let cell_idx = tile.x as usize + list_idx / 4;
            tile.z += 1;

            cells[cell_idx].words[list_idx % 4] = source_idx as u32;
        }
    }

    Some(cells)
}
