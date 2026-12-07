//! Content and backdrop chromatic aberration with adjustable channel offsets.

use gpui::{
    App, Bounds, Context, IntoElement, Render, Window, WindowBounds, WindowOptions, div, point,
    prelude::*, px, rgb, rgba, size,
};

struct ChromaticAberrationExample {
    amount: f32,
}

impl Render for ChromaticAberrationExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let offset = point(px(self.amount), px(self.amount * 0.25));
        let button = |label| {
            div()
                .px_4()
                .py_2()
                .rounded_md()
                .bg(rgb(0x334155))
                .cursor_pointer()
                .child(label)
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_6()
            .p_8()
            .bg(rgb(0x0f172a))
            .text_color(rgb(0xffffff))
            .child(div().text_2xl().child("Chromatic aberration"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .children(
                        [
                            ("Decrease", "decrease", Some(-0.5)),
                            ("Increase", "increase", Some(0.5)),
                            ("Reset", "reset", None),
                        ]
                        .map(|(label, id, delta)| {
                            button(label).id(id).on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.amount = delta.map_or(0.0, |delta| {
                                        (this.amount + delta).clamp(-12.0, 12.0)
                                    });
                                    cx.notify();
                                },
                            ))
                        }),
                    )
                    .child(format!(
                        "Offset: {:.1}px, {:.2}px",
                        self.amount,
                        self.amount * 0.25
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child("Content filter")
                    .child(
                        div()
                            .p_6()
                            .text_3xl()
                            .chromatic_aberration(offset)
                            .child("RGB channels separate at the edges"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child("Backdrop filter")
                    .child(
                        div()
                            .relative()
                            .h(px(160.0))
                            .w_full()
                            .overflow_hidden()
                            .children((0..24).map(|idx| {
                                div()
                                    .absolute()
                                    .left(px(idx as f32 * 32.0))
                                    .top_0()
                                    .w(px(16.0))
                                    .h_full()
                                    .bg(rgb(0xffffff))
                            }))
                            .child(
                                div()
                                    .absolute()
                                    .inset_4()
                                    .rounded_xl()
                                    .rounded_smoothing(0.6)
                                    .backdrop_chromatic_aberration(offset)
                                    .bg(rgba(0x0f172a55))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child("The backdrop shifts. This text stays sharp."),
                            ),
                    ),
            )
            .child(
                div()
                    .blur(px(1.0))
                    .chromatic_aberration(offset)
                    .text_2xl()
                    .child("Blur followed by chromatic aberration"),
            )
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        cx.activate(true);
        cx.on_window_closed(|cx, _cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::new(point(px(100.0), px(100.0)), size(px(840.0), px(640.0)));
        cx.open_window(
            WindowOptions::new().window_bounds(Some(WindowBounds::Windowed(bounds))),
            |_window, cx| cx.new(|_cx| ChromaticAberrationExample { amount: 2.0 }),
        )
        .expect("failed to open window");
    });
}
