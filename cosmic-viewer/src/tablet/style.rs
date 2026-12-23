// SPDX-License-Identifier: GPL-3.0-only

use super::{MARGIN, Message, TOUCH};
use cosmic::{
    Apply, Element,
    iced::{Alignment, Background, Border, Color, Degrees, Length, gradient::Linear},
    theme,
    widget::{self, button, container},
};

/// A panel below the button for the menu
pub fn sheet(content: Element<'_, Message>, width: f32) -> Element<'_, Message> {
    widget::container(content)
        .padding([8, 0])
        .width(width)
        .class(theme::Container::custom(|theme| {
            let cosmic = theme.cosmic();
            let component = &cosmic.background(false).component;
            container::Style {
                background: Some(Background::Color(component.base.into())),
                text_color: Some(component.on.into()),
                icon_color: Some(component.on.into()),
                border: Border {
                    radius: cosmic.radius_m().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
        .apply(widget::container)
        .width(Length::Fill)
        .align_x(Alignment::End)
        .padding([68, MARGIN, 0, MARGIN])
        .into()
}

pub fn card() -> theme::Button {
    let style = |theme: &cosmic::Theme, pressed: bool, hovered: bool| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(false).component;
        let color = if pressed {
            component.pressed
        } else if hovered {
            component.hover
        } else {
            component.base
        };
        let mut style = button::Style::new();
        style.border_radius = cosmic.radius_s().into();
        style.background = Some(Background::Color(color.into()));
        // A picture covers the background, so something has to lie over it
        if pressed {
            style.overlay = Some(Background::Color(Color::from_rgba(0.5, 0.5, 0.5, 0.4)));
        }
        style.text_color = Some(component.on.into());
        style.icon_color = Some(component.on.into());
        style
    };
    theme::Button::Custom {
        active: Box::new(move |_, theme| style(theme, false, false)),
        disabled: Box::new(move |theme| style(theme, false, false)),
        hovered: Box::new(move |_, theme| style(theme, false, true)),
        pressed: Box::new(move |_, theme| style(theme, true, true)),
    }
}

pub fn overlay_button<'a>(name: &'static str, message: Message) -> Element<'a, Message> {
    let style = |gray: f32, alpha: f32| {
        let mut style = button::Style::new();
        style.background = Some(Background::Color(Color::from_rgba(gray, gray, gray, alpha)));
        style.border_radius = 100.0.into();
        style.icon_color = Some(Color::WHITE);
        style.text_color = Some(Color::WHITE);
        style
    };
    widget::icon::from_name(name)
        .size(24)
        .apply(widget::container)
        .center(TOUCH)
        .apply(widget::button::custom)
        .padding(0)
        .class(theme::Button::Custom {
            active: Box::new(move |_, _| style(0.2, 0.65)),
            disabled: Box::new(move |_| style(0.2, 0.4)),
            hovered: Box::new(move |_, _| style(0.2, 0.75)),
            pressed: Box::new(move |_, _| style(0.5, 1.0)),
        })
        .on_press(message)
        .into()
}

/// The name on the picture of a document
pub fn label() -> theme::Container<'static> {
    theme::Container::custom(|_| container::Style {
        background: Some(Background::Color(Color::from_rgba(0.1, 0.1, 0.1, 0.85))),
        text_color: Some(Color::WHITE),
        border: Border {
            radius: [0.0, 0.0, 8.0, 8.0].into(),
            ..Default::default()
        },
        ..Default::default()
    })
}

/// Darkens the picture below the controls, from the edge inwards. The white pages of a document need more than that.
pub fn scrim(top: bool, solid: bool) -> theme::Container<'static> {
    theme::Container::custom(move |_| {
        if solid {
            return container::Style {
                background: Some(Background::Color(Color::from_rgba(0.1, 0.1, 0.1, 0.95))),
                text_color: Some(Color::WHITE),
                icon_color: Some(Color::WHITE),
                ..Default::default()
            };
        }
        let dark = Color::from_rgba(0.0, 0.0, 0.0, 0.8);
        let (start, end) = if top {
            (dark, Color::TRANSPARENT)
        } else {
            (Color::TRANSPARENT, dark)
        };
        container::Style {
            background: Some(Background::Gradient(
                Linear::new(Degrees(180.0))
                    .add_stop(0.0, start)
                    .add_stop(1.0, end)
                    .into(),
            )),
            text_color: Some(Color::WHITE),
            icon_color: Some(Color::WHITE),
            ..Default::default()
        }
    })
}
