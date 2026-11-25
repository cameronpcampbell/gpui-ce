//! Shared merge decoration evaluation and fragment entry points.

#[wgsl_rs::wgsl]
mod source {
    use super::super::common::*;
    use super::super::merge_common::*;
    use super::super::merge_union::*;
    use wgsl_rs::std::*;

    pub fn evaluate_merge(input: MergeVarying, border: bool) -> Vec4f {
        let source = merge_source(input.source_idx);

        if source.behavior == MERGE_BEHAVIOR_UNION {
            return evaluate_union(input, source, border);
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
pub use super::merge_union::*;
pub use source::{WGSL_SOURCE, evaluate_merge, fragment_merge_border, fragment_merge_fill};
