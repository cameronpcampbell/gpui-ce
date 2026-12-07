#[path = "shared/prelude.rs"]
mod example_prelude;

use std::array::from_fn;

use gpui::{
    AnyElement, App, Bounds, Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    Point, Size, Stateful, Window, WindowBounds, WindowOptions, checkerboard, div, hsla, point,
    prelude::*, px, rgb, rgba, size,
};

struct MergeExample {
    draggable_positions: [Point<Pixels>; 27],
    drag: Option<(usize, Point<Pixels>, Point<Pixels>)>,
    separate_siblings: bool,
    smoothing: f32,
    isolated: bool,
    separate_child: bool,
    separated: bool,
}

impl Default for MergeExample {
    fn default() -> Self {
        Self {
            draggable_positions: from_fn(|source_idx| match source_idx {
                0 => point(px(220.), px(35.)),
                1 => point(px(384.), px(85.)),
                grid_idx => point(
                    px(24. + ((grid_idx - 2) % 5) as f32 * 150.),
                    px(24. + ((grid_idx - 2) / 5) as f32 * 140.),
                ),
            }),
            drag: None,
            separate_siblings: false,
            smoothing: 0.6,
            isolated: false,
            separate_child: false,
            separated: false,
        }
    }
}

impl MergeExample {
    fn decoration(&self, element: Div) -> Div {
        element
            .when(!self.separated, |element| element.merge_union())
            .rounded(px(32.))
            .rounded_smoothing(self.smoothing)
            .border_color(rgba(0xffffffdd))
    }

    fn separate(element: impl IntoElement, separate: bool) -> AnyElement {
        if separate {
            return div().absolute().inset_0().child(element).into_any_element();
        }

        element.into_any_element()
    }

    fn section(&self, height: f32) -> Div {
        div()
            .relative()
            .w(px(840.))
            .h(px(height))
            .flex_shrink_0()
            .bg(checkerboard(rgb(0x303038), 12.))
            .when(self.isolated, |element| element.opacity(0.7))
    }

    fn nested_child(&self) -> AnyElement {
        self.decoration(div())
            .absolute()
            .right(px(-16.))
            .top(px(12.))
            .w(px(52.))
            .h(px(36.))
            .rounded(px(12.))
            .border_2()
            .bg(rgba(0x44ffbb99))
            .flex()
            .items_center()
            .justify_center()
            .child("Child")
            .map(|element| Self::separate(element, self.separate_child))
    }

    fn grid_size(grid_idx: usize) -> Size<Pixels> {
        size(
            px(110. + (grid_idx * 37 % 65) as f32),
            px(85. + (grid_idx * 23 % 65) as f32),
        )
    }

    fn draggable(
        &self,
        element: Div,
        source_idx: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        element
            .id(("merge-source", source_idx))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.drag = Some((source_idx, event.position, position));
                    cx.notify();
                }),
            )
    }

    fn move_source(&mut self, event: &MouseMoveEvent) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;

            return;
        }

        let Some((source_idx, mouse, origin)) = self.drag else {
            return;
        };
        let position = origin + event.position - mouse;

        let overhang = if source_idx == 0 || source_idx == 2 {
            px(16.)
        } else {
            px(0.)
        };

        let maximum = if source_idx < 2 {
            point(px(680.) - overhang, px(110.))
        } else {
            let dimensions = Self::grid_size(source_idx - 2);

            point(
                px(840.) - dimensions.width - overhang,
                px(760.) - dimensions.height,
            )
        };

        self.draggable_positions[source_idx] = position.clamp(&point(px(0.), px(0.)), &maximum);
    }

    fn source(&self, source_idx: usize, cx: &mut Context<Self>) -> AnyElement {
        let color = if source_idx == 0 {
            rgba(0x4488ff99)
        } else {
            rgba(0xff884499)
        };

        let element = self.decoration(div());
        let position = self.draggable_positions[source_idx];

        self.draggable(element, source_idx, position, cx)
            .absolute()
            .left(position.x)
            .top(position.y)
            .w(px(155.))
            .h(px(125.))
            .border(px(if source_idx == 0 { 1. } else { 8. }))
            .bg(color)
            .when(source_idx == 0, |element| {
                element.child(self.nested_child())
            })
            .flex()
            .items_center()
            .justify_center()
            .child(if source_idx == 0 {
                "Drag / 1px"
            } else {
                "Drag / 8px"
            })
            .map(|element| Self::separate(element, source_idx == 1 && self.separate_siblings))
    }

    fn union_member(&self, width: f32, height: f32, color: u32) -> Div {
        div()
            .absolute()
            .left(px(8.))
            .w(px(width))
            .h(px(height))
            .merge_union()
            .rounded(px(32.))
            .rounded_smoothing(self.smoothing)
            .bg(rgb(color))
            .border_2()
            .border_color(rgb(0xd4df52))
    }

    fn union_cases(&self) -> Div {
        let cases = [
            ("Separated", 100., 50., 8.),
            ("Touching", 100., 50., 0.),
            ("Short ledge", 150., 50., 0.),
            ("Short side", 100., 28., 0.),
        ];

        self.section(190.)
            .flex()
            .gap_4()
            .p_4()
            .children(cases.into_iter().enumerate().map(
                |(case_idx, (label, width, height, gap))| {
                    div()
                        .relative()
                        .w(px(186.))
                        .h(px(158.))
                        .flex_shrink_0()
                        .child(label)
                        .child(
                            self.union_member(width, height, 0x843a36)
                                .top(px(80. - height)),
                        )
                        .child(
                            self.union_member(160., 65., 0x397068)
                                .top(px(80. + gap))
                                .when(case_idx == 2, |element| element.border_dashed()),
                        )
                },
            ))
    }

    fn controls(&self, cx: &mut Context<Self>) -> Div {
        let labels = [
            format!("Separate siblings: {}", self.separate_siblings),
            format!("Smoothing: {:.1}", self.smoothing),
            format!("Opacity target: {}", self.isolated),
            format!("Separate child: {}", self.separate_child),
            format!("Merge: {}", if self.separated { "off" } else { "on" }),
            String::from("Reset"),
        ];

        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(labels.into_iter().enumerate().map(|(control_idx, label)| {
                div()
                    .id(("control", control_idx))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x34343c))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        match control_idx {
                            0 => this.separate_siblings = !this.separate_siblings,
                            1 => {
                                this.smoothing = if this.smoothing < 0.5 {
                                    0.6
                                } else if this.smoothing < 1. {
                                    1.
                                } else {
                                    0.
                                };
                            }
                            2 => this.isolated = !this.isolated,
                            3 => this.separate_child = !this.separate_child,
                            4 => this.separated = !this.separated,
                            _else => *this = Self::default(),
                        }

                        cx.notify();
                    }))
                    .child(label)
            }))
    }
}

impl Render for MergeExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nested = self
            .decoration(div())
            .relative()
            .w(px(350.))
            .h(px(130.))
            .border_4()
            .bg(rgba(0x4488ff99))
            .p_4()
            .child("Parent content")
            .child(
                self.decoration(div())
                    .absolute()
                    .left(px(210.))
                    .top(px(30.))
                    .w(px(180.))
                    .h(px(80.))
                    .border_8()
                    .bg(rgba(0xff884499))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("Child content")
                    .map(|element| Self::separate(element, self.separate_child)),
            );

        div()
            .id("merge-example")
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x18181b))
            .text_color(rgb(0xffffff))
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .on_mouse_move(cx.listener(move |this, event, _window, cx| {
                if this.drag.is_some() {
                    this.move_source(event);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.drag = None;
                    cx.notify();
                }),
            )
            .child("Union contact and corner limits")
            .child(self.union_cases())
            .child(self.controls(cx))
            .child(
                self.section(250.)
                    .child(self.source(0, cx))
                    .child(self.source(1, cx)),
            )
            .child(self.section(200.).p_6().child(nested))
            .child(self.section(760.).children((0..25).map(|grid_idx| {
                let source_idx = grid_idx + 2;
                let position = self.draggable_positions[source_idx];
                let dimensions = Self::grid_size(grid_idx);

                let element = self.decoration(div());

                self.draggable(element, source_idx, position, cx)
                    .absolute()
                    .left(position.x)
                    .top(position.y)
                    .w(dimensions.width)
                    .h(dimensions.height)
                    .border_2()
                    .when(grid_idx == 0, |element| element.child(self.nested_child()))
                    .bg(hsla(grid_idx as f32 / 25., 0.75, 0.6, 0.75))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(format!("{}", grid_idx + 1))
                    .map(|element| {
                        Self::separate(element, self.separate_siblings && grid_idx % 2 == 1)
                    })
            })))
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(940.), px(650.)), cx);
        cx.open_window(
            WindowOptions::new().window_bounds(Some(WindowBounds::Windowed(bounds))),
            |_window, cx| cx.new(|_cx| MergeExample::default()),
        )
        .expect("Failed to open window");

        example_prelude::init_example(cx, "Merge");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_clamps_each_source_independently_and_stops_on_release() {
        let mut example = MergeExample::default();
        let mut expected = example.draggable_positions;

        for source_idx in 0..expected.len() {
            let overhang = if source_idx == 0 || source_idx == 2 {
                px(16.)
            } else {
                px(0.)
            };

            let maximum = if source_idx < 2 {
                point(px(680.) - overhang, px(110.))
            } else {
                let dimensions = MergeExample::grid_size(source_idx - 2);

                point(
                    px(840.) - dimensions.width - overhang,
                    px(760.) - dimensions.height,
                )
            };

            example.drag = Some((source_idx, point(px(400.), px(100.)), expected[source_idx]));

            let mut event = MouseMoveEvent {
                position: point(px(410.), px(105.)),
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            };

            example.move_source(&event);
            expected[source_idx] += point(px(10.), px(5.));
            assert_eq!(example.draggable_positions, expected);
            event.position = point(px(2000.), px(-2000.));
            example.move_source(&event);
            expected[source_idx] = point(maximum.x, px(0.));
            assert_eq!(example.draggable_positions, expected);

            event.position = point(px(-2000.), px(2000.));
            example.move_source(&event);
            expected[source_idx] = point(px(0.), maximum.y);
            assert_eq!(example.draggable_positions, expected);
            event.pressed_button = None;
            example.move_source(&event);
            assert!(example.drag.is_none());
            assert_eq!(example.draggable_positions, expected);
        }
    }
}
