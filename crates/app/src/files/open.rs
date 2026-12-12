//! 打开文件的规则：用什么打开、什么时候把改过的副本传回服务器（界面在 `view/open.rs`）。

use std::path::Path;
use std::time::SystemTime;

/// 用什么打开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWith {
    /// 文本（包括没扩展名的配置文件、日志、脚本）：默认的文本编辑器（`open -t`）。`.command` 这类也只当文字打开，不会被执行。
    TextEditor,
    /// 图片、PDF、音视频：交给它自己的默认程序看（预览、QuickTime）。
    Viewer,
}

/// 从服务器打开的只认这两类：别的二进制（`.jar`、`.pkg`、`.dmg`、`.app` 里的东西…）交给默认程序会被执行、安装或挂载。
/// `head` 是文件开头的一段：没有零字节就当文本（空文件也是）。
pub fn open_with(name: &str, head: &[u8]) -> Option<OpenWith> {
    if !head.contains(&0) {
        return Some(OpenWith::TextEditor);
    }
    viewable(name).then_some(OpenWith::Viewer)
}

/// 本机终端里 ⌘ 点的文件用什么打开；None = 只在访达里选中它。终端里的路径是程序打印出来的，点它的人不一定想运行它：
/// 图片、PDF、音视频交给默认程序（按扩展名，`shot.png` 由预览打开、不管内容），文本进文本编辑器（`.command`、
/// 没扩展名的脚本也只当文字打开），别的（可执行文件、安装包、磁盘映像）交给默认程序会被运行、安装或挂载。
pub fn open_with_local(name: &str, head: &[u8]) -> Option<OpenWith> {
    if viewable(name) {
        return Some(OpenWith::Viewer);
    }
    (!head.contains(&0)).then_some(OpenWith::TextEditor)
}

/// 服务器上的这个文件双击时进 SSHL 的编辑器吗（右键菜单里也因此是「编辑」）：图片、PDF、音视频照旧交给本机程序看，
/// 压缩包、安装包、库这些一看扩展名就不是文本的、超过 `editor::MAX_BYTES` 的（编辑器整个读进内存）也是。
/// 别的读下来看：是 UTF-8 文本才进编辑器（`editor::text::decode`），不是的照旧交给本机程序。
pub fn edits_in_sshl(name: &str, size: u64) -> bool {
    !viewable(name) && !has_extension(name, BINARY) && size <= crate::editor::MAX_BYTES
}

fn viewable(name: &str) -> bool {
    has_extension(name, VIEWABLE)
}

fn has_extension(name: &str, list: &[&str]) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| list.contains(&extension.to_ascii_lowercase().as_str()))
}

/// 肯定不是文本的：压缩包、安装包、磁盘映像、可执行文件和库、数据库、Office 文档、字体。
const BINARY: &[&str] = &[
    "zip", "gz", "tgz", "tar", "bz2", "xz", "zst", "7z", "rar", "jar", "war", "deb", "rpm", "pkg", "dmg", "iso", "exe", "dll", "so", "dylib",
    "class", "pyc", "wasm", "db", "sqlite", "sqlite3", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "ttf", "otf", "woff", "woff2",
];

const VIEWABLE: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "ico", "pdf", "mp4", "mov", "m4v", "mp3", "m4a", "wav", "aac",
    "flac", "aiff",
];

/// 看文件开头多少字节来判断是不是文本。
pub const HEAD_BYTES: usize = 8192;

/// 文件开头的 `HEAD_BYTES` 个字节（读不了是空的）。只对普通文件调：命名管道打开了会一直等。
pub fn read_head(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut head = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(HEAD_BYTES as u64).read_to_end(&mut head);
    }
    head
}

/// 比这大的先问一句：要整个下载下来才能打开。
pub const LARGE_FILE: u64 = 50 * 1024 * 1024;

/// 本地副本要不要传回：和上次同步时不一样，并且这一轮和上一轮看到的一样（编辑器写完了，不在写到一半的时候传）。
pub fn ready_to_upload(synced: Option<SystemTime>, previous: Option<SystemTime>, now: Option<SystemTime>) -> bool {
    now.is_some() && now != synced && now == previous
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn text_goes_to_the_text_editor_whatever_its_name() {
        for name in ["nginx.conf", "Dockerfile", ".env", "deploy.sh", "run.command", "notes.md", "index.html", "empty"] {
            assert_eq!(open_with(name, b"listen 80;\n"), Some(OpenWith::TextEditor), "{name}");
        }
        assert_eq!(open_with("empty.log", b""), Some(OpenWith::TextEditor), "空文件");
        assert_eq!(open_with("报告.txt", "中文内容".as_bytes()), Some(OpenWith::TextEditor));
    }

    /// 双击服务器上的文件：配置、脚本、没扩展名的进 SSHL 的编辑器；图片、PDF、音视频交给本机程序看；超过 10 MB 的也交给本机程序。
    #[test]
    fn remote_text_files_open_in_the_built_in_editor() {
        for name in ["nginx.conf", "Dockerfile", ".env", "deploy.sh", "app.py", "config.yaml", "README", "logo.svg"] {
            assert!(edits_in_sshl(name, 2048), "{name}");
        }
        for name in ["shot.png", "SHOT.JPG", "manual.pdf", "clip.mp4", "song.mp3", "backup.tar.gz", "site.ZIP", "app.jar", "data.sqlite"] {
            assert!(!edits_in_sshl(name, 2048), "{name}");
        }
        assert!(edits_in_sshl("access.log", crate::editor::MAX_BYTES));
        assert!(!edits_in_sshl("access.log", crate::editor::MAX_BYTES + 1), "太大：照旧交给本机程序");
    }

    #[test]
    fn only_viewable_binaries_are_opened() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        assert_eq!(open_with("shot.png", png), Some(OpenWith::Viewer));
        assert_eq!(open_with("SHOT.PNG", png), Some(OpenWith::Viewer), "扩展名不分大小写");
        assert_eq!(open_with("manual.pdf", b"%PDF-1.7\n\0"), Some(OpenWith::Viewer));
        // 交给默认程序会被执行、安装或挂载的：不开
        for name in ["app.jar", "setup.pkg", "disk.dmg", "server", "lib.so", "archive.tar.gz", "png"] {
            assert_eq!(open_with(name, b"PK\x03\x04\0\0"), None, "{name}");
        }
    }

    #[test]
    fn local_files_clicked_in_the_terminal_are_viewed_edited_or_shown() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        assert_eq!(open_with_local("shot.png", png), Some(OpenWith::Viewer));
        assert_eq!(open_with_local("Shot.PNG", png), Some(OpenWith::Viewer));
        assert_eq!(open_with_local("fake.png", b"#!/bin/sh\nrm -rf ~\n"), Some(OpenWith::Viewer), "按扩展名交给预览，不会被执行");
        for name in ["notes.md", "run.command", "build", "deploy.sh", "Dockerfile"] {
            assert_eq!(open_with_local(name, b"#!/bin/sh\necho hi\n"), Some(OpenWith::TextEditor), "{name}");
        }
        // 二进制：可执行文件、安装包、磁盘映像都只在访达里选中
        for name in ["server", "setup.pkg", "disk.dmg", "app.jar", "lib.dylib"] {
            assert_eq!(open_with_local(name, b"\xcf\xfa\xed\xfe\0\0"), None, "{name}");
        }
    }

    #[test]
    fn a_save_is_uploaded_once_the_file_stops_changing() {
        let t = |s: u64| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(s));
        assert!(!ready_to_upload(t(1), t(1), t(1)), "没改过");
        assert!(!ready_to_upload(t(1), t(1), t(2)), "刚看到变了：等下一轮，编辑器可能还在写");
        assert!(ready_to_upload(t(1), t(2), t(2)), "两轮一样：写完了");
        assert!(!ready_to_upload(t(1), t(2), t(3)), "还在变");
        assert!(!ready_to_upload(t(2), t(2), t(2)), "已经传过这一版");
        assert!(!ready_to_upload(t(1), None, None), "副本没了");
    }
}
