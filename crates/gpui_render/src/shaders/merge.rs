//! Shared merge decoration evaluation and fragment entry points.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::merge_common::*;
    use super::super::merge_liquid::*;
    use super::super::merge_union::*;
    use wgsl_rs::std::*;

    pub fn evaluate_merge(input: MergeVarying, border: bool) -> Vec4f {
        let base = input.source_idx * MERGE_RECORD_CELLS;
        let behavior = merge_word(base, MERGE_BEHAVIOR_WORD);
        let mut component_start = 0u32;
        let mut members = vec2u(0u32, 0u32);

        let mut sample = LiquidFields {
            fields: vec2f(0.0, 0.0),
            owner: input.source_idx,
            active_count: 0u32,
            minimum_distance: 0.0,
            radius: 0.0,
            shell_idx: input.source_idx,
            shell_distance: 0.0,
        };

        if behavior == MERGE_BEHAVIOR_LIQUID {
            let component = merge_component(base);
            component_start = component.x;
            members = liquid_members_at(base, component.y, input.position.xy());
            sample = sample_liquid_fields(
                component_start,
                members,
                input.source_idx,
                input.position.xy(),
                border,
            );
        }

        // WebGPU requires derivatives outside the non-uniform behavior branch.
        let derivative_width = vec2f(fwidth(sample.fields.x), fwidth(sample.fields.y));

        if behavior == MERGE_BEHAVIOR_UNION {
            return evaluate_union(input, merge_source(input.source_idx), border);
        }

        if behavior == MERGE_BEHAVIOR_LIQUID {
            return evaluate_liquid(
                input,
                component_start,
                members,
                sample,
                derivative_width,
                border,
            );
        }

        return transparent();
    }

    #[fragment]
    pub fn fragment_merge_fill(input: MergeVarying) -> Vec4f {
        return evaluate_merge(input, false);
    }

    #[fragment]
    pub fn fragment_merge_border(input: MergeVarying) -> Vec4f {
        return evaluate_merge(input, true);
    }
}

pub use super::merge_common::*;
pub use super::merge_liquid::*;
pub use super::merge_union::*;
pub use source::{WGSL_SOURCE, evaluate_merge, fragment_merge_border, fragment_merge_fill};
