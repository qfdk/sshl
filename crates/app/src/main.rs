#[macro_use]
extern crate sshl_core;

#[cfg(test)]
mod a11y_cache_tests;
mod app_icons;
mod assets;
mod brands;
mod cached_part;
mod backend;
mod connection_dialog;
#[cfg(any(debug_assertions, feature = "devhook"))]
mod devhook;
mod editor;
mod favorites;
mod files;
mod fullscreen;
#[cfg(test)]
mod glyph_tile_tests;
mod groups;
mod i18n_en;
mod import_dialog;
mod keymap;
mod launchers;
mod open_request;
mod prompts;
mod quick_connect;
mod screen;
mod settings;
mod settings_dialog;
mod sidebar;
mod snippets;
mod system_panel;
mod terminal;
mod theme;
mod topbar;
mod ui;
mod update;
mod workspace;

use std::borrow::Cow;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui::{App, AppContext, Bounds, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, actions, px};

use workspace::Workspace;

actions!(sshl, [Quit, Hide, HideOthers, ShowAll, CheckForUpdates, About]);

/// 开着测试口（`SSHL_DEV_SOCKET`，见 `devhook.rs`）：自动化测试一遍遍起进程，打开时的自动动作（检查更新、开本机终端）都不做。
pub fn test_hook_on() -> bool {
    std::env::var_os("SSHL_DEV_SOCKET").is_some()
}

/// 主窗口里的工作区。
fn workspace_of(root: &gpui_base::Root) -> Option<gpui::Entity<Workspace>> {
    root.view().clone().downcast::<Workspace>().ok()
}

/// 无障碍树是懒建的：第一次有人来问才开始建，那一次答的是一棵空树（没有焦点元素），下一帧才有真的。
/// 听写工具每次按住只问一次，不提前建的话每次启动后头几次按住都落空。这里自己先问一次，等于把它提前打开。
fn warm_accessibility() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let count: usize = msg_send![windows, count];
        for index in 0..count {
            let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            let _: *mut AnyObject = msg_send![window, accessibilityFocusedUIElement];
        }
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "sshl=info,sshl_core=info,warn".into()),
        )
        .try_init()
        .ok();

    // 后端事件（传输进度、连接列表变化）从 tokio 线程转回界面线程
    let (events_tx, mut events_rx) = unbounded();
    backend::init(move |event| {
        let _ = events_tx.unbounded_send(event);
    });

    let app = gpui_platform::application().with_assets(assets::Assets);
    // 关窗只隐藏、进程常驻；点 Dock 图标直接显示，不再走一遍冷启动。GPUI 只在没有可见窗口时调这里（窗口最小化了），
    // 关窗口后藏起来的窗口系统照样算可见、不会调：那种回来当作重新打开，在工作区的窗口激活里处理（`Workspace::close_window`）
    app.on_reopen(|cx| {
        cx.activate(true);
        if let Some(window) = cx.windows().first() {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
    });
    // 「用 SSHL 打开这个文件夹」（open -a、拖到程序坞图标上、访达工具栏按钮）：先同步记下来，再叫工作区去开（见 open_request.rs）。
    // 冷启动时它在窗口建好之前就到了：那时只记着，建窗口时 open_terminal_on_launch 取走
    let (open_tx, mut open_rx) = unbounded::<()>();
    app.on_open_urls(move |urls| {
        open_request::push(&urls);
        let _ = open_tx.unbounded_send(());
    });
    app.run(move |cx: &mut App| {
        gpui_base::init(cx);
        gpui_base::Theme::global_mut(cx).tokens = theme::base_tokens(false);
        let prompts = prompts::init(cx);
        sshl_core::i18n::register_en(i18n_en::TABLE);
        settings::init(cx);
        cx.text_system()
            .add_fonts(vec![
                Cow::Borrowed(include_bytes!("../../../assets/fonts/JetBrainsMonoNerdFont-Regular.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../../../assets/fonts/JetBrainsMonoNerdFont-Bold.ttf").as_slice()),
            ])
            .expect("load bundled terminal font");

        // 快捷键：gpui-base 的、设置里能改的、写死的，一次建好（键盘布局变了、设置改了会重建）
        keymap::init(cx);
        // ⌘Q 先到工作区（开着标签时要确认，见 Workspace::request_quit）。没有主窗口时（⌘M 最小化了）菜单的 ⌘Q 没人接，
        // 落到这里：一样交给工作区去问，不能不声不响把所有会话关掉。按键分发途中窗口正被占着，等这一轮完了再进去
        cx.on_action(|_: &Quit, cx| {
            let Some(window) = cx.windows().first().and_then(|w| w.downcast::<gpui_base::Root>()) else { return cx.quit() };
            cx.defer(move |cx| {
                let asked = window.update(cx, |root, window, cx| {
                    let workspace = workspace_of(root)?;
                    // 最小化的窗口拿出来，不然确认框在看不见的窗口里
                    window.activate_window();
                    workspace.update(cx, |workspace, cx| workspace.request_quit(window, cx));
                    Some(())
                });
                if !matches!(asked, Ok(Some(()))) {
                    cx.quit();
                }
            });
        });
        // 菜单栏「检查更新…」：同 ⌘Q，等这一轮按键 / 菜单分发完了再进窗口（结果的提示框要弹在窗口里）
        cx.on_action(|_: &CheckForUpdates, cx| {
            let Some(window) = cx.windows().first().copied() else { return };
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| update::check_now(window, cx, update::Report::Prompt));
            });
        });
        // 菜单栏「关于 SSHL」：打开设置的「关于」页
        cx.on_action(|_: &About, cx| {
            let Some(window) = cx.windows().first().and_then(|w| w.downcast::<gpui_base::Root>()) else { return };
            cx.defer(move |cx| {
                let _ = window.update(cx, |root, window, cx| {
                    window.activate_window();
                    if let Some(workspace) = workspace_of(root) {
                        workspace.update(cx, |workspace, cx| workspace.open_about(window, cx));
                    }
                });
            });
        });
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        fullscreen::no_system_menu_item();
        set_menus(cx);

        // 主窗口开在鼠标所在的屏幕上：用户摆过的照上次的大小和位置，没摆过的铺满那块屏幕的可用区域
        // （只让出菜单栏和 Dock），不进原生全屏。见 screen.rs
        let display = screen::display_under_mouse(cx).or_else(|| cx.primary_display());
        #[cfg(any(debug_assertions, feature = "devhook"))]
        let display = devhook::display_override(cx).or(display);
        let bounds = display
            .as_ref()
            .map(|display| screen::opening_bounds(settings::get(cx).window_frame, display.visible_bounds()))
            .unwrap_or_else(|| Bounds::centered(None, gpui::size(px(1280.), px(800.)), cx));
        #[cfg(any(debug_assertions, feature = "devhook"))]
        let bounds = devhook::size_override().map_or(bounds, |size| Bounds::centered(display.as_ref().map(|display| display.id()), size, cx));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id: display.map(|display| display.id()),
            titlebar: Some(TitlebarOptions {
                title: Some("SSHL".into()),
                appears_transparent: true,
                traffic_light_position: Some(workspace::traffic_light_position(settings::get(cx).compact_bar())),
            }),
            window_min_size: Some(screen::MIN_SIZE),
            // 标题栏是自己画的（标签、按钮都在红绿灯那一条里），拖窗口只走 workspace::drag_region。
            // 不设的话 AppKit 在标题栏高度内自己拖窗口：拖标签排序时整个窗口跟着走，GPUI 拦不住
            app_owns_titlebar_drag: true,
            ..Default::default()
        };
        // 系统问「焦点元素」时问的是窗口和第一响应者（GPUI 自己的视图），而无障碍树挂在外层的内容视图上，问不到：
        // 不补这个转发，焦点元素永远是窗口，听写工具（Voilà 按住鼠标说话）认不出终端能输入。窗口类在启动时就建好了，只补一次。
        unsafe { accesskit_macos::add_focus_forwarder_to_window_class("GPUIWindow") };

        let window = cx
            .open_window(options, |window, cx| {
                let workspace = cx.new(|cx| Workspace::new(prompts.clone(), window, cx));
                // 打开就是一个本机终端标签（设置里能关）：在第一帧之前开好，窗口出来时标签和终端已经在了
                workspace.update(cx, |workspace, cx| workspace.open_terminal_on_launch(window, cx));
                cx.new(|cx| gpui_base::Root::new(workspace, window, cx))
            })
            .expect("open main window");
        warm_accessibility();
        // 打开时检查更新：窗口出来后在后台查，不在启动路径上
        update::init(cx);

        // 关窗口（红点 / ⌘W 没有标签时）只隐藏应用，会话、预热连接、界面都留着
        let _ = window.update(cx, |_, window, cx| {
            window.on_window_should_close(cx, |window, cx| {
                match window.root::<gpui_base::Root>().flatten().and_then(|root| workspace_of(root.read(cx))) {
                    Some(workspace) => workspace.update(cx, |workspace, cx| workspace.close_window(window, cx)),
                    None => cx.hide(),
                }
                false
            });
        });

        #[cfg(any(debug_assertions, feature = "devhook"))]
        devhook::start(window.into(), cx);

        cx.spawn(async move |cx| {
            while open_rx.next().await.is_some() {
                let _ = window.update(cx, |root, window, cx| {
                    if let Some(workspace) = workspace_of(root) {
                        workspace.update(cx, |workspace, cx| workspace.open_requested(window, cx));
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(event) = events_rx.next().await {
                let _ = window.update(cx, |root, _, cx| {
                    if let Some(workspace) = workspace_of(root) {
                        workspace.update(cx, |workspace, cx| workspace.core_event(event, cx));
                    }
                });
            }
        })
        .detach();
    });
}

/// 菜单栏上有没有菜单开着（含苹果菜单）：这时不能重建菜单栏，换掉它开着的菜单就关了（见 `keymap::follow_layout`）。
pub fn menu_bar_open() -> bool {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let menu: *mut AnyObject = msg_send![app, mainMenu];
        if menu.is_null() {
            return false;
        }
        let open: *mut AnyObject = msg_send![menu, highlightedItem];
        !open.is_null()
    }
}

/// 菜单栏。文字在建的时候就定了，所以换语言后要重建一次（`settings::replace`）。
pub fn set_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "SSHL".into(),
            items: vec![
                MenuItem::action(tr!("关于 SSHL"), About),
                MenuItem::action(tr!("检查更新…"), CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action(tr!("隐藏 SSHL"), Hide),
                MenuItem::action(tr!("隐藏其他"), HideOthers),
                MenuItem::action(tr!("全部显示"), ShowAll),
                MenuItem::separator(),
                MenuItem::action(tr!("退出 SSHL"), Quit),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("编辑").into(),
            items: vec![
                MenuItem::action(tr!("拷贝"), terminal::view::Copy),
                MenuItem::action(tr!("粘贴"), terminal::view::Paste),
                MenuItem::action(tr!("全选"), terminal::view::SelectAll),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("窗口").into(),
            items: vec![MenuItem::action(tr!("最小化"), workspace::Minimize), MenuItem::action(tr!("进入 / 退出全屏"), workspace::ToggleFullScreen)],
            disabled: false,
        },
    ]);
}
