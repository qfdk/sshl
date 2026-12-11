//! 检查更新。有新版本时提示框里点「更新并重启」：SSHL 自己下载、核对、换掉 SSHL.app，再重新打开（用户 2026-11-30 选的，
//! 取代 11-21 的「直接弹一框让他们去 GitHub 去下载」）；几步怎么做、怎么核对见 `install.rs`。自己更新不了时
//! （开发版、ad-hoc 签名的包、不在 .app 里跑）和更新失败时照旧给 GitHub 的发布页。不自动下载：点了才下。
//!
//! 查的是 GitHub Releases 的 latest（只有正式版，没有草稿和预发布），用系统自带的 curl 在单独的线程上请求：
//! 为一次请求引入一整套 HTTP / TLS 依赖不值；curl 也照用户的代理环境变量走。
//!
//! 自动：打开 SSHL 时查一次（用户：「打开的时候检查不就好了」）——启动，和关窗口后从程序坞点开（进程常驻，这也是打开）；
//! 窗口出来两秒后在后台查，不在启动路径上；来回点开时离上次自动检查不满一小时不再查。查到新版本时窗口在前台就直接弹，
//! 不在前台（打开后马上切走了）先记着，等切回 SSHL（窗口变成激活）时再弹：不在打开的那一刻之外抢焦点
//! （终端里正敲着命令、输着 sudo 密码时弹框会抢走焦点，回车按到「前往下载」上）。
//! 手动：菜单栏「SSHL → 检查更新…」，马上显示结果（有新版本、已是最新、查不到）。
//! 「以后再说」= 这个版本不再自动提醒（`settings.skipped_update`），手动检查照样显示；更新的版本出来照常提醒。
//! 「更新并重启」先在提示框里说清楚开着的标签会关闭（同 ⌘Q 的确认），点了就不再问第二次（框排队的工夫又多开了标签的话
//! 补问一句，见 `told_too_few`）；进度框里能取消，
//! 换包之前取消什么都不动。
//! 打开时的检查可以在设置 →「关于」里关掉（`settings.auto_check_updates`），那一页也有「检查更新」按钮。

mod install;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use gpui::{App, Global, Window};

use crate::prompts::{self, Options};
use crate::settings;

/// 最新的正式版。
const LATEST: &str = "https://api.github.com/repos/qfdk/sshl/releases/latest";
/// 只打开这个仓库的发布页：接口返回别的地址一律不开。
const RELEASES_PAGE: &str = "https://github.com/qfdk/sshl/releases/";
/// 打开后多久自动检查：窗口已经出来了，不在启动路径上。
const AFTER_OPEN: Duration = Duration::from_secs(2);
/// 两次自动检查至少隔这么久：关窗口后从程序坞点开也算打开，来回点不反复请求 GitHub。
const MIN_GAP: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// 原样的 tag（`v0.7.6`），提示框里显示、「以后再说」时记下来。
    pub tag: String,
    pub version: Version,
    /// 发布页。
    pub url: String,
    /// 给 macOS 的包（「更新并重启」下载它）；发布里没有就只能去发布页。
    pub asset: Option<install::Asset>,
}

pub type Version = (u64, u64, u64);

/// `v0.7.6` / `0.7.6` / `v1.2`（补成 1.2.0）。带后缀的（`0.8.0-rc.1`）和别的写法不认。
pub fn parse_version(tag: &str) -> Option<Version> {
    let tag = tag.trim();
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    let patch = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// GitHub 接口返回的 latest：草稿、预发布、版本号认不出、发布页不是这个仓库的，都不算。
pub fn parse_latest(json: &str) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    if value["draft"].as_bool() == Some(true) || value["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = value["tag_name"].as_str()?;
    let version = parse_version(tag)?;
    let url = value["html_url"].as_str().filter(|url| url.starts_with(RELEASES_PAGE))?;
    let asset = install::pick_asset(&value["assets"], tag);
    Some(Release { tag: tag.to_string(), version, url: url.to_string(), asset })
}

/// 比现在用的新（按数字比，0.7.10 比 0.7.9 新）。
pub fn is_newer(release: &Release, current: &str) -> bool {
    parse_version(current).is_some_and(|current| release.version > current)
}

/// 这次打开要不要自动检查：第一次打开，或者离上次自动检查满 [`MIN_GAP`]。
pub fn due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= MIN_GAP)
}

/// 一次检查的结果。设置 →「关于」的状态行照它写（「当前版本 0.7.5 · 已是最新版本」）。
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    UpToDate,
    Newer(Release),
    Failed(String),
}

pub fn outcome(result: Result<Release, String>, current: &str) -> Outcome {
    match result {
        Ok(release) if is_newer(&release, current) => Outcome::Newer(release),
        Ok(_) => Outcome::UpToDate,
        Err(error) => Outcome::Failed(error),
    }
}

/// 「复制版本信息」：报问题时贴出来的一行，`SSHL 0.7.5 · macOS 26.1 · aarch64`。点的时候才问系统版本（sw_vers，十几毫秒）。
pub fn version_info() -> String {
    let macos = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| "?".into());
    format!("SSHL {} · macOS {macos} · {}", current_version(), std::env::consts::ARCH)
}

/// 自动检查查到的这个版本要不要提醒：比现在的新，而且没点过「以后再说」。
pub fn worth_announcing(release: &Release, current: &str, skipped: &str) -> bool {
    is_newer(release, current) && release.tag != skipped
}

/// 现在用的版本。开发版可以用 `SSHL_DEV_VERSION=0.7.0` 假装是旧版本，看「有新版本」的提示框。
pub fn current_version() -> String {
    #[cfg(any(debug_assertions, feature = "devhook"))]
    if let Ok(version) = std::env::var("SSHL_DEV_VERSION") {
        return version;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

fn fetch_blocking(current: &str) -> Result<Release, String> {
    let output = std::process::Command::new("/usr/bin/curl")
        .args(["--silent", "--show-error", "--fail", "--location", "--max-time", "15"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .args(["--user-agent", &format!("SSHL/{current}"), LATEST])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let release = parse_latest(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| tr!("GitHub 返回的内容和预期的不一样").to_string())?;
    // 能不能自己更新要跑一次 codesign：在这个线程上先问好，界面上显示「更新并重启」时就不用等
    install::self_updatable();
    Ok(release)
}

/// 在单独的线程上请求（最多 15 秒），不占界面线程和后端的 tokio 线程。
async fn fetch(current: String) -> Result<Release, String> {
    let (reply, answer) = oneshot::channel();
    std::thread::Builder::new()
        .name("sshl-update".into())
        .spawn(move || {
            let _ = reply.send(fetch_blocking(&current));
        })
        .map_err(|error| error.to_string())?;
    answer.await.map_err(|_| tr!("检查更新的线程没有回音").to_string())?
}

#[derive(Default)]
struct UpdateState {
    /// 自动检查查到、还没弹出来的新版本（打开后马上切走了，等窗口下次激活）。
    pending: Option<Release>,
    /// 正在手动检查：连点菜单不重复请求。
    checking: bool,
    /// 上次自动检查的时候（见 [`due`]）。
    last_auto: Option<Instant>,
    /// 这次运行里最近一次检查的结果（自动的失败不记：没网时状态行别冒出一句报错）。
    last: Option<Outcome>,
    /// 正在「更新并重启」：连点不重复开始。
    installing: bool,
}

impl Global for UpdateState {}

/// 启动时调一次（窗口出来之后）：记下状态，做这次打开的自动检查。
pub fn init(cx: &mut App) {
    cx.set_global(UpdateState::default());
    check_on_open(cx);
}

/// 打开 SSHL 时（启动、从程序坞点开）自动检查一次。设置里关掉了、开发构建、开着测试口（自动化测试一遍遍起进程）时不查，
/// 手动检查照样能用。查不到（没网、GitHub 限流）不出声，下次打开再查。
pub fn check_on_open(cx: &mut App) {
    if cfg!(debug_assertions) || crate::test_hook_on() || !cx.has_global::<UpdateState>() {
        return;
    }
    if !settings::get(cx).auto_check_updates {
        return;
    }
    let now = Instant::now();
    let state = cx.global_mut::<UpdateState>();
    if !due(state.last_auto, now) {
        return;
    }
    state.last_auto = Some(now);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(AFTER_OPEN).await;
        let current = current_version();
        let Ok(release) = fetch(current.clone()).await else { return };
        cx.update(|cx| {
            cx.global_mut::<UpdateState>().last = Some(outcome(Ok(release.clone()), &current));
            cx.refresh_windows();
            if !worth_announcing(&release, &current, &settings::get(cx).skipped_update) {
                return;
            }
            // 窗口在前台（刚打开）：直接弹；打开后马上切走了：等切回来
            let shown = cx.windows().first().copied().and_then(|window| {
                window
                    .update(cx, |_, window, cx| {
                        let active = window.is_window_active();
                        if active {
                            let tabs = crate::workspace::tab_count(window, cx);
                            announce(release.clone(), tabs, window, cx);
                        }
                        active
                    })
                    .ok()
            });
            if shown != Some(true) {
                cx.global_mut::<UpdateState>().pending = Some(release);
            }
        });
    })
    .detach();
}

/// 窗口变成激活时（工作区里调，`tabs` 是它开着的标签数：这时工作区正在更新，不能再去读它）：自动检查查到的新版本这时候弹。
pub fn show_pending(tabs: usize, window: &mut Window, cx: &mut App) {
    if let Some(release) = cx.global_mut::<UpdateState>().pending.take() {
        announce(release, tabs, window, cx);
    }
}

/// 正在手动检查（设置 →「关于」的按钮这时写「检查中…」）。
pub fn is_checking(cx: &App) -> bool {
    cx.global::<UpdateState>().checking
}

/// 正在「更新并重启」（设置 →「关于」的更新那一段这时写「更新中…」）。
pub fn is_installing(cx: &App) -> bool {
    cx.global::<UpdateState>().installing
}

/// 这个新版本能不能「更新并重启」：发布里有给 macOS 的包，这个 SSHL 也能自己更新（见 `install::self_updatable`）。
/// 不能的话只能去发布页下载。
pub fn can_install(release: &Release) -> bool {
    release.asset.is_some() && install::self_updatable().is_some()
}

/// 这次运行里最近一次检查的结果，还没查过是 None。
pub fn last_outcome(cx: &App) -> Option<Outcome> {
    cx.global::<UpdateState>().last.clone()
}

/// 手动检查的结果怎么告诉用户。
#[derive(Clone, Copy, PartialEq)]
pub enum Report {
    /// 菜单栏「检查更新…」：弹框（有新版本、已是最新、查不到）。
    Prompt,
    /// 设置 →「关于」的按钮：写在那一页的状态行上，不弹框。
    Inline,
}

/// 马上查。结果记下来（[`last_outcome`]），按 `report` 弹框或只刷新界面。
pub fn check_now(window: &mut Window, cx: &mut App, report: Report) {
    if std::mem::replace(&mut cx.global_mut::<UpdateState>().checking, true) {
        return;
    }
    cx.refresh_windows();
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let current = current_version();
        let result = outcome(fetch(current.clone()).await, &current);
        cx.update(|cx| {
            let state = cx.global_mut::<UpdateState>();
            state.checking = false;
            state.pending = None;
            state.last = Some(result.clone());
            cx.refresh_windows();
        });
        if report == Report::Inline {
            return;
        }
        let _ = window_handle.update(cx, |_, window, cx| {
            // 窗口可能最小化或藏起来了：拿出来，不然提示框在看不见的地方
            window.activate_window();
            match result {
                Outcome::Newer(release) => {
                    let tabs = crate::workspace::tab_count(window, cx);
                    announce(release, tabs, window, cx)
                }
                Outcome::UpToDate => prompts::alert_later(
                    window,
                    cx,
                    Options::new(tr!("已是最新版本")).message(tr!("SSHL v{} 是目前最新的版本。", current)),
                ),
                Outcome::Failed(error) => prompts::alert_later(window, cx, Options::new(tr!("检查更新失败")).message(error)),
            }
        });
    })
    .detach();
}

/// 「SSHL v0.7.6 发布了」：更新并重启 = 自己下载、换掉、重新打开（[`install`]）；自己更新不了时是前往下载 = 打开发布页；
/// 以后再说（和 Esc）= 这个版本不再自动提醒。`tabs` 是开着的标签数（重启时会关掉）。
fn announce(release: Release, tabs: usize, window: &mut Window, cx: &mut App) {
    let installable = can_install(&release);
    let options = if installable {
        // 开着标签时同 ⌘Q 的确认说清楚：点了就不再问第二次
        Options::new(tr!("SSHL {} 发布了", release.tag)).message(restart_message(tabs)).confirm(tr!("更新并重启"))
    } else {
        Options::new(tr!("SSHL {} 发布了", release.tag))
            .message(tr!("你现在用的是 v{}。到 GitHub 下载新版本，替换「应用程序」里的 SSHL 就行。", current_version()))
            .confirm(tr!("前往下载"))
    }
    .cancel(tr!("以后再说"));
    let answer = prompts::confirm(window, cx, options);
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let go = answer.await.unwrap_or(false);
        if !go {
            cx.update(|cx| settings::update(cx, |s| s.skipped_update = release.tag.clone()));
        } else if installable {
            let _ = window_handle.update(cx, |_, window, cx| {
                if told_too_few(tabs, crate::workspace::tab_count(window, cx)) {
                    install_asking(release, window, cx);
                } else {
                    install(release, window, cx);
                }
            });
        } else {
            cx.update(|cx| cx.open_url(&release.url));
        }
    })
    .detach();
}

/// 「更新并重启」会做什么；开着标签时同 ⌘Q 的确认，说清楚会关掉几个、会话会断开。
fn restart_message(tabs: usize) -> String {
    match tabs {
        0 => tr!("你现在用的是 v{}。「更新并重启」会下载新版本、换掉 SSHL.app，再重新打开 SSHL。", current_version()),
        tabs => tr!(
            "你现在用的是 v{0}。「更新并重启」会下载新版本、换掉 SSHL.app，再重新打开 SSHL；开着的 {1} 个标签会关闭，连着的会话会断开。",
            current_version(),
            tabs
        ),
    }
}

/// 新版本的提示框是按排队时的标签数写的，点「更新并重启」时开着的比那时多：框里没提到的标签也会被关掉，再问一句
/// （[`install_asking`]）。框可能排在别的框后面好一会儿：没开标签时连一台新主机，提示框排在主机密钥确认后面，
/// 「信任」之后会话开了，更新框照旧说「会重新打开 SSHL」，点了就退出，那个会话没提醒就断了。
fn told_too_few(told: usize, now: usize) -> bool {
    now > told
}

/// 点了「更新并重启」要不要先问：会退出重开（能自己更新）而且开着标签。没开标签、只是去发布页下载，都不会丢东西。
fn asks_before_restart(tabs: usize, installable: bool) -> bool {
    installable && tabs > 0
}

/// 设置 →「关于」的更新那一段点了「更新并重启」：开着标签时先问一句（同新版本的提示框，说清楚会关掉几个标签），
/// 不然直接更新。以前直接开始，换好包就退出，开着的会话不声不响全断了。
pub fn install_asking(release: Release, window: &mut Window, cx: &mut App) {
    let tabs = crate::workspace::tab_count(window, cx);
    if !asks_before_restart(tabs, can_install(&release)) {
        return install(release, window, cx);
    }
    let options = Options::new(tr!("SSHL {} 发布了", release.tag)).message(restart_message(tabs)).confirm(tr!("更新并重启"));
    let answer = prompts::confirm(window, cx, options);
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        if answer.await.unwrap_or(false) {
            let _ = window_handle.update(cx, |_, window, cx| install(release, window, cx));
        }
    })
    .detach();
}

/// 「更新并重启」：进度框里下载、核对、换掉 SSHL.app（`install::run`，在单独的线程上），成功就退出、由小脚本打开新版
/// （开着的会话随之断开，提示框里说过了）。取消、失败都不动现在的 SSHL；失败时说原因，可以去发布页下载。
/// 自己更新不了时直接打开发布页。
fn install(release: Release, window: &mut Window, cx: &mut App) {
    let (Some(asset), Some(target)) = (release.asset.clone(), install::self_updatable()) else {
        cx.open_url(&release.url);
        return;
    };
    // 编辑器里还有改过没保存的文件：重启会把它们丢掉，先存或关掉再更新
    let unsaved = crate::workspace::unsaved_files(window, cx);
    if unsaved > 0 {
        let options = Options::new(tr!("有 {} 个文件还没保存", unsaved)).message(tr!("更新会重新打开 SSHL。先保存或关掉编辑器里改过的文件，再更新。"));
        prompts::alert_later(window, cx, options);
        return;
    }
    if std::mem::replace(&mut cx.global_mut::<UpdateState>().installing, true) {
        return;
    }
    cx.refresh_windows();
    let (progress, cancelled) = prompts::progress(window, cx, Options::new(tr!("正在更新到 {}", release.tag)).message(tr!("正在下载…")));
    let cancel = Arc::new(AtomicBool::new(false));
    let (steps, mut step_rx) = mpsc::unbounded();
    let (done, result) = oneshot::channel();
    let version = release.version;
    let worker = {
        let cancel = cancel.clone();
        let asset = asset.clone();
        std::thread::Builder::new().name("sshl-install".into()).spawn(move || {
            let outcome = install::run(target, &asset, version, &cancel, &|step| {
                let _ = steps.unbounded_send(step);
            });
            let _ = done.send(outcome);
        })
    };
    if let Err(error) = worker {
        prompts::progress_close(window, cx, progress);
        cx.global_mut::<UpdateState>().installing = false;
        failed(release, error.to_string(), window, cx);
        return;
    }
    // 进度框里点了取消（或 Esc）：下一步之前停，下载中途杀掉 curl。框是我们自己关的话这里收到的是「发送端没了」，不算取消
    cx.spawn(async move |_| {
        if cancelled.await.is_ok() {
            cancel.store(true, Ordering::SeqCst);
        }
    })
    .detach();
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        while let Some(step) = step_rx.next().await {
            let message = match step {
                install::Step::Download(bytes) => tr!(
                    "正在下载 {}%（{} / {}）",
                    (bytes.min(asset.size) * 100 / asset.size.max(1)),
                    crate::system_panel::format_bytes(bytes),
                    crate::system_panel::format_bytes(asset.size)
                ),
                install::Step::Verify => tr!("正在核对签名…").to_string(),
                install::Step::Install => tr!("正在安装…").to_string(),
            };
            let fraction = match step {
                install::Step::Download(bytes) => Some(bytes.min(asset.size) as f32 / asset.size.max(1) as f32),
                _ => None,
            };
            // 开始换包就不能取消了（换到一半停下才麻烦）
            let cancellable = step != install::Step::Install;
            cx.update(|cx| prompts::progress_set(cx, progress, message.into(), fraction, cancellable));
        }
        let outcome = result.await.unwrap_or_else(|_| Err(install::Failure::Error(tr!("更新的线程没有回音").into())));
        let _ = window_handle.update(cx, |_, window, cx| {
            if outcome.is_ok() {
                // 换好了：退出，小脚本等这个进程退出后打开新版。连小脚本都起不来的话新版本已经装好，退出再打开就是新版
                match install::relaunch_after_exit(&target.app) {
                    Ok(()) => cx.quit(),
                    Err(error) => {
                        prompts::progress_close(window, cx, progress);
                        cx.global_mut::<UpdateState>().installing = false;
                        prompts::alert_later(
                            window,
                            cx,
                            Options::new(tr!("新版本已经装好")).message(tr!("没能自动重新打开 SSHL（{}）。退出再打开 SSHL 就是新版本。", error)),
                        );
                    }
                }
                return;
            }
            prompts::progress_close(window, cx, progress);
            cx.global_mut::<UpdateState>().installing = false;
            cx.refresh_windows();
            if let Err(install::Failure::Error(error)) = outcome {
                failed(release, error, window, cx);
            }
        });
    })
    .detach();
}

/// 更新失败：说原因，可以去发布页手动下载。
fn failed(release: Release, error: String, window: &mut Window, cx: &mut App) {
    let options = Options::new(tr!("更新失败")).message(error).confirm(tr!("前往下载")).cancel(tr!("关闭"));
    let answer = prompts::confirm(window, cx, options);
    cx.spawn(async move |cx| {
        if answer.await.unwrap_or(false) {
            cx.update(|cx| cx.open_url(&release.url));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> Release {
        Release { tag: tag.into(), version: parse_version(tag).unwrap(), url: format!("{RELEASES_PAGE}tag/{tag}"), asset: None }
    }

    #[test]
    fn versions_are_read_from_tags() {
        assert_eq!(parse_version("v0.7.6"), Some((0, 7, 6)));
        assert_eq!(parse_version("0.7.6"), Some((0, 7, 6)));
        assert_eq!(parse_version(" v1.2 "), Some((1, 2, 0)));
        assert_eq!(parse_version("v2"), Some((2, 0, 0)));
        for odd in ["v0.8.0-rc.1", "nightly", "", "v", "v1.2.3.4", "v1..2"] {
            assert_eq!(parse_version(odd), None, "{odd}");
        }
    }

    /// 按数字比，不按字符串：0.7.10 比 0.7.9 新。同一个版本、旧的版本都不算新。
    #[test]
    fn newer_compares_numbers() {
        assert!(is_newer(&release("v0.7.10"), "0.7.9"));
        assert!(is_newer(&release("v0.8.0"), "0.7.5"));
        assert!(is_newer(&release("v1.0.0"), "0.99.99"));
        assert!(!is_newer(&release("v0.7.5"), "0.7.5"));
        assert!(!is_newer(&release("v0.7.4"), "0.7.5"));
        assert!(!is_newer(&release("v0.7.6"), "garbage"), "认不出现在的版本：不提醒");
    }

    /// 打开时自动检查：第一次打开要查；之后（关窗口后从程序坞点开）离上次自动检查满一小时才再查。
    #[test]
    fn opening_again_soon_does_not_check_again() {
        let now = Instant::now();
        assert!(due(None, now));
        assert!(!due(Some(now), now));
        assert!(!due(now.checked_sub(Duration::from_secs(59 * 60)), now));
        assert!(due(now.checked_sub(Duration::from_secs(61 * 60)), now));
    }

    /// 检查的结果（「关于」页的状态行照它写）：比现在新的是新版本，一样或更旧的是已是最新，请求失败带原因。
    #[test]
    fn a_check_ends_in_one_of_three_outcomes() {
        assert_eq!(outcome(Ok(release("v0.7.6")), "0.7.5"), Outcome::Newer(release("v0.7.6")));
        assert_eq!(outcome(Ok(release("v0.7.5")), "0.7.5"), Outcome::UpToDate);
        assert_eq!(outcome(Ok(release("v0.7.4")), "0.7.5"), Outcome::UpToDate);
        assert_eq!(outcome(Err("curl: (6) Could not resolve host".into()), "0.7.5"), Outcome::Failed("curl: (6) Could not resolve host".into()));
    }

    /// 自动检查：点过「以后再说」的版本不再提醒，更新的版本出来照常提醒。
    #[test]
    fn a_skipped_version_is_not_announced_again() {
        assert!(worth_announcing(&release("v0.7.6"), "0.7.5", ""));
        assert!(!worth_announcing(&release("v0.7.6"), "0.7.5", "v0.7.6"));
        assert!(worth_announcing(&release("v0.7.7"), "0.7.5", "v0.7.6"));
        assert!(!worth_announcing(&release("v0.7.5"), "0.7.5", ""));
    }

    /// 设置 →「关于」里点「更新并重启」：开着标签时先问（换好包就退出，会话全断），同新版本提示框的说法；
    /// 没开标签、或者只是去发布页下载（不退出），直接做。
    #[test]
    fn restarting_to_update_asks_first_when_tabs_are_open() {
        assert!(asks_before_restart(3, true));
        assert!(!asks_before_restart(0, true), "没开标签：直接更新");
        assert!(!asks_before_restart(3, false), "只是打开发布页：不退出，不用问");
        assert!(restart_message(3).contains("开着的 3 个标签会关闭"));
        assert!(!restart_message(0).contains("标签"));
    }

    /// 新版本的提示框排在别的框后面时，标签数是排队时数的：点「更新并重启」时多开了标签（从没有到有），再问一句；
    /// 一样多或者少了（关掉了几个），框里说的已经够了，不再问。
    #[test]
    fn restarting_asks_again_when_tabs_were_opened_after_the_prompt_was_queued() {
        assert!(told_too_few(0, 1));
        assert!(told_too_few(2, 3));
        assert!(!told_too_few(2, 2));
        assert!(!told_too_few(3, 1));
        assert!(!told_too_few(0, 0));
    }

    /// GitHub 接口的返回（截取有用的几项）：只认正式版、认得出的版本号、这个仓库的发布页。
    #[test]
    fn the_latest_release_is_read_from_the_api() {
        let json = r#"{"tag_name":"v0.7.6","name":"v0.7.6","draft":false,"prerelease":false,
            "html_url":"https://github.com/qfdk/sshl/releases/tag/v0.7.6","assets":[]}"#;
        assert_eq!(
            parse_latest(json),
            Some(Release { tag: "v0.7.6".into(), version: (0, 7, 6), url: "https://github.com/qfdk/sshl/releases/tag/v0.7.6".into(), asset: None })
        );
        let with_zip = json.replace(
            r#""assets":[]"#,
            r#""assets":[{"name":"SSHL-v0.7.6-macos.zip","size":12345,"browser_download_url":"https://github.com/qfdk/sshl/releases/download/v0.7.6/SSHL-v0.7.6-macos.zip"}]"#,
        );
        assert_eq!(
            parse_latest(&with_zip).and_then(|release| release.asset),
            Some(install::Asset { url: "https://github.com/qfdk/sshl/releases/download/v0.7.6/SSHL-v0.7.6-macos.zip".into(), size: 12345 }),
            "「更新并重启」下载的包"
        );
        let with = |field: &str, value: &str| json.replace(field, value);
        assert_eq!(parse_latest(&with(r#""draft":false"#, r#""draft":true"#)), None);
        assert_eq!(parse_latest(&with(r#""prerelease":false"#, r#""prerelease":true"#)), None);
        assert_eq!(parse_latest(&with(r#""tag_name":"v0.7.6""#, r#""tag_name":"latest-build""#)), None);
        assert_eq!(parse_latest(&with("https://github.com/qfdk/sshl/releases/tag/v0.7.6", "https://evil.example/sshl.zip")), None, "只开本仓库的发布页");
        assert_eq!(parse_latest(r#"{"message":"API rate limit exceeded"}"#), None);
        assert_eq!(parse_latest("<html>"), None);
    }
}
