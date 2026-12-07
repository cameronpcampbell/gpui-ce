use gpui::{
    Bounds, ContentMask, DevicePixels, PlatformHeadlessRenderer, Quad, ScaledPixels, Scene, Size,
    point, rgba, size,
};

pub(super) const TARGET: Size<DevicePixels> = size(DevicePixels(310), DevicePixels(100));

pub(super) fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds::new(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(width), ScaledPixels(height)),
    )
}

pub(super) fn full_mask(target: Size<DevicePixels>) -> ContentMask<ScaledPixels> {
    ContentMask {
        bounds: bounds(0.0, 0.0, target.width.0 as f32, target.height.0 as f32),
        ..Default::default()
    }
}

pub(super) fn source(x: f32) -> Quad {
    Quad {
        bounds: bounds(x, 20.0, 30.0, 40.0),
        content_mask: full_mask(TARGET),
        background: rgba(0xff000080).into(),
        ..Default::default()
    }
}

pub(super) fn render(
    renderer: &mut impl PlatformHeadlessRenderer,
    scene: &mut Scene,
    target: Size<DevicePixels>,
) -> image::RgbaImage {
    scene.finish();

    renderer.render_scene_to_image(scene, target).unwrap()
}
