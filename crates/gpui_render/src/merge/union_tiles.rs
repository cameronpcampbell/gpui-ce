use super::{PreparedUnion, support_box};
use crate::shaders::merge::{MergeCell, UNION_TILE_SIZE};
use gpui::MergeRecord;
use wgsl_rs::std::{Vec2f, Vec4u, max, min, vec2f, vec4u};

const MAX_TILES: usize = 4096;
const MAX_COMPONENT_INDEX_CELLS: usize = 16_384;
pub(super) const MAX_SCENE_INDEX_CELLS: usize = 131_072;

#[derive(Default)]
struct Tile {
    edges: Vec<u32>,
    crossings: Vec<u32>,
    members: Vec<u32>,
    patches: Vec<u32>,
}

struct Grid {
    origin: Vec2f,
    size: [usize; 2],
    tiles: Vec<Tile>,
    references_left: usize,
}

impl Grid {
    fn add(
        &mut self,
        minimum: Vec2f,
        maximum: Vec2f,
        list: fn(&mut Tile) -> &mut Vec<u32>,
        idx: usize,
    ) -> Option<()> {
        let range = |axis, lower: f32, upper: f32| {
            let tile = |value: f32| ((value / UNION_TILE_SIZE) as usize).min(self.size[axis] - 1);

            tile(lower)..tile(upper) + 1
        };

        let minimum = minimum - self.origin;
        let maximum = maximum - self.origin;
        let columns = range(0usize, minimum.x, maximum.x);
        let rows = range(1usize, minimum.y, maximum.y);
        self.references_left = self
            .references_left
            .checked_sub(columns.len() * rows.len())?;

        for row in rows {
            for column in columns.clone() {
                list(&mut self.tiles[row * self.size[0] + column]).push(idx as u32);
            }
        }

        Some(())
    }

    fn pack(self, maximum_cells: usize) -> Option<Vec<MergeCell>> {
        let header_cells = 1 + self.tiles.len() * 2;
        let empty = MergeCell {
            words: vec4u(0, 0, 0, 0),
        };
        let mut cells = vec![empty; header_cells];

        // Each tile stores four pairs of cell offsets and counts. Offsets are
        // relative to this grid's first cell so the renderer can append it later.
        cells[0].words = vec4u(
            self.origin.x.to_bits(),
            self.origin.y.to_bits(),
            self.size[0] as u32,
            self.size[1] as u32,
        );

        for (idx, tile) in self.tiles.into_iter().enumerate() {
            let mut ranges = [0; 8];

            for (range_idx, list) in [tile.edges, tile.crossings, tile.members, tile.patches]
                .into_iter()
                .enumerate()
            {
                if cells.len() + list.len().div_ceil(4) > maximum_cells {
                    return None;
                }

                ranges[range_idx * 2] = cells.len() as u32;
                ranges[range_idx * 2 + 1] = list.len() as u32;

                cells.extend(list.chunks(4).map(|chunk| {
                    let mut words = [0; 4];
                    words[..chunk.len()].copy_from_slice(chunk);

                    MergeCell {
                        words: Vec4u::from_array(words),
                    }
                }));
            }

            cells[1 + idx * 2].words = vec4u(ranges[0], ranges[1], ranges[2], ranges[3]);
            cells[2 + idx * 2].words = vec4u(ranges[4], ranges[5], ranges[6], ranges[7]);
        }

        Some(cells)
    }
}

pub(super) fn prepare(
    union: &PreparedUnion,
    records: &[MergeRecord],
    maximum_cells: usize,
) -> Option<Vec<MergeCell>> {
    if union.segments.len() < 16 {
        return None;
    }

    let maximum_cells = maximum_cells.min(MAX_COMPONENT_INDEX_CELLS);

    let bounds = union
        .raster_bounds
        .iter()
        .copied()
        .reduce(|first, second| first.union(&second))?;
    let origin = vec2f(bounds.origin.x.0, bounds.origin.y.0);
    let size = [bounds.size.width.0, bounds.size.height.0];
    let size = size.map(|length| (length / UNION_TILE_SIZE).ceil() as usize);
    let count = size[0].checked_mul(size[1])?;

    if !(2..=MAX_TILES).contains(&count) || 1 + count * 2 >= maximum_cells {
        return None;
    }

    let mut grid = Grid {
        origin,
        size,
        tiles: (0..count).map(|_| Tile::default()).collect(),
        references_left: (maximum_cells - 1 - count * 2) * 4,
    };

    // Include coverage at tile boundaries and allow for rounding in shader coordinates.
    let padding = vec2f(1.0, 1.0);

    for (idx, segment) in union.segments.iter().enumerate() {
        let minimum = min(segment.start, segment.end);
        let maximum = max(segment.start, segment.end);

        if minimum.y != maximum.y {
            grid.add(
                vec2f(origin.x, minimum.y - padding.y),
                maximum + padding,
                |tile| &mut tile.crossings,
                idx,
            )?;
        }

        let (lower, upper) = segment.coverage_bounds();

        grid.add(
            lower - padding,
            upper + padding,
            |tile| &mut tile.edges,
            idx,
        )?;
    }

    for (idx, record) in records.iter().enumerate() {
        let bounds = record.candidate_bounds;
        let minimum = bounds.minimum.min(&record.source.quad.bounds.origin);
        let minimum = vec2f(minimum.x.0, minimum.y.0);
        let maximum = vec2f(bounds.maximum.x.0, bounds.maximum.y.0);

        grid.add(
            minimum - padding,
            maximum + padding,
            |tile| &mut tile.members,
            idx,
        )?;
    }

    for (patch_idx, &span_idx) in union.patches.iter().enumerate() {
        let vertex = union.spans[span_idx].end;
        let bounds = support_box(vertex, union.corners[union.next[span_idx]]);
        let minimum = vec2f(bounds.origin.x, bounds.origin.y);
        let maximum = minimum + vec2f(bounds.size.width, bounds.size.height);

        grid.add(
            minimum - padding,
            maximum + padding,
            |tile| &mut tile.patches,
            patch_idx,
        )?;
    }

    let full_scan =
        count.saturating_mul(union.segments.len() + records.len() + union.patches.len());
    let indexed_scan = grid
        .tiles
        .iter()
        .map(|tile| {
            tile.edges.len() + tile.crossings.len() + tile.members.len() + tile.patches.len()
        })
        .sum::<usize>();

    if indexed_scan > full_scan - full_scan / 4 {
        return None;
    }

    grid.pack(maximum_cells)
}
