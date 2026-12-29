//! 连接流程：连上、重连、断开、掉线，以及会话没了之后跟着要收拾的（传输、磁盘扫描、编辑器里的文件）。
//! 每个标签一条自己的 SSH 连接；标签怎么排、切到哪个在 `tabs.rs`。

use super::*;

/// 连接遮罩延迟出现：预热池命中时整个连接 <300ms，像本地终端一样直接出终端，不闪一层遮罩。
const LOADING_DELAY: Duration = Duration::from_millis(300);
/// 标签栏延迟多久量一次。
pub(super) const LATENCY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
/// 关标签 / 重新连接时等磁盘扫描停下（服务器上的 du 杀掉）最多这么久：平常不到一秒；连接正卡住时 kill 发不出去，
/// 不能一直等着不断开。
const SCAN_STOP_WAIT: Duration = Duration::from_secs(15);

pub(super) struct Pending {
    connection_id: String,
    name: SharedString,
    view: Entity<TerminalView>,
    /// 新建连接：连上后再保存（要存的, 对话框里填的）。没连上时照填的重新打开对话框。
    pub(super) save: Option<(SaveConnectionInput, ConnectionForm)>,
    pub(super) show_overlay: bool,
    _subscription: Subscription,
    _overlay_timer: Task<()>,
}

impl Workspace {
    // ---------- 连接 ----------

    /// 侧栏双击 / ⌘K / 右键「连接」：每次都开一个新标签，是一条新的 SSH 连接（用户 2026-12-18：「只要是新的连接都要给我建一个新标签」，
    /// GitHub issue #2）。这台服务器已经开着的话放在它的标签后面，第二个起名字带序号（「web 2」）。回到开着的标签点标签栏。
    pub(crate) fn connect_to_saved(&mut self, connection_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        self.prepare_saved(connection_id, window, cx, |this, conn, details, window, cx| {
            // 问密码的工夫又点了一次：只连一个
            if this.pending.is_some() {
                return;
            }
            this.start_connect(conn.id.clone(), conn.name.clone().into(), details, None, window, cx);
        });
    }

    /// 已保存连接的连接参数，交给 `go`。密码方式但没存密码时先问（只用这一次，不保存）。
    fn prepare_saved(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        go: impl FnOnce(&mut Self, StoredConnection, ConnectionDetails, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(conn) = self.connection(id).cloned() else { return };
        let mut details = ConnectionDetails {
            id: Some(conn.id.clone()),
            host: conn.host.clone(),
            port: conn.port,
            username: conn.username.clone(),
            password: None,
            private_key: conn.private_key.clone(),
            passphrase: None,
            auth: conn.auth,
            cols: 0,
            rows: 0,
        };
        if conn.auth == AuthKind::Password && !crypto_store::has(&conn.id, "password") {
            let target = format!("{}@{}", conn.username, conn.host);
            let options = Options::new(tr!("连接 {}", conn.name)).message(tr!("输入 {} 的密码。", target)).confirm(tr!("连接"));
            let answer = prompts::password(window, cx, options, tr!("密码"), Vec::new());
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Some(PasswordAnswer::Password(password))) = answer.await else { return };
                let _ = this.update_in(cx, |this, window, cx| {
                    details.password = Some(password);
                    go(this, conn, details, window, cx);
                });
            })
            .detach();
            return;
        }
        go(self, conn, details, window, cx);
    }

    pub(super) fn start_connect(
        &mut self,
        connection_id: String,
        name: SharedString,
        details: ConnectionDetails,
        save: Option<(SaveConnectionInput, ConnectionForm)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metrics = Metrics::measure(window, cx);
        let area = self.terminal_area.map(|b| b.size).unwrap_or_else(|| window.viewport_size());
        let grid = metrics.grid(area);
        let view = cx.new(|cx| TerminalView::connect(details, grid, window, cx));
        let subscription = cx.subscribe_in(&view, window, Self::terminal_event);
        let overlay_timer = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(pending) = &mut this.pending {
                    pending.show_overlay = true;
                    cx.notify();
                }
            });
        });
        self.pending = Some(Pending {
            connection_id,
            name,
            view,
            save,
            show_overlay: false,
            _subscription: subscription,
            _overlay_timer: overlay_timer,
        });
        cx.notify();
    }

    /// 取消正在进行的连接（遮罩上的「取消」、Esc）。
    pub(crate) fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else { return };
        let attempt = pending.view.read(cx).attempt_id.clone();
        pending.view.read(cx).close();
        backend::get().runtime.spawn(async move {
            ssh::cancel_connect(&backend::get().state, &attempt).await;
        });
        cx.notify();
    }

    pub(super) fn connecting_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("connecting")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::alpha(ui::CARD, 0.7))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_5()
                    .py_4()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme::color(ui::BORDER))
                    .bg(theme::color(ui::CARD))
                    .shadow_xl()
                    .child(kit::icon(crate::assets::Icon::LoaderCircle).text_color(theme::color(ui::PRIMARY)))
                    .child(tr!("正在连接服务器..."))
                    .child(
                        kit::button("cancel-connect", kit::Variant::Outline)
                            .h(px(28.))
                            .px_2()
                            .text_size(px(12.))
                            .child(tr!("取消"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_connect(cx))),
                    ),
            )
            .into_any_element()
    }

    // ---------- 回到标签、重连 ----------

    /// 回到一个开着的标签：断开的原地重连，连着的乐观切换（后台探活，失效自动重连）。
    pub(super) fn resume_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(id).is_some_and(|s| s.view.read(cx).is_disconnected()) {
            self.reconnect_in_place(id, window, cx);
        } else {
            self.switch_to(id, window, cx);
        }
    }

    /// 切到已开的标签：乐观切换，探活放到后台（不挡在每次切换前面），失效且用户仍停在该标签上时自动重连。
    /// 本机标签、断开的标签只切过去。
    pub(super) fn switch_to(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session_id) = self.tabs.get(id).and_then(|s| s.view.read(cx).session_id().map(str::to_string)) else {
            // 断开的标签：切过去看（终端里有「按 Enter 重新连接」），不自动重连
            if self.tabs.get(id).is_some() && !self.tabs.is_active(id) {
                self.activate(id, window, cx);
            }
            return;
        };
        if !self.tabs.is_active(id) {
            self.activate(id, window, cx);
        }
        if self.revalidating.contains_key(&session_id) {
            return;
        }
        self.revalidating.insert(session_id.clone(), id.to_string());
        let probe_id = session_id.clone();
        let probe = backend::spawn(async move { ssh::validate(&backend::get().state, &probe_id).await });
        cx.spawn_in(window, async move |this, cx| {
            let alive = probe.await.unwrap_or(false);
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(id) = this.revalidating.remove(&session_id) else { return };
                if alive {
                    return;
                }
                // 后端探活失败时已关闭该会话；用户还停在这个标签上就原地重连（屏幕内容留着）
                if this.tabs.is_active(&id) && this.tabs.get(&id).is_some() {
                    this.reconnect_in_place(&id, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 断开的标签里原地重连：屏幕内容留着，新连接接在下面。
    fn reconnect_in_place(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_active(id) {
            self.activate(id, window, cx);
        }
        let Some(connection_id) = self.tabs.get(id).map(|s| s.connection_id.clone()) else { return };
        let id = id.to_string();
        self.prepare_saved(&connection_id, window, cx, move |this, _, details, window, cx| {
            if let Some(view) = this.tabs.get(&id).map(|s| s.view.clone()) {
                view.update(cx, |view, cx| view.reconnect(details, window, cx));
            }
        });
    }

    /// 标签右键「重新连接」：还连着的先在后端断开旧会话（终端的 reconnect 只换 shell 通道，不关旧连接），
    /// 再原地重连，屏幕内容和回滚历史留着。
    pub(crate) fn reconnect_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.get(id) else { return };
        // 连接被删了就没有参数可重连，别先把旧会话断掉
        if self.connection(&session.connection_id).is_none() {
            return;
        }
        let old = session.view.read(cx).session_id().map(str::to_string);
        let Some(old) = old else { return self.reconnect_in_place(id, window, cx) };
        self.revalidating.remove(&old);
        // 断开、重连都等它的磁盘扫描停下以后（服务器上的 du 要经旧会话杀掉；重连换终端通道时旧连接跟着断）
        let disconnected = disconnect_after(self.forget_session(&old, cx), old);
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            disconnected.await;
            let _ = this.update_in(cx, |this, window, cx| this.reconnect_in_place(&id, window, cx));
        })
        .detach();
    }

    // ---------- 连着的时候 ----------

    pub(super) fn terminal_event(&mut self, view: &Entity<TerminalView>, event: &TerminalEvent, window: &mut Window, cx: &mut Context<Self>) {
        let is_pending = self.pending.as_ref().is_some_and(|p| &p.view == view);
        match event {
            TerminalEvent::Connected if is_pending => {
                let pending = self.pending.take().expect("pending");
                if let Some((save, _)) = pending.save {
                    if let Err(error) = config_store::save_connection(&backend::get().events, save) {
                        prompts::alert_later(window, cx, Options::new(tr!("保存连接失败")).message(error.to_string()));
                    }
                    self.reload_connections();
                }
                let subscription = cx.subscribe_in(&pending.view, window, Self::terminal_event);
                let tab_state = cached_part::notify_when_changed(&pending.view, tab_state, cx);
                let id = self.tabs.next_id("ssh");
                // 这台服务器已经开着标签：新的放在它们后面，名字带序号（「web 2」）
                let session = Session {
                    number: self.tabs.next_number(&pending.connection_id),
                    id: id.clone(),
                    connection_id: pending.connection_id,
                    name: pending.name,
                    custom_title: None,
                    view: pending.view,
                    local: false,
                    _subscription: subscription,
                    _tab_state: tab_state,
                };
                self.tabs.insert(session);
                self.activate(&id, window, cx);
                self.detect_os(&id, cx);
            }
            TerminalEvent::Failed(error) if is_pending => {
                self.reopen_new_connection(window, cx);
                prompts::alert_later(window, cx, Options::new(tr!("连接失败")).message(error.clone()));
                cx.notify();
            }
            TerminalEvent::Declined if is_pending => {
                self.reopen_new_connection(window, cx);
                cx.notify();
            }
            // 已有标签原地重连失败（没信任主机也算；旧会话在开始重连时已经忘掉了，见 `SessionEnded`）：标签是灰点，
            // 当前标签的话文件管理显示已断开（带「重新连接」），系统页清掉机器——重连途中切回这个标签时它们只是空着
            TerminalEvent::Failed(_) | TerminalEvent::Declined => {
                if let Some(id) = self.tab_of(view) {
                    if self.tabs.is_active(&id) {
                        self.show_disconnected(&id, window, cx);
                    }
                    cx.notify();
                }
            }
            // 本机 shell 退出（exit、^D）：标签直接关掉，同 Ghostty / Terminal
            TerminalEvent::Closed => {
                if let Some(id) = self.tab_of(view) {
                    self.disconnect_now(&id, window, cx);
                }
            }
            // 远端关了（exit、掉线）、原地重连换掉了旧会话：标签和屏幕留着，终端里提示按回车重连；文件管理、系统页忘掉旧会话
            TerminalEvent::SessionEnded(session_id) => {
                if let Some(id) = self.tab_of(view) {
                    self.session_ended(&id, session_id, window, cx);
                }
            }
            TerminalEvent::ReconnectRequested => {
                if let Some(id) = self.tab_of(view) {
                    self.reconnect_in_place(&id, window, cx);
                }
            }
            // 原地重连成功：当前标签的话，文件管理和延迟换到新会话
            TerminalEvent::Connected => {
                if let Some(id) = self.tab_of(view) {
                    // 断开前从这个连接打开、会话没了的远程文件接到新会话上：断开期间保存的改动这就传回去（不在看这个标签也一样）
                    if let Some(session) = self.file_session(&id, cx) {
                        self.file_manager.update(cx, |files, _| files.session_connected(&session));
                        // 编辑器里开着的文件也接上：断开时按过的保存这就存
                        self.editor.update(cx, |editor, cx| editor.session_connected(&session, window, cx));
                    }
                    if self.tabs.is_active(&id) {
                        self.activate(&id, window, cx);
                    }
                    self.detect_os(&id, cx);
                }
                cx.notify();
            }
            TerminalEvent::PasswordPrompt => cx.notify(),
            TerminalEvent::FilesDropped(paths) if self.tabs.active().is_some_and(|s| &s.view == view) => {
                let paths = paths.clone();
                self.file_manager.update(cx, |files, cx| files.upload_to_terminal_cwd(paths, window, cx));
            }
            _ => {}
        }
    }

    /// 这个终端是哪个标签的。
    fn tab_of(&self, view: &Entity<TerminalView>) -> Option<String> {
        self.tabs.iter().find(|s| &s.view == view).map(|s| s.id.clone())
    }

    /// 连上之后在后台认一下服务器是什么系统，侧栏的图标换成它的标志（Ubuntu、Debian…）。每次连上都认（重装过系统也跟得上），
    /// 和记着的一样就不写库；认不出（命令没跑成）就留着原来的。
    fn detect_os(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.get(id) else { return };
        let Some(session_id) = session.view.read(cx).session_id().map(str::to_string) else { return };
        let connection_id = session.connection_id.clone();
        if self.connection(&connection_id).is_none() {
            return;
        }
        let detected = backend::spawn(async move { server_info::os(&backend::get().state, &Machine::Remote(session_id)).await });
        cx.spawn(async move |this, cx| {
            let os = match detected.await {
                Some(Ok(Some(os))) => os,
                Some(Err(error)) => {
                    tracing::debug!("detect os of {connection_id}: {error}");
                    return;
                }
                _ => return,
            };
            let _ = this.update(cx, |this, _| {
                if this.connection(&connection_id).is_some_and(|c| c.os != os)
                    && let Err(error) = config_store::set_connection_os(&backend::get().events, &connection_id, &os)
                {
                    tracing::warn!("remember os of {connection_id}: {error}");
                }
            });
        })
        .detach();
    }

    /// 量一次当前会话的往返延迟（标签栏右侧显示）。
    pub(super) fn measure_latency(&mut self, cx: &mut Context<Self>) {
        let Some((id, session_id)) = self.tabs.active().and_then(|s| Some((s.id.clone(), s.view.read(cx).session_id()?.to_string()))) else {
            return;
        };
        let rtt = backend::spawn(async move { ssh::latency(&backend::get().state, &session_id).await });
        cx.spawn(async move |this, cx| {
            let rtt = rtt.await.flatten();
            let _ = this.update(cx, |this, cx| {
                if this.tabs.is_active(&id) {
                    this.latency = Some((id, rtt));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---------- 断开、关标签 ----------

    /// 关一个标签的入口（标签 ×、标签右键「关闭」、⌘W，侧栏「断开连接」只开着一个标签时）都走这里，统一先确认。
    pub(crate) fn disconnect(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.get(id) else { return };
        // 这个连接的最后一个标签，编辑器里又有它改过没保存的文件：先问要不要存（这个框同时确认了关标签）。
        // 同一台服务器还开着别的标签时文件留着（接到那边的会话上），不用问
        if self.tabs.of(&session.connection_id).count() == 1 {
            let unsaved = self.editor.read(cx).unsaved(Some(&session.connection_id));
            if !unsaved.is_empty() {
                return self.close_with_unsaved(id.to_string(), unsaved, window, cx);
            }
        }
        // 本机标签一律先问（用户：「只要是关闭标签都要有一个确认框」）：关了就回不来，shell 的目录、环境、历史都没了。
        // 有程序在跑（vim、ssh、dev server）时说清会结束它
        if session.local {
            let id = id.to_string();
            let message = match session.view.read(cx).local_busy() {
                Some(program) => tr!("「{}」还在运行，关闭标签会结束它。", program),
                None => tr!("关闭标签会结束这个终端。").to_string(),
            };
            let answer = prompts::confirm(window, cx, Options::new(tr!("关闭「{}」", self.tab_name(session))).message(message).confirm(tr!("关闭")));
            cx.spawn_in(window, async move |this, cx| {
                if answer.await.unwrap_or(false) {
                    let _ = this.update_in(cx, |this, window, cx| this.disconnect_now(&id, window, cx));
                }
            })
            .detach();
            return;
        }
        // 已经断开的标签：关掉就是了，不用确认
        if session.view.read(cx).is_disconnected() {
            let id = id.to_string();
            return self.disconnect_now(&id, window, cx);
        }
        let name = self.tab_name(session);
        let name = if name.is_empty() { SharedString::from(tr!("这个会话")) } else { name };
        let on_files = self.main_tab == MainTab::Files && self.tabs.is_active(id);
        let transferring = self.file_manager.read(cx).active_transfers() > 0;
        let consequence = if transferring {
            tr!("正在进行的文件传输会中断。")
        } else if on_files {
            tr!("文件管理会一并关闭。")
        } else {
            ""
        };
        let message = [tr!("确定要断开「{}」吗？", name), consequence.to_string()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let answer = prompts::confirm(window, cx, Options::new(tr!("断开连接")).message(message).confirm(tr!("断开")));
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| this.disconnect_now(&id, window, cx));
        })
        .detach();
    }

    /// 关一个编辑器里还有没保存的文件的标签（这个连接的最后一个标签）：见 `ask_to_save`。
    fn close_with_unsaved(&mut self, id: String, unsaved: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.get(&id) else { return };
        let tab = self.tab_name(session);
        let ask = tr!("关闭「{}」之前要保存吗？不保存的话，这些修改会丢掉。", tab);
        let lost = tr!("连接已断开，现在存不了。关闭「{}」会丢掉这些修改。", tab);
        let close = self.ask_to_save(unsaved, ask, lost, tr!("关闭").into(), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if close.await {
                let _ = this.update_in(cx, |this, window, cx| this.disconnect_now(&id, window, cx));
            }
        })
        .detach();
    }

    /// 侧栏右键「断开连接」：这个连接开着的标签都关掉。只开着一个时同关这个标签；开着几个时一次确认。
    pub(crate) fn disconnect_connection(&mut self, connection_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.tabs.of(connection_id).map(|s| s.id.clone()).collect();
        match ids.as_slice() {
            [] => {}
            [id] => self.disconnect(id, window, cx),
            _ => {
                let name = self.connection(connection_id).map(|c| c.name.clone()).unwrap_or_default();
                let consequence = tr!("这个连接开着的 {} 个标签都会关闭。", ids.len());
                let confirm = Options::new(tr!("断开连接"))
                    .message(format!("{}\n{}", tr!("确定要断开「{}」吗？", name), consequence))
                    .confirm(tr!("断开"));
                self.close_tabs(ids, confirm, consequence, None, window, cx);
            }
        }
    }

    /// 一次关掉几个标签（「关闭其他标签」、侧栏断开开着几个标签的连接），关完切到 `keep`。先确认（`confirm`）；关完哪个连接
    /// 一个标签都不剩、编辑器里还有它改过没保存的文件时，换成问要不要保存（以前不问，改过的直接丢了）：`consequence` 说关掉的是什么，
    /// 文件所在的连接断开了、存不了时按钮同 `confirm` 的。
    pub(super) fn close_tabs(&mut self, ids: Vec<String>, confirm: Options, consequence: String, keep: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let unsaved: Vec<u64> = self
            .tabs
            .connections_closed_by(&ids)
            .iter()
            .flat_map(|connection| self.editor.read(cx).unsaved(Some(connection)))
            .collect();
        let answer = if unsaved.is_empty() {
            let answer = prompts::confirm(window, cx, confirm);
            cx.spawn(async move |_, _| answer.await.unwrap_or(false))
        } else {
            let ask = format!("{}\n{}", tr!("关闭之前要保存吗？不保存的话，这些修改会丢掉。"), consequence);
            let lost = format!("{}\n{}", tr!("有的连接已断开，现在存不了。关闭会丢掉这些修改。"), consequence);
            self.ask_to_save(unsaved, ask, lost, confirm.confirm_label, window, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            if !answer.await {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                for id in &ids {
                    this.disconnect_now(id, window, cx);
                }
                if let Some(keep) = keep {
                    this.switch_to(&keep, window, cx);
                }
            });
        })
        .detach();
    }

    fn disconnect_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Closed { tab: session, was_active, next }) = self.tabs.close(id) else { return };
        // 正在重命名的标签被关掉：输入框跟着收掉（不改名）。焦点在它里面的话，最后交给内容区，
        // 免得停在没了的输入框上（切到文件管理页的标签时 activate 不挪焦点）
        let rename_focused = self.renaming.take_if(|r| r.id == id).is_some_and(|r| r.is_focused(window, cx));
        // 正在重连时关掉：连接请求一起取消，免得连上一个没人管的会话
        if !session.local {
            let attempt = session.view.read(cx).attempt_id.clone();
            backend::get().runtime.spawn(async move { ssh::cancel_connect(&backend::get().state, &attempt).await });
        }
        match session.view.read(cx).session_id().map(str::to_string) {
            Some(session_id) => {
                // 用户主动断开：探活结果回来时不能把它当成「连接失效」去自动重连
                self.revalidating.remove(&session_id);
                // 终端通道一关整条连接就断了：等磁盘扫描停下（服务器上的 du 杀掉）再一起断开
                drop(disconnect_after(self.forget_session(&session_id, cx), session_id));
            }
            None => session.view.read(cx).close(),
        }
        // 关掉的是当前标签、还剩别的标签：切到相邻的那个（`next`），不要停在「点击左侧连接」的空页面上（标签明明还在）
        self.session_gone(&session.connection_id, was_active && next.is_none(), window, cx);
        if let Some(next) = next {
            self.switch_to(&next, window, cx);
        }
        if rename_focused {
            self.refocus(window, cx);
        }
        cx.notify();
    }

    // ---------- 会话没了 ----------

    /// 标签关了（它的会话已经忘掉了，见 `disconnect_now`）。是这个连接的最后一个标签：编辑器里它的文件关掉（没保存的已经问过了），
    /// 从它打开的远程文件不再传回；同一台服务器还开着别的标签：这些都留着，接到那边连着的会话上（`rehome_files`）。
    /// 是当前标签（又没有相邻的可切）就回到终端占位、文件管理显示空状态。
    fn session_gone(&mut self, connection_id: &str, was_active: bool, window: &mut Window, cx: &mut Context<Self>) {
        let last = !self.tabs.has(connection_id);
        self.editor.update(cx, |editor, cx| {
            if last {
                editor.forget_connection(connection_id, cx);
            }
            if was_active {
                editor.set_connection(None, cx);
            }
        });
        self.file_manager.update(cx, |files, cx| {
            if last {
                files.forget_connection(connection_id);
            }
            if was_active {
                files.set_session(None, window, cx);
                files.show_disconnected(None, window, cx);
            }
        });
        if !last {
            self.rehome_files(connection_id, window, cx);
        }
        if was_active {
            self.tabs.clear_active();
            if self.main_tab != MainTab::Terminal {
                self.main_tab = MainTab::Terminal;
                self.file_manager.update(cx, |files, cx| files.set_active(false, window, cx));
                self.system_panel.update(cx, |panel, cx| panel.set_active(false, cx));
            }
            self.system_panel.update(cx, |panel, cx| panel.set_machine(None, None, cx));
            self.overlays.close_tab_popups();
            if !self.dialog_holds_focus(cx) {
                window.focus(&self.focus, cx);
            }
        }
    }

    /// 一个 SSH 会话没了：文件管理忘掉它（身份记录、排着的传输、等着它的上传；从它打开的远程文件留着，重连上了接着传回），
    /// 系统页停下它的磁盘扫描、丢掉扫描结果（按会话 id 记的，以后用不上了）。返回的等待在扫描真停下（服务器上的 du
    /// 杀掉了）时完：会话还连着时，要等它完了再断开（`disconnect_after`）。
    fn forget_session(&mut self, session_id: &str, cx: &mut Context<Self>) -> impl Future<Output = ()> + Send + use<> {
        self.file_manager.update(cx, |files, _| files.forget_session(session_id));
        self.editor.update(cx, |editor, cx| editor.forget_session(session_id, cx));
        self.system_panel.update(cx, |panel, cx| panel.forget_machine(&Machine::Remote(session_id.to_string()), cx))
    }

    /// 标签里的 SSH 会话没了、标签还在（远端关闭、掉线、原地重连换成了新会话）：忘掉它（`forget_session`，
    /// 会话已经断了，不用等扫描）。是当前标签就显示已断开。同一台服务器别的标签还连着的话，从这个会话打开的文件接过去。
    fn session_ended(&mut self, id: &str, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        drop(self.forget_session(session_id, cx));
        if self.tabs.is_active(id) {
            self.show_disconnected(id, window, cx);
        }
        if let Some(connection_id) = self.tabs.get(id).map(|s| s.connection_id.clone()) {
            self.rehome_files(&connection_id, window, cx);
        }
        cx.notify();
    }

    /// 当前标签没有连着的会话了（断开、正在重连、重连失败）：文件管理显示已断开（带「重新连接」），系统页清掉机器，
    /// 延迟和填充密码菜单收掉。
    pub(super) fn show_disconnected(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.latency = None;
        self.overlays.close_fill_menu();
        self.file_manager.update(cx, |files, cx| {
            files.set_session(None, window, cx);
            files.show_disconnected(Some(id.to_string()), window, cx);
        });
        self.system_panel.update(cx, |panel, cx| panel.set_machine(None, None, cx));
    }

    /// 会话没了的文件（编辑器里开着的、交给本机程序打开的远程文件）接到这个连接的一个连着的标签上：最近看过的优先。
    /// 保存照常能存，断开时按过的保存这就存。一个连着的都没有就等哪个重连上（`TerminalEvent::Connected`）。
    /// 发出这次的标签此刻已经没有会话了（`SessionEnded` 发出时终端已是「已断开」或「正在重连」），不会选回它自己。
    fn rehome_files(&mut self, connection_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.tabs.recent(connection_id).iter().find_map(|s| self.file_session(&s.id, cx)) else { return };
        self.file_manager.update(cx, |files, _| files.session_connected(&session));
        self.editor.update(cx, |editor, cx| editor.session_connected(&session, window, cx));
    }
}

/// 断开一个还连着的会话，等 `scans`（它的磁盘扫描停下，见 `Workspace::forget_session`）完了再断：停下时要以同一身份
/// 经这个会话把服务器上的 du 杀掉，会话先断了就杀不掉，du 一直跑到下次写输出（深目录可能几分钟）。终端通道一关
/// 整条连接就断了，所以终端也交给这里关（`ssh::disconnect` 关它）。返回的等待在断开以后完。
fn disconnect_after(scans: impl Future<Output = ()> + Send + 'static, session_id: String) -> impl Future<Output = Option<()>> {
    backend::spawn(async move {
        let _ = tokio::time::timeout(SCAN_STOP_WAIT, scans).await;
        ssh::disconnect(&backend::get().state, &session_id).await;
    })
}

/// 新连接的 id：毫秒时间戳（同旧版）。
pub(super) fn new_connection_id() -> String {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis().to_string()).unwrap_or_default()
}

impl ConnectionForm {
    pub fn to_details(&self, id: Option<String>) -> ConnectionDetails {
        let key = self.auth == AuthKind::Key;
        ConnectionDetails {
            id,
            host: self.host.trim().to_string(),
            port: self.port,
            username: self.username.trim().to_string(),
            password: (self.auth == AuthKind::Password).then(|| self.password.clone()),
            private_key: key.then(|| self.private_key.clone()),
            passphrase: (key && !self.passphrase.is_empty()).then(|| self.passphrase.clone()),
            auth: self.auth,
            cols: 0,
            rows: 0,
        }
    }

    pub fn to_save_input(&self, id: Option<String>, save_password: bool) -> SaveConnectionInput {
        let key = self.auth == AuthKind::Key;
        SaveConnectionInput {
            id,
            name: self.name.trim().to_string(),
            host: self.host.trim().to_string(),
            port: self.port,
            username: self.username.trim().to_string(),
            password: (self.auth == AuthKind::Password && save_password).then(|| self.password.clone()),
            private_key: key.then(|| self.private_key.clone()),
            passphrase: (key && save_password && !self.passphrase.is_empty()).then(|| self.passphrase.clone()),
            group: self.group.trim().to_string(),
            auth: self.auth,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(auth: AuthKind) -> ConnectionForm {
        ConnectionForm {
            name: " web ".into(),
            group: "".into(),
            host: " example.com ".into(),
            port: 22,
            username: "root".into(),
            auth,
            password: "pw".into(),
            private_key: "/k/id_ed25519".into(),
            passphrase: "".into(),
            save_password: true,
        }
    }

    #[test]
    fn each_auth_method_carries_only_its_own_credentials() {
        let auto = form(AuthKind::Auto);
        let details = auto.to_details(None);
        assert_eq!((details.password, details.private_key, details.auth), (None, None, AuthKind::Auto));
        let saved = auto.to_save_input(None, true);
        assert_eq!((saved.password, saved.private_key, saved.auth), (None, None, AuthKind::Auto), "免密不存密码 / 私钥");

        let key = form(AuthKind::Key);
        let details = key.to_details(None);
        assert_eq!((details.password, details.private_key.as_deref(), details.passphrase), (None, Some("/k/id_ed25519"), None));
        assert_eq!(key.to_save_input(None, true).auth, AuthKind::Key);

        let password = form(AuthKind::Password);
        assert_eq!(password.to_details(None).password.as_deref(), Some("pw"));
        assert_eq!(password.to_save_input(None, false).password, None, "不勾保存密码就不存");
        assert_eq!(password.to_save_input(Some("1".into()), true).host, "example.com");
    }
}
