use gpui::ScaledMergeBox;
use gpui_render::merge::MergeTable;

mod merge_support;

fn main() -> anyhow::Result<()> {
    merge_support::run(merge_support::MergeBenchmark {
        label: "Fallback",
        register: |scene, quad, _scale| {
            scene
                .register_merge_box(ScaledMergeBox {
                    quad,
                    raster_bounds: quad.bounds,
                })
                .unwrap()
        },
        prepare: MergeTable::prepare,
        expect_fallback: true,
    })
}
