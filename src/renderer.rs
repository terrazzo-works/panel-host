//! The **only** module allowed to touch Iced widget APIs.
//!
//! `Node -> widget` mapping lives here so the contract types never leak
//! into the layout code and the layout code never leaks into the runtime.

use iced::widget::{
    button, checkbox, column, container, mouse_area, pick_list, radio, row, scrollable, slider,
    text, text_input, toggler, tooltip, Column, Row,
};
use iced::window::{self, Direction};
use iced::{Alignment, Border, Color, Element, Length, Theme};

use crate::panels::{PanelLayer, PanelSpec};
use crate::runtime::{Align, BadgeStatus, Layout, Node, Ui};
use crate::{logging, manifest, panels, prefs, update, version, App, Message, Tab, UpdateState};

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
        settings_window(app, window)
    } else if Some(window) == app.install_dialog {
        install_dialog_view(app, window)
    } else if Some(window) == app.panel_dialog {
        panel_dialog_view(app, window)
    } else if Some(window) == app.source_dialog {
        source_dialog_view(app, window)
    } else if let Some(index) = app.panel_for_window(window) {
        panel_window(app, index, window)
    } else {
        hint("这个窗口没有对应的视图")
    }
}

// ---------------------------------------------------------------------------
// 控件词汇表
//
// 所有窗口的按钮、按钮条、弹窗外壳都只从这里来。以前每个界面自己写
// `button(text(..).size(..)).padding(..)`，于是同一个「取消」在弹窗里是 12 号字
// 带内边距、在列表里是 11 号字、在设置里干脆写成英文 Cancel；「确认」有的在左、
// 有的在右。尺寸、权重、顺序、对齐现在各只有一处定义。
// ---------------------------------------------------------------------------

/// 动作按钮的字号与内边距。
const ACTION_TEXT: f32 = 12.0;
const ACTION_PAD: [u16; 2] = [5, 14];
/// 卡片内部的小按钮。
const SMALL_TEXT: f32 = 11.0;
const SMALL_PAD: [u16; 2] = [3, 10];
/// 列表卡片的内边距（插件行、面板行、源行、设置分组都一样）。
const CARD_PAD: f32 = 10.0;
/// 弹窗标题的字号（主界面标题是 20）。
const DIALOG_TITLE: f32 = 16.0;

/// 一个按钮的权重：只决定它长什么样，不决定它做什么。
#[derive(Debug, Clone, Copy)]
enum Weight {
    /// 次要动作：取消、关闭，以及各种「还能再点」的入口。
    Plain,
    /// 主操作。一个对话框里只应该有一个。
    Primary,
    /// 不可逆的删除。
    Danger,
}

fn weight_style(weight: Weight) -> impl Fn(&Theme, button::Status) -> button::Style + Copy {
    move |theme, status| match weight {
        Weight::Plain => button::secondary(theme, status),
        Weight::Primary => button::primary(theme, status),
        // 红色只用来标文字，不整块染红：列表里每行都有删除按钮，满屏红块就没法
        // 看出哪一个是危险操作了。
        Weight::Danger => {
            let mut style = button::secondary(theme, status);
            style.text_color = ink(theme).danger;
            style
        }
    }
}

/// 动作按钮。`message` 为 `None` 时画成禁用态：位置还在，但按不动。
fn action<'a>(
    label: impl Into<String>,
    weight: Weight,
    message: Option<Message>,
) -> Element<'a, Message> {
    let control = button(text(label.into()).size(ACTION_TEXT))
        .padding(ACTION_PAD)
        .style(weight_style(weight));

    match message {
        Some(message) => control.on_press(message).into(),
        None => control.into(),
    }
}

/// 卡片内部的小按钮。
fn small_action<'a>(
    label: impl Into<String>,
    weight: Weight,
    message: Message,
) -> Element<'a, Message> {
    button(text(label.into()).size(SMALL_TEXT))
        .on_press(message)
        .padding(SMALL_PAD)
        .style(weight_style(weight))
        .into()
}

/// 对话框底部按钮条：**取消在左、主操作在右**，整条贴右边缘。
///
/// 这一个函数就替掉了以前每个弹窗各自拼的一行 —— 「关闭 / 安装」「取消 / 添加」
/// 「Save / Cancel」三种顺序和对齐，现在都只有一种。
fn dialog_footer<'a>(buttons: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    container(
        Row::with_children(buttons)
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .align_x(Alignment::End)
    .into()
}

/// 窗口控制按钮（— / ▢ / ✕）。主界面和弹窗都用它，于是标题栏右侧那组符号
/// 看起来是同一套东西。
const WINDOW_CONTROL_TEXT: f32 = 13.0;

fn window_control<'a>(symbol: &'a str, message: Message) -> Element<'a, Message> {
    button(text(symbol).size(WINDOW_CONTROL_TEXT))
        .on_press(message)
        .padding(4)
        .style(button::text)
        .into()
}

/// 所有弹窗共用的外壳：自绘标题栏（拖动 + ✕）、圆角卡片、边框上的缩放手柄。
///
/// `close` 是「这个弹窗被关掉」的消息，和底部「取消 / 关闭」用的是同一个 —— ✕ 与
/// 取消在语义上本来就一样。
fn dialog_shell<'a>(
    window: window::Id,
    title: &'a str,
    close: Message,
    content: Element<'a, Message>,
) -> Element<'a, Message> {
    let header = row![
        text(title).size(DIALOG_TITLE),
        container("").width(Length::Fill),
        // 弹窗没有「最小化 / 最大化」，所以只有 ✕。
        window_control("✕", close),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let card = popup_card(
        column![
            mouse_area(header)
                .on_press(Message::DragDialog(window))
                .interaction(iced::mouse::Interaction::Grab),
            content,
        ]
        .spacing(12)
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
    );

    resize_borders(card, move |direction| {
        Message::ResizeDialog(window, direction)
    })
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
        // A decoration-less window has no ✕/▢/— of its own, so the header
        // carries them. Maximize is here because the OS double-click title bar
        // gesture would otherwise be unavailable.
        bar = bar.push(window_control("—", Message::Minimize(window)));
        bar = bar.push(window_control("▢", Message::ToggleMaximize(window)));
    }

    let bar = bar.push(window_control("✕", Message::Quit));

    match app.main_window {
        Some(window) => mouse_area(bar)
            .on_press(Message::DragMain(window))
            // Double-clicking a title bar maximizes it; a decoration-less window
            // has to ask for that itself.
            .on_double_click(Message::ToggleMaximize(window))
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
        Tab::Sources => sources_tab(app),
        Tab::Panels => panel_tab(app),
        Tab::Settings => settings_tab(app),
        Tab::Logs => log_tab(app),
    };

    let content = column![main_header(app), tab_bar(app), body]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill);

    let card = popup_card(content.into());
    match app.main_window {
        Some(window) => resize_borders(card, move |direction| {
            Message::ResizeMain(window, direction)
        }),
        None => card,
    }
}

/// Tab switcher with a live count per tab.
fn tab_bar(app: &App) -> Element<'_, Message> {
    let tabs = |tab: Tab| {
        let label = match tab {
            Tab::Plugins => format!("{} ({})", tab.label(), app.scheduler.slots().len()),
            Tab::Sources => format!("{} ({})", tab.label(), app.sources.sources.len()),
            Tab::Panels => format!("{} ({})", tab.label(), app.panels.panels.len()),
            Tab::Settings | Tab::Logs => tab.label().to_owned(),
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

    row![
        tabs(Tab::Plugins),
        tabs(Tab::Sources),
        tabs(Tab::Panels),
        tabs(Tab::Settings),
        tabs(Tab::Logs)
    ]
    .spacing(6)
    .into()
}

/// 源 tab：订阅的索引 + 每个源里能装什么。
fn sources_tab(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(8).width(Length::Fill);

    if app.sources.sources.is_empty() {
        list = list.push(hint(
            "还没有插件源 · 插件源是一份 YAML（或 JSON）索引，像软件源一样列出可以安装的插件",
        ));
    }

    for (index, source) in app.sources.sources.iter().enumerate() {
        let mut header = row![
            toggler(source.enabled).on_toggle(move |_| Message::ToggleSource(index)),
            text(source.label()).size(13),
            text(format!("· {} 个插件", source.plugins.len()))
                .size(10)
                .style(muted_text),
            container("").width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        if let Some(fetched) = &source.fetched {
            header = header.push(
                text(format!("上次刷新 {fetched}"))
                    .size(10)
                    .style(muted_text),
            );
        }

        header = header.push(small_action(
            "删除",
            Weight::Danger,
            Message::RemoveSource(index),
        ));

        let mut card = column![header, hint(source.url.clone())]
            .spacing(6)
            .width(Length::Fill);

        // 这里只列内容，不给安装按钮：装东西统一走「插件 → 添加插件 → 源」。
        // 订阅一个源只是把清单拉下来，不代表要装它里面的东西。
        if !source.plugins.is_empty() {
            let names = source
                .plugins
                .iter()
                .map(|entry| format!("{} {}", entry.label(), entry.version()))
                .collect::<Vec<_>>()
                .join("、");
            card = card.push(text(names).size(10).style(muted_text));
        }

        list = list.push(
            container(card)
                .padding(CARD_PAD)
                .width(Length::Fill)
                .style(card_style),
        );
    }

    let mut actions = row![
        action("添加源", Weight::Primary, Some(Message::OpenSourceDialog)),
        action("刷新全部", Weight::Plain, Some(Message::RefreshSources)),
    ]
    .spacing(8);

    if let Some(status) = &app.source_status {
        actions = actions.push(text(status.clone()).size(10).style(muted_text));
    }

    column![
        scrollable(list).height(Length::Fill),
        actions.width(Length::Fill),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// 添加源：一个 URL 输入框。
fn source_dialog_view(app: &App, window: window::Id) -> Element<'_, Message> {
    let status = app
        .source_status
        .clone()
        .map(|text| Element::from(iced::widget::text(text).size(11).style(danger_text)))
        .unwrap_or_else(|| hint(""));

    let body = column![
        hint(
            "填一份索引的地址（YAML 或 JSON）。索引里的每个插件都要有 id 和压缩包地址；\
             带 sha256 会先校验再安装。"
        ),
        text_input("https://example.com/plugins/index.yaml", &app.source_input)
            .on_input(Message::SourceInputChanged)
            .on_submit(Message::AddSource)
            .padding(8),
        status,
        // 按钮条永远贴在窗口底部，而不是跟着内容浮在半空。
        container("").height(Length::Fill),
        dialog_footer(vec![
            action("取消", Weight::Plain, Some(Message::CloseSourceDialog),),
            action("添加", Weight::Primary, Some(Message::AddSource)),
        ]),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill);

    dialog_shell(
        window,
        "添加插件源",
        Message::CloseSourceDialog,
        body.into(),
    )
}

/// 日志 tab: the tail of the run log, same lines the file gets.
/// Reading the log used to mean restarting from a terminal; the whole point of
/// keeping a ring buffer in [`crate::logging`] is that this tab can just show it.
fn log_tab(app: &App) -> Element<'_, Message> {
    let path = logging::path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "（无法确定日志文件路径）".to_owned());

    let mut lines = column![].spacing(1).width(Length::Fill);

    if app.logs.is_empty() {
        lines = lines.push(hint("还没有日志。"));
    }

    for line in &app.logs {
        lines = lines.push(
            text(line.as_str())
                .size(11)
                .font(iced::Font::MONOSPACE)
                .width(Length::Fill),
        );
    }

    column![
        row![
            text(path).size(10).style(muted_text),
            container("").width(Length::Fill),
            small_action("刷新", Weight::Plain, Message::RefreshLogs),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        scrollable(lines).height(Length::Fill).width(Length::Fill),
        hint("日志同时写在上面这个文件里，界面只保留最近 500 行。"),
    ]
    .spacing(8)
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// Plugin tab: manage installed plugins (enable/disable, settings, uninstall)
/// and install a new one from a directory path.
fn plugin_tab(app: &App) -> Element<'_, Message> {
    column![
        scrollable(plugin_list(app)).height(Length::Fill),
        row![
            action(
                "添加插件",
                Weight::Primary,
                Some(Message::OpenInstallDialog)
            ),
            action("全部刷新", Weight::Plain, Some(Message::Refresh)),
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
        setting_row(
            "轮换间隔",
            "轮播类面板每隔多少秒换成下一个插件；堆叠类面板不受影响。",
            row![
                slider(3.0..=600.0, app.panels.rotation_secs as f32, |seconds| {
                    Message::SetRotation(seconds.round() as u64)
                },)
                .width(220.0),
                text(format!("{}s", app.panels.rotation_secs))
                    .size(11)
                    .style(muted_text),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        ),
        row![
            action("添加面板", Weight::Primary, Some(Message::OpenPanelDialog)),
            action(
                "隐藏面板",
                Weight::Plain,
                Some(Message::SetPanelsHidden(true))
            ),
            action(
                "显示面板",
                Weight::Plain,
                Some(Message::SetPanelsHidden(false))
            ),
            action("取下全部", Weight::Plain, Some(Message::CloseAllPanels)),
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
fn install_dialog_view(app: &App, window: window::Id) -> Element<'_, Message> {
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
        // 「源」不填输入框，从下拉里选。
        crate::InstallKind::Source => "",
    };

    // 「源」从下拉里挑，其余三种填输入框。
    let mut source = match app.install_kind {
        crate::InstallKind::Source => {
            let options = app.source_options();
            let control: Element<'_, Message> = if options.is_empty() {
                text("还没有可安装的插件：去「源」tab 添加一个源并刷新。")
                    .size(11)
                    .style(muted_text)
                    .into()
            } else {
                pick_list(options, app.source_pick.clone(), Message::PickSourcePlugin)
                    .placeholder("选择一个插件")
                    .padding(6)
                    .width(Length::Fill)
                    .into()
            };

            row![control].width(Length::Fill)
        }
        _ => row![text_input(placeholder, &app.install_input)
            .on_input(Message::InstallInputChanged)
            .on_submit(Message::StartInstall)
            .padding(6)
            .width(Length::Fill)],
    }
    .spacing(8)
    .align_y(iced::Alignment::Center);

    if app.install_kind.pickable() {
        source = source.push(action(
            "选择…",
            Weight::Plain,
            Some(Message::PickInstallPath),
        ));
    }

    let install_label = if app.installing {
        "安装中…"
    } else {
        "安装"
    };
    // 选了「源」却没挑插件时不要假装按钮可用。
    let ready = !app.installing
        && (app.install_kind != crate::InstallKind::Source || app.source_pick.is_some());

    let intro = match app.install_kind {
        crate::InstallKind::Source => {
            "从订阅的源里选一个插件。源的增删与刷新在「源」tab —— 订阅源只是拿到清单，\
             不代表要装它里面的东西。"
        }
        _ => "四种来源任选：http(s) 链接、已解开的目录、.zip / .tar.gz 压缩包，或已订阅的源。",
    };

    let mut form = column![hint(intro), kinds, source]
        .spacing(10)
        .width(Length::Fill);

    if let Some(error) = &app.install_error {
        form = form.push(text(error.clone()).size(11).style(danger_text));
    }

    form = form.push(hint(
        "压缩包里要有 plugin.json 和它声明的 .wasm（根目录或单层子目录均可）。安装 = 复制到 \
         <数据目录>/terrazzo/plugins/<plugin-id>；manifest 与组件都在写入前校验。",
    ));

    let body = column![
        form,
        container("").height(Length::Fill),
        dialog_footer(vec![
            action("关闭", Weight::Plain, Some(Message::CloseInstallDialog)),
            action(
                install_label,
                Weight::Primary,
                ready.then_some(Message::StartInstall),
            ),
        ]),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill);

    dialog_shell(window, "添加插件", Message::CloseInstallDialog, body.into())
}

/// 添加面板 dialog: pick a kind. The list comes from the `PanelKind` registry, so
/// a new kind shows up here without touching this file.
fn panel_dialog_view(app: &App, window: window::Id) -> Element<'_, Message> {
    // 每一条都是「选它就创建」，所以用主操作样式的整行按钮，而不是卡片角落里的
    // 小按钮 —— 这个弹窗里没有别的按钮，权重不需要再分主次。
    let mut list = column![hint(
        "选一个类型；类型来自 panels::Kinds 注册表，新增类型不需要改渲染层。"
    ),]
    .spacing(8)
    .width(Length::Fill);

    for kind in app.kinds.all() {
        list = list.push(
            button(
                row![
                    text(format!("+ {}", kind.label())).size(12),
                    // 说明紧跟标签，不推到右边缘：整行都是一个按钮，读起来像一句
                    // 话，而不是「名称 …… 一大段空白 …… 说明」。
                    text(kind.description()).size(11).style(muted_text),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .on_press(Message::CreatePanel(kind.id().to_owned()))
            .padding([6, 10])
            .width(Length::Fill)
            .style(button::secondary),
        );
    }

    let body = column![
        scrollable(list).height(Length::Fill),
        dialog_footer(vec![action(
            "关闭",
            Weight::Plain,
            Some(Message::ClosePanelDialog)
        )]),
    ]
    .spacing(10)
    .width(Length::Fill)
    .height(Length::Fill);

    dialog_shell(window, "添加面板", Message::ClosePanelDialog, body.into())
}

/// 设置 tab: host-level preferences belong to the process, not to any plugin, so
/// they get their own tab instead of a strip at the bottom of the plugin list.
fn settings_tab(app: &App) -> Element<'_, Message> {
    let appearance = container(
        column![
            text("外观").size(14),
            setting_row(
                "主题",
                "白天 / 夜晚 / 跟随系统。主界面和所有面板一起切换；跟随系统由桌面的深色模式决定。",
                row![
                    radio(
                        "白天",
                        prefs::ThemeMode::Light,
                        Some(app.prefs.theme),
                        Message::SetTheme
                    ),
                    radio(
                        "夜晚",
                        prefs::ThemeMode::Dark,
                        Some(app.prefs.theme),
                        Message::SetTheme
                    ),
                    radio(
                        "跟随系统",
                        prefs::ThemeMode::System,
                        Some(app.prefs.theme),
                        Message::SetTheme
                    ),
                ]
                .spacing(16)
                .align_y(Alignment::Center)
                .into(),
            ),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let startup = container(
        column![
            text("启动").size(14),
            setting_row(
                "开机启动",
                "写入 autostart 目录里的 Desktop Entry（Exec 指向当前可执行文件）；关掉即删除该文件。",
                toggler(app.prefs.autostart)
                    .on_toggle(|_| Message::ToggleAutostart)
                    .into(),
            ),
            setting_row(
                "静默启动",
                "启动后主界面直接收进系统栏，只把已挂载的面板弹出来。",
                toggler(app.prefs.start_minimized)
                    .on_toggle(|_| Message::ToggleStartMinimized)
                    .into(),
            ),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let close = container(
        column![
            text("关闭").size(14),
            setting_row(
                "✕ 收进右下角",
                "开启后， ✕ / Alt+F4 只把主界面收进右下角的系统栏图标，面板继续挂着；\
                 要真正退出用右边的「退出应用」。托盘不可用时退回最小化到任务栏。",
                row![
                    toggler(app.prefs.close_minimizes).on_toggle(|_| Message::ToggleCloseMinimizes),
                    action("退出应用", Weight::Danger, Some(Message::QuitNow)),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .into(),
            ),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let about = container(
        column![
            text("关于").size(14),
            hint(format!(
                "Terrazzo Panel {} · {} · {} 位",
                version::current(),
                std::env::consts::OS,
                if cfg!(target_pointer_width = "64") {
                    "64"
                } else {
                    "32"
                }
            )),
            hint(format!(
                "发布产物：panel-host-*-{}.tar.gz",
                update::target_triple()
            )),
            hint("仓库：github.com/terrazzo-works/panel-host · MIT"),
            hint(match logging::path() {
                Some(path) => format!("日志：{}", path.display()),
                None => "日志：无法确定路径".to_owned(),
            }),
        ]
        .spacing(6),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style);

    let release = update_card(app);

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

    scrollable(column![appearance, startup, close, about, release, paths].spacing(10))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// 「更新」卡片：检查、显示结果、下载并替换。
///
/// 状态机在 `UpdateState` 里；这里只把它翻译成一行文字和按钮的可用性。
fn update_card(app: &App) -> Element<'_, Message> {
    let busy = matches!(app.update, UpdateState::Checking | UpdateState::Installing);

    let status = match &app.update {
        UpdateState::Idle => "还没检查过。".to_owned(),
        UpdateState::Checking => "正在检查 GitHub 上的发布记录…".to_owned(),
        UpdateState::UpToDate(Some(latest)) => {
            format!(
                "已是最新（{} 通道最新的是 {}）。",
                app.prefs.update_channel.label(),
                latest
            )
        }
        UpdateState::UpToDate(None) => format!(
            "已是最新（{} 通道上还没有发行记录）。",
            app.prefs.update_channel.label()
        ),
        UpdateState::Available(release) => format!(
            "有新版本 {}（当前 {}）。更新会下载 {} 平台的产物，校验 sha256 后替换当前可执行文件。",
            release.tag,
            version::current(),
            update::target_triple()
        ),
        UpdateState::Installing => "正在下载、校验并替换可执行文件…".to_owned(),
        UpdateState::Installed(path) => {
            format!("已更新：{path}。重启应用后生效。")
        }
        UpdateState::Failed(err) => format!("失败：{err}"),
    };

    let mut actions = row![].spacing(8);

    if !busy {
        actions = actions.push(action(
            "检查更新",
            Weight::Plain,
            Some(Message::CheckUpdate),
        ));
    }

    if matches!(app.update, UpdateState::Available(_)) {
        actions = actions.push(action(
            "立即更新",
            Weight::Primary,
            Some(Message::InstallUpdate),
        ));
    }

    container(
        column![
            text("更新").size(14),
            setting_row(
                "通道",
                "稳定版只认 vX.Y.Z；预览版连 vX.Y.Z-preview.N 一起比。这个项目目前只发过预览版，所以默认走预览通道。",
                row![
                    radio(
                        "稳定版",
                        prefs::UpdateChannel::Stable,
                        Some(app.prefs.update_channel),
                        Message::SetUpdateChannel
                    ),
                    radio(
                        "预览版",
                        prefs::UpdateChannel::Preview,
                        Some(app.prefs.update_channel),
                        Message::SetUpdateChannel
                    ),
                ]
                .spacing(16)
                .align_y(Alignment::Center)
                .into(),
            ),
            setting_row(
                "版本",
                "检查更新读的是 GitHub Releases 列表；更新会下载本平台产物、校验发布时附带的 sha256，然后替换正在运行的可执行文件。",
                actions.into(),
            ),
            text(status).size(11).style(muted_text),
        ]
        .spacing(8),
    )
    .padding(10)
    .width(Length::Fill)
    .style(card_style)
    .into()
}

/// 一行设置：标签、`?`、然后是控件。
///
/// 说明文字平时不占版面，鼠标移到 `?` 上才出现。
fn setting_row<'a>(
    label: &'a str,
    help: &'static str,
    control: Element<'a, Message>,
) -> Element<'a, Message> {
    row![
        text(label).size(12),
        help_dot(help),
        container("").width(Length::Fill),
        control,
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

/// `?` 后面跟着说明：悬停才出现。
fn help_dot(help: &'static str) -> Element<'static, Message> {
    tooltip(
        text("?").size(11).style(muted_text),
        text(help).size(10),
        tooltip::Position::Top,
    )
    .gap(6)
    .padding(6)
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
                    toggler(slot.enabled).on_toggle(move |_| Message::TogglePlugin(index)),
                    small_action("设置", Weight::Plain, Message::OpenSettingsFor(index)),
                    small_action(
                        if app.uninstalling == Some(index) {
                            "确认删除"
                        } else {
                            "卸载"
                        },
                        Weight::Danger,
                        Message::UninstallPlugin(index),
                    ),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
            )
            .padding(CARD_PAD)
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
        let window = app.panel_window(&panel.id);
        let mounted = window.is_some();
        let editing = window.is_some_and(|window| app.editing.contains(&window));

        // Mount/unmount, edit mode, delete — the panel itself has no controls.
        let mut actions = row![small_action(
            if mounted { "取下" } else { "挂载" },
            Weight::Plain,
            Message::ToggleMount(index)
        )]
        .spacing(6)
        .align_y(Alignment::Center);

        if let Some(window) = window {
            actions = actions.push(small_action(
                if editing { "完成编辑" } else { "编辑" },
                Weight::Plain,
                Message::TogglePanelEdit(window),
            ));
        }

        actions = actions.push(small_action(
            "删除",
            Weight::Danger,
            Message::RemovePanel(index),
        ));

        let mut chips = column![].spacing(4).width(Length::Fill);
        for slot in app.scheduler.slots() {
            let selected = panel.plugins.iter().any(|id| id == slot.id());
            let plugin_id = slot.id().to_owned();

            chips = chips.push(
                checkbox(selected)
                    .label(slot.display_name().to_owned())
                    .text_size(11)
                    .on_toggle(move |_| Message::TogglePanelPlugin(index, plugin_id.clone())),
            );
        }

        list = list.push(
            container(
                column![
                    row![
                        text_input("面板名称", panel.name.as_str())
                            .on_input(move |name| Message::RenamePanel(index, name))
                            .size(13)
                            .padding([4, 8])
                            .width(Length::Fixed(180.0)),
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
                        actions,
                    ]
                    .spacing(6)
                    .align_y(iced::Alignment::Center),
                    kind_chips(app, index, &panel.kind),
                    layer_chips(index, panel.layer),
                    setting_row(
                        "显示标题",
                        "面板窗口顶部的标题行（和底部状态行）。关掉之后面板上只剩插件自己渲染的内容；编辑模式仍会显示，因为拖动靠它。",
                        toggler(!panel.title_hidden)
                            .on_toggle(move |_| Message::TogglePanelTitle(index))
                            .into(),
                    ),
                    setting_row(
                        "透明度",
                        "面板窗口的不透明度。面板本身不再提供调色板，所有调节都在这里。",
                        row![
                            slider(PanelSpec::MIN_OPACITY..=1.0, panel.opacity, move |value| {
                                Message::SetPanelOpacity(index, value)
                            },)
                            .width(160.0),
                            text(format!("{:.0}%", panel.opacity * 100.0))
                                .size(11)
                                .style(muted_text),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .into(),
                    ),
                    chips,
                ]
                .spacing(8)
                .width(Length::Fill),
            )
            .padding(CARD_PAD)
            .width(Length::Fill)
            .style(card_style),
        );
    }

    list.into()
}

/// Stacking order of a panel: 最上层 keeps it above other windows, 最下层 sinks
/// it to the desktop.
fn layer_chips<'a>(index: usize, current: PanelLayer) -> Element<'a, Message> {
    row![
        text("层级").size(10).style(muted_text),
        radio("最上层", PanelLayer::Top, Some(current), move |layer| {
            Message::SetPanelLayer(index, layer)
        }),
        radio(
            "最下层",
            PanelLayer::Bottom,
            Some(current),
            move |layer| { Message::SetPanelLayer(index, layer) }
        ),
    ]
    .spacing(12)
    .width(Length::Fill)
    .align_y(Alignment::Center)
    .into()
}

/// Type switcher for an existing panel.
fn kind_chips<'a>(app: &'a App, index: usize, current: &str) -> Element<'a, Message> {
    let options: Vec<&'static str> = app.kinds.all().map(|kind| kind.label()).collect();
    let selected = app.kinds.get(current).label();

    row![
        text("类型").size(10).style(muted_text),
        pick_list(options, Some(selected), move |label| {
            let id = app
                .kinds
                .all()
                .find(|kind| kind.label() == label)
                .map(|kind| kind.id().to_owned())
                .unwrap_or_default();
            Message::SetPanelKind(index, id)
        })
        .text_size(11)
        .padding([3, 6]),
    ]
    .spacing(8)
    .width(Length::Fill)
    .align_y(Alignment::Center)
    .into()
}

/// A mounted desktop panel: borderless, transparent, always on top.
///
/// The surface is content only — nothing to configure here. Moving lives on the
/// title row, resizing on the window border, and opacity in the main window.
fn panel_window(app: &App, index: usize, window: window::Id) -> Element<'_, Message> {
    let Some(panel) = app.panels.panels.get(index) else {
        return hint("面板不存在");
    };

    let plugins = app.panel_plugins(panel);
    let cursor = app.cursors.get(index).copied().unwrap_or(0);
    let shown = app.kinds.get(&panel.kind).visible(&plugins, cursor);

    let mut body = column![].spacing(8).width(Length::Fill);

    if shown.is_empty() {
        body = body.push(hint("此面板还没有插件 · 在主界面「面板」里勾选"));
    }

    for plugin in shown {
        body = body.push(plugin_section(app, plugin));
    }

    let editing = app.editing.contains(&window);

    // 标题行（和底部状态行）是宿主加的壳：可以关掉。编辑模式例外 —— 拖动要靠它，
    // 否则隐藏标题之后面板就没法移动了。
    let show_chrome = !panel.title_hidden || editing;

    let mut content = column![].spacing(10).width(Length::Fill);

    if show_chrome {
        content = content.push(panel_header(app, index, window, editing));
    }

    content = content.push(body).width(Length::Fill).height(Length::Fill);

    if show_chrome {
        content = content.push(panel_footer(app, index));
    }

    let alpha = panel.opacity;

    let surface: Element<'_, Message> = container(content)
        .padding(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |theme: &Theme| container::Style {
            background: Some(panel_bg(theme, alpha).into()),
            border: Border {
                radius: 14.0.into(),
                // Edit mode is the only affordance a panel shows: a brighter
                // border, no buttons.
                width: if editing { 2.0 } else { 1.0 },
                color: if editing {
                    theme.palette().primary
                } else {
                    ink(theme).border
                },
            },
            // 没有 shadow：面板是桌面上的圆角卡片，`container::Style::shadow` 给的是
            // 一个和窗口一样大的矩形偏移阴影，圆角开得比模糊半径小，四个角就会
            // 露出方形的阴影块。透明无边框窗口本来也没有真实的投影可对齐。
            text_color: Some(ink(theme).text),
            ..container::Style::default()
        })
        .into();

    // A panel is furniture until the main window puts it in edit mode: it cannot
    // be moved or resized from the desktop itself.
    if editing {
        return resize_borders(surface, move |direction| {
            Message::ResizePanel(window, direction)
        });
    }

    surface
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

/// One plugin's slice of a panel window.
///
/// A panel is the plugin's canvas and nothing else: no buttons, no gear, no
/// affordances. The name stays because a panel can hold several plugins and the
/// rows would otherwise run together; every action lives in the main window.
fn plugin_section(app: &App, index: usize) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(index) else {
        return hint("");
    };

    let mut section = column![text(slot.display_name()).size(13)]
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

    // No buttons here at all: everything a panel can do is done from the main
    // window. In edit mode the title row is also the drag handle.
    let bar = row![
        text(title).size(15),
        container("").width(Length::Fill),
        if editing {
            Element::from(text("编辑中 · 拖动标题栏移动").size(10).style(muted_text))
        } else {
            Element::from(container(""))
        },
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center);

    match editing {
        true => mouse_area(bar)
            .on_press(Message::DragPanel(window))
            .interaction(iced::mouse::Interaction::Grab)
            .into(),
        false => bar.into(),
    }
}

/// Thickness of the invisible resize strips along a window's border.
const RESIZE_EDGE: f32 = 6.0;
/// Corners are a little fatter so they are easier to grab.
const RESIZE_CORNER: f32 = 16.0;

/// Adds the eight resize strips every decorated window gets for free.
///
/// A decoration-less window has no border for the window manager to grab, so the
/// app draws one: thin `mouse_area` strips along every edge and corner that start
/// the same resize the OS would.
fn resize_borders<'a>(
    content: Element<'a, Message>,
    make: impl Fn(Direction) -> Message + Copy + 'a,
) -> Element<'a, Message> {
    let directions = [
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
        Direction::NorthWest,
        Direction::NorthEast,
        Direction::SouthWest,
        Direction::SouthEast,
    ];

    let mut stack = iced::widget::Stack::new().push(content);
    for direction in directions {
        stack = stack.push(resize_zone(direction, make(direction)));
    }
    stack.into()
}

fn resize_zone<'a>(direction: Direction, message: Message) -> Element<'a, Message> {
    use iced::mouse::Interaction;

    let (width, height, align_x, align_y, interaction) = match direction {
        Direction::North => (
            Length::Fill,
            Length::Fixed(RESIZE_EDGE),
            Alignment::Center,
            Alignment::Start,
            Interaction::ResizingVertically,
        ),
        Direction::South => (
            Length::Fill,
            Length::Fixed(RESIZE_EDGE),
            Alignment::Center,
            Alignment::End,
            Interaction::ResizingVertically,
        ),
        Direction::West => (
            Length::Fixed(RESIZE_EDGE),
            Length::Fill,
            Alignment::Start,
            Alignment::Center,
            Interaction::ResizingHorizontally,
        ),
        Direction::East => (
            Length::Fixed(RESIZE_EDGE),
            Length::Fill,
            Alignment::End,
            Alignment::Center,
            Interaction::ResizingHorizontally,
        ),
        Direction::NorthWest => (
            Length::Fixed(RESIZE_CORNER),
            Length::Fixed(RESIZE_CORNER),
            Alignment::Start,
            Alignment::Start,
            Interaction::ResizingDiagonallyUp,
        ),
        Direction::NorthEast => (
            Length::Fixed(RESIZE_CORNER),
            Length::Fixed(RESIZE_CORNER),
            Alignment::End,
            Alignment::Start,
            Interaction::ResizingDiagonallyUp,
        ),
        Direction::SouthWest => (
            Length::Fixed(RESIZE_CORNER),
            Length::Fixed(RESIZE_CORNER),
            Alignment::Start,
            Alignment::End,
            Interaction::ResizingDiagonallyDown,
        ),
        _ => (
            Length::Fixed(RESIZE_CORNER),
            Length::Fixed(RESIZE_CORNER),
            Alignment::End,
            Alignment::End,
            Interaction::ResizingDiagonallyDown,
        ),
    };

    container(
        mouse_area(container("").width(width).height(height))
            .on_press(message)
            .interaction(interaction),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .align_x(align_x)
    .align_y(align_y)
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
fn settings_window(app: &App, window: window::Id) -> Element<'_, Message> {
    let Some(slot) = app.scheduler.get(app.selected) else {
        let body = column![
            hint("没有选中的插件。"),
            container("").height(Length::Fill),
            dialog_footer(vec![action(
                "关闭",
                Weight::Plain,
                Some(Message::CloseSettings)
            )]),
        ]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill);

        return dialog_shell(window, "插件设置", Message::CloseSettings, body.into());
    };

    let heading = column![
        text(slot.plugin.manifest.name.clone()).size(13),
        text(slot.id().to_owned()).size(10).style(muted_text),
    ]
    .spacing(2);

    let body = column![
        heading,
        scrollable(form_fields(app)).height(Length::Fill),
        // 和其他弹窗一样：取消在左、保存在右。
        dialog_footer(vec![
            action("取消", Weight::Plain, Some(Message::CloseSettings)),
            action("保存", Weight::Primary, Some(Message::SaveSettings)),
        ]),
    ]
    .spacing(12)
    .width(Length::Fill)
    .height(Length::Fill);

    dialog_shell(window, "插件设置", Message::CloseSettings, body.into())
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
