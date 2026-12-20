//! 传输：一次传一个的队列（多选的一批文件算一个，并着下）、进度、同名先问、没有写权限时用 sudo 上传、拖到终端上传。

use sshl_core::sftp::FailedDownload;

use super::*;

impl FileManager {
    /// 正在传的和排队的一共几个（断开前提醒用）。
    pub fn active_transfers(&self) -> usize {
        self.queue.len() + usize::from(self.current.is_some())
    }

    /// 传完 / 停下 / 跳过的那句提示 3 秒后收起。
    pub(super) fn hide_status_later(&mut self, cx: &mut Context<Self>) {
        self.hide_status = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |this, cx| {
                this.status.hide();
                cx.notify();
            });
        }));
    }

    /// 有传输正在进行（显示「停止」）。
    pub fn is_transferring(&self) -> bool {
        self.current.is_some()
    }

    /// 停止：排队的不传了，正在传的在下一块时停下（服务器 / 本地原有的同名文件不受影响）。
    pub fn stop_transfers(&mut self, cx: &mut Context<Self>) {
        self.queue.clear();
        if let Some((_, stop)) = &self.current {
            stop.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    /// 会话没了：它排着的不传了，正在传的停下。
    pub(super) fn forget_transfers(&mut self, session_id: &str) {
        self.queue.retain(|job| job.session.session_id != session_id);
        if let Some((_, stop)) = self.current.as_ref().filter(|(session, _)| session == session_id) {
            stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn core_event(&mut self, event: &CoreEvent, cx: &mut Context<Self>) {
        let (upload, progress) = match event {
            CoreEvent::UploadProgress(p) if self.quiet.contains(&(p.session_id.clone(), p.remote_path.clone())) => return,
            CoreEvent::UploadProgress(p) => (true, TransferProgress::from(p)),
            CoreEvent::DownloadProgress(p) => (false, TransferProgress::from(p)),
            CoreEvent::ConnectionsUpdated => return,
        };
        let speed = self.speed.record(std::time::Instant::now(), progress.transferred);
        self.status = describe_progress(upload, &progress, speed, self.queue.len());
        cx.notify();
    }

    pub(super) fn upload_items(&mut self, items: Vec<FileEntry>, directory: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        // 远程栏还不知道在哪个目录（刚换了身份、正在重新找终端目录）：不传，空目录拼出来是 `/名字`
        let directory = directory.unwrap_or_else(|| self.remote.path.clone());
        if directory.is_empty() {
            return;
        }
        let jobs = items
            .into_iter()
            .map(|item| {
                let op = if item.is_directory { Op::UploadDir } else { Op::UploadFile };
                Job::new(session.clone(), op, item.path.clone(), join_path(&directory, &basename(&item.path)))
            })
            .collect();
        self.enqueue(jobs, window, cx);
    }

    pub(super) fn download_items(&mut self, items: Vec<FileEntry>, directory: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let directory = directory.unwrap_or_else(|| self.local.path.clone());
        if directory.is_empty() {
            return;
        }
        let jobs = items
            .into_iter()
            .map(|item| {
                let op = if item.is_directory { Op::DownloadDir } else { Op::DownloadFile };
                Job::new(session.clone(), op, item.path.clone(), join_path(&directory, &basename(&item.path)))
            })
            .collect();
        self.enqueue(jobs, window, cx);
    }

    /// 本机文件传到 `session` 的 `directory`：会话由调用方给，不取此刻的（目录是在那个会话上定的）。
    pub(super) fn upload_paths(&mut self, session: FileSession, paths: Vec<String>, directory: String, window: &mut Window, cx: &mut Context<Self>) {
        let kinds = backend::spawn(local_fs::file_local_kinds(paths.clone()));
        cx.spawn_in(window, async move |this, cx| {
            let kinds = kinds.await.unwrap_or_else(|| vec![false; paths.len()]);
            let jobs = paths
                .into_iter()
                .enumerate()
                .map(|(index, local)| {
                    let op = if kinds.get(index).copied().unwrap_or(false) { Op::UploadDir } else { Op::UploadFile };
                    let destination = join_path(&directory, &basename(&local));
                    Job::new(session.clone(), op, local, destination)
                })
                .collect();
            let _ = this.update_in(cx, |this, window, cx| this.enqueue(jobs, window, cx));
        })
        .detach();
    }

    /// 加进传输队列；队列没在跑就跑起来，一个传完接下一个。
    pub(super) fn enqueue(&mut self, jobs: Vec<Job>, window: &mut Window, cx: &mut Context<Self>) {
        if jobs.is_empty() {
            return;
        }
        for mut job in jobs {
            self.next_job += 1;
            job.seq = self.next_job;
            self.queue.push_back(job);
        }
        cx.notify();
        if self.worker {
            return;
        }
        self.worker = true;
        self.finished = Finished::default();
        self.on_conflict = None;
        cx.spawn_in(window, async move |this, cx| {
            // 取下一个（下一批）和「队列空了就停」在同一次 update 里：中间不会有新加的任务被漏掉
            while let Some(jobs) = this
                .update(cx, |this, _| {
                    let jobs = this.next_jobs();
                    this.worker = !jobs.is_empty();
                    jobs
                })
                .ok()
                .filter(|jobs| !jobs.is_empty())
            {
                match <[Job; 1]>::try_from(jobs) {
                    Ok([job]) => {
                        run_transfer(&this, cx, job).await;
                    }
                    Err(jobs) => run_downloads(&this, cx, jobs).await,
                }
            }
        })
        .detach();
    }

    /// 从队头取下一次要传的，一般是一个。打头的是「下载一个文件」时，把紧跟着的、同一个会话落到同一个本地目录的
    /// 「下载一个文件」一起取出来当一批并着下（`run_downloads`）：多选了一百个小文件，一个一个下光等往返就要二十多秒。
    /// 目标重名的不放进同一批（不分大小写：`README` 和 `readme` 在 Mac 上是同一个文件），留给下一批——
    /// 等前一个落了盘，照「已有同名的」先问。
    pub(super) fn next_jobs(&mut self) -> Vec<Job> {
        let Some(first) = self.queue.pop_front() else { return Vec::new() };
        let mut jobs = vec![first];
        if !matches!(jobs[0].op, Op::DownloadFile) {
            return jobs;
        }
        let folder = parent_path(&jobs[0].destination, PaneKind::Local);
        let mut taken = HashSet::from([jobs[0].destination.to_lowercase()]);
        while let Some(next) = self.queue.front() {
            let same_batch = matches!(next.op, Op::DownloadFile)
                && next.session.session_id == jobs[0].session.session_id
                && parent_path(&next.destination, PaneKind::Local) == folder;
            if !same_batch || !taken.insert(next.destination.to_lowercase()) {
                break;
            }
            jobs.extend(self.queue.pop_front());
        }
        jobs
    }

    /// 状态栏里接在「正在传……」后面的「还有几个」；后面没有排着的就不说。
    fn queued_note(&self) -> String {
        if self.queue.is_empty() { String::new() } else { tr!(" · 还有 {} 个", self.queue.len()) }
    }

    /// 开始传一个（或一批）：记下是哪个会话的、怎么叫停，状态栏显示 `status`。
    fn transfer_started(&mut self, session_id: &str, stop: Arc<AtomicBool>, status: String, cx: &mut Context<Self>) {
        self.current = Some((session_id.to_string(), stop));
        self.speed.reset();
        self.hide_status = None;
        self.status = TransferStatus::show(0, status);
        cx.notify();
    }

    /// 这一个（这一批）不传了——同名的都选了跳过：状态栏说一声。
    fn transfer_skipped(&mut self, status: String, cx: &mut Context<Self>) {
        self.current = None;
        self.status = TransferStatus::show(0, status);
        self.hide_status_later(cx);
        cx.notify();
    }

    /// 一次传输结束（一个，或并着下的一批）：状态栏那句话、刷新目标那一栏、整个没成时弹框，3 秒后收起。
    /// `landed` 是传到了的各个目标；`Outcome::Ok` 而一个都没传到 = 一批里个个都没下成（原因由调用方另说）。
    pub(super) fn transfer_ended(&mut self, op: Op, session_id: &str, outcome: &Outcome, landed: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let verb = op.verb();
        self.current = None;
        match outcome {
            Outcome::Ok => match landed.last() {
                Some(destination) => {
                    let count = landed.iter().fold(0, |_, landed| self.finished.add(op, session_id, landed));
                    self.status = TransferStatus::show(100, finished_message(op, destination, count));
                    self.transfer_finished(op, window, cx);
                }
                None => self.status = TransferStatus::show(0, tr!("{}失败", verb)),
            },
            // 用户在 sudo 确认或密码框里取消：不算失败，不弹报错
            Outcome::Cancelled => self.status = TransferStatus::show(0, tr!("已取消{}", verb)),
            // 停在中途：已经传完的文件留着，刷新一下目标那边
            Outcome::Stopped => {
                self.status = TransferStatus::show(0, tr!("已停止{}", verb));
                self.transfer_finished(op, window, cx);
            }
            Outcome::Failed(error) => {
                self.status = TransferStatus::show(0, tr!("{}失败", verb));
                // 会话没了：同一会话后面排队的也传不了，别一个个弹框
                if error.contains("session not found") {
                    self.queue.retain(|job| job.session.session_id != session_id);
                }
                prompts::alert_later(window, cx, Options::new(tr!("{}失败", verb)).message(error.clone()));
            }
        }
        self.hide_status_later(cx);
        cx.notify();
    }

    pub(super) fn select_folder_to_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let directory = self.remote.path.clone();
        if directory.is_empty() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |this, window, cx| this.upload_paths(session, vec![path], directory, window, cx));
            }
        })
        .detach();
    }

    /// 队尾那一个的编号（队列空了就是正在传的 `seq`）：同名框弹出来时记下，框里「还有 N 个」说的就是到它为止的这些。
    pub(super) fn queue_tail(&self, seq: u64) -> u64 {
        self.queue.back().map_or(seq, |job| job.seq)
    }

    /// 同名时勾了「后面再遇到同名的也这样处理」：只管框弹出来时已经排着的（编号到那时的队尾 `last` 为止）。之后才加进来的
    /// （框开着的时候、或者回答以后；另一台服务器、一次下载）照样问：用户没看到它们，不能悄悄覆盖。
    pub(super) fn remember_conflict(&mut self, overwrite: bool, last: u64) {
        self.on_conflict = Some((overwrite, last));
    }

    /// 编号 `seq` 的这一个同名时是不是已经有了回答（Some(true) 覆盖，Some(false) 跳过）。
    pub(super) fn remembered_conflict(&self, seq: u64) -> Option<bool> {
        self.on_conflict.filter(|(_, last)| seq <= *last).map(|(overwrite, _)| overwrite)
    }

    pub(super) fn transfer_finished(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        let kind = if op.is_upload() { PaneKind::Remote } else { PaneKind::Local };
        if kind == PaneKind::Remote && self.session.is_none() {
            return;
        }
        self.invalidate(kind);
        let path = self.pane(kind).path.clone();
        let path = if kind == PaneKind::Remote && path.is_empty() { "/".to_string() } else { path };
        self.load(kind, Some(path), true, window, cx);
    }

    /// 文件拖到终端上：传到终端此刻所在的目录（读不到就传到文件管理的远程目录，再不行传到主目录）。
    /// 先对一下终端此刻是谁：root 登录后 su 成别人，传上去的文件要归那个人，不能还是 root 的。
    /// 记着拖在哪个会话上：等身份同步时切了标签，也只传到这个会话（见 `settle_waiting`）。
    pub fn upload_to_terminal_cwd(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        self.after_sync.push(WaitingUpload { session, paths });
        self.sync_identity(true, window, cx);
    }

    pub(super) fn upload_to_terminal_cwd_now(&mut self, session: FileSession, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        // 这个会话的文件管理停着的目录（不一定是正在看的会话）
        let fallback = self.records.get(&session.session_id).map(|record| record.remote_path.clone()).unwrap_or_default();
        let sid = session.session_id.clone();
        let directory = backend::spawn(async move {
            let state = &backend::get().state;
            match sftp::file_terminal_cwd(state, sid.clone()).await.ok().flatten() {
                Some(cwd) => Some(cwd),
                None if !fallback.is_empty() => Some(fallback),
                None => sftp::file_remote_home(state, sid).await.ok().filter(|home| home.starts_with('/')),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let directory = directory.await.flatten();
            // 等目录期间切了标签也照样传：会话是拖进去的那个，不是此刻在看的；只有会话被移除了（断开、关了标签）才不传
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.records.contains_key(&session.session_id) {
                    return;
                }
                match directory {
                    Some(directory) => this.upload_paths(session, paths, directory, window, cx),
                    None => prompts::alert_later(window, cx, Options::new(tr!("上传失败")).message(tr!("读不到终端当前目录，也拿不到远程主目录。"))),
                }
            });
        })
        .detach();
    }

    /// 正在进行或刚结束的传输（终端界面上也要看得到进度）。
    pub fn transfer_status(&self) -> Option<&TransferStatus> {
        self.status.active.then_some(&self.status)
    }

    pub(super) fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let progress = self.status.progress.min(100) as f32 / 100.;
        div()
            .h(px(44.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .px(px(14.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme::color(ui::BORDER))
            .bg(theme::color(ui::CARD))
            .text_size(px(12.))
            .child(
                div()
                    .size(px(26.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(theme::color(ui::ACCENT))
                    .text_color(theme::color(ui::PRIMARY))
                    .child(kit::icon_sized(Icon::ArrowDownUp, 14.)),
            )
            .child(div().flex_1().min_w_0().child(self.status.info.clone()))
            .child(
                div()
                    .w(px(192.))
                    .h(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .overflow_hidden()
                    .bg(theme::alpha(ui::PRIMARY, 0.2))
                    .child(div().h_full().w(gpui::relative(progress)).bg(theme::color(ui::PRIMARY))),
            )
            .when(self.current.is_some(), |d| {
                d.child(
                    kit::mini_button("transfer-stop", Icon::X, tr!("停止传输"), ui::MUTED_FOREGROUND)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_transfers(cx))),
                )
            })
            .into_any_element()
    }
}

/// 拖到终端上、等着身份同步的上传：只传到拖进去的那个会话。
pub(super) struct WaitingUpload {
    pub(super) session: FileSession,
    pub(super) paths: Vec<String>,
}

/// 传输队列里的一项。
pub(super) struct Job {
    pub(super) session: FileSession,
    op: Op,
    source: String,
    destination: String,
    /// 加进队列时的编号（越晚越大，`enqueue` 给）：同名的回答管到哪一个为止（见 `remember_conflict`）。
    pub(super) seq: u64,
}

impl Job {
    pub(super) fn new(session: FileSession, op: Op, source: String, destination: String) -> Self {
        Self { session, op, source, destination, seq: 0 }
    }
}

/// 叫停了（点了停止、会话关掉了）以后传输报的错不算失败、不弹框：通道被关掉时报的是断开的错，不一定是「已停止」。
pub(super) fn after_stop(outcome: Outcome, stopped: bool) -> Outcome {
    match outcome {
        Outcome::Failed(_) if stopped => Outcome::Stopped,
        other => other,
    }
}

/// 一次传输（旧 useTransfer.run）：进度条、完成后刷新目标一侧、失败弹框、3 秒后收起。
#[derive(Clone, Copy)]
pub(super) enum Op {
    UploadFile,
    UploadDir,
    DownloadFile,
    DownloadDir,
}

impl Op {
    pub(super) fn verb(self) -> &'static str {
        match self {
            Op::UploadFile => tr!("上传"),
            Op::UploadDir => tr!("上传文件夹"),
            Op::DownloadFile => tr!("下载"),
            Op::DownloadDir => tr!("下载文件夹"),
        }
    }

    /// 「正在……」后面接的那个词：中文和 `verb` 一样，英文是进行时。
    pub(super) fn doing(self) -> &'static str {
        match self {
            Op::UploadFile => trc!("进行中", "上传"),
            Op::UploadDir => trc!("进行中", "上传文件夹"),
            Op::DownloadFile => trc!("进行中", "下载"),
            Op::DownloadDir => trc!("进行中", "下载文件夹"),
        }
    }

    pub(super) fn is_upload(self) -> bool {
        matches!(self, Op::UploadFile | Op::UploadDir)
    }

    pub(super) fn is_dir(self) -> bool {
        matches!(self, Op::UploadDir | Op::DownloadDir)
    }

    /// 目标落在哪一边。
    pub(super) fn target_side(self) -> PaneKind {
        if self.is_upload() { PaneKind::Remote } else { PaneKind::Local }
    }
}

/// 目标已有同名的时问的话：（标题，说明，复选框）。`merge` = 文件夹传到已有的同名文件夹；还有排队的才给复选框。
pub(super) fn conflict_text(name: &str, merge: bool, queued: usize) -> (String, &'static str, Option<&'static str>) {
    let message = if merge { tr!("覆盖会合并进原来的文件夹，同名的文件被替换。") } else { tr!("覆盖会替换原来的文件。") };
    (tr!("{} 已存在", name), message, (queued > 0).then_some(tr!("后面再遇到同名的也这样处理")))
}

/// 目标在不在：None = 不在（或看不到，照常传），Some(是不是目录)。上传看服务器（以文件管理当前身份），下载看本地。
pub(super) async fn destination_exists(session: &FileSession, op: Op, destination: &str) -> Option<bool> {
    let path = destination.to_string();
    if op.is_upload() {
        let sid = session.session_id.clone();
        backend::spawn(async move { sftp::file_remote_exists(&backend::get().state, sid, path).await }).await.and_then(Result::ok).flatten()
    } else {
        backend::spawn(async move { local_fs::local_exists(&path) }).await.flatten()
    }
}

/// 这一轮传完了几个（传完的提示说「3 个已上传到 …」）。只数连着的同一批：同是上传或下载、落在同一个目录
/// （上传还要是同一台服务器），换了就从 1 重新数：提示说的是「几个已上传 / 下载到这个目录」，别把别的算进来。
#[derive(Default)]
pub(super) struct Finished {
    /// （是不是上传，上传到的会话，落在的目录）。
    batch: Option<(bool, String, String)>,
    count: usize,
}

impl Finished {
    /// 又传完一个，返回提示里该说的个数。
    pub(super) fn add(&mut self, op: Op, session_id: &str, destination: &str) -> usize {
        let upload = op.is_upload();
        // 下载都落在本机：从哪台服务器下的都算同一批
        let session = if upload { session_id.to_string() } else { String::new() };
        let batch = (upload, session, parent_path(destination, op.target_side()));
        if self.batch.as_ref() != Some(&batch) {
            self.batch = Some(batch);
            self.count = 0;
        }
        self.count += 1;
        self.count
    }
}

/// 传完的提示写明落在哪个目录：从终端拖文件上传时，看这一句就知道传到哪了。
/// 一次排了好几个时说一共几个（`count` = 同一批传完的个数，含这一个，见 `Finished`）。
pub(super) fn finished_message(op: Op, destination: &str, count: usize) -> String {
    let place = parent_path(destination, op.target_side());
    match (op.is_upload(), count > 1) {
        (true, true) => tr!("{} 个已上传到 {}", count, place),
        (true, false) => tr!("{} 已上传到 {}", basename(destination), place),
        (false, true) => tr!("{} 个已下载到 {}", count, place),
        (false, false) => tr!("{} 已下载到 {}", basename(destination), place),
    }
}

/// 目标已有同名的（`existing_dir`：它是不是目录）：覆盖还是跳过。勾过「后面也这样」、管得到这一个的照办，不然问。
/// 并着下的一批里它后面还有 `behind` 个、这一批最后一个的编号是 `batch_last`（单个传的是 0 和它自己的编号）：
/// 连同队列里排着的，后面还有才给「后面也这样」的复选框，勾了管到这时排在最后的那个为止。窗口没了为 None。
async fn overwrite_existing(
    this: &WeakEntity<FileManager>,
    cx: &mut AsyncWindowContext,
    job: &Job,
    existing_dir: bool,
    behind: usize,
    batch_last: u64,
) -> Option<bool> {
    let (remembered, queued, last) = this
        .read_with(cx, |this, _| (this.remembered_conflict(job.seq), this.queue.len() + behind, this.queue_tail(batch_last)))
        .unwrap_or((None, 0, job.seq));
    if let Some(choice) = remembered {
        return Some(choice);
    }
    let (title, message, checkbox) = conflict_text(&basename(&job.source), job.op.is_dir() && existing_dir, queued);
    let mut options =
        Options::new(title).detail(parent_path(&job.destination, job.op.target_side())).message(message).confirm(tr!("覆盖")).cancel(tr!("跳过"));
    options.destructive = true;
    if let Some(label) = checkbox {
        options = options.checkbox(label);
    }
    let answer = cx.update(|window, cx| prompts::confirm_with_check(window, cx, options)).ok()?;
    let (overwrite, remember) = answer.await.unwrap_or((false, false));
    if remember {
        let _ = this.update(cx, |this, _| this.remember_conflict(overwrite, last));
    }
    Some(overwrite)
}

pub(super) async fn run_transfer(this: &WeakEntity<FileManager>, cx: &mut AsyncWindowContext, job: Job) -> Outcome {
    let (op, name) = (job.op, basename(&job.source));
    let stop = Arc::new(AtomicBool::new(false));
    let started = this.update(cx, |this, cx| {
        let status = tr!("正在{} {}{}", op.doing(), name, this.queued_note());
        this.transfer_started(&job.session.session_id, stop.clone(), status, cx);
    });
    if started.is_err() {
        return Outcome::Cancelled;
    }
    // 目标已有同名的：问覆盖还是跳过（勾过「后面也这样」就照办，不再问）
    if let Some(existing_dir) = destination_exists(&job.session, op, &job.destination).await {
        let Some(overwrite) = overwrite_existing(this, cx, &job, existing_dir, 0, job.seq).await else { return Outcome::Cancelled };
        if !overwrite {
            let _ = this.update(cx, |this, cx| this.transfer_skipped(tr!("已跳过 {}", name), cx));
            return Outcome::Cancelled;
        }
    }
    let Job { session, source, destination, .. } = job;
    let landed = [destination.clone()];
    let stopped = stop.clone();
    let outcome = match op {
        Op::UploadFile => upload_with_sudo(this, cx, &session, source, destination, Upload::File, stop).await,
        Op::UploadDir => upload_with_sudo(this, cx, &session, source, destination, Upload::Directory, stop).await,
        Op::DownloadFile => {
            let sid = session.session_id.clone();
            let b = backend::get();
            Outcome::from_transfer(
                backend::spawn(sftp::cancellable(stop, async move { sftp::file_download(&b.events, &b.state, sid, source, destination).await })).await,
            )
        }
        Op::DownloadDir => {
            let sid = session.session_id.clone();
            let b = backend::get();
            Outcome::from_transfer(
                backend::spawn(sftp::cancellable(stop, async move { sftp::file_download_directory(&b.events, &b.state, sid, source, destination).await }))
                    .await,
            )
        }
    };
    let outcome = after_stop(outcome, stopped.load(Ordering::Relaxed));
    let _ = this.update_in(cx, |this, window, cx| this.transfer_ended(op, &session.session_id, &outcome, &landed, window, cx));
    outcome
}

/// 多选的一批文件并着下（`jobs`：同一个会话、落在同一个本地目录、目标不重名，见 `FileManager::next_jobs`）。
/// 规矩同一个一个下：目标已有同名的先问（都问完才开始下），可以停，会话没了就停。不同的是传完只刷新一次目标那一栏；
/// 哪个文件下不了别的照下，末了一个框说是哪些、为什么（一个一个下的时候是一个文件弹一个框）。
pub(super) async fn run_downloads(this: &WeakEntity<FileManager>, cx: &mut AsyncWindowContext, jobs: Vec<Job>) {
    let op = Op::DownloadFile;
    let Some(session) = jobs.first().map(|job| job.session.clone()) else { return };
    let (sid, asked) = (session.session_id.clone(), jobs.len());
    let stop = Arc::new(AtomicBool::new(false));
    let started = this.update(cx, |this, cx| {
        let status = tr!("正在下载 {} 个文件{}", asked, this.queued_note());
        this.transfer_started(&sid, stop.clone(), status, cx);
    });
    if started.is_err() {
        return;
    }
    let targets: Vec<String> = jobs.iter().map(|job| job.destination.clone()).collect();
    let existing = backend::spawn(async move { targets.iter().map(|path| local_fs::local_exists(path)).collect::<Vec<_>>() }).await.unwrap_or_default();
    let Some(jobs) = settle_conflicts(this, cx, jobs, existing, &stop).await else { return };
    let (outcome, failed) = if stop.load(Ordering::Relaxed) {
        (Outcome::Stopped, Vec::new())
    } else if jobs.is_empty() {
        let _ = this.update(cx, |this, cx| this.transfer_skipped(tr!("已跳过 {} 个文件", asked), cx));
        return;
    } else {
        let files = jobs.iter().map(|job| (job.source.clone(), job.destination.clone())).collect();
        let (b, sid) = (backend::get(), sid.clone());
        match backend::spawn(sftp::cancellable(stop.clone(), async move { sftp::file_download_files(&b.events, &b.state, sid, files).await })).await {
            Some(Ok(failed)) => (Outcome::Ok, failed),
            other => (after_stop(Outcome::from_transfer(other), stop.load(Ordering::Relaxed)), Vec::new()),
        }
    };
    let missing: HashSet<&str> = failed.iter().map(|file| file.remote_path.as_str()).collect();
    let landed: Vec<String> = jobs.iter().filter(|job| !missing.contains(job.source.as_str())).map(|job| job.destination.clone()).collect();
    let _ = this.update_in(cx, |this, window, cx| {
        this.transfer_ended(op, &sid, &outcome, &landed, window, cx);
        if let Some((title, message)) = failed_downloads_text(&failed) {
            prompts::alert_later(window, cx, Options::new(title).message(message));
        }
    });
}

/// 一批下载里目标已有同名的（`existing` 同 `destination_exists`，和 `jobs` 一一对应）一个个问完，回来的是要下的那些：
/// 没有同名的、说了覆盖的。窗口没了为 None。问到一半叫停了（`stop`：点了停止、会话关掉了）就不再问。
pub(super) async fn settle_conflicts(
    this: &WeakEntity<FileManager>,
    cx: &mut AsyncWindowContext,
    jobs: Vec<Job>,
    existing: Vec<Option<bool>>,
    stop: &AtomicBool,
) -> Option<Vec<Job>> {
    let (count, last) = (jobs.len(), jobs.last().map_or(0, |job| job.seq));
    let mut wanted = Vec::with_capacity(count);
    for (index, job) in jobs.into_iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let overwrite = match existing.get(index).copied().flatten() {
            Some(existing_dir) => overwrite_existing(this, cx, &job, existing_dir, count - index - 1, last).await?,
            None => true,
        };
        if overwrite {
            wanted.push(job);
        }
    }
    Some(wanted)
}

/// 没下成的文件在框里最多列这么多个原因，再多的只说个数。
const FAILED_SHOWN: usize = 8;

/// 一批下载里没下成的那些合成一个框：（标题，说明）；都下成了为 None。说明一行一个原因（原因里带着是哪个文件）。
pub(super) fn failed_downloads_text(failed: &[FailedDownload]) -> Option<(String, String)> {
    if failed.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = failed.iter().take(FAILED_SHOWN).map(|file| file.reason.clone()).collect();
    if failed.len() > FAILED_SHOWN {
        lines.push(tr!("另外还有 {} 个文件", failed.len() - FAILED_SHOWN));
    }
    Some((tr!("{} 个文件没有下载下来", failed.len()), lines.join("\n")))
}

/// 传上去的是什么：决定走哪条上传、没权限时 sudo 怎么写、问的时候怎么说。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Upload {
    File,
    Directory,
    /// 编辑器保存：sudo 时原地写进这个文件（`sftp::file_save_sudo`），所有者和权限不变；
    /// sudo 上传是换成新文件，归目录的所有者。
    Save,
}

/// 普通上传；目标目录无写权限时问一次是否用 sudo（见 sudo.rs）。
pub(super) async fn upload_with_sudo(
    this: &WeakEntity<FileManager>,
    cx: &mut AsyncWindowContext,
    session: &FileSession,
    local: String,
    remote: String,
    kind: Upload,
    stop: Arc<AtomicBool>,
) -> Outcome {
    let sudo_stop = stop.clone();
    let sid = session.session_id.clone();
    let elevated = this.read_with(cx, |this, _| this.records.get(&sid).and_then(|r| r.identity.as_ref()).is_some_and(FileIdentity::elevated)).unwrap_or(false);
    let user = Rc::new(RefCell::new(String::new()));
    let parent = {
        let trimmed = remote.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(i) if i > 0 => trimmed[..i].to_string(),
            _ => "/".to_string(),
        }
    };
    let (normal_sid, normal_local, normal_remote) = (sid.clone(), local.clone(), remote.clone());
    let (sudo_sid, sudo_local, sudo_remote) = (sid.clone(), local.clone(), remote.clone());
    let confirm_remote = remote.clone();
    let own_sid = sid.clone();
    let own_user = user.clone();
    let ask_user = user.clone();
    let connection_id = session.connection_id.clone();
    let mut confirm_cx = cx.clone();
    let mut ask_cx = cx.clone();
    let outcome = upload_with_sudo_fallback(
        async move || {
            let b = backend::get();
            Outcome::from_transfer(
                backend::spawn(sftp::cancellable(stop, async move {
                    if kind == Upload::Directory {
                        sftp::file_upload_directory(&b.events, &b.state, normal_sid, normal_local, normal_remote).await
                    } else {
                        sftp::file_upload(&b.events, &b.state, normal_sid, normal_local, normal_remote).await
                    }
                }))
                .await,
            )
        },
        async move |secret| {
            let b = backend::get();
            let (password, credential) = split_secret(secret);
            let (sid, local, remote) = (sudo_sid.clone(), sudo_local.clone(), sudo_remote.clone());
            Outcome::from_transfer(
                backend::spawn(sftp::cancellable(sudo_stop.clone(), async move {
                    match kind {
                        Upload::Save => sftp::file_save_sudo(&b.events, &b.state, sid, local, remote, password, credential).await,
                        _ => sftp::file_upload_sudo(&b.events, &b.state, sid, local, remote, kind == Upload::Directory, password, credential).await,
                    }
                }))
                .await,
            )
        },
        async move || {
            let options = match kind {
                Upload::Save => Options::new(tr!("没有写入权限"))
                    .message(tr!("当前登录用户不能写这个文件。要用 sudo 保存吗？文件的所有者和权限不变。"))
                    .detail(confirm_remote)
                    .confirm(tr!("用 sudo 保存")),
                _ => Options::new(tr!("没有写入权限"))
                    .message(tr!("当前登录用户不能写入这个目录。要用 sudo 上传吗？文件会归目录的所有者。"))
                    .detail(parent)
                    .confirm(tr!("用 sudo 上传")),
            };
            let Ok(answer) = confirm_cx.update(|window, cx| prompts::confirm(window, cx, options)) else { return false };
            answer.await.unwrap_or(false)
        },
        async move || {
            let identity = backend::spawn(async move { sftp::file_sudo_identity(&backend::get().state, own_sid).await }).await;
            let identity = identity.and_then(Result::ok)?;
            *own_user.borrow_mut() = identity.user;
            identity.credential
        },
        async move |retry, exclude| {
            let user = ask_user.borrow().clone();
            let connection_id = connection_id.clone();
            let saved = backend::spawn(async move { config_store::cred_list(connection_id) }).await;
            let choices = saved_password_choices(saved.as_ref(), &user, &exclude, &user);
            let title = if retry { tr!("sudo 密码不正确") } else { tr!("需要 sudo 密码") };
            let message = if user.is_empty() { tr!("sudo 要的是当前登录用户的密码。").to_string() } else { tr!("sudo 要的是当前登录用户 {} 的密码。", user) };
            let confirm = if kind == Upload::Save { tr!("保存") } else { tr!("上传") };
            ask_password(&mut ask_cx, Options::new(title).message(message).confirm(confirm), choices).await
        },
        elevated,
    )
    .await;
    match outcome {
        Outcome::Failed(error) if error.starts_with("SUDO_") => Outcome::Failed(sudo_error_message(Some(&error))),
        other => other,
    }
}

pub(super) fn split_secret(secret: Option<Secret>) -> (Option<String>, Option<String>) {
    match secret {
        Some(Secret::Password(password)) => (Some(password), None),
        Some(Secret::Credential(credential)) => (None, Some(credential)),
        None => (None, None),
    }
}

/// 密码框：确定 → 手输的密码，点选已保存的 → 它的标识（密码不经过界面），取消 → None。
pub(super) async fn ask_password(cx: &mut AsyncWindowContext, options: Options, choices: Vec<(String, String)>) -> Option<Secret> {
    let placeholder = if choices.is_empty() { tr!("输入密码") } else { tr!("或输入密码") };
    let choices = choices.into_iter().map(|(value, label)| Choice { value, label: label.into() }).collect();
    let answer = cx.update(|window, cx| prompts::password(window, cx, options, placeholder, choices)).ok()?;
    match answer.await.ok().flatten()? {
        PasswordAnswer::Password(password) => Some(Secret::Password(password)),
        PasswordAnswer::Choice(choice) => Some(Secret::Credential(choice)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use sshl_core::sftp::FailedDownload;

    use super::super::tests::{file_manager, file_manager_with_prompts};
    use super::super::{FileManager, FileSession};
    use super::{FAILED_SHOWN, Finished, Job, Op, Outcome, after_stop, conflict_text, failed_downloads_text, finished_message, settle_conflicts};
    use crate::prompts;

    fn session(id: &str) -> FileSession {
        FileSession { session_id: id.into(), connection_id: id.into(), name: id.to_string().into() }
    }

    /// `session_id` 上的 /srv/`name` 下载到本机的 /dl/`name`。
    fn download(session_id: &str, name: &str) -> Job {
        Job::new(session(session_id), Op::DownloadFile, format!("/srv/{name}"), format!("/dl/{name}"))
    }

    fn names(jobs: &[Job]) -> Vec<String> {
        jobs.iter().map(|job| job.source.rsplit('/').next().unwrap().to_string()).collect()
    }

    /// 多选的一批文件——队列里连着的「下载一个文件」，同一个会话、落在同一个本地目录——一次取出来并着下；
    /// 上传、文件夹、别的会话的、落到别的目录的照旧各是各的。目标重名的（不分大小写）不在同一批：后一个要等前一个落了盘再问。
    /// 以前一律一个一个下：往返 50 毫秒的服务器上 100 个小文件要二十多秒。
    #[gpui::test]
    fn consecutive_file_downloads_are_taken_as_one_batch(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                // 队列在跑（不真的去传）
                files.worker = true;
                let job = |op, name: &str, to: &str| Job::new(session("a"), op, format!("/srv/{name}"), format!("{to}/{name}"));
                files.enqueue(
                    vec![
                        download("a", "1"),
                        download("a", "2"),
                        download("a", "3"),
                        download("b", "4"),
                        download("a", "5"),
                        job(Op::DownloadFile, "6", "/elsewhere"),
                        download("a", "README"),
                        download("a", "readme"),
                        download("a", "7"),
                        download("a", "Notes"),
                        download("a", "NOTES"),
                        job(Op::DownloadDir, "dir", "/dl"),
                        download("a", "8"),
                        job(Op::UploadFile, "9", "/dl"),
                        job(Op::UploadFile, "10", "/dl"),
                    ],
                    window,
                    cx,
                );
                let mut batches = Vec::new();
                loop {
                    let jobs = files.next_jobs();
                    if jobs.is_empty() {
                        break;
                    }
                    assert!(jobs.windows(2).all(|pair| pair[0].seq < pair[1].seq), "先后不变");
                    batches.push(names(&jobs).join(" "));
                }
                assert_eq!(batches, ["1 2 3", "4", "5", "6", "README", "readme 7 Notes", "NOTES", "dir", "8", "9", "10"]);
                assert!(files.queue.is_empty());
            })
        });
    }

    /// 一批里的 `jobs`（`existing[i]`：第 i 个的目标已经在了）问同名的，回答由调用方用按键给；结果放进返回的格子里。
    fn settle(files: &Entity<FileManager>, cx: &mut VisualTestContext, jobs: Vec<Job>, existing: &[bool], stop: Arc<AtomicBool>) -> Rc<RefCell<Option<Option<Vec<String>>>>> {
        let settled = Rc::new(RefCell::new(None));
        let (out, existing) = (settled.clone(), existing.iter().map(|there| there.then_some(false)).collect());
        cx.update(|window, cx| {
            files.update(cx, |_, cx| {
                cx.spawn_in(window, async move |this, cx| {
                    let wanted = settle_conflicts(&this, cx, jobs, existing, &stop).await;
                    *out.borrow_mut() = Some(wanted.map(|jobs| names(&jobs)));
                })
                .detach()
            })
        });
        cx.run_until_parked();
        settled
    }

    fn asking(cx: &mut VisualTestContext) -> Vec<(String, bool)> {
        cx.update(|_, cx| prompts::showing(cx).into_iter().map(|(title, _, checkbox)| (title, checkbox.is_some())).collect())
    }

    fn press(cx: &mut VisualTestContext, keys: &str) {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    /// 取出队头的一批（给了编号的）。
    fn batch(files: &Entity<FileManager>, cx: &mut VisualTestContext, jobs: Vec<Job>) -> Vec<Job> {
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.worker = true;
                files.enqueue(jobs, window, cx);
                files.next_jobs()
            })
        })
    }

    /// 并着下的一批里目标已有同名的：一个一个问完才开始下，没有同名的不问。覆盖的下、跳过的不下。
    /// 这一批后面还有（或者队列里还有）才给「后面再遇到同名的也这样处理」，最后一个不给。
    #[gpui::test]
    fn a_batch_asks_about_every_file_that_already_exists(cx: &mut TestAppContext) {
        let (files, cx) = file_manager_with_prompts(cx);
        let jobs = batch(&files, cx, ["a", "b", "c", "d", "e"].map(|name| download("s", name)).into());
        assert_eq!(jobs.len(), 5);
        let settled = settle(&files, cx, jobs, &[false, true, false, true, true], Arc::new(AtomicBool::new(false)));
        assert_eq!(asking(cx), [("b 已存在".to_string(), true)]);
        assert!(settled.borrow().is_none(), "没问完不开始");
        press(cx, "enter");
        assert_eq!(asking(cx), [("d 已存在".to_string(), true)]);
        press(cx, "escape");
        assert_eq!(asking(cx), [("e 已存在".to_string(), false)], "后面没有了：不给复选框");
        press(cx, "enter");
        assert!(asking(cx).is_empty());
        assert_eq!(*settled.borrow(), Some(Some(["a", "b", "c", "e"].map(String::from).to_vec())));
    }

    /// 勾了「后面再遇到同名的也这样处理」：这一批剩下的、队列里这时排着的都照办，不再问；回答之后才加进来的照样问。
    #[gpui::test]
    fn the_same_name_answer_covers_the_rest_of_the_batch_and_the_queue(cx: &mut TestAppContext) {
        let (files, cx) = file_manager_with_prompts(cx);
        // 落到别的目录的那个不在这一批里，留在队列里
        let mut queued: Vec<Job> = ["a", "b", "c", "d"].map(|name| download("s", name)).into();
        queued.push(Job::new(session("s"), Op::DownloadFile, "/srv/later".into(), "/elsewhere/later".into()));
        let jobs = batch(&files, cx, queued);
        assert_eq!(names(&jobs), ["a", "b", "c", "d"]);
        let behind = cx.update(|_, cx| files.read(cx).queue.back().unwrap().seq);

        let settled = settle(&files, cx, jobs, &[true, true, false, true], Arc::new(AtomicBool::new(false)));
        assert_eq!(asking(cx), [("a 已存在".to_string(), true)]);
        // 勾上复选框，再按「跳过」
        press(cx, "tab space escape");
        assert!(asking(cx).is_empty(), "b、d 不再问");
        assert_eq!(*settled.borrow(), Some(Some(vec!["c".to_string()])), "同名的都跳过，没有同名的照下");
        let added = cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                assert_eq!(files.remembered_conflict(behind), Some(false), "问的时候排着的：照办");
                files.enqueue(vec![download("s", "added")], window, cx);
                files.queue.back().unwrap().seq
            })
        });
        assert_eq!(cx.update(|_, cx| files.read(cx).remembered_conflict(added)), None, "回答以后才加进来的：照样问");

        // 队列里没有别的了：勾了照样管到这一批的最后一个
        cx.update(|_, cx| files.update(cx, |files, _| files.queue.clear()));
        let jobs = batch(&files, cx, ["p", "q", "r"].map(|name| download("s", name)).into());
        let settled = settle(&files, cx, jobs, &[true, true, true], Arc::new(AtomicBool::new(false)));
        assert_eq!(asking(cx), [("p 已存在".to_string(), true)]);
        press(cx, "tab space enter");
        assert!(asking(cx).is_empty(), "q、r 不再问");
        assert_eq!(*settled.borrow(), Some(Some(["p", "q", "r"].map(String::from).to_vec())));

        // 之前就勾过「都覆盖」的：一个都不问
        let jobs = batch(&files, cx, ["x", "y"].map(|name| download("s", name)).into());
        cx.update(|_, cx| files.update(cx, |files, _| files.remember_conflict(true, jobs[1].seq)));
        let settled = settle(&files, cx, jobs, &[true, true], Arc::new(AtomicBool::new(false)));
        assert!(asking(cx).is_empty());
        assert_eq!(*settled.borrow(), Some(Some(["x", "y"].map(String::from).to_vec())));
    }

    /// 问到一半会话关掉了（或点了停止）：剩下的不再一个个问。
    #[gpui::test]
    fn a_stopped_batch_stops_asking(cx: &mut TestAppContext) {
        let (files, cx) = file_manager_with_prompts(cx);
        let jobs = batch(&files, cx, ["a", "b", "c"].map(|name| download("s", name)).into());
        let stop = Arc::new(AtomicBool::new(false));
        let settled = settle(&files, cx, jobs, &[true, true, true], stop.clone());
        assert_eq!(asking(cx).len(), 1);
        stop.store(true, Ordering::Relaxed);
        press(cx, "enter");
        assert!(asking(cx).is_empty(), "b、c 不问了");
        assert!(settled.borrow().as_ref().is_some_and(Option::is_some));
    }

    fn status(files: &Entity<FileManager>, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| files.read(cx).status.info.clone())
    }

    /// 一批下完：状态栏说一共几个落在哪儿（接着同一轮里先前下到同一个目录的数），传输算结束（「停止」收起）。
    /// 一个都没下成的说「下载失败」，原因另有一个框。
    #[gpui::test]
    fn a_finished_batch_says_how_many_files_landed(cx: &mut TestAppContext) {
        let (files, cx) = file_manager_with_prompts(cx);
        let landed: Vec<String> = ["a", "b", "c"].map(|name| format!("/dl/{name}")).to_vec();
        let end = |cx: &mut VisualTestContext, outcome: Outcome, landed: &[String]| {
            cx.update(|window, cx| {
                files.update(cx, |files, cx| {
                    files.current = Some(("s".into(), Arc::new(AtomicBool::new(false))));
                    files.transfer_ended(Op::DownloadFile, "s", &outcome, landed, window, cx);
                    assert!(!files.is_transferring());
                })
            });
        };
        end(cx, Outcome::Ok, &landed);
        assert_eq!(status(&files, cx), "3 个已下载到 /dl");
        end(cx, Outcome::Ok, &landed[..1]);
        assert_eq!(status(&files, cx), "4 个已下载到 /dl", "同一轮里连着下到同一个目录的接着数");
        end(cx, Outcome::Ok, &[]);
        assert_eq!(status(&files, cx), "下载失败");
        assert!(asking(cx).is_empty(), "哪些没下成由调用方说，这里不另弹框");
        end(cx, Outcome::Stopped, &[]);
        assert_eq!(status(&files, cx), "已停止下载");
        assert!(asking(cx).is_empty());

        // 整个没成（连接断了）：弹框说原因；会话没了的话它排着的也不传了
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.worker = true;
                files.enqueue(vec![download("s", "x"), download("other", "y")], window, cx);
            })
        });
        end(cx, Outcome::Failed("session not found: s".into()), &[]);
        assert_eq!(status(&files, cx), "下载失败");
        assert_eq!(cx.update(|_, cx| prompts::showing(cx)), [("下载失败".to_string(), Some("session not found: s".to_string()), None)]);
        assert_eq!(cx.update(|_, cx| names(&Vec::from_iter(files.update(cx, |files, _| std::mem::take(&mut files.queue))))), ["y"]);
    }

    /// 一批里没下成的合成一个框：一行一个原因，太多了只列前几个、说还有几个。都下成了不弹框。
    #[test]
    fn failed_downloads_are_reported_in_one_prompt() {
        let failed = |count: usize| -> Vec<FailedDownload> {
            (0..count).map(|i| FailedDownload { remote_path: format!("/srv/f{i}"), reason: format!("sftp error: open remote /srv/f{i}: Permission denied") }).collect()
        };
        assert_eq!(failed_downloads_text(&[]), None);
        let (title, message) = failed_downloads_text(&failed(2)).unwrap();
        assert_eq!(title, "2 个文件没有下载下来");
        assert_eq!(message, "sftp error: open remote /srv/f0: Permission denied\nsftp error: open remote /srv/f1: Permission denied");

        let (title, message) = failed_downloads_text(&failed(FAILED_SHOWN + 300)).unwrap();
        assert_eq!(title, format!("{} 个文件没有下载下来", FAILED_SHOWN + 300));
        let lines: Vec<&str> = message.lines().collect();
        assert_eq!(lines.len(), FAILED_SHOWN + 1);
        assert_eq!(lines[FAILED_SHOWN], "另外还有 300 个文件");
        assert_eq!(failed_downloads_text(&failed(FAILED_SHOWN)).unwrap().1.lines().count(), FAILED_SHOWN, "正好列得下：不说「另外还有 0 个」");
    }

    #[test]
    fn errors_after_a_stop_are_not_failures() {
        let gone = || Outcome::Failed("session not found: 3f2a".into());
        assert_eq!(after_stop(gone(), true), Outcome::Stopped, "会话关掉了：不弹「上传失败」");
        assert_eq!(after_stop(gone(), false), gone(), "没叫停：照常报错");
        assert_eq!(after_stop(Outcome::Ok, true), Outcome::Ok, "停之前就传完了");
    }

    #[test]
    fn finished_transfers_say_where_the_file_went() {
        assert_eq!(finished_message(Op::UploadFile, "/var/www/html/a.zip", 1), "a.zip 已上传到 /var/www/html");
        assert_eq!(finished_message(Op::UploadDir, "/srv/app", 1), "app 已上传到 /srv");
        assert_eq!(finished_message(Op::DownloadFile, "/Users/me/Downloads/log.txt", 1), "log.txt 已下载到 /Users/me/Downloads");
        assert_eq!(finished_message(Op::UploadFile, "/home/q/b.txt", 3), "3 个已上传到 /home/q", "排了好几个时说一共几个");
    }

    fn done(finished: &mut Finished, op: Op, session: &str, destination: &str) -> String {
        let count = finished.add(op, session, destination);
        finished_message(op, destination, count)
    }

    /// 「N 个已上传到 …」只数连着的同一批：同是上传或下载、落在同一个目录（上传还要是同一台服务器）。
    /// 以前数的是这一轮所有传完的：先上传两个再下载一个，提示「3 个已下载到 …」。
    #[test]
    fn finished_count_only_covers_the_same_kind_and_place() {
        let mut finished = Finished::default();
        assert_eq!(done(&mut finished, Op::UploadFile, "a", "/srv/www/a.zip"), "a.zip 已上传到 /srv/www");
        assert_eq!(done(&mut finished, Op::UploadDir, "a", "/srv/www/assets"), "2 个已上传到 /srv/www");
        assert_eq!(done(&mut finished, Op::DownloadFile, "a", "/Users/me/Downloads/log.txt"), "log.txt 已下载到 /Users/me/Downloads", "前两个是上传");
        assert_eq!(done(&mut finished, Op::DownloadDir, "b", "/Users/me/Downloads/conf"), "2 个已下载到 /Users/me/Downloads", "下载落在本机，哪台服务器的都算");
        assert_eq!(done(&mut finished, Op::DownloadFile, "a", "/Users/me/Desktop/c.txt"), "c.txt 已下载到 /Users/me/Desktop", "换了目录");
        assert_eq!(done(&mut finished, Op::UploadFile, "a", "/root/x"), "x 已上传到 /root");
        assert_eq!(done(&mut finished, Op::UploadFile, "b", "/root/y"), "y 已上传到 /root", "同一个目录、另一台服务器");
    }

    #[test]
    fn same_name_prompt_says_what_overwriting_does() {
        assert_eq!(conflict_text("a.zip", false, 0), ("a.zip 已存在".into(), "覆盖会替换原来的文件。", None));
        let (_, message, checkbox) = conflict_text("app", true, 2);
        assert_eq!(message, "覆盖会合并进原来的文件夹，同名的文件被替换。");
        assert_eq!(checkbox, Some("后面再遇到同名的也这样处理"), "还有排队的才问要不要都这样");
    }
}
