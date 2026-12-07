use gpui_render::merge::MergeTable;

mod merge_support;

fn main() -> anyhow::Result<()> {
    merge_support::run(merge_support::MergeBenchmark {
        label: "Union",
        register: &|scene, quad, _scale| {
            scene.register_union_box(quad, quad.bounds.into()).unwrap()
        },
        prepare: MergeTable::prepare,
        expect_fallback: false,
        estimate_visits: None,
        expect_distant_separate: true,
    })
}
