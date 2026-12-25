// SPDX-License-Identifier: GPL-3.0-only

pub mod manager;

use crate::state::{CanvasImage, CanvasMessage, Interaction, ToolKind};
use cosmic::{
    Renderer, Theme,
    iced::advanced::image::Renderer as IcedRenderer,
    iced::widget::canvas::{Action, Event, Frame, Geometry, Program},
    iced::{
        Rectangle, Size, Vector,
        mouse::{self, Button, Cursor, Event as MouseEvent},
        touch::Event as TouchEvent,
    },
    widget::canvas::Cache,
};
use viewer_tools::ToolOperation;

/// Per-pixel touchpad zoom sensitivity. Lower = slower.
const PIXEL_ZOOM_RATE: f32 = 0.0025;

/// Scale to fit an image within the frame, capped at 1.0: images smaller than the
/// frame render at actual size rather than being upscaled to fill (fit never
/// enlarges - so a tiny icon opens at 100%, not thousands of percent).
pub(crate) fn fit_scale(frame_w: f32, frame_h: f32, img_w: f32, img_h: f32) -> f32 {
    (frame_w / img_w).min(frame_h / img_h).min(1.0)
}

/// Fit scale without the 1.0 cap: images smaller than the frame enlarge to fill it.
/// Used during crop so a small image fills the viewport and the crop frame spans it.
pub(crate) fn fit_scale_uncapped(frame_w: f32, frame_h: f32, img_w: f32, img_h: f32) -> f32 {
    (frame_w / img_w).min(frame_h / img_h)
}

/// Per-frame view of the canvas state, built by `ViewportManager`.
pub struct ViewerCanvas<'a> {
    pub image: Option<&'a CanvasImage>,
    pub cache: &'a Cache,
    pub zoom: f32,
    pub pan: Vector,
    pub active_tool: Option<ToolKind>,
    pub select_target: Option<usize>,
    pub operations: &'a [Box<dyn ToolOperation>],
    pub preview: Option<&'a dyn ToolOperation>,
    pub overlay_only: bool,
}

impl ViewerCanvas<'_> {
    // reason: image dimensions are pixel counts; f32 precision is ample for geometry.
    #[allow(clippy::cast_precision_loss)]
    fn image_exceeds_bounds(&self, bounds: Rectangle) -> bool {
        self.image.is_some_and(|image| {
            let fit_scale = fit_scale(
                bounds.width,
                bounds.height,
                image.width as f32,
                image.height as f32,
            );
            let scale = self.zoom * fit_scale;
            image.width as f32 * scale > bounds.width || image.height as f32 * scale > bounds.height
        })
    }

    /// The first finger pans like the mouse. A tap on an image that cannot move is left to
    /// the toolkit, which turns it into a click.
    fn update_touch(
        &self,
        state: &mut Interaction,
        event: &TouchEvent,
        bounds: Rectangle,
    ) -> Option<Action<CanvasMessage>> {
        match (event, &*state) {
            (
                TouchEvent::FingerPressed { id, .. },
                Interaction::Panning {
                    finger: Some(finger),
                    ..
                },
            ) if id != finger => None,
            (TouchEvent::FingerPressed { id, position }, _)
                if self.active_tool.is_none()
                    && bounds.contains(*position)
                    && self.image_exceeds_bounds(bounds) =>
            {
                *state = Interaction::Panning {
                    start: *position,
                    start_pan: self.pan,
                    finger: Some(*id),
                };
                // The click that would close the menu does not come after a captured press
                Some(Action::publish(CanvasMessage::ContextMenu(None)).and_capture())
            }
            (
                TouchEvent::FingerMoved { id, position },
                Interaction::Panning {
                    start,
                    start_pan,
                    finger: Some(finger),
                },
            ) if id == finger => Some(
                Action::publish(CanvasMessage::Pan(*start_pan + (*position - *start)))
                    .and_capture(),
            ),
            (
                TouchEvent::FingerLifted { id, .. } | TouchEvent::FingerLost { id, .. },
                Interaction::Panning {
                    finger: Some(finger),
                    ..
                },
            ) if id == finger => {
                *state = Interaction::None;
                Some(Action::capture())
            }
            _ => None,
        }
    }
}

impl Program<CanvasMessage, Theme, Renderer> for ViewerCanvas<'_> {
    type State = Interaction;

    fn update(
        &self,
        state: &mut Interaction,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<CanvasMessage>> {
        if let Event::Touch(event) = event {
            return self.update_touch(state, event, bounds);
        }
        let position = cursor.position_in(bounds)?;

        match event {
            Event::Mouse(mouse_event) => match mouse_event {
                MouseEvent::ButtonPressed(Button::Right) => {
                    Some(Action::publish(CanvasMessage::ContextMenu(Some(position))))
                }
                MouseEvent::ButtonPressed(Button::Left) => {
                    if self.active_tool.is_none() && self.image_exceeds_bounds(bounds) {
                        *state = Interaction::Panning {
                            start: position,
                            start_pan: self.pan,
                            finger: None,
                        };
                    }
                    Some(Action::publish(CanvasMessage::ContextMenu(None)))
                }
                MouseEvent::CursorMoved { .. } => match state {
                    Interaction::Panning {
                        start,
                        start_pan,
                        finger: None,
                    } => {
                        let delta = Vector::new(position.x - start.x, position.y - start.y);
                        Some(Action::publish(CanvasMessage::Pan(*start_pan + delta)))
                    }
                    // The toolkit moves the mouse to a resting finger for a right click
                    _ => None,
                },
                MouseEvent::ButtonReleased(Button::Left) => {
                    *state = Interaction::None;
                    Some(Action::capture())
                }
                MouseEvent::WheelScrolled { delta } => {
                    let msg = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => {
                            if *y < 0.0 {
                                CanvasMessage::ZoomOut
                            } else {
                                CanvasMessage::ZoomIn
                            }
                        }
                        mouse::ScrollDelta::Pixels { y, .. } => {
                            CanvasMessage::ZoomBy((1.0 + y * PIXEL_ZOOM_RATE).clamp(0.5, 2.0))
                        }
                    };

                    Some(Action::publish(msg))
                }
                _ => None,
            },
            _ => None,
        }
    }

    // reason: image dimensions are pixel counts used for rendering geometry; f32 precision is ample.
    #[allow(clippy::cast_precision_loss)]
    fn draw(
        &self,
        _state: &Interaction,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());

        if let Some(image) = self.image {
            let fit_scale = if self.active_tool == Some(ToolKind::Crop) {
                fit_scale_uncapped(
                    bounds.width,
                    bounds.height,
                    image.width as f32,
                    image.height as f32,
                )
            } else {
                fit_scale(
                    bounds.width,
                    bounds.height,
                    image.width as f32,
                    image.height as f32,
                )
            };
            let image_size = Size::new(image.width as f32, image.height as f32);

            let _ = renderer.load_image(&image.handle);

            if self.overlay_only {
                // Overlay layer. `center` is the outer frame's center; it must be captured
                // explicitly rather than read via `frame.center()` inside `with_clip`, because the
                // drafted clip frame reports its own (clip-sized) center.
                let center = frame.center();
                let effective_scale = self.zoom * fit_scale;

                let render = |frame: &mut Frame<Renderer>| {
                    frame.translate(Vector::new(center.x, center.y));
                    frame.translate(self.pan);
                    frame.scale(effective_scale);
                    frame.translate(Vector::new(
                        -(image.width as f32) / 2.0,
                        -(image.height as f32) / 2.0,
                    ));

                    for (i, op) in self.operations.into_iter().enumerate() {
                        let is_selected = self.select_target.is_some_and(|s| s == i);
                        op.draw(frame, image_size, effective_scale, is_selected);
                    }

                    if let Some(preview) = self.preview {
                        preview.draw(frame, image_size, effective_scale, false);
                    }
                };

                if self.active_tool == Some(ToolKind::Crop) {
                    // Crop frame: never clip - the handles extend past the image edge by design.
                    render(&mut frame);
                } else {
                    // Annotations: clip to the image rectangle so marks outside the (possibly
                    // cropped) image aren't painted into the dead area, matching the rasterized
                    // save where apply() can only write within the image buffer.
                    let img_clip = Rectangle {
                        x: center.x + self.pan.x - image.width as f32 * effective_scale / 2.0,
                        y: center.y + self.pan.y - image.height as f32 * effective_scale / 2.0,
                        width: image.width as f32 * effective_scale,
                        height: image.height as f32 * effective_scale,
                    };
                    frame.with_clip(img_clip, render);
                }
            } else {
                // Image layer
                let clip_region = Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width: bounds.width,
                    height: bounds.height,
                };

                frame.with_clip(clip_region, |frame| {
                    let center = frame.center();
                    frame.translate(Vector::new(center.x, center.y));
                    frame.translate(self.pan);
                    frame.scale(self.zoom * fit_scale);

                    let img_rect = Rectangle {
                        x: -(image.width as f32) / 2.0,
                        y: -(image.height as f32) / 2.0,
                        width: image.width as f32,
                        height: image.height as f32,
                    };

                    frame.draw_image(img_rect, &image.handle);
                });
            }
        }

        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Interaction,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if !cursor.is_over(bounds) {
            return mouse::Interaction::default();
        }

        match state {
            Interaction::Panning { .. } => mouse::Interaction::Grabbing,
            Interaction::None => {
                if self.active_tool.is_some() {
                    mouse::Interaction::Crosshair
                } else {
                    mouse::Interaction::default()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::{
        iced::{Point, touch::Finger},
        widget::image::Handle,
    };

    const BOUNDS: Rectangle = Rectangle {
        x: 100.0,
        y: 50.0,
        width: 800.0,
        height: 600.0,
    };

    fn send(canvas: &ViewerCanvas<'_>, state: &mut Interaction, event: TouchEvent) -> Sent {
        canvas
            .update(state, &Event::Touch(event), BOUNDS, Cursor::Unavailable)
            .map(|x| x.into_inner().0)
    }

    type Sent = Option<Option<CanvasMessage>>;

    #[test]
    fn one_finger_pans_a_zoomed_image() {
        let image = CanvasImage {
            handle: Handle::from_rgba(1, 1, vec![0; 4]),
            width: 4000,
            height: 3000,
        };
        let cache = Cache::new();
        let mut canvas = ViewerCanvas {
            image: Some(&image),
            cache: &cache,
            zoom: 2.0,
            pan: Vector::new(5.0, 0.0),
            active_tool: None,
            select_target: None,
            operations: &[],
            preview: None,
            overlay_only: false,
        };
        let pressed = |id, x, y| TouchEvent::FingerPressed {
            id: Finger(id),
            position: Point::new(x, y),
        };
        let moved = |id, x, y| TouchEvent::FingerMoved {
            id: Finger(id),
            position: Point::new(x, y),
        };
        let mut state = Interaction::None;
        assert!(send(&canvas, &mut state, pressed(1, 20.0, 20.0)).is_none());
        assert!(matches!(
            send(&canvas, &mut state, pressed(1, 300.0, 300.0)),
            Some(Some(CanvasMessage::ContextMenu(None)))
        ));
        assert!(send(&canvas, &mut state, pressed(2, 500.0, 300.0)).is_none());
        assert!(send(&canvas, &mut state, moved(2, 700.0, 300.0)).is_none());
        let Some(Some(CanvasMessage::Pan(pan))) = send(&canvas, &mut state, moved(1, 330.0, 290.0))
        else {
            panic!("the image does not move");
        };
        assert_eq!((pan.x, pan.y), (35.0, -10.0));
        let lifted = TouchEvent::FingerLifted {
            id: Finger(1),
            position: Point::new(330.0, 290.0),
        };
        assert!(send(&canvas, &mut state, lifted).is_some());
        assert!(send(&canvas, &mut state, moved(1, 400.0, 290.0)).is_none());

        // Everything is on the screen, so a tap stays a tap
        canvas.zoom = 1.0;
        assert!(send(&canvas, &mut state, pressed(1, 300.0, 300.0)).is_none());
    }
}
