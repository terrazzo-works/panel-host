//! The **only** module allowed to touch Iced widget APIs.
//!
//! `DisplayBlock -> widget` mapping lives here so the contract types never leak
//! into the layout code and the layout code never leaks into the runtime.

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, slider, text, text_input,
};
use iced::window::{self, Direction};
use iced::{Border, Color, Element, Length, Shadow, Theme};

use crate::panels::Layout;
use crate::runtime::{BadgeStatus, DisplayBlock};
use crate::settings::PanelPrefs;
use crate::{App, Message};

const HAIRLINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.08);
const MUTED: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.55);

fn panel_bg(alpha: f32) -> Color {
    Color::from_rgba(0.07, 0.08, 0.11, alpha)
}

/// Dispatches on the window id: the panel and the settings popup are separate
/// OS windows with completely different chrome.
pub fn view(app: &App, window: window::Id) -> Element<'_, Message> {
    if Some(window) == app.settings {
        settings_window(app)
    } else if Some(window) == app.manager {
        manager_window(app)
    } else if Some(window) == app.panels_window {
        panels_window(app)
    } else {
        panel(app)
    }
}

fn panel(app: &App) -> Element<'_, Message> {
    let surface = surface(app);

    let mut content = column![header(app)].spacing(10).width(Length::Fill);

    if app.editing {
        content = content.push(edit_bar()).push(edit_controls(app));
    }

    let content = content
        .push(surface)
        .push(footer(app))
        .width(Length::Fill)
        .height(Length::Fill);

    let alpha = app.prefs.opacity;

    container(content)
        .padding(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_theme: &Theme| container::Style {
            background: Some(panel_bg(alpha).into()),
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

/// Renders the main surface according to the configured layout.
///
/// `Carousel` shows one `(panel, plugin)` slide at a time; `Tiled` stacks every
/// panel and lets each of them rotate internally.
fn surface(app: &App) -> Element<'_, Message> {
    if app.scheduler.is_empty() {
        return hint("No plugins installed.\nDrop a plugin package into the plugins directory.");
    }

    match app.panels.layout {
        Layout::Carousel => {
            let slides = app.slides();
            if slides.is_empty() {
                return hint("没有可展示的插件 · 用 ▦ 面板管理选择插件");
            }
            let (panel_index, plugin_index) = slides[app.surface_cursor % slides.len()];
            panel_card(app, panel_index, &[plugin_index])
        }
        Layout::Tiled => {
            let mut stack = column![].spacing(10).width(Length::Fill);

            for (index, panel) in app.panels.panels.iter().enumerate() {
                let plugins = app.panel_plugins(panel);
                let shown: Vec<usize> = if panel.carousel && plugins.len() > 1 {
                    let cursor = app.cursors.get(index).copied().unwrap_or(0);
                    vec![plugins[cursor % plugins.len()]]
                } else {
                    plugins
                };

                stack = stack.push(panel_card(app, index, &shown));
            }

            scrollable(stack).height(Length::Fill).into()
        }
    }
}

fn hint(message: impl Into<String>) -> Element<'static, Message> {
    text(message.into()).size(13).color(MUTED).into()
}

/// One configured panel: a titled card holding its plugins' sections.
fn panel_card<'a>(app: &'a App, index: usize, plugins: &[usize]) -> Element<'a, Message> {
    let name = app
        .panels
        .panels
        .get(index)
        .map(|panel| panel.name.clone())
        .unwrap_or_default();

    let mut card = column![row![
        text(name).size(10).color(MUTED),
        container("").width(Length::Fill),
    ]
    .align_y(iced::Alignment::Center)]
    .spacing(8)
    .width(Length::Fill);

    if plugins.is_empty() {
        card = card.push(hint("此面板还没有选择插件"));
    }

    for &plugin in plugins {
        card = card.push(plugin_section(app, plugin));
    }

    container(card)
        .padding(10)
        .width(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Color::from_rgba(1.0, 1.0, 1.0, 0.03).into()),
            border: Border {
                radius: 10.0.into(),
                width: 1.0,
                color: HAIRLINE,
            },
            ..container::Style::default()
        })
        .into()
}

/// One plugin inside a panel card.
fn plugin_section(app: &App, index: usize) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(index) else {
        return hint("");
    };

    let mut section = column![row![
        text(slot.display_name()).size(13),
        container("").width(Length::Fill),
        button(text("⚙").size(11))
            .on_press(Message::OpenSettingsFor(index))
            .padding(2),
    ]
    .align_y(iced::Alignment::Center)]
    .spacing(6)
    .width(Length::Fill);

    if !slot.enabled {
        section = section.push(hint("已禁用 · 用 ☰ 插件管理启用"));
    } else if slot.blocks.is_empty() {
        section = section.push(hint(if slot.state.label() == "running" {
            "Loading…"
        } else {
            "Nothing to show yet."
        }));
    } else {
        for block in &slot.blocks {
            section = section.push(render_block(block));
        }
    }

    section.into()
}

/// The panel manager: layout, per-panel plugin selection, panel lifecycle.
fn panels_window(app: &App) -> Element<'_, Message> {
    let mut stack = column![].spacing(10).width(Length::Fill);

    for (index, panel) in app.panels.panels.iter().enumerate() {
        let mut chips = row![].spacing(6).width(Length::Fill);
        let mut has_plugins = false;

        for slot in app.scheduler.slots() {
            has_plugins = true;
            let selected = panel.plugins.iter().any(|id| id == slot.id());
            let label = if selected {
                format!("✓ {}", slot.display_name())
            } else {
                slot.display_name().to_owned()
            };

            chips = chips.push(
                button(text(label).size(11))
                    .on_press(Message::TogglePanelPlugin(index, slot.id().to_owned()))
                    .padding([3, 8]),
            );
        }

        if !has_plugins {
            chips = chips.push(text("没有可用插件").size(10).color(MUTED));
        }

        let header = row![
            text(panel.name.clone()).size(13),
            container("").width(Length::Fill),
            button(
                text(if panel.carousel {
                    "轮播 ✓"
                } else {
                    "轮播"
                })
                .size(11)
            )
            .on_press(Message::TogglePanelCarousel(index))
            .padding([3, 8]),
            button(text("删除").size(11))
                .on_press(Message::RemovePanel(index))
                .padding([3, 8]),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);

        stack = stack.push(
            container(column![header, chips].spacing(8).width(Length::Fill))
                .padding(8)
                .width(Length::Fill)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Color::from_rgba(1.0, 1.0, 1.0, 0.04).into()),
                    border: Border {
                        radius: 8.0.into(),
                        width: 1.0,
                        color: HAIRLINE,
                    },
                    ..container::Style::default()
                }),
        );
    }

    let rotation = app.panels.rotation_secs;

    popup_card(
        column![
            text("面板管理").size(15),
            row![
                text("布局").size(11).color(MUTED),
                button(text(format!("{}（点击切换）", app.panels.layout.label())).size(11))
                    .on_press(Message::SetLayout(app.panels.layout.next()))
                    .padding([3, 8]),
                text(format!("每 {rotation}s 轮换")).size(10).color(MUTED),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            text("不勾选任何插件的面板 = 展示全部已启用插件")
                .size(10)
                .color(MUTED),
            scrollable(stack).height(Length::Fill),
            row![
                button(text("新增面板").size(11))
                    .on_press(Message::AddPanel)
                    .padding([3, 8]),
                button(text("Close").size(12)).on_press(Message::ClosePanels),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .height(Length::Fill)
        .into(),
    )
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
        button(text("☰").size(13))
            .on_press(Message::OpenManager)
            .padding(4),
        button(text("▦").size(13))
            .on_press(Message::OpenPanels)
            .padding(4),
        button(text("⚙").size(13))
            .on_press(Message::OpenSettings)
            .padding(4),
        button(text(if app.editing { "✓" } else { "✥" }).size(13))
            .on_press(Message::ToggleEditMode)
            .padding(4),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center)
    .into()
}

/// Edit mode: the panel is decoration-less, so the window can only be moved or
/// resized through explicit `window::drag` / `window::drag_resize` calls.
fn edit_bar() -> Element<'static, Message> {
    mouse_area(
        container(text("✥ 按住拖动窗口").size(11).color(MUTED))
            .width(Length::Fill)
            .center_x(Length::Fill)
            .padding([4, 6]),
    )
    .on_press(Message::DragPanel)
    .into()
}

fn edit_controls(app: &App) -> Element<'_, Message> {
    row![
        text("透明度").size(11).color(MUTED),
        slider(
            PanelPrefs::MIN_OPACITY..=1.0,
            app.prefs.opacity,
            Message::OpacityChanged
        )
        .width(Length::Fill),
        resize_handle("↔", Direction::East),
        resize_handle("↕", Direction::South),
        resize_handle("◢", Direction::SouthEast),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center)
    .into()
}

fn resize_handle(label: &'static str, direction: Direction) -> Element<'static, Message> {
    mouse_area(text(label).size(12).color(MUTED))
        .on_press(Message::ResizePanel(direction))
        .into()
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

/// Shared chrome for the two popups (settings, plugin manager).
fn popup_card(content: Element<'_, Message>) -> Element<'_, Message> {
    container(content)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Color::from_rgba(0.09, 0.10, 0.14, 0.98).into()),
            border: Border {
                radius: 12.0.into(),
                width: 1.0,
                color: HAIRLINE,
            },
            text_color: Some(Color::WHITE),
            ..container::Style::default()
        })
        .into()
}

/// The plugin manager: enable/disable every plugin and jump to its settings.
fn manager_window(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(8).width(Length::Fill);

    if app.scheduler.is_empty() {
        list = list.push(text("没有安装任何插件").size(12).color(MUTED));
    }

    for (index, slot) in app.scheduler.slots().iter().enumerate() {
        let state = if slot.enabled {
            slot.state.label()
        } else {
            "disabled"
        };

        let actions = row![
            button(text(if slot.enabled { "禁用" } else { "启用" }).size(11))
                .on_press(Message::TogglePlugin(index))
                .padding([3, 8]),
            button(text("设置").size(11))
                .on_press(Message::OpenSettingsFor(index))
                .padding([3, 8]),
        ]
        .spacing(6);

        let entry = row![
            column![
                text(format!(
                    "{} · {}",
                    slot.display_name(),
                    slot.plugin.manifest.version
                ))
                .size(13),
                text(format!("{} · {state}", slot.id()))
                    .size(10)
                    .color(MUTED),
            ]
            .spacing(2)
            .width(Length::Fill),
            actions,
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        list = list.push(container(entry).padding(8).width(Length::Fill).style(
            |_theme: &Theme| container::Style {
                background: Some(Color::from_rgba(1.0, 1.0, 1.0, 0.04).into()),
                border: Border {
                    radius: 8.0.into(),
                    width: 1.0,
                    color: HAIRLINE,
                },
                ..container::Style::default()
            },
        ));
    }

    popup_card(
        column![
            text("插件管理").size(15),
            text("禁用后不再调度，已渲染内容会清空；配置与凭据保留。")
                .size(10)
                .color(MUTED),
            scrollable(list).height(Length::Fill),
            row![button(text("Close").size(12)).on_press(Message::CloseManager)].spacing(8),
        ]
        .spacing(12)
        .height(Length::Fill)
        .into(),
    )
}

/// The settings popup is its own OS window: the panel surface stays a dashboard.
fn settings_window(app: &App) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(app.selected) else {
        return container(text("no plugin selected").size(12).color(MUTED))
            .padding(16)
            .into();
    };

    let heading = column![
        text("插件设置").size(15),
        text(slot.plugin.manifest.name.clone())
            .size(12)
            .color(MUTED),
        text(slot.id().to_owned()).size(10).color(MUTED),
    ]
    .spacing(2);

    container(
        column![
            heading,
            scrollable(form_fields(app)).height(Length::Fill),
            row![
                button(text("Save").size(12)).on_press(Message::SaveSettings),
                button(text("Cancel").size(12)).on_press(Message::CloseSettings),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .height(Length::Fill),
    )
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(|_theme: &Theme| container::Style {
        background: Some(Color::from_rgba(0.09, 0.10, 0.14, 0.98).into()),
        border: Border {
            radius: 12.0.into(),
            width: 1.0,
            color: HAIRLINE,
        },
        text_color: Some(Color::WHITE),
        ..container::Style::default()
    })
    .into()
}

/// Config properties from the manifest schema plus the declared credentials.
/// Secrets are typed into a masked field and handed to the keychain.
fn form_fields(app: &App) -> iced::widget::Column<'_, Message> {
    let mut form = column![].spacing(10).width(Length::Fill);

    let Some(slot) = app.scheduler.get(app.selected) else {
        return form.push(text("no plugin selected").size(12).color(MUTED));
    };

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

    form
}
