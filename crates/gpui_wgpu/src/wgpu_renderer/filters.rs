use gpui::ScaledFilter;
use gpui_render::shaders::interface as shader_interface;
use gpui_render::{
    blur::{FilterCompositeParameters, ScissorRectangle},
    filters::{FilterPipeline, FilterTexture, filter_passes},
    shaders::blur::BlurUniforms,
};

use super::{WgpuRenderer, begin_color_render_pass, pipelines};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FrameUniformRequirements {
    pub(super) filter_count: u64,
    pub(super) surface_count: u64,
}

const _: () = assert!(std::mem::size_of::<BlurUniforms>() == 112);

impl WgpuRenderer {
    fn draw_filter_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        label: &str,
        pipeline: &pipelines::WgpuRenderPipeline,
        target: &wgpu::TextureView,
        source: &wgpu::TextureView,
        uniforms: BlurUniforms,
        load: wgpu::LoadOp<wgpu::Color>,
        scissor: Option<ScissorRectangle>,
    ) {
        let resources = self.resources();
        let uniform_offset = resources.filter_uniforms.write(&uniforms);
        let bind_group = resources.blur_bind_group(source);
        let mut pass = begin_color_render_pass(encoder, label, target, load);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(
            shader_interface::GLOBAL_BIND_GROUP,
            &resources.globals_bind_group,
            &[],
        );
        pass.set_bind_group(
            shader_interface::DATA_BIND_GROUP,
            &bind_group,
            &[uniform_offset],
        );

        if let Some(scissor) = scissor {
            pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
        }

        pass.draw(0..pipeline.fixed_vertex_count(), 0..1);
    }

    pub(super) fn filter_and_composite(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        target: &wgpu::TextureView,
        filters: &[ScaledFilter],
        parameters: FilterCompositeParameters,
    ) {
        let resources = self.resources();
        let texture = |texture| match texture {
            FilterTexture::Source => source,
            FilterTexture::Destination => target,
            FilterTexture::BlurPing => resources
                .blur_ping_view
                .as_ref()
                .expect("blur scratch prepared"),
            FilterTexture::BlurPong => resources
                .blur_pong_view
                .as_ref()
                .expect("blur scratch prepared"),
            FilterTexture::Scratch(idx) => &resources.filter_scratch_views[idx],
        };

        for pass in filter_passes(
            filters,
            parameters,
            [self.target.width(), self.target.height()],
        ) {
            let pipeline = match pass.pipeline {
                FilterPipeline::Sample => &resources.pipelines.blur_downsample,
                FilterPipeline::Blur => &resources.pipelines.blur,
                FilterPipeline::Composite => &resources.pipelines.blur_composite,
                FilterPipeline::SmoothedComposite => &resources.pipelines.smoothed_blur_composite,
            };
            let load = if pass.pipeline.is_composite() {
                wgpu::LoadOp::Load
            } else {
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
            };
            self.draw_filter_pass(
                encoder,
                "filter_pass",
                pipeline,
                texture(pass.target),
                texture(pass.source),
                pass.uniforms,
                load,
                Some(pass.scissor),
            );
        }
    }

    pub(super) fn snapshot_backdrop<'a>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        sources: impl Iterator<Item = &'a wgpu::TextureView>,
    ) -> wgpu::TextureView {
        let target = self
            .resources()
            .backdrop_snapshot_view
            .as_ref()
            .expect("backdrop snapshot was prepared")
            .clone();
        let parameters = FilterCompositeParameters::snapshot(
            self.target.width() as f32,
            self.target.height() as f32,
        );
        drop(begin_color_render_pass(
            encoder,
            "clear_backdrop_snapshot",
            &target,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        ));

        for source in sources {
            self.filter_and_composite(encoder, source, &target, &[], parameters);
        }

        target
    }

    pub(super) fn blit_to_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        frame_view: &wgpu::TextureView,
    ) {
        let size = [self.target.width() as f32, self.target.height() as f32];

        self.draw_filter_pass(
            encoder,
            "scene_blit",
            &self.resources().pipelines.blur_downsample,
            frame_view,
            source,
            BlurUniforms::copy(size),
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
    }
}
