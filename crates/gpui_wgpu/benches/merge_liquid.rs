use anyhow::ensure;
use gpui::ScaledPixels;
use gpui_render::merge::MergeTable;
use std::env;

mod merge_support;

fn main() -> anyhow::Result<()> {
    let reach: f32 = env::var("GPUI_LIQUID_REACH")
        .unwrap_or_else(|_| "24".into())
        .parse()?;

    ensure!(
        reach.is_finite() && reach > 0.0,
        "GPUI_LIQUID_REACH must be positive and finite"
    );
    eprintln!("liquid_reach_px={reach}");

    merge_support::run(merge_support::MergeBenchmark {
        label: "Liquid",
        register: &|scene, quad, scale| {
            scene
                .register_liquid_box(quad, ScaledPixels(8. * scale), ScaledPixels(reach * scale))
                .unwrap()
        },
        prepare: MergeTable::prepare,
        expect_fallback: false,
        estimate_visits: Some(MergeTable::estimated_liquid_field_visits),
        expect_distant_separate: reach <= 24.0,
    })
}
