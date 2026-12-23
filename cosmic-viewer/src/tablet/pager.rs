// SPDX-License-Identifier: GPL-3.0-only

//! Shows one picture or page, and its neighbours while a finger pulls them in. Pinch and double tap zoom.

use cosmic::{
    Element, Renderer, Theme,
    iced::{
        Color, Event, Length, Point, Rectangle, Size, Vector,
        core::{
            Clipboard, Layout, Shell, Widget, image, layout, mouse, renderer, touch,
            widget::{Tree, tree},
        },
        window,
    },
    widget::image::Handle,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const SLOP: f32 = 10.0;
const DOUBLE: Duration = Duration::from_millis(280);
const LONG: Duration = Duration::from_millis(500);
const ANIMATION: Duration = Duration::from_millis(220);
/// Pixels per second that turn the page, however short the way was
const FLICK: f32 = 500.0;
/// The part of the width that turns the page
const TURN: f32 = 0.25;
/// Space between two pictures while they move
const GAP: f32 = 24.0;

#[derive(Clone, Debug)]
pub struct Sheet {
    /// Changes with the picture
    pub key: u64,
    pub size: Size,
    pub preview: Option<Handle>,
    /// A sharper version for zooming
    pub detail: Option<Handle>,
    pub frames: Option<Arc<Vec<(Handle, Duration)>>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PagerEvent {
    Tap,
    /// To the next (1) or the previous (-1)
    Step(i32),
    /// Pixels of the longest side that the current zoom can show
    Pixels(u32),
}

/// Where the picture is: `zoom` 1 fits it into the window, `pan` moves its centre
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    zoom: f32,
    pan: Vector,
}

const FIT: View = View {
    zoom: 1.0,
    pan: Vector::new(0.0, 0.0),
};

fn fitted(sheet: Size, bounds: Size) -> Size {
    let scale = (bounds.width / sheet.width.max(1.0)).min(bounds.height / sheet.height.max(1.0));
    Size::new(sheet.width * scale, sheet.height * scale)
}

impl View {
    /// How far the centre may move so that no empty space appears at the sides
    fn limits(self, fit: Size, bounds: Size) -> Vector {
        Vector::new(
            ((fit.width * self.zoom - bounds.width) / 2.0).max(0.0),
            ((fit.height * self.zoom - bounds.height) / 2.0).max(0.0),
        )
    }

    fn clamped(self, fit: Size, bounds: Size) -> Self {
        let limits = self.limits(fit, bounds);
        Self {
            zoom: self.zoom,
            pan: Vector::new(
                self.pan.x.clamp(-limits.x, limits.x),
                self.pan.y.clamp(-limits.y, limits.y),
            ),
        }
    }

    /// Zoom so that the place below `point` stays there. `point` counts from the centre of the window.
    fn zoomed(self, zoom: f32, point: Vector) -> Self {
        let factor = zoom / self.zoom;
        Self {
            zoom,
            pan: Vector::new(
                point.x - (point.x - self.pan.x) * factor,
                point.y - (point.y - self.pan.y) * factor,
            ),
        }
    }

    fn between(self, to: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| (b - a).mul_add(t, a);
        Self {
            zoom: mix(self.zoom, to.zoom),
            pan: Vector::new(mix(self.pan.x, to.pan.x), mix(self.pan.y, to.pan.y)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// Not decided yet
    Press,
    Pan,
    /// The neighbour comes in from the side
    Turn,
    /// Over the end of a page of a document
    Over,
    Pinch,
    /// Moved, but it means nothing
    Ignore,
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    View {
        from: View,
        to: View,
        start: Instant,
    },
    Slide {
        from: f32,
        to: f32,
        start: Instant,
        step: i32,
    },
    Fling {
        speed: Vector,
        last: Instant,
    },
}

struct State {
    key: Option<u64>,
    view: View,
    slide: f32,
    fingers: Vec<(touch::Finger, Point)>,
    mode: Mode,
    start: Point,
    since: Instant,
    /// The last places of the finger, for its speed
    trail: Vec<(Instant, Point)>,
    motion: Option<Motion>,
    waiting: Option<(Instant, Point)>,
    /// Where a document goes on after a page was turned: its top (1) or its end (-1)
    arrive: i32,
    sent: u32,
    shown_since: Instant,
    mouse: bool,
}

const MOUSE: touch::Finger = touch::Finger(u64::MAX);

impl State {
    fn new(key: Option<u64>) -> Self {
        let now = Instant::now();
        Self {
            key,
            view: FIT,
            slide: 0.0,
            fingers: Vec::new(),
            mode: Mode::Ignore,
            start: Point::ORIGIN,
            since: now,
            trail: Vec::new(),
            motion: None,
            waiting: None,
            arrive: 0,
            sent: 0,
            shown_since: now,
            mouse: false,
        }
    }

    fn speed(&self, now: Instant) -> Vector {
        let recent = |x: &&(Instant, Point)| now - x.0 < Duration::from_millis(100);
        let (Some(first), Some(last)) = (self.trail.iter().find(recent), self.trail.last()) else {
            return Vector::ZERO;
        };
        let time = (last.0 - first.0).as_secs_f32();
        if time < 0.005 {
            return Vector::ZERO;
        }
        Vector::new((last.1.x - first.1.x) / time, (last.1.y - first.1.y) / time)
    }
}

/// Decide what a movement with one finger is
fn decide(by: Vector, view: View, limits: Vector, document: bool) -> Mode {
    let room = |pan: f32, limit: f32, by: f32| {
        limit > 0.5
            && if by > 0.0 {
                pan < limit - 1.0
            } else {
                pan > 1.0 - limit
            }
    };
    if by.x.abs() > by.y.abs() {
        if room(view.pan.x, limits.x, by.x) {
            Mode::Pan
        } else {
            Mode::Turn
        }
    } else if room(view.pan.y, limits.y, by.y) {
        Mode::Pan
    } else if document {
        Mode::Over
    } else if limits.x > 0.5 || limits.y > 0.5 {
        Mode::Pan
    } else {
        Mode::Ignore
    }
}

pub struct Pager<'a, Message> {
    pub current: Sheet,
    pub previous: Option<Sheet>,
    pub next: Option<Sheet>,
    /// Pages of a document keep the zoom, and go on at their end
    pub document: bool,
    pub on_event: Box<dyn Fn(PagerEvent) -> Message + 'a>,
}

impl<Message> Pager<'_, Message> {
    const fn max_zoom(&self, fit: Size) -> f32 {
        if self.document {
            6.0
        } else {
            // Up to three points for each pixel of the file
            (self.current.size.width * 3.0 / fit.width.max(1.0)).clamp(3.0, 20.0)
        }
    }

    fn neighbor(&self, step: i32) -> Option<&Sheet> {
        if step > 0 {
            self.next.as_ref()
        } else {
            self.previous.as_ref()
        }
    }

    /// The zoom after a double tap
    fn close_up(&self, fit: Size, bounds: Size) -> f32 {
        // Fill the other side, which is the width of an upright page
        let fill = (bounds.width / fit.width).max(bounds.height / fit.height);
        let zoom = if fill > 1.2 { fill } else { 2.5 };
        zoom.min(self.max_zoom(fit))
    }

    fn finger_down(&self, state: &mut State, id: touch::Finger, at: Point, now: Instant) {
        if state.fingers.len() >= 2 || matches!(state.motion, Some(Motion::Slide { .. })) {
            return;
        }
        state.motion = None;
        state.fingers.push((id, at));
        state.trail.clear();
        if state.fingers.len() == 1 {
            state.mode = Mode::Press;
            state.start = at;
            state.since = now;
        } else {
            state.mode = Mode::Pinch;
            state.slide = 0.0;
            state.waiting = None;
        }
    }

    fn finger_moved(&self, state: &mut State, id: touch::Finger, at: Point, bounds: Size) {
        let Some(i) = state.fingers.iter().position(|x| x.0 == id) else {
            return;
        };
        let before = state.fingers[i].1;
        let fit = fitted(self.current.size, bounds);
        if let (Mode::Pinch, [a, b]) = (state.mode, state.fingers.as_slice()) {
            let (a, b) = (a.1, b.1);
            state.fingers[i].1 = at;
            let (c, d) = (state.fingers[0].1, state.fingers[1].1);
            let middle = |a: Point, b: Point| {
                Vector::new(
                    f32::midpoint(a.x, b.x) - bounds.width / 2.0,
                    f32::midpoint(a.y, b.y) - bounds.height / 2.0,
                )
            };
            let (old, new) = (middle(a, b), middle(c, d));
            let factor = c.distance(d) / a.distance(b).max(1.0);
            let zoom = (state.view.zoom * factor).clamp(0.7, self.max_zoom(fit) * 1.2);
            let mut view = state.view.zoomed(zoom, old);
            view.pan = view.pan + (new - old);
            state.view = view;
            return;
        }
        state.fingers[i].1 = at;
        state.trail.push((Instant::now(), at));
        if state.trail.len() > 12 {
            state.trail.remove(0);
        }
        if state.mode == Mode::Press {
            let by = at - state.start;
            if by.x.hypot(by.y) < SLOP {
                return;
            }
            state.waiting = None;
            let limits = state.view.limits(fit, bounds);
            state.mode = decide(by, state.view, limits, self.document);
            // Without a jump by the way that it took to decide
            state.start = at;
            return;
        }
        match state.mode {
            Mode::Pan => {
                state.view.pan = state.view.pan + (at - before);
                state.view = state.view.clamped(fit, bounds);
            }
            Mode::Turn => {
                let by = at.x - state.start.x;
                let step = if by < 0.0 { 1 } else { -1 };
                state.slide = if self.neighbor(step).is_some() {
                    by
                } else {
                    by / 4.0
                };
            }
            _ => {}
        }
    }

    /// Returns what it means, if anything
    fn finger_up(
        &self,
        state: &mut State,
        id: touch::Finger,
        bounds: Size,
        now: Instant,
    ) -> Option<PagerEvent> {
        let i = state.fingers.iter().position(|x| x.0 == id)?;
        let (_, at) = state.fingers.remove(i);
        let fit = fitted(self.current.size, bounds);
        match state.mode {
            Mode::Pinch => {
                let zoom = state.view.zoom.clamp(1.0, self.max_zoom(fit));
                let to = View {
                    zoom,
                    pan: state.view.pan * (zoom / state.view.zoom),
                }
                .clamped(fit, bounds);
                state.motion = Some(Motion::View {
                    from: state.view,
                    to,
                    start: now,
                });
                // The other finger does nothing until it is lifted, too
                state.mode = Mode::Ignore;
            }
            Mode::Pan => {
                let speed = state.speed(now);
                if speed.x.hypot(speed.y) > 100.0 {
                    state.motion = Some(Motion::Fling { speed, last: now });
                }
            }
            Mode::Turn => {
                let speed = state.speed(now).x;
                let step = if state.slide < 0.0 { 1 } else { -1 };
                let along = speed * state.slide > 0.0;
                let far = state.slide.abs() > bounds.width * TURN && (along || speed.abs() < 200.0);
                let turns = self.neighbor(step).is_some() && (far || along && speed.abs() > FLICK);
                state.motion = Some(Motion::Slide {
                    from: state.slide,
                    to: if turns {
                        -(step as f32) * (bounds.width + GAP)
                    } else {
                        0.0
                    },
                    start: now,
                    step: if turns { step } else { 0 },
                });
            }
            Mode::Over => {
                let by = at.y - state.start.y;
                let step = if by < 0.0 { 1 } else { -1 };
                let fast = state.speed(now).y.abs() > FLICK;
                if (by.abs() > 90.0 || fast) && self.neighbor(step).is_some() {
                    state.arrive = step;
                    return Some(PagerEvent::Step(step));
                }
            }
            Mode::Press if now - state.since < LONG => {
                let center = Vector::new(at.x - bounds.width / 2.0, at.y - bounds.height / 2.0);
                let again = state
                    .waiting
                    .take()
                    .is_some_and(|(time, place)| now - time < DOUBLE && place.distance(at) < 60.0);
                if !again {
                    state.waiting = Some((now, at));
                    return None;
                }
                let to = if state.view.zoom > 1.05 {
                    FIT
                } else {
                    state.view.zoomed(self.close_up(fit, bounds), center)
                };
                state.motion = Some(Motion::View {
                    from: state.view,
                    to: to.clamped(fit, bounds),
                    start: now,
                });
            }
            _ => {}
        }
        None
    }

    /// Go on with what moves by itself. Returns what it means when it ended.
    fn animate(&self, state: &mut State, bounds: Size, now: Instant) -> Option<PagerEvent> {
        let ease = |start: Instant| {
            let t = ((now - start).as_secs_f32() / ANIMATION.as_secs_f32()).min(1.0);
            (1.0 - (1.0 - t).powi(3), t >= 1.0)
        };
        match state.motion? {
            Motion::View { from, to, start } => {
                let (t, done) = ease(start);
                state.view = from.between(to, t);
                if done {
                    state.motion = None;
                }
            }
            Motion::Slide {
                from,
                to,
                start,
                step,
            } => {
                let (t, done) = ease(start);
                state.slide = (to - from).mul_add(t, from);
                if done {
                    state.motion = None;
                    if step != 0 {
                        state.arrive = 1;
                        return Some(PagerEvent::Step(step));
                    }
                    state.slide = 0.0;
                }
            }
            Motion::Fling { speed, last } => {
                let time = (now - last).as_secs_f32().min(0.05);
                let fit = fitted(self.current.size, bounds);
                state.view.pan = state.view.pan + speed * time;
                state.view = state.view.clamped(fit, bounds);
                let speed = speed * (-3.5 * time).exp();
                state.motion =
                    (speed.x.hypot(speed.y) > 20.0).then_some(Motion::Fling { speed, last: now });
            }
        }
        None
    }

    fn frame<'s>(sheet: &'s Sheet, since: Instant, now: Instant) -> Option<(&'s Handle, Duration)> {
        let frames = sheet.frames.as_ref()?;
        let total: Duration = frames.iter().map(|x| x.1).sum();
        let mut at =
            Duration::from_millis(((now - since).as_millis() % total.as_millis().max(1)) as u64);
        for (handle, delay) in frames.iter() {
            if at < *delay {
                return Some((handle, *delay - at));
            }
            at -= *delay;
        }
        None
    }
}

impl<Message> Widget<Message, Theme, Renderer> for Pager<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::new(Some(self.current.key)))
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<State>();
        let bounds = limits.max();
        let fit = fitted(self.current.size, bounds);
        if state.key != Some(self.current.key) {
            let zoom = if self.document { state.view.zoom } else { 1.0 };
            let mut view = View {
                zoom,
                pan: Vector::new(state.view.pan.x, 0.0),
            };
            view.pan.y = view.limits(fit, bounds).y * if state.arrive < 0 { -1.0 } else { 1.0 };
            *state = State {
                view,
                ..State::new(Some(self.current.key))
            };
        }
        // Turning the tablet leaves no empty space, either
        if state.fingers.is_empty() && state.motion.is_none() {
            state.view = state.view.clamped(fit, bounds);
        }
        layout::Node::new(bounds)
    }

    #[allow(clippy::too_many_lines)]
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let area = layout.bounds();
        let bounds = area.size();
        let local = |x: Point| Point::new(x.x - area.x, x.y - area.y);
        let now = Instant::now();
        let mut result = None;
        let used = match *event {
            Event::Touch(touch::Event::FingerPressed { id, position }) => {
                if shell.is_event_captured() || !area.contains(position) {
                    return;
                }
                self.finger_down(state, id, local(position), now);
                true
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                self.finger_moved(state, id, local(position), bounds);
                state.fingers.iter().any(|x| x.0 == id)
            }
            Event::Touch(touch::Event::FingerLifted { id, .. }) => {
                let known = state.fingers.iter().any(|x| x.0 == id);
                result = self.finger_up(state, id, bounds, now);
                known
            }
            Event::Touch(touch::Event::FingerLost { id, .. }) => {
                let known = state.fingers.iter().any(|x| x.0 == id);
                if known {
                    state.fingers.clear();
                    let fit = fitted(self.current.size, bounds);
                    if state.slide == 0.0 {
                        let mut to = state.view;
                        to.zoom = to.zoom.clamp(1.0, self.max_zoom(fit));
                        state.view = to.clamped(fit, bounds);
                    } else {
                        state.motion = Some(Motion::Slide {
                            from: state.slide,
                            to: 0.0,
                            start: now,
                            step: 0,
                        });
                    }
                    state.mode = Mode::Ignore;
                }
                known
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(at) = cursor.position_over(area) else {
                    return;
                };
                if shell.is_event_captured() {
                    return;
                }
                state.mouse = true;
                self.finger_down(state, MOUSE, local(at), now);
                true
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if state.mouse => {
                self.finger_moved(state, MOUSE, local(position), bounds);
                true
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.mouse => {
                state.mouse = false;
                result = self.finger_up(state, MOUSE, bounds, now);
                true
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let Some(at) = cursor.position_over(area) else {
                    return;
                };
                let y = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y,
                    mouse::ScrollDelta::Pixels { y, .. } => y / 60.0,
                };
                let fit = fitted(self.current.size, bounds);
                let zoom = (state.view.zoom * 1.2_f32.powf(y)).clamp(1.0, self.max_zoom(fit));
                let at = local(at);
                let center = Vector::new(at.x - bounds.width / 2.0, at.y - bounds.height / 2.0);
                state.motion = None;
                state.view = state.view.zoomed(zoom, center).clamped(fit, bounds);
                true
            }
            Event::Window(window::Event::RedrawRequested(_)) => {
                result = self.animate(state, bounds, now);
                if result.is_none()
                    && let Some((time, _)) = state.waiting
                    && now >= time + DOUBLE
                    && state.fingers.is_empty()
                {
                    state.waiting = None;
                    result = Some(PagerEvent::Tap);
                }
                false
            }
            _ => return,
        };
        if used {
            shell.capture_event();
            shell.request_redraw();
        }
        if state.motion.is_some() {
            shell.request_redraw();
        } else if let Some((time, _)) = state.waiting {
            shell.request_redraw_at(window::RedrawRequest::At(time + DOUBLE));
        } else if let Some((_, wait)) = Self::frame(&self.current, state.shown_since, now) {
            shell.request_redraw_at(window::RedrawRequest::At(now + wait));
        }
        if let Some(event) = result {
            shell.publish((self.on_event)(event));
        } else if state.motion.is_none() && state.fingers.is_empty() && bounds.width > 0.0 {
            // At rest: ask for the pixels that this zoom can show, on a screen with one and a half pixels per point
            let fit = fitted(self.current.size, bounds);
            let pixels = (fit.width.max(fit.height) * state.view.zoom * 1.5).ceil() as u32;
            if pixels != state.sent {
                state.sent = pixels;
                shell.publish((self.on_event)(PagerEvent::Pixels(pixels)));
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use cosmic::iced::core::Renderer as _;
        use image::Renderer as _;
        let state = tree.state.downcast_ref::<State>();
        let area = layout.bounds();
        let Some(clip) = area.intersection(viewport) else {
            return;
        };
        let mut paint = |sheet: &Sheet, view: View, offset: f32, frame: Option<&Handle>| {
            let fit = fitted(sheet.size, area.size());
            let size = Size::new(fit.width * view.zoom, fit.height * view.zoom);
            let place = Rectangle::new(
                Point::new(
                    area.center_x() - size.width / 2.0 + view.pan.x + offset,
                    area.center_y() - size.height / 2.0 + view.pan.y,
                ),
                size,
            );
            if place.intersection(&clip).is_none() {
                return;
            }
            // White paper until the page is drawn, and below the letters of it
            if self.document {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: place,
                        ..Default::default()
                    },
                    Color::WHITE,
                );
            }
            // The preview stays below the sharp one, which appears a little later
            let handles = [frame.or(sheet.preview.as_ref()), sheet.detail.as_ref()];
            for handle in handles.into_iter().flatten() {
                renderer.draw_image(image::Image::new(handle.clone()), place, clip);
            }
        };
        let frame = Self::frame(&self.current, state.shown_since, Instant::now()).map(|x| x.0);
        paint(&self.current, state.view, state.slide, frame);
        if state.slide != 0.0 {
            let step = if state.slide < 0.0 { 1 } else { -1 };
            if let Some(sheet) = self.neighbor(step) {
                let offset = (step as f32).mul_add(area.width + GAP, state.slide);
                let mut view = FIT;
                if self.document {
                    // The same place as after the turn: the top of the page
                    view.zoom = state.view.zoom;
                    let limits = view.limits(fitted(sheet.size, area.size()), area.size());
                    view.pan = Vector::new(state.view.pan.x, limits.y);
                }
                paint(sheet, view, offset, None);
            }
        }
    }
}

impl<'a, Message: 'a> From<Pager<'a, Message>> for Element<'a, Message> {
    fn from(pager: Pager<'a, Message>) -> Self {
        Element::new(pager)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Size = Size::new(1280.0, 800.0);

    #[test]
    fn zoom_keeps_the_place_below_the_fingers() {
        let point = Vector::new(300.0, -200.0);
        let view = FIT.zoomed(2.0, point).zoomed(3.0, point);
        // The place at `point` was 300, -200 from the centre of the picture, and is three times as far now
        assert!((view.pan.x + 300.0 * 3.0 - 300.0).abs() < 0.01);
        assert!((view.pan.y - 200.0 * 3.0 + 200.0).abs() < 0.01);
    }

    #[test]
    fn no_empty_space() {
        let fit = fitted(Size::new(4000.0, 3000.0), WINDOW);
        assert_eq!((fit.height.round(), fit.width.round()), (800.0, 1067.0));
        let far = View {
            zoom: 2.0,
            pan: Vector::new(5000.0, -5000.0),
        }
        .clamped(fit, WINDOW);
        assert!((far.pan.x - (fit.width * 2.0 - 1280.0) / 2.0).abs() < 0.01);
        assert!((far.pan.y + 400.0).abs() < 0.01);
        let back = View { zoom: 1.0, ..far }.clamped(fit, WINDOW);
        assert!(back.pan.x.abs() < 0.01 && back.pan.y.abs() < 0.01);
    }

    #[test]
    fn a_finger_pans_or_turns() {
        let fit = fitted(Size::new(4000.0, 3000.0), WINDOW);
        let zoomed = View { zoom: 2.0, ..FIT };
        let limits = zoomed.limits(fit, WINDOW);
        let none = Vector::ZERO;
        let left = Vector::new(-12.0, 2.0);
        assert_eq!(decide(left, FIT, none, false), Mode::Turn);
        assert_eq!(decide(left, zoomed, limits, false), Mode::Pan);
        // At the right end of a zoomed picture the next one comes
        let end = View {
            pan: Vector::new(-limits.x, 0.0),
            ..zoomed
        };
        assert_eq!(decide(left, end, limits, false), Mode::Turn);
        assert_eq!(
            decide(Vector::new(12.0, 2.0), end, limits, false),
            Mode::Pan
        );
        // Up and down only matters for documents
        let up = Vector::new(1.0, -12.0);
        assert_eq!(decide(up, FIT, none, false), Mode::Ignore);
        assert_eq!(decide(up, FIT, none, true), Mode::Over);
    }
}
