//! 内置编辑器（`crate::editor`）要文件管理做的：双击服务器上的文本文件时读下来交给编辑器（不是 UTF-8 文本的照旧交给本机程序），
//! 编辑器保存时传回去——以文件管理当前身份（终端 sudo -i 之后就是 root），没权限时问要不要 sudo（原地写进去，所有者和权限不变）。

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use sshl_core::sftp::RemoteStamp;

use super::open::{new_copy_path, prepare_cache, remote_stamp};
use super::transfer::{Upload, upload_with_sudo};
use super::*;
use crate::editor::text::{self, Loaded};

/// 双击了服务器上的一个文本文件（`FileManagerEvent::Edit`）。工作区看编辑器里开着没有，没开的经 `load_for_editor` 读下来。
#[derive(Clone, Debug)]
pub struct EditRequest {
    pub session: FileSession,
    pub path: String,
    pub name: String,
}

/// 读下来交给编辑器的文件。
pub struct LoadedFile {
    pub loaded: Loaded,
    /// 读之前服务器上的样子（大小、修改时间）：保存前比一比，不一样就是打开之后被别人改过。
    pub stamp: Option<RemoteStamp>,
}

impl FileManager {
    /// 读一个服务器上的文件给编辑器。是 UTF-8 文本就交出去；不是的（GBK 这类别的编码、二进制）照旧交给本机程序（同以前双击），
    /// 给 None；读失败弹框说原因，也是 None。
    pub fn load_for_editor(&mut self, request: EditRequest, window: &mut Window, cx: &mut Context<Self>) -> Task<Option<LoadedFile>> {
        cx.spawn_in(window, async move |this, cx| {
            let EditRequest { session, path, name } = request;
            let sid = session.session_id.clone();
            // 先记下服务器上的样子再下载：下载途中被改了，保存时会多问一句，不会悄悄覆盖
            let stamp = remote_stamp(&sid, &path).await;
            let local = new_copy_path(&name);
            let (remote, copy) = (path.clone(), local.to_string_lossy().into_owned());
            let b = backend::get();
            let downloaded = backend::spawn(async move {
                prepare_cache(Path::new(&copy))?;
                sftp::file_download(&b.events, &b.state, sid, remote, copy).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.status.hide();
                cx.notify();
            });
            let folder = local.parent().map(Path::to_path_buf).unwrap_or_else(|| local.clone());
            if let Outcome::Failed(error) = Outcome::from_result(downloaded) {
                let _ = std::fs::remove_dir_all(&folder);
                alert(cx, tr!("打开失败"), error);
                return None;
            }
            let read = local.clone();
            let decoded = cx.background_executor().spawn(async move { std::fs::read(&read).ok().and_then(|bytes| text::decode(&bytes)) }).await;
            match decoded {
                Some(loaded) => {
                    let _ = std::fs::remove_dir_all(&folder);
                    Some(LoadedFile { loaded, stamp })
                }
                None => {
                    let _ = this.update_in(cx, |this, window, cx| this.launch_downloaded(session, path, local, stamp, window, cx));
                    None
                }
            }
        })
    }

    /// 编辑器保存：`bytes` 成为服务器上 `remote` 的新内容。以文件管理当前身份写（同上传：先写临时文件再换上、沿用原文件的权限位；
    /// 符号链接、别人的文件原地写），没权限时问要不要 sudo（原地写，所有者和权限不变）。传的进度不进文件管理的状态栏（`quiet`）。
    pub fn save_text(&mut self, session: FileSession, remote: String, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) -> Task<Outcome> {
        let key = (session.session_id.clone(), remote.clone());
        self.quiet.insert(key.clone());
        cx.spawn_in(window, async move |this, cx| {
            let local = new_copy_path(&basename(&remote));
            let folder = local.parent().map(Path::to_path_buf).unwrap_or_else(|| local.clone());
            let copy = local.clone();
            let written = cx.background_executor().spawn(async move { write_private(&copy, &bytes) }).await;
            let outcome = match written {
                Err(error) => Outcome::Failed(error.to_string()),
                Ok(()) => {
                    let stop = Arc::new(AtomicBool::new(false));
                    upload_with_sudo(&this, cx, &session, local.to_string_lossy().into_owned(), remote.clone(), Upload::Save, stop).await
                }
            };
            let _ = std::fs::remove_dir_all(&folder);
            let _ = this.update_in(cx, |this, window, cx| {
                this.quiet.remove(&key);
                // 文件列表上的大小、修改时间跟着变
                if outcome == Outcome::Ok && this.session_id().as_deref() == Some(session.session_id.as_str()) && this.remote.path == parent_path(&remote, PaneKind::Remote) {
                    this.invalidate(PaneKind::Remote);
                    this.refresh_list(PaneKind::Remote, window, cx);
                }
            });
            outcome
        })
    }

    /// 这个会话现在以谁的身份读写文件（编辑器标签行上的徽标、保存用的身份）。还没同步过是 None。
    pub fn file_user(&self, session_id: &str) -> Option<String> {
        self.records.get(session_id)?.identity.as_ref().map(|identity| identity.file_user.clone())
    }
}

/// 要存回去的内容先写成一个只有自己能读的文件（目录也是：配置里可能有密码）。
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    prepare_cache(path)?;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(bytes)
}
