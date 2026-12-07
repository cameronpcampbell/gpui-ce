//! Shared merge table decoding and decoration entry points.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::corner_smoothing::*;
    use super::super::quad::*;
    use wgsl_rs::std::*;

    // Source headers share one packed table at group 1, binding 0 on every transport.
    pub const MERGE_RECORD_CELLS: u32 = 18u32;
    pub const MERGE_BOUNDS_WORD: u32 = 4u32;
    pub const MERGE_BORDER_WIDTHS_WORD: u32 = 56u32;
    pub const MERGE_RASTER_BOUNDS_WORD: u32 = 62u32;
    pub const MERGE_COMPONENT_START_WORD: u32 = 66u32;
    pub const MERGE_BEHAVIOR_WORD: u32 = 68u32;
    pub const MERGE_PAYLOAD_START_WORD: u32 = 69u32;
    pub const MERGE_BORDER_ORDER_WORD: u32 = 70u32;

    #[repr(C)]
    #[derive(Clone, Copy, Wgsl)]
    pub struct MergeCell {
        pub words: Vec4u,
    }

    storage!(group(1), binding(0), MERGE_CELLS: RuntimeArray<MergeCell>);

    // Keep Quad separate so packed merge decoding fits WebGL2's struct nesting limit.
    #[derive(Clone, Copy, Wgsl)]
    pub struct MergeSource {
        pub source_idx: u32,
        pub raster_bounds: Bounds,
        pub component_start: u32,
        pub component_count: u32,
        pub behavior: u32,
        pub payload_start: u32,
        pub border_order: u32,
    }

    pub fn merge_word(base: u32, word: u32) -> u32 {
        let cell_idx = base + word / 4u32;

        return get!(MERGE_CELLS)[cell_idx as usize].words[word % 4u32];
    }

    pub fn merge_range_item(range: Vec2u, idx: u32) -> u32 {
        if range.x == 0u32 {
            return idx;
        }

        return merge_word(range.x, idx);
    }

    pub fn merge_float(base: u32, word: u32) -> f32 {
        return bitcast_f32(merge_word(base, word));
    }

    pub fn merge_vector(base: u32, word: u32) -> Vec4f {
        return vec4f(
            merge_float(base, word),
            merge_float(base, word + 1u32),
            merge_float(base, word + 2u32),
            merge_float(base, word + 3u32),
        );
    }

    pub fn merge_hsla(base: u32, word: u32) -> Hsla {
        let value = merge_vector(base, word);

        return Hsla {
            h: value.x,
            s: value.y,
            l: value.z,
            a: value.w,
        };
    }

    pub fn merge_bounds(base: u32, word: u32) -> Bounds {
        let value = merge_vector(base, word);

        return Bounds {
            origin: value.xy(),
            size: value.zw(),
        };
    }

    pub fn merge_background(base: u32, word: u32) -> Background {
        let tag = merge_word(base, word);
        let mut background_tag = BackgroundTag::Solid;

        if tag == 1u32 {
            background_tag = BackgroundTag::LinearGradient;
        } else if tag == 2u32 {
            background_tag = BackgroundTag::PatternSlash;
        } else if tag == 3u32 {
            background_tag = BackgroundTag::Checkerboard;
        }

        let mut color_space = ColorSpace::Srgb;

        if merge_word(base, word + 1u32) == 1u32 {
            color_space = ColorSpace::Oklab;
        }

        return Background {
            tag: background_tag,
            color_space,
            solid: merge_hsla(base, word + 2u32),
            gradient_angle_or_pattern_height: merge_float(base, word + 6u32),
            colors: [
                LinearColorStop {
                    color: merge_hsla(base, word + 7u32),
                    percentage: merge_float(base, word + 11u32),
                },
                LinearColorStop {
                    color: merge_hsla(base, word + 12u32),
                    percentage: merge_float(base, word + 16u32),
                },
            ],
            padding: 0u32,
        };
    }

    pub fn merge_component(base: u32) -> Vec2u {
        return vec2u(
            merge_word(base, MERGE_COMPONENT_START_WORD),
            merge_word(base, MERGE_COMPONENT_START_WORD + 1u32),
        );
    }

    pub fn merge_content_mask(base: u32) -> ContentMask {
        let bounds = merge_bounds(base, 8u32);
        let fade = merge_vector(base, 12u32);

        return ContentMask {
            bounds,
            fade_out: Edges {
                top: fade.x,
                right: fade.y,
                bottom: fade.z,
                left: fade.w,
            },
        };
    }

    pub fn merge_source(source_idx: u32) -> MergeSource {
        let base = source_idx * MERGE_RECORD_CELLS;

        return MergeSource {
            source_idx,
            raster_bounds: merge_bounds(base, MERGE_RASTER_BOUNDS_WORD),
            component_start: merge_word(base, MERGE_COMPONENT_START_WORD),
            component_count: merge_word(base, MERGE_COMPONENT_START_WORD + 1u32),
            behavior: merge_word(base, MERGE_BEHAVIOR_WORD),
            payload_start: merge_word(base, MERGE_PAYLOAD_START_WORD),
            border_order: merge_word(base, MERGE_BORDER_ORDER_WORD),
        };
    }

    pub fn merge_quad(source_idx: u32) -> Quad {
        let base = source_idx * MERGE_RECORD_CELLS;
        let bounds = merge_bounds(base, MERGE_BOUNDS_WORD);
        let radii = merge_vector(base, 52u32);
        let widths = merge_vector(base, MERGE_BORDER_WIDTHS_WORD);

        let mut border_style = BorderStyle::Solid;

        if merge_word(base, 1u32) == 1u32 {
            border_style = BorderStyle::Dashed;
        }

        return Quad {
            order: 0u32,
            border_style,
            border_dashed_length: merge_float(base, 2u32),
            border_dashed_gap: merge_float(base, 3u32),
            bounds,
            content_mask: merge_content_mask(base),
            background: merge_background(base, 16u32),
            border_color: merge_background(base, 34u32),
            corner_radii: Corners {
                top_left: radii.x,
                top_right: radii.y,
                bottom_right: radii.z,
                bottom_left: radii.w,
            },
            border_widths: Edges {
                top: widths.x,
                right: widths.y,
                bottom: widths.z,
                left: widths.w,
            },
            corner_smoothing: merge_float(base, 60u32),
            padding: 0u32,
        };
    }

    pub fn merge_corners(source: MergeSource) -> PreparedCorners {
        return merge_corners_at(source.payload_start);
    }

    pub fn merge_corners_at(base: u32) -> PreparedCorners {
        return PreparedCorners {
            horizontal_reaches: merge_vector(base, 0u32),
            vertical_reaches: merge_vector(base, 4u32),
            smoothing_factors: merge_vector(base, 8u32),
            superellipse_power: merge_float(base, 12u32),
        };
    }

    pub fn merge_fill_power(source: MergeSource) -> f32 {
        return merge_float(source.payload_start, 13u32);
    }

    pub fn merge_paint(source_idx: u32, position: Vec2f, border: bool) -> Vec4f {
        let base = source_idx * MERGE_RECORD_CELLS;
        let mut word = 16u32;

        if border {
            word = 34u32;
        }

        let paint = Paint::new(
            merge_background(base, word),
            merge_bounds(base, MERGE_BOUNDS_WORD),
        );

        return paint_color(paint, position, prepare_paint(paint));
    }

    #[derive(Clone, Copy, Wgsl)]
    pub struct MergeVarying {
        #[builtin(position)]
        pub position: Vec4f,
        #[location(0)]
        #[interpolate(flat)]
        pub source_idx: u32,
    }

    #[vertex]
    pub fn vertex_merge(
        #[builtin(vertex_index)] vertex_id: u32,
        #[builtin(instance_index)] instance_id: u32,
    ) -> MergeVarying {
        let bounds = merge_bounds(instance_id * MERGE_RECORD_CELLS, MERGE_RASTER_BOUNDS_WORD);

        return MergeVarying {
            position: rectangle_vertex(vertex_id, bounds).clip_position,
            source_idx: instance_id,
        };
    }
}

pub use source::*;
