//! The **only** module allowed to touch Iced widget APIs.
//!
//! `Node -> widget` mapping lives here so the contract types never leak
//! into the layout code and the layout code never leaks into the runtime.

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, slider, text, text_input, Column, Row,
};
use iced::window::{self, Direction};
use iced::{Border, Color, Element, Length, Shadow, Theme};

use crate::panels::{PanelLayer, PanelSpec};
use crate::runtime::{Align, BadgeStatus, Layout, Node, Ui};
use crate::{manifest, panels, prefs, App, Message, Tab};

const HAIRLINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.08);
const MUTED: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.55);
const DANGER: Color = Color::from_rgb(0.98, 0.42, 0.42);

/// Colors the host paints itself.
///
/// iced styles its own widgets from the active [`Theme`], but everything here is
/// hand-drawn (cards, panel windows, secondary text), so those need a palette
/// too — otherwise 白天 would show light widgets floating on a dark card. One
/// palette therefore drives the main window **and** every panel.
#[derive(Debug, Clone, Copy)]
pub struct Ink {
    /// Solid background of the main window's card and the settings popup.
    pub card: Color,
    /// Base tint for a panel window, whose alpha comes from the panel's opacity.
    pub panel: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub danger: Color,
}

pub fn ink(theme: &Theme) -> Ink {
    if matches!(theme, Theme::Light) {
        Ink {
            card: Color::from_rgba(0.97, 0.97, 0.99, 0.98),
            panel: Color::from_rgb(0.97, 0.97, 0.99),
            border: Color::from_rgba(0.0, 0.0, 0.0, 0.12),
            text: Color::from_rgb(0.09, 0.10, 0.13),
            muted: Color::from_rgba(0.09, 0.10, 0.13, 0.62),
            danger: Color::from_rgb(0.72, 0.15, 0.15),
        }
    } else {
        Ink {
            card: Color::from_rgba(0.09, 0.10, 0.14, 0.98),
            panel: Color::from_rgb(0.07, 0.08, 0.11),
            border: HAIRLINE,
            text: Color::WHITE,
            muted: MUTED,
            danger: DANGER,
        }
    }
}

fn muted_text(theme: &Theme) -> iced::widget::text::Style {
    iced::widget::text::Style {
        color: Some(ink(theme).muted),
    }
}

fn danger_text(theme: &Theme) -> iced::widget::text::Style {
    iced::widget::text::Style {
        color: Some(ink(theme).danger),
    }
}

fn panel_bg(theme: &Theme, alpha: f32) -> Color {
    Color {
        a: alpha,
        ..ink(theme).panel
    }
}

/// Dispatches on the window id: management window, desktop panels and the
/// settings popup are separate OS windows with different chrome.
pub fn view(app: &App, window: window::Id) -> Element<'_, Message> {
    if Some(window) == app.main_window {
        main_view(app)
    } else if Some(window) == app.settings {
        settings_window(app)
    } else if Some(window) == app.install_dialog {
        install_dialog_view(app)
    } else if Some(window) == app.panel_dialog {
        panel_dialog_view(app)
    } else if let Some(index) = app.panel_for_window(window) {
        panel_window(app, index, window)
    } else {
        hint("这个窗口没有对应的视图")
    }
}

/// Header of the management window, including its own window controls: the
/// window is decoration-less on some setups, so minimize/quit live in-app.
///
/// The whole header is the drag handle — a narrow strip between the title and the
/// counters was too easy to miss, which made the window feel undraggable. The
/// buttons still win the press: `mouse_area` only acts when its content did not
/// capture the event.
fn main_header(app: &App) -> Element<'_, Message> {
    let bar = row![
        text("Terrazzo Panel").size(20),
        container("").width(Length::Fill),
        text(format!(
            "{} 个插件 · {} 个面板 · 每 {}s 轮换",
            app.scheduler.slots().len(),
            app.panels.panels.len(),
            app.panels.rotation_secs
        ))
        .size(11)
        .style(muted_text),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    let mut bar = bar;

    if let Some(window) = app.main_window {
        bar = bar.push(
            button(text("—").size(13))
                .on_press(Message::Minimize(window))
                .padding(4),
        );
    }

    let bar = bar.push(
        button(text("✕").size(13))
            .on_press(Message::Quit)
            .padding(4),
    );

    match app.main_window {
        Some(window) => mouse_area(bar)
            .on_press(Message::DragMain(window))
            .interaction(iced::mouse::Interaction::Grab)
            .into(),
        None => bar.into(),
    }
}

/// 主界面: the app's home window. 插件 / 面板 / 设置 are separate tabs — a plugin
/// is code, a panel is where it hangs on the desktop, and settings belong to the
/// host itself; mixing them in one column made all three harder to scan.
fn main_view(app: &App) -> Element<'_, Message> {
    let body = match app.tab {
        Tab::Plugins => plugin_tab(app),
        Tab::Panels => panel_tab(app),
        Tab::Settings => settings_tab(app),
    };

    let mut content = column![main_header(app), tab_bar(app), body]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill);

    if let Some(window) = app.main_window {
        content = content.push(
            row![
                container("").width(Length::Fill),
                resize_handle("◢", Message::ResizeMain(window, Direction::SouthEast)),
            ]
            .width(Length::Fill),
        );
    }

    popup_card(content.into())
}

/// Tab switcher with a live count per tab.
fn tab_bar(app: &App) -> Element<'_, Message> {
    let tabs = |tab: Tab| {
        let label = match tab {
            Tab::Plugins => format!("{} ({})", tab.label(), app.scheduler.slots().len()),
            Tab::Panels => format!("{} ({})", tab.label(), app.panels.panels.len()),
            Tab::Settings => tab.label().to_owned(),
        };
        let active = app.tab == tab;

        button(text(label).size(12))
            .on_press(Message::SetTab(tab))
            .padding([5, 16])
            .style(move |theme: &Theme, status| match active {
                true => button::primary(theme, status),
                false => button::text(theme, status),
            })
    };

    row![tabs(Tab::Plugins), tabs(Tab::Panels), tabs(Tab::Settings)]
        .spacing(6)
        .into()
}

/// Plugin tab: manage installed plugins (enable/disable, settings, uninstall)
/// and install a new one from a directory path.
fn plugin_tab(app: &App) -> Element<'_, Message> {
    column![
        scrollable(plugin_list(app)).height(Length::Fill),
        row![
            button(text("添加插件").size(12))
                .on_press(Message::OpenInstallDialog)
                .padding([4, 12]),
            button(text("全部刷新").size(12))
                .on_press(Message::Refresh)
                .padding([4, 12]),
        ]
        .spacing(8),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// Panel tab: the desktop surfaces and their batch actions.
fn panel_tab(app: &App) -> Element<'_, Message> {
    column![
        scrollable(panel_list(app)).height(Length::Fill),
        row![
            button(text("添加面板").size(12))
                .on_press(Message::OpenPanelDialog)
                .padding([4, 12]),
            button(text("隐藏面板").size(12))
                .on_press(Message::SetPanelsHidden(true))
                .padding([4, 12]),
            button(text("显示面板").size(12))
                .on_press(Message::SetPanelsHidden(false))
                .padding([4, 12]),
            button(text("取下全部").size(12))
                .on_press(Message::CloseAllPanels)
                .padding([4, 12]),
        ]
        .spacing(8),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// "添加插件" form: a path to a directory that already contains `plugin.json`
/// and its component. Installing copies it into the plugin root.
/// 添加插件 dialog: the three ways a plugin actually arrives — a link, a folder,
/// or an archive. All three are read on a worker thread.
fn install_dialog_view(app: &App) -> Element<'_, Message> {
    let mut kinds = row![].spacing(6);
    for kind in crate::InstallKind::ALL {
        kinds = kinds.push(
            button(text(kind.label()).size(12))
                .on_press(Message::InstallKindPicked(kind))
                .padding([5, 14])
                .style(
                    move |theme: &Theme, status| match app.install_kind == kind {
                        true => button::primary(theme, status),
                        false => button::text(theme, status),
                    },
                ),
        );
    }

    let placeholder = match app.install_kind {
        crate::InstallKind::Url => "https://example.com/gotify-inbox-0.1.0.zip",
        crate::InstallKind::Directory => "插件目录，例如 /home/me/gotify-inbox",
        crate::InstallKind::Archive => "压缩包路径，例如 /home/me/gotify-inbox.zip",
    };

    let mut source = row![text_input(placeholder, &app.install_input)
        .on_input(Message::InstallInputChanged)
        .on_submit(Message::StartInstall)
        .padding(6)
        .width(Length::Fill),]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    if app.install_kind.pickable() {
        source = source.push(
            button(text("选择…").size(12))
                .on_press(Message::PickInstallPath)
                .padding([4, 12]),
        );
    }

    let install_label = if app.installing {
        "安装中…"
    } else {
        "安装"
    };
    let mut install_button = button(text(install_label).size(12)).padding([4, 14]);
    if !app.installing {
        install_button = install_button.on_press(Message::StartInstall);
    }

    let mut form = column![
        text("添加插件").size(16),
        hint("三种来源任选：http(s) 链接、已解开的目录，或 .zip / .tar.gz 压缩包。"),
        kinds,
        source,
        row![
            install_button,
            button(text("关闭").size(12))
                .on_press(Message::CloseInstallDialog)
                .padding([4, 12]),
        ]
        .spacing(8),
    ]
    .spacing(10);

    if let Some(error) = &app.install_error {
        form = form.push(text(error.clone()).size(11).style(danger_text));
    }

    form = form.push(hint(
        "压缩包里要有 plugin.json 和它声明的 .wasm（根目录或单层子目录均可）。安装 = 复制到 \
         <数据目录>/terrazzo/plugins/<plugin-id>；manifest 与组件都在写入前校验。",
    ));

    popup_card(form.width(Length::Fill).into())
}

/// 添加面板 dialog: pick a kind. The list comes from the `PanelKind` registry, so
/// a new kind shows up here without touching this file.
fn panel_dialog_view(app: &App) -> Element<'_, Message> {
    let mut list = column![
        text("添加面板").size(16),
        hint("选一个类型；类型来自 panels::Kinds 注册表，新增类型不需要改渲染层。"),
    ]
    .spacing(10);

    for kind in app.kinds.all() {
        list = list.push(
            container(
                row![
                    button(text(format!("+ {}", kind.label())).size(12))
                        .on_press(Message::CreatePanel(kind.id().to_owned()))
                        .padding([4, 12]),
                    text(kind.description()).size(11).style(muted_text),
                ]
                .spacing(10)
                .align_y(iced::Alignment::Center),
            )
            .padding(8)
            .width(Length::Fill)
            .style(card_style),
        );
    }

    list = list.push(
        row![button(text("关闭").size(12))
            .on_press(Message::ClosePanelDialog)
            .padding([4, 12])]
        .spacing(8),
    );

    popup_card(list.width(Length::Fill).into())
}

/// 设置 tab: host-level preferences belong to the process, not to any plugin, so
/// they get their own tab instead of a strip at the bottom of the plugin list.
fn settings_tab(app: &App) -> Element<'_, Message> {
    let mark = |on: bool| if on { "✓ " } else { "" };
    let toggle = |label: String, message: Message| {
        button(text(label).size(12))
            .on_press(message)
            .padding([5, 12])
    };

    let appearance = container(
        column![
            text("外观").size(14),
            row![
                theme_button(app, prefs::ThemeMode::Light),
                theme_button(app, prefs::ThemeMode::Dark),
                theme_button(app, prefs::ThemeMode::System),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            hint("主界面和所有面板一起切换；跟随系统由桌面的深色模式决定"),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let startup = container(
        column![
            text("启动").size(14),
            row![
                toggle(
                    format!("{}开机启动", mark(app.prefs.autostart)),
                    Message::ToggleAutostart
                ),
                toggle(
                    format!("{}启动时最小化（静默）", mark(app.prefs.start_minimized)),
                    Message::ToggleStartMinimized
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            hint("开机启动写入 autostart 目录；静默启动只弹出面板，主界面直接收进系统栏"),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let close = container(
        column![
            text("关闭").size(14),
            row![toggle(
                format!("{}✕ 只最小化到系统栏", mark(app.prefs.close_minimizes)),
                Message::ToggleCloseMinimizes
            )]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            hint(if app.prefs.close_minimizes {
                "标题栏 ✕ / Alt+F4 只把主界面收进系统栏，面板继续挂着；标题右侧的 ✕ 按钮仍然直接退出"
            } else {
                "关闭即退出整个程序（面板一起关）；打开开关后改为只最小化"
            }),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let paths = container(
        column![
            text("数据").size(14),
            hint(format!("宿主偏好：{}", prefs::path().display())),
            hint(format!("面板与挂载状态：{}", panels::path().display())),
            hint(format!(
                "插件目录：{}",
                manifest::default_plugin_root().display()
            )),
            hint(format!(
                "凭据：OS keychain · 版本 {} · 契约 terrazzo-works:plugin/2.0",
                env!("CARGO_PKG_VERSION")
            )),
        ]
        .spacing(6),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    scrollable(column![appearance, startup, close, paths].spacing(10))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// One of 白天 / 夜晚 / 跟随系统: the active choice is filled, the others plain.
fn theme_button(app: &App, mode: prefs::ThemeMode) -> Element<'_, Message> {
    let active = app.prefs.theme == mode;
    let mark = if active { "✓ " } else { "" };

    button(text(format!("{mark}{}", mode.label())).size(12))
        .on_press(Message::SetTheme(mode))
        .padding([5, 14])
        .style(move |theme: &Theme, status| match active {
            true => button::primary(theme, status),
            false => button::text(theme, status),
        })
        .into()
}

/// One row per plugin: enable/disable and open its settings popup.
fn plugin_list(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(6).width(Length::Fill);

    if app.scheduler.is_empty() {
        list = list.push(hint(
            "没有安装插件 · 把插件目录放进 $XDG_DATA_HOME/terrazzo/plugins",
        ));
        return list.into();
    }

    for (index, slot) in app.scheduler.slots().iter().enumerate() {
        let state = if slot.enabled {
            slot.state.label()
        } else {
            "disabled"
        };

        list = list.push(
            container(
                row![
                    column![
                        text(format!(
                            "{} · {}",
                            slot.display_name(),
                            slot.plugin.manifest.version
                        ))
                        .size(13),
                        text(format!("{} · {state}", slot.id()))
                            .size(10)
                            .style(muted_text),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text(if slot.enabled { "禁用" } else { "启用" }).size(11))
                        .on_press(Message::TogglePlugin(index))
                        .padding([3, 8]),
                    button(text("设置").size(11))
                        .on_press(Message::OpenSettingsFor(index))
                        .padding([3, 8]),
                    button(
                        text(if app.uninstalling == Some(index) {
                            "确认删除"
                        } else {
                            "卸载"
                        })
                        .size(11),
                    )
                    .on_press(Message::UninstallPlugin(index))
                    .padding([3, 8]),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
            )
            .padding(8)
            .width(Length::Fill)
            .style(card_style),
        );
    }

    list.into()
}

/// One card per panel: mount/unmount, pick plugins, stacking order.
fn panel_list(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(8).width(Length::Fill);

    if app.panels.panels.is_empty() {
        list = list.push(hint(
            "还没有面板 · 面板就是挂到桌面上的插件，点下面的「添加面板」选一个类型",
        ));
    }

    for (index, panel) in app.panels.panels.iter().enumerate() {
        let mounted = app.panel_window(&panel.id).is_some();

        let mut chips = row![].spacing(6).width(Length::Fill);
        for slot in app.scheduler.slots() {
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

        list = list.push(
            container(
                column![
                    row![
                        text(panel.name.clone()).size(13),
                        text(app.kinds.get(&panel.kind).label())
                            .size(10)
                            .style(muted_text),
                        text(if mounted {
                            "· 已挂载"
                        } else {
                            "· 未挂载"
                        })
                        .size(10)
                        .style(muted_text),
                        container("").width(Length::Fill),
                        button(text(if mounted { "取下" } else { "挂载" }).size(11))
                            .on_press(Message::ToggleMount(index))
                            .padding([3, 8]),
                        button(text("删除").size(11))
                            .on_press(Message::RemovePanel(index))
                            .padding([3, 8]),
                    ]
                    .spacing(6)
                    .align_y(iced::Alignment::Center),
                    kind_chips(app, index, &panel.kind),
                    layer_chips(index, panel.layer),
                    chips,
                ]
                .spacing(8)
                .width(Length::Fill),
            )
            .padding(8)
            .width(Length::Fill)
            .style(card_style),
        );
    }

    list.into()
}

/// Stacking order of a panel: 最上层 keeps it above other windows, 最下层 sinks
/// it to the desktop.
fn layer_chips<'a>(index: usize, current: PanelLayer) -> Element<'a, Message> {
    let mut chips = row![text("层级").size(10).style(muted_text)]
        .spacing(4)
        .width(Length::Fill)
        .align_y(iced::Alignment::Center);

    for layer in PanelLayer::ALL {
        let label = if layer == current {
            format!("✓ {}", layer.label())
        } else {
            layer.label().to_owned()
        };

        chips = chips.push(
            button(text(label).size(10))
                .on_press(Message::SetPanelLayer(index, layer))
                .padding([2, 6]),
        );
    }

    chips.into()
}

/// Type switcher for an existing panel.
fn kind_chips<'a>(app: &'a App, index: usize, current: &str) -> Element<'a, Message> {
    let mut chips = row![].spacing(4).width(Length::Fill);

    for kind in app.kinds.all() {
        let label = if kind.id() == current {
            format!("✓ {}", kind.label())
        } else {
            kind.label().to_owned()
        };

        chips = chips.push(
            button(text(label).size(10))
                .on_press(Message::SetPanelKind(index, kind.id().to_owned()))
                .padding([2, 6]),
        );
    }

    chips.into()
}

/// A mounted desktop panel: borderless, transparent, always on top.
fn panel_window(app: &App, index: usize, window: window::Id) -> Element<'_, Message> {
    let Some(panel) = app.panels.panels.get(index) else {
        return hint("面板不存在");
    };

    let editing = app.editing.contains(&window);
    let plugins = app.panel_plugins(panel);
    let cursor = app.cursors.get(index).copied().unwrap_or(0);
    let shown = app.kinds.get(&panel.kind).visible(&plugins, cursor);

    let mut body = column![].spacing(8).width(Length::Fill);

    if shown.is_empty() {
        body = body.push(hint("此面板还没有插件 · 在管理窗口里勾选"));
    }

    for plugin in shown {
        body = body.push(plugin_section(app, plugin));
    }

    let mut content = column![panel_header(app, index, window, editing)]
        .spacing(10)
        .width(Length::Fill);

    if editing {
        content = content.push(edit_controls(panel, window));
    }

    let content = content
        .push(body)
        .push(panel_footer(app, index))
        .width(Length::Fill)
        .height(Length::Fill);

    let alpha = panel.opacity;

    let surface: Element<'_, Message> = container(content)
        .padding(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |theme: &Theme| container::Style {
            background: Some(panel_bg(theme, alpha).into()),
            border: Border {
                radius: 14.0.into(),
                width: 1.0,
                color: ink(theme).border,
            },
            shadow: Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.45),
                offset: iced::Vector::new(0.0, 6.0),
                blur_radius: 24.0,
            },
            text_color: Some(ink(theme).text),
            ..container::Style::default()
        })
        .into();

    // Hover tracking lives on the surface: the edit affordance only shows up
    // while the pointer is inside the window, so a desktop panel stays clean.
    mouse_area(surface)
        .on_enter(Message::PanelHover(window, true))
        .on_exit(Message::PanelHover(window, false))
        .into()
}

fn hint(message: impl Into<String>) -> Element<'static, Message> {
    text(message.into()).size(12).style(muted_text).into()
}

fn card_style(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(ink(theme).card.into()),
        border: Border {
            radius: 8.0.into(),
            width: 1.0,
            color: ink(theme).border,
        },
        ..container::Style::default()
    }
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
        section = section.push(hint("已禁用 · 在「插件」tab 里启用"));
    } else if let Some(ui) = &slot.ui {
        section = section.push(render_tree(ui));
    } else {
        section = section.push(hint(if slot.state.label() == "running" {
            "Loading…"
        } else {
            "Nothing to show yet."
        }));
    }

    section.into()
}

/// Deepest nesting the host will render. Trees come from plugins, so both the
/// depth and the branching are bounded: a malformed tree degrades to a hint
/// instead of blowing the stack or the layout.
const MAX_DEPTH: u8 = 16;
/// Largest number of children rendered per container.
const MAX_CHILDREN: usize = 128;

/// Renders a plugin's `ui`: one root node plus an arena of nodes.
fn render_tree(ui: &Ui) -> Element<'_, Message> {
    node_element(ui, ui.root, 0).unwrap_or_else(|| hint("插件返回了无法渲染的界面"))
}

fn node_element(ui: &Ui, index: u32, depth: u8) -> Option<Element<'_, Message>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let node = ui.nodes.get(index as usize)?;

    Some(match node {
        Node::Text(value) => text(value.as_str()).size(13).into(),

        Node::List(items) => {
            let mut list = column![].spacing(4).width(Length::Fill);
            for item in items {
                list = list.push(
                    row![
                        text("•").size(13).style(muted_text),
                        text(item.as_str()).size(13)
                    ]
                    .spacing(6)
                    .width(Length::Fill),
                );
            }
            list.into()
        }

        Node::Badge(badge) => badge_widget(badge.status, badge.text.as_str()),

        Node::Divider => container("")
            .width(Length::Fill)
            .height(1)
            .style(|theme: &Theme| container::Style {
                background: Some(ink(theme).border.into()),
                ..container::Style::default()
            })
            .into(),

        // `row` / `column` are containers: children are indices into the arena.
        Node::Row(layout) => Row::with_children(children(ui, layout, depth))
            .spacing(layout.gap as f32)
            .align_y(alignment(layout.align))
            .width(Length::Fill)
            .into(),

        Node::Column(layout) => Column::with_children(children(ui, layout, depth))
            .spacing(layout.gap as f32)
            .align_x(alignment(layout.align))
            .width(Length::Fill)
            .into(),

        Node::Grid(grid) => {
            // iced has no grid widget; a grid of `columns` is a column of rows.
            let columns = (grid.columns.max(1)) as usize;
            let mut rows = column![].spacing(grid.gap as f32).width(Length::Fill);
            let mut current = Vec::new();
            for child in grid
                .children
                .iter()
                .take(MAX_CHILDREN)
                .filter_map(|index| node_element(ui, *index, depth + 1))
            {
                current.push(child);
                if current.len() == columns {
                    rows = rows.push(
                        Row::with_children(std::mem::take(&mut current))
                            .spacing(grid.gap as f32)
                            .width(Length::Fill),
                    );
                }
            }
            if !current.is_empty() {
                rows = rows.push(
                    Row::with_children(current)
                        .spacing(grid.gap as f32)
                        .width(Length::Fill),
                );
            }
            rows.into()
        }
    })
}

fn children<'a>(ui: &'a Ui, layout: &Layout, depth: u8) -> Vec<Element<'a, Message>> {
    layout
        .children
        .iter()
        .take(MAX_CHILDREN)
        .filter_map(|index| node_element(ui, *index, depth + 1))
        .collect()
}

fn alignment(align: Align) -> iced::Alignment {
    match align {
        Align::Start | Align::Stretch => iced::Alignment::Start,
        Align::Center => iced::Alignment::Center,
        Align::End => iced::Alignment::End,
    }
}

/// The contract's badge: status drives the palette.
fn badge_widget<'a>(status: BadgeStatus, label: &'a str) -> Element<'a, Message> {
    container(
        text(label)
            .size(12)
            .style(move |theme: &Theme| iced::widget::text::Style {
                color: Some(status_color(theme, status)),
            }),
    )
    .padding([2, 8])
    .style(move |theme: &Theme| container::Style {
        background: Some(status_tint(theme, status).into()),
        border: Border {
            radius: 999.0.into(),
            width: 1.0,
            color: status_color(theme, status),
        },
        ..container::Style::default()
    })
    .into()
}

fn status_color(theme: &Theme, status: BadgeStatus) -> Color {
    let light = matches!(theme, Theme::Light);
    match (status, light) {
        (BadgeStatus::Ok, false) => Color::from_rgb(0.35, 0.86, 0.55),
        (BadgeStatus::Ok, true) => Color::from_rgb(0.05, 0.48, 0.24),
        (BadgeStatus::Warn, false) => Color::from_rgb(0.98, 0.72, 0.25),
        (BadgeStatus::Warn, true) => Color::from_rgb(0.62, 0.42, 0.02),
        (BadgeStatus::Error, false) => Color::from_rgb(0.98, 0.42, 0.42),
        (BadgeStatus::Error, true) => Color::from_rgb(0.72, 0.15, 0.15),
    }
}

fn status_tint(theme: &Theme, status: BadgeStatus) -> Color {
    let base = status_color(theme, status);
    Color::from_rgba(base.r, base.g, base.b, 0.14)
}

fn panel_header(
    app: &App,
    index: usize,
    window: window::Id,
    editing: bool,
) -> Element<'_, Message> {
    let title = app
        .panels
        .panels
        .get(index)
        .map(|panel| panel.name.clone())
        .unwrap_or_default();

    // The edit button is an affordance, not furniture: it appears on hover (and
    // stays put while editing) so a panel on the desktop looks like a widget and
    // not like a toolbar.
    let show_edit = editing || app.hovered.contains(&window);

    // A panel only carries the actions that belong to the surface itself:
    // refresh its data and enter edit mode. Mounting stays in the main window —
    // the panel is opened by it, so it does not close or minimize itself.
    let mut bar = row![
        text(title).size(15),
        container("").width(Length::Fill),
        button(text("↻").size(13))
            .on_press(Message::Refresh)
            .padding(4),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center);

    if show_edit {
        bar = bar.push(
            button(text(if editing { "✓" } else { "✥" }).size(13))
                .on_press(Message::ToggleEdit(window))
                .padding(4),
        );
    }

    // In edit mode the title bar is the drag handle — a separate "hold to drag"
    // strip was both ugly and a second thing to hit.
    match editing {
        true => mouse_area(bar)
            .on_press(Message::DragPanel(window))
            .interaction(iced::mouse::Interaction::Grab)
            .into(),
        false => bar.into(),
    }
}

fn edit_controls(panel: &PanelSpec, window: window::Id) -> Element<'_, Message> {
    row![
        text("透明度").size(11).style(muted_text),
        slider(PanelSpec::MIN_OPACITY..=1.0, panel.opacity, move |value| {
            Message::OpacityChanged(window, value)
        })
        .width(Length::Fill),
        resize_handle("↔", Message::ResizePanel(window, Direction::East)),
        resize_handle("↕", Message::ResizePanel(window, Direction::South)),
        resize_handle("◢", Message::ResizePanel(window, Direction::SouthEast)),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center)
    .into()
}

fn resize_handle(label: &'static str, message: Message) -> Element<'static, Message> {
    mouse_area(text(label).size(12).style(muted_text))
        .on_press(message)
        .into()
}

fn panel_footer(app: &App, index: usize) -> Element<'_, Message> {
    let Some(panel) = app.panels.panels.get(index) else {
        return hint("");
    };

    let plugins = app.panel_plugins(panel);
    let cursor = app.cursors.get(index).copied().unwrap_or(0);

    let kind = app.kinds.get(&panel.kind);

    let status = if kind.rotates() && plugins.len() > 1 {
        format!(
            "{} · 轮播 {}/{} · 每 {}s",
            kind.label(),
            cursor % plugins.len() + 1,
            plugins.len(),
            app.panels.rotation_secs
        )
    } else {
        format!("{} · {} 个插件", kind.label(), plugins.len())
    };

    text(status).size(11).style(muted_text).into()
}

/// Shared chrome for the two popups (settings, plugin manager).
fn popup_card(content: Element<'_, Message>) -> Element<'_, Message> {
    container(content)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|theme: &Theme| container::Style {
            background: Some(ink(theme).card.into()),
            border: Border {
                radius: 12.0.into(),
                width: 1.0,
                color: ink(theme).border,
            },
            text_color: Some(ink(theme).text),
            ..container::Style::default()
        })
        .into()
}

/// The settings popup is its own OS window: the panel surface stays a dashboard.
fn settings_window(app: &App) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(app.selected) else {
        return container(text("no plugin selected").size(12).style(muted_text))
            .padding(16)
            .into();
    };

    let heading = column![
        text("插件设置").size(15),
        text(slot.plugin.manifest.name.clone())
            .size(12)
            .style(muted_text),
        text(slot.id().to_owned()).size(10).style(muted_text),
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
    .style(|theme: &Theme| container::Style {
        background: Some(ink(theme).card.into()),
        border: Border {
            radius: 12.0.into(),
            width: 1.0,
            color: ink(theme).border,
        },
        text_color: Some(ink(theme).text),
        ..container::Style::default()
    })
    .into()
}

/// Config properties from the manifest schema plus the declared credentials.
/// Secrets are typed into a masked field and handed to the keychain.
fn form_fields(app: &App) -> iced::widget::Column<'_, Message> {
    let mut form = column![].spacing(10).width(Length::Fill);

    let Some(slot) = app.scheduler.get(app.selected) else {
        return form.push(text("no plugin selected").size(12).style(muted_text));
    };

    if let Some(schema) = &slot.plugin.manifest.config {
        for (key, property) in &schema.properties {
            let label = property.title.clone().unwrap_or_else(|| key.clone());
            let value = app.draft.get(key).cloned().unwrap_or_default();
            let key_owned = key.clone();
            form = form.push(
                column![
                    text(label).size(11).style(muted_text),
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
                text(spec.label.clone()).size(11).style(muted_text),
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
