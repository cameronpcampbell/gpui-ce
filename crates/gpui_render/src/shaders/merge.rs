//! Shared merge decoration evaluation and fragment entry points.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::merge_common::*;
    use wgsl_rs::std::*;

    /// Coverage remains zero until a behavior supplies prepared geometry.
    pub fn evaluate_merge(input: MergeVarying, border: bool) -> Vec4f {
        let source = merge_source(input.source_idx);

        return blend_color(merge_paint(source, input.position.xy(), border), 0.0);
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
pub use source::{WGSL_SOURCE, evaluate_merge, fragment_merge_border, fragment_merge_fill};
