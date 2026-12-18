//! 打开文件：双击或右键「打开」。本地的交给默认程序（同 Finder）；远程的文本进 SSHL 的编辑器（`edit.rs`、`crate::editor`），
//! 图片、PDF、音视频、太大的、不是 UTF-8 的，和右键「用默认程序打开」的，先下载到缓存目录（`~/Library/Caches/SSHL/open`），
//! 再用本机的程序打开，每秒看一眼副本，保存后自动传回原路径（文件管理当前身份，没权限时走 sudo 上传）。
//! 传回前比一比服务器上的大小和修改时间，打开之后被别人改过就先问。用什么打开、什么时候传在 `files::open`。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::SystemTime;

use sshl_core::sftp::RemoteStamp;

use super::super::open::{LARGE_FILE, OpenWith, edits_in_sshl, open_with, read_head, ready_to_upload};
use super::edit::EditRequest;
use super::transfer::{Upload, upload_with_sudo};
use super::*;

/// 从服务器打开、正在盯着的一个文件。
pub(super) struct OpenedFile {
    /// 从哪个连接打开的：原地重连后接到这个连接的新会话上（`reattach_opened`），标签关了才丢。
    connection_id: String,
    /// 传回用的会话。None = 会话没了（掉线、正在重连）：保存了也先不传，重连上了再传。
    session: Option<FileSession>,
    remote: String,
    local: PathBuf,
    /// 下载时 / 上次传回后服务器上的样子：传回前比一比，不一样就是这期间被别人改过。
    stamp: Option<RemoteStamp>,
    /// 副本上次和服务器一致时的修改时间（下载完、传回成功后）。不一样 = 副本上有没传回去的改动，再打开时不能重新下载冲掉。
    synced: Option<SystemTime>,
    /// 上次处理过的那一版的修改时间（传了、选了不传、传失败都算）：同一版不每秒重试、重复弹框，下次保存再传。
    handled: Option<SystemTime>,
    /// 上一轮看到的修改时间：连着两轮一样才传（编辑器写到一半不传）。
    seen: Option<SystemTime>,
    /// 正在传回（或在问要不要覆盖）。
    busy: bool,
}

impl OpenedFile {
    fn new(session: FileSession, remote: String, local: PathBuf, stamp: Option<RemoteStamp>, synced: Option<SystemTime>) -> Self {
        Self { connection_id: session.connection_id.clone(), session: Some(session), remote, local, stamp, synced, handled: synced, seen: synced, busy: false }
    }

    /// 这一版（修改时间 `version`）处理完了。`uploaded` 是传回去之后服务器上的样子：没传成（不传、失败、取消）是 None，
    /// 副本和服务器就还不一致。
    fn done(&mut self, version: Option<SystemTime>, uploaded: Option<Option<RemoteStamp>>) {
        self.busy = false;
        self.handled = version;
        if let Some(stamp) = uploaded {
            self.stamp = stamp;
            self.synced = version;
        }
    }
}

/// 再打开同一个远程文件时直接用手上这份副本吗：服务器上没变，或者副本上还有没传回去的改动（不能冲掉）。否则重新下载。
/// 副本没了（`modified` 读不到：清理工具删了缓存目录）就重新下载。
fn keep_copy(server: Option<RemoteStamp>, recorded: Option<RemoteStamp>, modified: Option<SystemTime>, synced: Option<SystemTime>) -> bool {
    modified.is_some() && (server == recorded || modified != synced)
}

impl FileManager {
    /// 双击文件 / 右键「打开」。
    pub(super) fn open_file(&mut self, kind: PaneKind, entry: &FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        if entry.is_directory || entry.is_parent() {
            return;
        }
        match kind {
            PaneKind::Local => launch(Path::new(&entry.path), None),
            PaneKind::Remote => self.open_remote(entry.clone(), window, cx),
        }
    }

    /// 双击远程文件：文本交给工作区开进编辑器（它看已经开着没有，没开的回头调 `load_for_editor`），别的交给本机程序。
    fn open_remote(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        if edits_in_sshl(&entry.name, entry.size) {
            cx.emit(FileManagerEvent::Edit(EditRequest { session, path: entry.path.clone(), name: entry.name.clone() }));
            return;
        }
        self.open_externally(entry, window, cx);
    }

    /// 下载下来用本机的程序打开（右键「用默认程序打开」，和双击时不进编辑器的）。
    pub(super) fn open_externally(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let existing = self.existing_copy(&session, &entry.path);
        cx.spawn_in(window, async move |this, cx| {
            let sid = session.session_id.clone();
            let name = entry.name.clone();
            // 先记下服务器上的样子再下载：下载途中被改了，保存时会多问一句，不会悄悄覆盖
            let stamp = remote_stamp(&sid, &entry.path).await;
            if let Some((local, recorded, synced)) = &existing
                && keep_copy(stamp, *recorded, modified(local), *synced)
            {
                if let Some(with) = open_with(&name, &read_head(local)) {
                    launch(local, Some(with));
                }
                return;
            }
            if existing.is_none() && entry.size > LARGE_FILE {
                let options = Options::new(tr!("「{}」有 {}", name, format_file_size(entry.size)))
                    .message(tr!("要先整个下载下来才能打开。继续吗？"))
                    .confirm(tr!("打开"));
                let Ok(answer) = cx.update(|window, cx| prompts::confirm(window, cx, options)) else { return };
                if !answer.await.unwrap_or(false) {
                    return;
                }
            }
            let local = existing.map(|(local, ..)| local).unwrap_or_else(|| new_copy_path(&name));
            let (remote, path) = (entry.path.clone(), local.to_string_lossy().into_owned());
            let b = backend::get();
            let downloaded = backend::spawn(async move {
                prepare_cache(Path::new(&path))?;
                sftp::file_download(&b.events, &b.state, sid, remote, path).await
            });
            let downloaded = downloaded.await;
            // 下载的进度条不留着（打开了、打不开、下载失败都一样）
            let _ = this.update(cx, |this, cx| {
                this.status.hide();
                cx.notify();
            });
            if let Outcome::Failed(error) = Outcome::from_result(downloaded) {
                alert(cx, tr!("打开失败"), error);
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| this.launch_downloaded(session, entry.path.clone(), local, stamp, window, cx));
        })
        .detach();
    }

    /// 下载好的副本交给本机程序：文本进默认文本编辑器，图片、PDF、音视频给它的默认程序，别的不打开（交给默认程序会被执行、安装）。
    /// 打开了就每秒看一眼副本，保存后传回去。`stamp` 是下载前服务器上的样子。
    pub(super) fn launch_downloaded(&mut self, session: FileSession, remote: String, local: PathBuf, stamp: Option<RemoteStamp>, window: &mut Window, cx: &mut Context<Self>) {
        let name = basename(&remote);
        let Some(with) = open_with(&name, &read_head(&local)) else {
            let _ = std::fs::remove_dir_all(local.parent().unwrap_or(&local));
            let options = Options::new(tr!("不能直接打开「{}」", name))
                .message(tr!("从服务器打开的只能是文本、图片、PDF 和音视频：别的文件交给默认程序可能会被执行或安装。可以下载下来再处理。"));
            prompts::alert_later(window, cx, options);
            return;
        };
        let synced = modified(&local);
        self.opened.retain(|file| file.local != local);
        self.opened.push(OpenedFile::new(session, remote, local.clone(), stamp, synced));
        self.watch_opened(window, cx);
        launch(&local, Some(with));
    }

    /// 每秒看一眼打开的副本，保存完了就传回去。没有在盯的了就停。
    fn watch_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.watching {
            return;
        }
        self.watching = true;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(paths) = this.update(cx, |this, _| {
                    let paths: Vec<PathBuf> = this.opened.iter().map(|file| file.local.clone()).collect();
                    if paths.is_empty() {
                        this.watching = false;
                    }
                    paths
                }) else {
                    return;
                };
                if paths.is_empty() {
                    return;
                }
                let times = cx.background_executor().spawn(async move { paths.into_iter().map(|path| (modified(&path), path)).collect::<Vec<_>>() }).await;
                let _ = this.update_in(cx, |this, window, cx| this.check_opened(times, window, cx));
            }
        })
        .detach();
    }

    fn check_opened(&mut self, times: Vec<(Option<SystemTime>, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) {
        for job in self.due_uploads(times) {
            self.upload_opened(job, window, cx);
        }
    }

    /// 这一轮该传回的（记成正在传）：保存完了（连着两轮修改时间一样），会话还在。会话没了（掉线、正在重连）的先不传，
    /// 这一版不算处理过，重连上了再传。
    pub(super) fn due_uploads(&mut self, times: Vec<(Option<SystemTime>, PathBuf)>) -> Vec<UploadJob> {
        let mut due = Vec::new();
        for (now, path) in times {
            let Some(file) = self.opened.iter_mut().find(|file| file.local == path && !file.busy) else { continue };
            let ready = ready_to_upload(file.handled, file.seen, now);
            file.seen = now;
            let Some(session) = file.session.clone().filter(|_| ready) else { continue };
            file.busy = true;
            due.push((session, file.remote.clone(), file.local.clone(), file.stamp, now));
        }
        due
    }

    /// 再打开同一个远程文件时手上的副本：(副本, 记下的服务器上的样子, 副本和服务器一致时的修改时间)。按连接找，
    /// 重连换了会话也还是它（不重新下载冲掉副本上没传回去的改动）。
    pub(super) fn existing_copy(&self, session: &FileSession, remote: &str) -> Option<(PathBuf, Option<RemoteStamp>, Option<SystemTime>)> {
        self.opened
            .iter()
            .find(|file| file.connection_id == session.connection_id && file.remote == remote)
            .map(|file| (file.local.clone(), file.stamp, file.synced))
    }

    /// 副本还接在 `session_id` 这个会话上吗：会话没了、换成了重连的新会话就不是了。
    fn opened_on(&self, local: &Path, session_id: &str) -> bool {
        self.opened.iter().any(|file| file.local == local && file.session.as_ref().is_some_and(|session| session.session_id == session_id))
    }

    /// 传回途中会话没了：这一版不算处理过（不弹冲突框、不报失败），重连上了再传。
    fn opened_interrupted(&mut self, local: &Path) {
        if let Some(file) = self.opened.iter_mut().find(|file| file.local == local) {
            file.busy = false;
        }
    }

    /// 把保存过的副本传回去。`now` 是这次要传的那一版的修改时间。传之前、问过之后、传完都看一眼会话还在不在：
    /// 掉线了就安静地等重连（不然对着没了的会话查服务器上的样子查不到，弹假的「被改过了」，点覆盖又报「找不到会话」）。
    fn upload_opened(&mut self, job: UploadJob, window: &mut Window, cx: &mut Context<Self>) {
        let (session, remote, local, stamp, now) = job;
        cx.spawn_in(window, async move |this, cx| {
            let name = basename(&remote);
            let current = remote_stamp(&session.session_id, &remote).await;
            let still_on = |this: &WeakEntity<FileManager>, cx: &mut AsyncWindowContext| {
                let alive = this.read_with(cx, |this, _| this.opened_on(&local, &session.session_id)).unwrap_or(false);
                if !alive {
                    let _ = this.update(cx, |this, _| this.opened_interrupted(&local));
                }
                alive
            };
            if !still_on(&this, cx) {
                return;
            }
            if current != stamp {
                let mut options = Options::new(tr!("「{}」在服务器上被改过了", name))
                    .message(tr!("打开之后，服务器上的这个文件又被改过。用你保存的版本覆盖它吗？"))
                    .detail(parent_path(&remote, PaneKind::Remote))
                    .confirm(tr!("覆盖"))
                    .cancel(tr!("不传"));
                options.destructive = true;
                let overwrite = match cx.update(|window, cx| prompts::confirm(window, cx, options)) {
                    Ok(answer) => answer.await.unwrap_or(false),
                    Err(_) => false,
                };
                if !overwrite {
                    // 这一版不传；下次保存还会再问（服务器上的仍然不是你打开时的那份）
                    let _ = this.update(cx, |this, _| this.opened_done(&local, now, None));
                    return;
                }
                if !still_on(&this, cx) {
                    return;
                }
            }
            let stop = Arc::new(AtomicBool::new(false));
            let outcome = upload_with_sudo(&this, cx, &session, local.to_string_lossy().into_owned(), remote.clone(), Upload::File, stop).await;
            if outcome != Outcome::Ok && !still_on(&this, cx) {
                return;
            }
            let stamp = match outcome {
                Outcome::Ok => Some(remote_stamp(&session.session_id, &remote).await),
                _ => None,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // 传失败也算处理过这一版：不然每秒重试、每秒弹框。下次保存再传
                this.opened_done(&local, now, stamp);
                match outcome {
                    Outcome::Ok => {
                        this.status = TransferStatus::show(100, tr!("{} 已传回服务器", name));
                        this.hide_status_later(cx);
                        if this.session_id().as_deref() == Some(session.session_id.as_str()) && this.remote.path == parent_path(&remote, PaneKind::Remote) {
                            this.invalidate(PaneKind::Remote);
                            this.refresh_list(PaneKind::Remote, window, cx);
                        }
                    }
                    Outcome::Failed(error) => prompts::alert_later(window, cx, Options::new(tr!("传回服务器失败")).detail(remote.clone()).message(error)),
                    Outcome::Cancelled | Outcome::Stopped => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 这一版处理完了（传了、没传、传失败）：见 `OpenedFile::done`。
    fn opened_done(&mut self, local: &Path, version: Option<SystemTime>, uploaded: Option<Option<RemoteStamp>>) {
        if let Some(file) = self.opened.iter_mut().find(|file| file.local == local) {
            file.done(version, uploaded);
        }
    }

    /// 会话没了（标签还在）：从它打开的文件先不传回，等重连。
    pub(super) fn detach_opened(&mut self, session_id: &str) {
        for file in &mut self.opened {
            if file.session.as_ref().is_some_and(|session| session.session_id == session_id) {
                file.session = None;
            }
        }
    }

    /// 这个连接有会话连上了：会话没了的文件接到它上面。还连着的不动（同一台服务器的几个标签各是一条连接，从哪个打开的就经哪个传回）。
    pub(super) fn reattach_opened(&mut self, session: &FileSession) {
        for file in &mut self.opened {
            if file.connection_id == session.connection_id && file.session.is_none() {
                file.session = Some(session.clone());
            }
        }
    }

    /// 标签关了：从这个连接打开的文件不再传回。
    pub(super) fn forget_opened(&mut self, connection_id: &str) {
        self.opened.retain(|file| file.connection_id != connection_id);
    }
}

/// 要传回的一个副本：(会话, 远程路径, 副本, 打开 / 上次传回时服务器上的样子, 这一版的修改时间)。
pub(super) type UploadJob = (FileSession, String, PathBuf, Option<RemoteStamp>, Option<SystemTime>);

pub async fn remote_stamp(session_id: &str, path: &str) -> Option<RemoteStamp> {
    let (sid, path) = (session_id.to_string(), path.to_string());
    backend::spawn(async move { sftp::file_remote_stamp(&backend::get().state, sid, path).await }).await.and_then(Result::ok).flatten()
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn cache_root() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("SSHL").join("open")
}

/// 每个打开的文件一个目录，文件名照原样（编辑器标题、按扩展名的语法高亮都对）。
pub(super) fn new_copy_path(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    cache_root().join(format!("{stamp:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))).join(name)
}

/// 建好副本所在的目录（只有自己能进：副本可能是 .env 之类）。这次运行第一次打开时顺手清掉上次留下的副本。
pub(super) fn prepare_cache(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    static CLEANED: AtomicBool = AtomicBool::new(false);
    let root = cache_root();
    if !CLEANED.swap(true, Ordering::Relaxed) {
        let _ = std::fs::remove_dir_all(&root);
    }
    let dir = path.parent().unwrap_or(&root);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// 交给系统打开：`Some(TextEditor)` 是默认文本编辑器，其余是这种文件的默认程序。测试口开着时只记日志，不去开别的程序。
fn launch(path: &Path, with: Option<OpenWith>) {
    tracing::info!("open file: {}", path.display());
    #[cfg(any(debug_assertions, feature = "devhook"))]
    if std::env::var_os("SSHL_DEV_SOCKET").is_some() {
        return;
    }
    let mut command = std::process::Command::new("/usr/bin/open");
    if with == Some(OpenWith::TextEditor) {
        command.arg("-t");
    }
    match command.arg(path).spawn() {
        // 等它退出，不留僵尸进程
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(error) => tracing::warn!("open {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn server(modified: u32) -> Option<RemoteStamp> {
        Some(RemoteStamp { size: 1, modified: Some(modified) })
    }

    /// 服务器上被别人改过、这一版选了「不传」（或传失败）：副本上的改动还没传回去。再打开时不能重新下载把它冲掉，
    /// 这一版也不每秒重试，下次保存再传（再问）。以前「不传」也记成了和服务器一致，再打开就被服务器上的版本覆盖了。
    #[test]
    fn edits_that_were_not_uploaded_survive_reopening() {
        let session = FileSession { session_id: "s".into(), connection_id: "c".into(), name: "web".into() };
        let mut file = OpenedFile::new(session, "/srv/a.conf".into(), "/tmp/a.conf".into(), server(1), at(10));
        file.busy = true;
        file.done(at(20), None);
        assert!(keep_copy(server(2), file.stamp, at(20), file.synced), "副本上有没传回去的改动：打开手上这份");
        assert!(!ready_to_upload(file.handled, at(20), at(20)), "这一版处理过了，不每秒重试");
        assert!(ready_to_upload(file.handled, at(30), at(30)), "又保存了一次：再传（再问）");
        file.done(at(30), Some(server(3)));
        assert!(keep_copy(server(3), file.stamp, at(30), file.synced), "传回去了、服务器上没再变：打开手上这份");
        assert!(!keep_copy(server(4), file.stamp, at(30), file.synced), "传回去之后服务器上又被改了、副本没动：重新下载");
    }

    /// 掉线 / 原地重连时，打开着的远程文件不丢：会话没了先不传（不对着没了的会话查服务器上的样子、弹假的「被改过了」），
    /// 重连上了接到新会话上，断开期间保存的这就传回去；再双击同一个文件，打开的还是手上这份副本。关了标签才不再传回。
    /// 以前按会话记：重连后保存弹假冲突框、点覆盖又报「找不到会话」，以后每次保存都这样；再双击又重新下载一份到别处。
    #[gpui::test]
    fn files_opened_before_a_reconnect_go_back_through_the_new_session(cx: &mut gpui::TestAppContext) {
        let (files, cx) = super::super::tests::file_manager(cx);
        let on = |id: &str| FileSession { session_id: id.into(), connection_id: "web".into(), name: "web".into() };
        let local = PathBuf::from("/tmp/sshl-test/a.conf");
        let saved = || vec![(at(20), local.clone())];
        cx.update(|_, cx| {
            files.update(cx, |files, _| {
                files.opened.push(OpenedFile::new(on("old"), "/srv/a.conf".into(), local.clone(), server(1), at(10)));
                // 掉线了，接着在编辑器里保存
                files.forget_session("old");
                assert!(files.due_uploads(saved()).is_empty());
                assert!(files.due_uploads(saved()).is_empty(), "会话没了：保存完了也先不传");

                files.session_connected(&on("new"));
                let due = files.due_uploads(saved());
                assert_eq!(due.iter().map(|job| job.0.session_id.as_str()).collect::<Vec<_>>(), ["new"], "重连上了：断开期间保存的传到新会话");
                assert_eq!(files.existing_copy(&on("new"), "/srv/a.conf").map(|copy| copy.0), Some(local.clone()), "再打开：用手上这份副本");

                // 传到一半又掉线：这次不算传过，重连上了再传
                assert!(files.opened_on(&local, "new"));
                files.forget_session("new");
                assert!(!files.opened_on(&local, "new"));
                files.opened_interrupted(&local);
                files.session_connected(&on("newer"));
                assert_eq!(files.due_uploads(saved()).len(), 1);

                files.forget_connection("web");
                assert!(files.opened.is_empty(), "关了标签：不再传回");
            })
        });
    }

    /// 同一台服务器开着两个标签（各一条 SSH 连接）：另一个标签连上 / 重连上了，不把从这个标签打开的副本抢过去
    /// （传回用的是打开它的那个标签的身份，那边 sudo -i 了是 root）；这个标签的会话没了，才接到另一个连着的会话上接着传回。
    #[gpui::test]
    fn another_tab_of_the_same_server_takes_only_orphaned_copies(cx: &mut gpui::TestAppContext) {
        let (files, cx) = super::super::tests::file_manager(cx);
        let on = |id: &str| FileSession { session_id: id.into(), connection_id: "web".into(), name: "web".into() };
        let local = PathBuf::from("/tmp/sshl-test/b.conf");
        cx.update(|_, cx| {
            files.update(cx, |files, _| {
                files.opened.push(OpenedFile::new(on("a"), "/srv/b.conf".into(), local.clone(), server(1), at(10)));
                files.session_connected(&on("b"));
                assert!(files.opened_on(&local, "a"), "a 还连着：不抢");
                files.forget_session("a");
                files.session_connected(&on("b"));
                assert!(files.opened_on(&local, "b"), "a 没了：接到 b 上");
            })
        });
    }

    /// 副本被清掉了（清理工具删了 ~/Library/Caches、手动删了）：重新下载。以前读不到修改时间也算「副本上有改动」，
    /// 双击这个远程文件去打开一个不存在的副本，什么都不发生。
    #[test]
    fn a_deleted_copy_is_downloaded_again() {
        assert!(!keep_copy(server(1), server(1), None, at(10)), "服务器上没变也要重新下载");
        assert!(!keep_copy(server(2), server(1), None, at(10)));
    }
}
