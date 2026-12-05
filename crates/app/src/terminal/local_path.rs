//! 本机终端里 ⌘ 点的路径（`frame::path_end` 认出来的）：换成本机上的哪个文件、怎么打开。

use std::path::{Path, PathBuf};

use crate::files::{OpenWith, open_with_local, read_head};

/// 怎么打开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// 交给默认程序：图片、PDF、音视频；文件夹在访达里打开。
    Open,
    /// 默认的文本编辑器（`open -t`）。
    Text,
    /// 只在访达里选中：应用、安装包、可执行文件这类交给默认程序会被运行的。
    Reveal,
}

/// 屏幕上的路径依次试哪几个本机路径：照写的，再试去掉结尾行号、列号的（`src/main.rs:12:5`，编译器、Claude Code 都这么写）。
/// `~/` 换成主目录，相对路径接在终端当前目录后面；不知道主目录 / 当前目录的就不试。
pub fn candidates(text: &str, home: Option<&Path>, cwd: Option<&Path>) -> Vec<PathBuf> {
    let resolve = |text: &str| match text.strip_prefix("~/") {
        Some(rest) => home.map(|home| home.join(rest)),
        None if text.starts_with('/') => Some(PathBuf::from(text)),
        None => cwd.map(|cwd| cwd.join(text)),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in std::iter::once(text).chain(without_position(text)).filter_map(resolve) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// 去掉结尾的 `:行` 或 `:行:列`；没有是 None。
fn without_position(text: &str) -> Option<&str> {
    let mut rest = text;
    for _ in 0..2 {
        let Some((head, tail)) = rest.rsplit_once(':') else { break };
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        rest = head;
    }
    (rest.len() < text.len() && !rest.is_empty()).then_some(rest)
}

/// 第一个存在的路径和怎么打开它；都不存在是 None。碰文件系统，在后台线程上调。
pub fn find(candidates: &[PathBuf]) -> Option<(PathBuf, Action)> {
    candidates.iter().find_map(|path| {
        let meta = std::fs::metadata(path).ok()?;
        Some((path.clone(), action(path, &meta)))
    })
}

fn action(path: &Path, meta: &std::fs::Metadata) -> Action {
    if meta.is_dir() {
        // 应用、安装包、偏好设置面板这类包：访达「打开」它就是运行 / 安装
        return if path.join("Contents/Info.plist").exists() { Action::Reveal } else { Action::Open };
    }
    // 命名管道、设备：不去读开头（管道打开了会一直等）
    if !meta.is_file() {
        return Action::Reveal;
    }
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    match open_with_local(&name, &read_head(path)) {
        Some(OpenWith::Viewer) => Action::Open,
        Some(OpenWith::TextEditor) => Action::Text,
        None => Action::Reveal,
    }
}

/// 交给系统打开。测试口开着时只记日志，不去开别的程序。
pub fn open(path: &Path, action: Action) {
    tracing::info!("open path: {} ({action:?})", path.display());
    #[cfg(any(debug_assertions, feature = "devhook"))]
    if std::env::var_os("SSHL_DEV_SOCKET").is_some() {
        return;
    }
    let mut command = std::process::Command::new("/usr/bin/open");
    match action {
        Action::Open => {}
        Action::Text => {
            command.arg("-t");
        }
        Action::Reveal => {
            command.arg("-R");
        }
    }
    match command.arg(path).spawn() {
        // 等它退出，不留僵尸进程
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(error) => tracing::warn!("open {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_paths_become_local_paths() {
        let (home, cwd) = (Path::new("/Users/me"), Path::new("/Users/me/proj"));
        let paths = |text: &str| candidates(text, Some(home), Some(cwd));
        let of = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(paths("/private/tmp/a.png"), of(&["/private/tmp/a.png"]));
        assert_eq!(paths("~/Downloads/a.txt"), of(&["/Users/me/Downloads/a.txt"]));
        assert_eq!(paths("src/main.rs"), of(&["/Users/me/proj/src/main.rs"]));
        assert_eq!(paths("./out/report.pdf"), of(&["/Users/me/proj/./out/report.pdf"]));
        assert_eq!(paths("../x/y.c"), of(&["/Users/me/proj/../x/y.c"]));
        // 行号、列号：照写的先试（文件名里真有冒号），再试去掉的
        assert_eq!(paths("src/main.rs:12"), of(&["/Users/me/proj/src/main.rs:12", "/Users/me/proj/src/main.rs"]));
        assert_eq!(paths("/a/b.rs:12:5"), of(&["/a/b.rs:12:5", "/a/b.rs"]));
        assert_eq!(paths("/a/b:c"), of(&["/a/b:c"]), "冒号后面不是数字");
        assert_eq!(paths("/a/b:1:2:3"), of(&["/a/b:1:2:3", "/a/b:1"]), "最多去掉两段");
        // 不知道当前目录：相对路径不试
        assert_eq!(candidates("src/main.rs", Some(home), None), Vec::<PathBuf>::new());
        assert_eq!(candidates("~/a", None, Some(cwd)), Vec::<PathBuf>::new());
    }

    #[test]
    fn existing_files_are_opened_by_kind() {
        let dir = std::env::temp_dir().join(format!("sshl-local-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Tool.app/Contents")).unwrap();
        std::fs::write(dir.join("Tool.app/Contents/Info.plist"), "<plist/>").unwrap();
        std::fs::write(dir.join("shot.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        std::fs::write(dir.join("run.command"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(dir.join("server"), b"\xcf\xfa\xed\xfe\0\0\0\0").unwrap();
        let at = |name: &str| dir.join(name);
        assert_eq!(find(&[at("shot.png")]), Some((at("shot.png"), Action::Open)));
        assert_eq!(find(&[at("run.command")]), Some((at("run.command"), Action::Text)), "脚本只当文字打开");
        assert_eq!(find(&[at("server")]), Some((at("server"), Action::Reveal)));
        assert_eq!(find(&[at("Tool.app")]), Some((at("Tool.app"), Action::Reveal)), "应用不运行");
        assert_eq!(find(std::slice::from_ref(&dir)), Some((dir.clone(), Action::Open)), "文件夹在访达里打开");
        // 命名管道：不去读（读了会一直等），只在访达里选中
        assert!(std::process::Command::new("/usr/bin/mkfifo").arg(at("pipe")).status().unwrap().success());
        assert_eq!(find(&[at("pipe")]), Some((at("pipe"), Action::Reveal)));
        // 照写的不存在，去掉行号的存在
        let candidates = candidates("run.command:12", None, Some(&dir));
        assert_eq!(find(&candidates), Some((at("run.command"), Action::Text)));
        assert_eq!(find(&[at("missing.txt")]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
