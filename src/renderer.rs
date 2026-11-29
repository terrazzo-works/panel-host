//! The **only** module allowed to touch Iced widget APIs.
//!
//! `DisplayBlock -> widget` mapping lives here so the contract types never leak
//! into the layout code and the layout code never leaks into the runtime.

use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Border, Color, Element, Length, Shadow, Theme};

use crate::runtime::{BadgeStatus, DisplayBlock};
use crate::{App, Message};

const PANEL_BG: Color = Color::from_rgba(0.07, 0.08, 0.11, 0.88);
const HAIRLINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.08);
const MUTED: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.55);

pub fn view(app: &App) -> Element<'_, Message> {
    let mut body = column![].spacing(10).width(Length::Fill);

    if app.scheduler.is_empty() {
        body = body.push(
            text("No plugins installed.\nDrop a plugin package into the plugins directory.")
                .size(13)
                .color(MUTED),
        );
    } else if app.settings_open {
        body = body.push(settings_form(app));
    } else if let Some(slot) = app.scheduler.get(app.selected) {
        if slot.blocks.is_empty() {
            body = body.push(
                text(if slot.state.label() == "running" {
                    "Loading…"
                } else {
                    "Nothing to show yet."
                })
                .size(13)
                .color(MUTED),
            );
        } else {
            for block in &slot.blocks {
                body = body.push(render_block(block));
            }
        }
    }

    let content = column![header(app), tabs(app), body, footer(app)]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill);

    container(content)
        .padding(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(PANEL_BG.into()),
            border: Border {
                radius: 14.0.into(),
                width: 1.0,
                color: HAIRLINE,
            },
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: iced::Vector::new(0.0, 6.0),
                blur_radius: 24.0,
            },
            text_color: Some(Color::WHITE),
            ..container::Style::default()
        })
        .into()
}

/// Maps one contract block to a widget. The contract drives the palette.
fn render_block(block: &DisplayBlock) -> Element<'_, Message> {
    match block {
        DisplayBlock::Text(value) => text(value.as_str()).size(13).into(),

        DisplayBlock::List(items) => {
            let mut list = column![].spacing(4).width(Length::Fill);
            for item in items {
                list = list.push(
                    row![
                        text("•").size(13).color(MUTED),
                        text(item.as_str()).size(13)
                    ]
                    .spacing(6)
                    .width(Length::Fill),
                );
            }
            list.into()
        }

        DisplayBlock::Badge(badge) => {
            let status = badge.status;
            container(
                text(badge.text.as_str())
                    .size(12)
                    .color(status_color(status)),
            )
            .padding([2, 8])
            .style(move |_theme: &Theme| container::Style {
                background: Some(status_tint(status).into()),
                border: Border {
                    radius: 999.0.into(),
                    width: 1.0,
                    color: status_color(status),
                },
                ..container::Style::default()
            })
            .into()
        }
    }
}

fn status_color(status: BadgeStatus) -> Color {
    match status {
        BadgeStatus::Ok => Color::from_rgb(0.35, 0.86, 0.55),
        BadgeStatus::Warn => Color::from_rgb(0.98, 0.72, 0.25),
        BadgeStatus::Error => Color::from_rgb(0.98, 0.42, 0.42),
    }
}

fn status_tint(status: BadgeStatus) -> Color {
    let base = status_color(status);
    Color::from_rgba(base.r, base.g, base.b, 0.14)
}

fn header(app: &App) -> Element<'_, Message> {
    let title = app
        .scheduler
        .get(app.selected)
        .map(|slot| slot.display_name().to_owned())
        .unwrap_or_else(|| "Terrazzo".to_owned());

    row![
        text(title).size(15),
        container("").width(Length::Fill),
        button(text("↻").size(13))
            .on_press(Message::Refresh)
            .padding(4),
        button(text("⚙").size(13))
            .on_press(Message::ToggleSettings)
            .padding(4),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center)
    .into()
}

fn tabs(app: &App) -> Element<'_, Message> {
    let mut row = row![].spacing(6).width(Length::Fill);

    for (index, slot) in app.scheduler.slots().iter().enumerate() {
        let label = if slot.state.label() == "faulted" {
            format!("{} ⚠", slot.display_name())
        } else {
            slot.display_name().to_owned()
        };

        row = row.push(
            button(text(label).size(11))
                .on_press(Message::SelectPlugin(index))
                .padding([3, 8]),
        );
    }

    row.into()
}

fn footer(app: &App) -> Element<'_, Message> {
    let status = match app.scheduler.get(app.selected) {
        Some(slot) => match (&slot.error, slot.state.label()) {
            (Some(error), _) => format!("{} · {}", slot.state.label(), error),
            (None, state) => {
                let last = slot.last_run.map(|_| " · just now").unwrap_or_default();
                format!("{state}{last}")
            }
        },
        None => "no plugin selected".to_owned(),
    };

    text(status).size(11).color(MUTED).into()
}

/// Settings form: config properties from the manifest schema plus the declared
/// credentials. Secrets are typed into a masked field and handed to the keychain.
fn settings_form(app: &App) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(app.selected) else {
        return text("no plugin selected").size(12).color(MUTED).into();
    };

    let mut form = column![
        text("Settings").size(13),
        text(slot.id().to_owned()).size(11).color(MUTED),
    ]
    .spacing(8)
    .width(Length::Fill);

    if let Some(schema) = &slot.plugin.manifest.config {
        for (key, property) in &schema.properties {
            let label = property.title.clone().unwrap_or_else(|| key.clone());
            let value = app.draft.get(key).cloned().unwrap_or_default();
            let key_owned = key.clone();
            form = form.push(
                column![
                    text(label).size(11).color(MUTED),
                    text_input("", &value)
                        .on_input(move |input| Message::FieldChanged(key_owned.clone(), input))
                        .padding(6)
                        .size(12),
                ]
                .spacing(2),
            );
        }
    }

    for spec in &slot.plugin.manifest.credentials {
        let value = app.draft.get(&spec.key).cloned().unwrap_or_default();
        let key_owned = spec.key.clone();
        form = form.push(
            column![
                text(spec.label.clone()).size(11).color(MUTED),
                text_input(
                    if spec.required {
                        "required"
                    } else {
                        "optional"
                    },
                    &value
                )
                .on_input(move |input| Message::FieldChanged(key_owned.clone(), input))
                .secure(spec.secret)
                .padding(6)
                .size(12),
            ]
            .spacing(2),
        );
    }

    form = form.push(
        row![
            button(text("Save").size(12)).on_press(Message::SaveSettings),
            button(text("Cancel").size(12)).on_press(Message::ToggleSettings),
        ]
        .spacing(6),
    );

    scrollable(form).height(Length::Fill).into()
}
