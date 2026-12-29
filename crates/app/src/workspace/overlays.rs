//! 盖在页面上面的东西和键盘焦点：对话框、浮层（⌘K、顶栏面板、填充密码、右键菜单），以及它们开着、关掉时焦点归谁。
//!
//! 开着什么只记在 [`Overlays`] 里，两个位置各最多一个：对话框拿着焦点、挡住快捷键；浮层互相顶替，再开一个就换掉前一个。
//! 加新的对话框、浮层就加一个 [`Dialog`] / [`Popup`]，不用再去各处补「它开着吗」。
//! 提示框（`prompts.rs`，自己排队）和文件管理页上的框不在这里，[`Workspace::dialog_holds_focus`] 一起问。

use super::*;

/// 顶栏按钮下面的面板。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TopPanel {
    /// 命令片段（⌘⇧P）。
    Snippets,
    /// 目录收藏（⌘⇧D）。
    Favorites,
}

pub struct ConnectionMenu {
    /// 标签菜单是标签 id，侧栏菜单是连接 id。
    pub id: String,
    pub position: Point<Pixels>,
    /// 在标签上点的右键（菜单是标签那一套），否则是侧栏连接项。
    pub on_tab: bool,
}

pub struct FillMenu {
    pub has_password: bool,
    pub accounts: Vec<String>,
    pub account: Entity<InputState>,
    pub password: Entity<InputState>,
}

pub(super) enum Dialog {
    Connection(Entity<ConnectionDialog>),
    Import(Entity<ImportDialog>),
    Settings(Entity<SettingsDialog>),
    Snippet(Entity<SnippetDialog>),
}

impl Dialog {
    fn view(&self) -> AnyView {
        match self {
            Dialog::Connection(dialog) => dialog.clone().into(),
            Dialog::Import(dialog) => dialog.clone().into(),
            Dialog::Settings(dialog) => dialog.clone().into(),
            Dialog::Snippet(dialog) => dialog.clone().into(),
        }
    }
}

pub(crate) enum Popup {
    /// 快速连接（⌘K）。
    QuickConnect,
    Top(TopPanel),
    FillPassword(FillMenu),
    /// 侧栏连接、标签的右键菜单。
    Menu(ConnectionMenu),
}

#[derive(Default)]
pub(crate) struct Overlays {
    /// 开着的对话框，连同盯着它的订阅。
    dialog: Option<(Dialog, Subscription)>,
    popup: Option<Popup>,
}

impl Overlays {
    fn open_dialog(&mut self, dialog: Dialog, events: Subscription) {
        self.dialog = Some((dialog, events));
    }

    fn close_dialog(&mut self) {
        self.dialog = None;
    }

    fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref().map(|(dialog, _)| dialog)
    }

    pub(super) fn dialog_view(&self) -> Option<AnyView> {
        self.dialog().map(Dialog::view)
    }

    /// 打开一个浮层，别的随之收掉。
    pub fn show(&mut self, popup: Popup) {
        self.popup = Some(popup);
    }

    pub(super) fn close_popup(&mut self) {
        self.popup = None;
    }

    pub fn quick_connect(&self) -> bool {
        matches!(self.popup, Some(Popup::QuickConnect))
    }

    pub fn top_panel(&self) -> Option<TopPanel> {
        match self.popup {
            Some(Popup::Top(panel)) => Some(panel),
            _ => None,
        }
    }

    pub fn fill_menu(&self) -> Option<&FillMenu> {
        match &self.popup {
            Some(Popup::FillPassword(menu)) => Some(menu),
            _ => None,
        }
    }

    pub fn menu(&self) -> Option<&ConnectionMenu> {
        match &self.popup {
            Some(Popup::Menu(menu)) => Some(menu),
            _ => None,
        }
    }

    // 下面几个只收指定的那种：开着的是别的浮层就不动

    pub(super) fn close_top_panel(&mut self) {
        self.popup.take_if(|popup| matches!(popup, Popup::Top(_)));
    }

    pub(super) fn close_fill_menu(&mut self) {
        self.popup.take_if(|popup| matches!(popup, Popup::FillPassword(_)));
    }

    pub fn close_menu(&mut self) {
        self.popup.take_if(|popup| matches!(popup, Popup::Menu(_)));
    }

    /// 当前标签换了、没了：收掉说的是那个标签的浮层（命令片段、目录收藏、填充密码）。
    pub(super) fn close_tab_popups(&mut self) {
        self.close_top_panel();
        self.close_fill_menu();
    }
}

impl Workspace {
    // ---------- 对话框 ----------

    pub(crate) fn open_connection_dialog(&mut self, editing: Option<StoredConnection>, window: &mut Window, cx: &mut Context<Self>) {
        let groups = groups::group_names(&self.connections, &self.group_order);
        let dialog = cx.new(|cx| ConnectionDialog::new(editing, groups, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::connection_dialog_event);
        self.overlays.open_dialog(Dialog::Connection(dialog), events);
        cx.notify();
    }

    fn connection_dialog_event(&mut self, _: &Entity<ConnectionDialog>, event: &ConnectionDialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ConnectionDialogEvent::Cancel => self.close_connection_dialog(window, cx),
            ConnectionDialogEvent::Import => {
                let saved = self.connections.clone();
                let dialog = cx.new(|cx| ImportDialog::new(saved, window, cx));
                let events = cx.subscribe_in(&dialog, window, |this, _, event: &ImportDialogEvent, window, cx| {
                    if let ImportDialogEvent::Imported(count) = event {
                        this.reload_connections();
                        tracing::info!("imported {count} hosts from ~/.ssh/config");
                    }
                    this.overlays.close_dialog();
                    this.refocus(window, cx);
                    cx.notify();
                });
                self.overlays.open_dialog(Dialog::Import(dialog), events);
                cx.notify();
            }
            ConnectionDialogEvent::Connect(form) => {
                if self.pending.is_some() {
                    return;
                }
                let id = new_connection_id();
                let save = form.to_save_input(Some(id.clone()), form.save_password);
                let details = form.to_details(Some(id.clone()));
                self.close_connection_dialog(window, cx);
                self.start_connect(id, form.name.clone().into(), details, Some((save, form.clone())), window, cx);
            }
            ConnectionDialogEvent::Save { id, form } => {
                let input = form.to_save_input(Some(id.clone()), form.save_password);
                match config_store::save_connection(&backend::get().events, input) {
                    Ok(_) => {
                        self.reload_connections();
                        self.close_connection_dialog(window, cx);
                    }
                    Err(error) => prompts::alert_later(window, cx, Options::new(tr!("编辑连接失败")).message(error.to_string())),
                }
            }
        }
    }

    /// 正在连的没连上（失败、拒绝了主机密钥）：是新建的连接就照刚才填的重新打开「新建连接」（以前填的全丢了，要从头再填），
    /// 失败的提示框在它上面，关掉后焦点回到对话框里。
    pub(super) fn reopen_new_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, form)) = self.pending.take().and_then(|pending| pending.save) else { return };
        // 连接途中开了别的对话框（设置、导入、命令片段）：不顶掉它
        if self.overlays.dialog().is_some() {
            return;
        }
        let groups = groups::group_names(&self.connections, &self.group_order);
        let dialog = cx.new(|cx| ConnectionDialog::retry(form, groups, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::connection_dialog_event);
        self.overlays.open_dialog(Dialog::Connection(dialog), events);
    }

    fn close_connection_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.close_dialog();
        self.refocus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| SettingsDialog::new(window, cx));
        let events = cx.subscribe_in(&dialog, window, |this, _, event: &SettingsDialogEvent, window, cx| match event {
            SettingsDialogEvent::Close => {
                this.overlays.close_dialog();
                this.reload_connections();
                this.refocus(window, cx);
                cx.notify();
            }
        });
        self.overlays.open_dialog(Dialog::Settings(dialog), events);
        cx.notify();
    }

    /// 菜单栏「关于 SSHL」：设置开着就切到「关于」页；有别的对话框 / 提示框开着时不动（同 ⌘,）。
    pub(crate) fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.overlays.dialog(), Some(Dialog::Settings(_))) {
            if self.modal_open(cx) {
                return;
            }
            self.open_settings(window, cx);
        }
        if let Some(Dialog::Settings(dialog)) = self.overlays.dialog() {
            dialog.update(cx, |dialog, cx| dialog.show_about(cx));
        }
    }

    /// 对话框关掉后焦点回到当前终端（否则要再点一下才能继续输入）。还有框开着时不动，焦点留在框里。
    pub(crate) fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_holds_focus(cx) {
            return;
        }
        if self.main_tab == MainTab::Files && self.tabs.active_id().is_some() {
            let focus = self.file_manager.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            return;
        }
        if self.main_tab == MainTab::System && self.tabs.active_id().is_some() {
            let focus = self.system_panel.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            return;
        }
        if self.main_tab == MainTab::Editor && self.tabs.active_id().is_some() {
            self.editor.update(cx, |editor, cx| editor.focus_current(window, cx));
            return;
        }
        if self.main_tab == MainTab::Terminal
            && let Some(session) = self.tabs.active() {
                let focus = session.view.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                return;
            }
        window.focus(&self.focus, cx);
    }

    // ---------- 填充密码 ----------

    pub(crate) fn fill_password_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection_id) = self.active_connection().map(str::to_string) else { return };
        let creds = config_store::cred_list(connection_id);
        if usize::from(creds.has_password) + creds.accounts.len() <= 1 {
            if creds.has_password {
                return self.fill_password("password".into(), window, cx);
            }
            if let [account] = creds.accounts.as_slice() {
                return self.fill_password(format!("acct:{account}"), window, cx);
            }
        }
        self.open_fill_menu(window, cx);
    }

    pub(crate) fn open_fill_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection_id) = self.active_connection().map(str::to_string) else { return };
        let creds = config_store::cred_list(connection_id);
        self.overlays.show(Popup::FillPassword(FillMenu {
            has_password: creds.has_password,
            accounts: creds.accounts,
            account: kit::input(|| tr!("账号"), window, cx),
            password: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr!("密码"))),
        }));
        cx.notify();
    }

    /// 收起填充密码菜单（按在外面、再点 ▾、在它的输入框里按 Esc）。焦点在它的输入框里的话交回内容区。
    pub(crate) fn close_fill_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.overlays.fill_menu() else { return };
        let inside = [&menu.account, &menu.password].iter().any(|input| input.read(cx).focus_handle(cx).is_focused(window));
        self.overlays.close_fill_menu();
        if inside {
            self.refocus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn fill_password(&mut self, kind: String, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.close_fill_menu();
        let Some(session_id) = self.tabs.active().and_then(|s| s.view.read(cx).session_id().map(str::to_string)) else { return };
        let fill = backend::spawn(async move { ssh::fill_password(&backend::get().state, &session_id, Some(kind)).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = fill.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Some(Ok(())) => {
                        this.fill_feedback = true;
                        this.fill_feedback_task = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_millis(1500)).await;
                            let _ = this.update(cx, |this, cx| {
                                this.fill_feedback = false;
                                cx.notify();
                            });
                        }));
                        this.refocus(window, cx);
                    }
                    Some(Err(error)) => prompts::alert_later(window, cx, Options::new(tr!("填充密码失败")).message(error.to_string())),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn save_fill_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(connection_id), Some(menu)) = (self.active_connection().map(str::to_string), self.overlays.fill_menu()) else { return };
        let account = menu.account.read(cx).value().trim().to_string();
        let password = menu.password.read(cx).value().to_string();
        if account.is_empty() || password.is_empty() {
            return;
        }
        if let Err(error) = config_store::cred_set(connection_id, account, password) {
            prompts::alert_later(window, cx, Options::new(tr!("保存失败")).message(error.to_string()));
        }
        self.open_fill_menu(window, cx);
    }

    /// 有对话框 / 提示框开着，或正在连接（连接遮罩）：这时快捷键不在它们背后切标签、切视图、弹面板。
    pub(super) fn modal_open(&self, cx: &App) -> bool {
        self.pending.is_some() || self.dialog_holds_focus(cx)
    }

    /// 有对话框 / 提示框开着：焦点归它（框里 Tab 出不去）。切标签、会话没了、面板收起这些地方都不能把焦点挪走，
    /// 不然框还开着、回车却落在框后面，键盘关不掉它。连接中的遮罩不拿焦点，不算。
    pub(super) fn dialog_holds_focus(&self, cx: &App) -> bool {
        self.overlays.dialog().is_some()
            || self.file_manager.read(cx).dialog_open()
            || prompts::is_open(cx)
    }

    /// 快捷键切标签 / 切视图之前：有对话框时不动（返回 false）；浮着的面板（⌘K、命令片段、填充密码、右键菜单）先收掉。
    pub(super) fn dismiss_panels_for_shortcut(&mut self, cx: &App) -> bool {
        if self.modal_open(cx) {
            return false;
        }
        self.overlays.close_popup();
        true
    }

    // ---------- 快速连接（⌘K） ----------

    pub(super) fn toggle_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.quick_connect() {
            return self.close_quick_connect(window, cx);
        }
        // 正在连 / 有对话框或提示框时不弹，免得叠在上面抢焦点
        if self.modal_open(cx) {
            return;
        }
        let list = quick_connect::sidebar_order(&self.connections, &self.group_order);
        let connected = self.tabs.iter().map(|s| s.connection_id.clone()).collect();
        self.overlays.show(Popup::QuickConnect);
        self.quick_connect.update(cx, |panel, cx| panel.open(list, connected, window, cx));
        cx.notify();
    }

    pub(super) fn close_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.overlays.quick_connect() {
            return;
        }
        self.overlays.close_popup();
        self.refocus(window, cx);
        cx.notify();
    }

    pub(super) fn quick_connect_event(&mut self, _: &Entity<QuickConnect>, event: &QuickConnectEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            QuickConnectEvent::Connect(id) => {
                self.close_quick_connect(window, cx);
                self.connect_to_saved(id, window, cx);
            }
            QuickConnectEvent::Close => self.close_quick_connect(window, cx),
        }
    }

    // ---------- 命令片段 ----------

    /// 命令片段、目录收藏归属的连接 id 和名字：本机标签共用一个（[`LOCAL_SCOPE`]）。
    fn snippet_scope(&self) -> Option<(String, SharedString)> {
        let session = self.tabs.active()?;
        if session.local {
            return Some((LOCAL_SCOPE.into(), tr!("本机").into()));
        }
        let id = session.connection_id.clone();
        let name = self.connection(&id).map(|c| SharedString::from(c.name.clone())).unwrap_or_else(|| session.name.clone());
        Some((id, name))
    }

    /// 点顶栏按钮 / 按快捷键：开着的是它就关，否则打开（别的浮层随之收掉）。
    pub(crate) fn toggle_top_panel(&mut self, panel: TopPanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.top_panel() == Some(panel) {
            return self.close_top_panel(window, cx);
        }
        let Some((scope, _)) = self.snippet_scope() else { return };
        if self.modal_open(cx) {
            return;
        }
        self.overlays.show(Popup::Top(panel));
        match panel {
            TopPanel::Snippets => self.snippet_panel.update(cx, |panel, cx| panel.open(scope, window, cx)),
            TopPanel::Favorites => self.open_favorites(scope, window, cx),
        }
        cx.notify();
    }

    pub(crate) fn close_top_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.top_panel().is_none() {
            return;
        }
        self.overlays.close_top_panel();
        self.refocus(window, cx);
        cx.notify();
    }

    // ---------- 目录收藏 ----------

    /// 「当前目录」：本机标签问 shell 的前台进程，文件管理页就是远程栏的目录；
    /// 远程的终端页 / 系统页要到服务器上读终端的目录，面板先开着，读到了星星再出来。
    fn open_favorites(&mut self, scope: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.active() else { return };
        let view = session.view.read(cx);
        let (current, probe) = if session.local {
            (view.local_cwd().map(|path| path.to_string_lossy().into_owned()), None)
        } else if self.main_tab == MainTab::Files {
            (self.file_manager.read(cx).remote_path(), None)
        } else {
            (None, view.session_id().map(str::to_string))
        };
        let opened = self.favorite_panel.update(cx, |panel, cx| panel.open(scope, current, window, cx));
        let Some(session_id) = probe else { return };
        let cwd = backend::spawn(async move { sftp::file_terminal_cwd(&backend::get().state, session_id).await });
        cx.spawn(async move |this, cx| {
            let cwd = cwd.await.and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, cx| this.favorite_panel.update(cx, |panel, cx| panel.set_current(opened, cwd, cx)));
        })
        .detach();
    }

    pub(super) fn favorite_panel_event(&mut self, _: &Entity<FavoritePanel>, event: &FavoritePanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FavoritePanelEvent::Go(path) => {
                self.overlays.close_top_panel();
                if self.main_tab == MainTab::Files && !self.tabs.active().is_some_and(|s| s.local) {
                    self.file_manager.update(cx, |files, cx| files.open_bookmark(path.clone(), window, cx));
                    self.refocus(window, cx);
                    cx.notify();
                } else {
                    self.run_in_terminal(&favorites::cd_command(path), true, window, cx);
                }
            }
            // 文件管理地址栏用的是同一份收藏
            FavoritePanelEvent::Changed => self.file_manager.update(cx, |files, cx| {
                files.reload_bookmarks();
                cx.notify();
            }),
            FavoritePanelEvent::Close => self.close_top_panel(window, cx),
        }
    }

    pub(super) fn snippet_panel_event(&mut self, _: &Entity<SnippetPanel>, event: &SnippetPanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SnippetPanelEvent::Run { command, execute } => {
                self.overlays.close_top_panel();
                self.run_in_terminal(command, *execute, window, cx);
            }
            SnippetPanelEvent::New => self.open_snippet_dialog(None, window, cx),
            SnippetPanelEvent::Edit(snippet) => self.open_snippet_dialog(Some(snippet.clone()), window, cx),
            SnippetPanelEvent::Close => self.close_top_panel(window, cx),
        }
    }

    /// 发到当前会话的终端（不在终端页就先切过去）。
    pub(super) fn run_in_terminal(&mut self, command: &str, execute: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.tabs.active().map(|s| s.view.clone()) else { return };
        if self.main_tab != MainTab::Terminal {
            self.set_main_tab(MainTab::Terminal, window, cx);
        }
        view.update(cx, |view, cx| view.send_command(command, execute, window, cx));
        self.refocus(window, cx);
        cx.notify();
    }

    fn open_snippet_dialog(&mut self, editing: Option<sshl_core::config_store::Snippet>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((connection_id, name)) = self.snippet_scope() else { return };
        self.overlays.close_top_panel();
        let dialog = cx.new(|cx| SnippetDialog::new(editing, connection_id, name, window, cx));
        // 存好或取消都回到片段面板：新建的那条马上就能点
        let events = cx.subscribe_in(&dialog, window, |this, _, _: &SnippetDialogEvent, window, cx| {
            this.overlays.close_dialog();
            this.toggle_top_panel(TopPanel::Snippets, window, cx);
        });
        self.overlays.open_dialog(Dialog::Snippet(dialog), events);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Popup {
        Popup::Menu(ConnectionMenu { id: "web".into(), position: Point::default(), on_tab: false })
    }

    /// 浮层一次只有一个：再开一个，前一个就收掉。
    #[test]
    fn opening_a_popup_replaces_the_one_before() {
        let mut overlays = Overlays::default();
        overlays.show(Popup::Top(TopPanel::Snippets));
        overlays.show(Popup::Top(TopPanel::Favorites));
        assert_eq!(overlays.top_panel(), Some(TopPanel::Favorites));
        overlays.show(Popup::QuickConnect);
        assert!(overlays.quick_connect() && overlays.top_panel().is_none());
        overlays.show(menu());
        assert!(!overlays.quick_connect() && overlays.menu().is_some());
    }

    /// 切标签只收掉跟着标签走的浮层；⌘K 开着时后台重连上了，不能把它关了。
    #[test]
    fn switching_tabs_closes_only_the_popups_of_that_tab() {
        let mut overlays = Overlays::default();
        overlays.show(Popup::Top(TopPanel::Snippets));
        overlays.close_tab_popups();
        assert!(overlays.top_panel().is_none());
        overlays.show(Popup::QuickConnect);
        overlays.close_tab_popups();
        overlays.close_menu();
        assert!(overlays.quick_connect());
        overlays.show(menu());
        overlays.close_top_panel();
        assert!(overlays.menu().is_some(), "晚到的「收起面板」不碰别的浮层");
    }
}
