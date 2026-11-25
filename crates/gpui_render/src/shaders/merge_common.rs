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
    pub const MERGE_PAYLOAD_START_WORD: u32 = 69u32;
    pub const MERGE_BORDER_ORDER_WORD: u32 = 70u32;

    #[repr(C)]
    #[derive(Clone, Copy, Wgsl)]
    pub struct MergeCell {
        pub words: Vec4u,
    }

    storage!(group(1), binding(0), MERGE_CELLS: RuntimeArray<MergeCell>);

    #[repr(C)]
    #[derive(Clone, Copy, Wgsl)]
    pub struct MergeGpuRecord {
        pub quad: Quad,
        pub raster_bounds: Bounds,
        pub component_start: u32,
        pub component_count: u32,
        pub behavior: u32,
        pub payload_start: u32,
        pub border_order: u32,
        pub padding: u32,
    }

    pub fn merge_word(base: u32, word: u32) -> u32 {
        let cell_idx = base + word / 4u32;

        return get!(MERGE_CELLS)[cell_idx as usize].words[word % 4u32];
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

    pub fn merge_source(source_idx: u32) -> MergeGpuRecord {
        let base = source_idx * MERGE_RECORD_CELLS;
        let bounds = merge_bounds(base, MERGE_BOUNDS_WORD);
        let mask_bounds = merge_bounds(base, 8u32);
        let fade = merge_vector(base, 12u32);
        let radii = merge_vector(base, 52u32);
        let widths = merge_vector(base, MERGE_BORDER_WIDTHS_WORD);
        let raster_bounds = merge_bounds(base, 62u32);

        let mut border_style = BorderStyle::Solid;

        if merge_word(base, 1u32) == 1u32 {
            border_style = BorderStyle::Dashed;
        }

        return MergeGpuRecord {
            quad: Quad {
                order: 0u32,
                border_style,
                border_dashed_length: merge_float(base, 2u32),
                border_dashed_gap: merge_float(base, 3u32),
                bounds,
                content_mask: ContentMask {
                    bounds: mask_bounds,
                    fade_out: Edges {
                        top: fade.x,
                        right: fade.y,
                        bottom: fade.z,
                        left: fade.w,
                    },
                },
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
            },
            raster_bounds,
            component_start: merge_word(base, 66u32),
            component_count: merge_word(base, 67u32),
            behavior: merge_word(base, 68u32),
            payload_start: merge_word(base, MERGE_PAYLOAD_START_WORD),
            border_order: merge_word(base, MERGE_BORDER_ORDER_WORD),
            padding: 0u32,
        };
    }

    pub fn merge_corners(source: MergeGpuRecord) -> PreparedCorners {
        let base = source.payload_start;

        return PreparedCorners {
            horizontal_reaches: merge_vector(base, 0u32),
            vertical_reaches: merge_vector(base, 4u32),
            smoothing_factors: merge_vector(base, 8u32),
            superellipse_power: merge_float(base, 12u32),
        };
    }

    pub fn merge_fill_power(source: MergeGpuRecord) -> f32 {
        return merge_float(source.payload_start, 13u32);
    }

    pub fn merge_paint(source: MergeGpuRecord, position: Vec2f, border: bool) -> Vec4f {
        let mut background = source.quad.background;

        if border {
            background = source.quad.border_color;
        }

        let paint = Paint::new(background, source.quad.bounds);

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
        let source = merge_source(instance_id);

        return MergeVarying {
            position: rectangle_vertex(vertex_id, source.raster_bounds).clip_position,
            source_idx: instance_id,
        };
    }
}

pub use source::*;
