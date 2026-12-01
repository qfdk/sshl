//! 一键更新的几步（用户 2026-11-30 选的「更新并重启」，取代 11-21 的「只给发布页」）：
//! 下载发布里的 zip → 看一遍 zip 里的条目 → 解压 → 核对签名和版本 → 原地换掉 SSHL.app → 退出后由一个小脚本打开新版。
//! 用到 curl、ditto、codesign，都会阻塞：在单独的线程上跑（`update::install`）。
//!
//! 核对：新包要过 `codesign --verify --deep --strict`，并满足「Apple 签发的证书链、包名 me.qfdk.sshl、
//! 和正在运行的这个同一个开发者（Team ID）」（[`requirement`]）；版本号要正是这次要装的那个（防止被换成旧版本）。
//! 正在运行的这个没有开发者签名（ad-hoc 的开发包）就不自己更新，照旧给发布页。curl 下载的文件不带隔离属性，
//! 系统打开时不会再查一遍，所以这一步不能省。解压在核对之前，所以先看 zip 里的条目（[`entries_ok`]）：
//! 只能是 SSHL.app 下面的普通文件和目录，没有绝对路径、`..`、符号链接。这一步照的是 zipinfo 列出来的文字，骗得过
//! （解压按的是每个条目自己头上记的名字，zipinfo 列的是目录里的；建档系统写成 FAT 的条目不显示权限位），
//! 所以解完再按文件系统看一遍（[`only_files_and_dirs`]）。ditto 自己把条目限制在目标目录里，解出来的链接它也不顺着往外写。
//!
//! 换包（[`replace`]）：新的先拷到 SSHL.app 所在的目录里（同一个卷上改名才是原子的），旧的改名让开、新的改名就位，
//! 再删掉旧的；中途失败把旧的放回去。正在运行的进程不受影响（它的可执行文件还开着，按 inode 读）。
//! 目录写不进去（/Applications 里的 SSHL 归别的管理员）时用系统的授权框要管理员密码，同 `launchers::install_cli`。

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use super::Version;

const BUNDLE_ID: &str = "me.qfdk.sshl";
/// 只从这个仓库的发布下载。
const DOWNLOADS: &str = "https://github.com/qfdk/sshl/releases/download/";

/// 发布里给 macOS 的包。
#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub url: String,
    /// 字节数（GitHub 接口给的）：下载进度按它算，下完也要对得上。
    pub size: u64,
}

/// 从 GitHub 接口返回的 `assets` 里挑出 release.sh 打的 `SSHL-v<版本>-macos.zip`。
/// 地址必须正是本仓库这个版本的下载地址，别的一律不要。
pub fn pick_asset(assets: &serde_json::Value, tag: &str) -> Option<Asset> {
    let name = format!("SSHL-v{}-macos.zip", tag.trim().trim_start_matches('v'));
    let expected = format!("{DOWNLOADS}{tag}/{name}");
    assets.as_array()?.iter().find_map(|asset| {
        let url = asset["browser_download_url"].as_str()?;
        let size = asset["size"].as_u64().filter(|size| *size > 0)?;
        (asset["name"].as_str()? == name && url == expected).then(|| Asset { url: url.to_string(), size })
    })
}

/// 能自己更新的 SSHL：在哪个 .app 里跑，签名的 Team ID 是什么。
#[derive(Debug)]
pub struct Updatable {
    pub app: PathBuf,
    pub team: String,
}

/// 能不能自己更新：在一个 .app 里跑（不是系统隔离出来的只读副本 App Translocation），而且有开发者签名。
/// 第一次问要跑一次 codesign（几十毫秒），之后记着：检查更新的线程上先问一次（`update::fetch`），界面线程上再问就不等了。
pub fn self_updatable() -> Option<&'static Updatable> {
    static ANSWER: OnceLock<Option<Updatable>> = OnceLock::new();
    ANSWER
        .get_or_init(|| {
            let app = crate::launchers::bundle()?;
            if crate::launchers::translocated(&app) {
                return None;
            }
            let team = team_id(&app)?;
            Some(Updatable { app, team })
        })
        .as_ref()
}

/// 这个包签名的 Team ID（`codesign -dv` 的 TeamIdentifier）；ad-hoc 签名、没签名时是 None。
fn team_id(app: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/codesign").args(["-dv", "--verbose=2"]).arg(app).output().ok()?;
    parse_team_id(&String::from_utf8_lossy(&output.stderr))
}

fn parse_team_id(text: &str) -> Option<String> {
    let id = text.lines().find_map(|line| line.strip_prefix("TeamIdentifier="))?.trim();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_string())
}

/// 新包的签名要求：Apple 签发的证书链（Developer ID），包名是 SSHL，证书是同一个开发者的。
/// Team ID 只有字母数字（[`parse_team_id`]），拼进去不会改变要求的意思。
fn requirement(team: &str) -> String {
    format!("=anchor apple generic and identifier \"{BUNDLE_ID}\" and certificate leaf[subject.OU] = \"{team}\"")
}

/// 进行到哪一步（进度框上写）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// 已经下载的字节数。
    Download(u64),
    Verify,
    Install,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    /// 用户点了取消：什么都没换。
    Cancelled,
    Error(String),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Failure::Error(error)
    }
}

/// 整个过程：下载、看条目、解压、核对，再把 `target.app` 换成新版本。`cancel` 置上就在下一步之前停
/// （下载中途杀掉 curl）；开始换包之后不再理会，换到一半停下才麻烦。下载、解压的东西都在缓存目录里，结束就删。
pub fn run(target: &Updatable, asset: &Asset, version: Version, cancel: &AtomicBool, report: &dyn Fn(Step)) -> Result<(), Failure> {
    let work = work_dir().map_err(|error| error.to_string())?;
    let result = (|| {
        let zip = work.join("SSHL.zip");
        download(&asset.url, &zip, cancel, &|bytes| report(Step::Download(bytes)))?;
        let got = std::fs::metadata(&zip).map(|meta| meta.len()).unwrap_or(0);
        if got != asset.size {
            return Err(Failure::Error(tr!("下载的文件大小不对（{} / {} 字节）", got, asset.size)));
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(Failure::Cancelled);
        }
        report(Step::Verify);
        check_entries(&zip)?;
        let new = unpack(&zip, &work.join("new"))?;
        verify(&new, &target.team, version)?;
        if cancel.load(Ordering::SeqCst) {
            return Err(Failure::Cancelled);
        }
        report(Step::Install);
        if let Err(error) = carry_custom_icon(&target.app, &new) {
            tracing::warn!("custom icon not carried over: {error}");
        }
        replace(&target.app, &new)?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    if let Some(root) = work.parent() {
        let _ = std::fs::remove_dir(root);
    }
    result
}

/// `~/Library/Caches/SSHL/update/<时间>`（只有自己能进）；上次留下的先清掉。
fn work_dir() -> io::Result<PathBuf> {
    let root = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("SSHL").join("update");
    let _ = std::fs::remove_dir_all(&root);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let dir = root.join(format!("{stamp:x}"));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

/// 用系统的 curl 下载（照用户的代理环境变量走，同检查更新）。只走 https，跳转也是；太慢（30 秒不到 1KB/s）算失败。
/// 每隔一会儿报一次下了多少；`cancel` 置上就杀掉 curl。
fn download(url: &str, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Result<(), Failure> {
    let mut child = Command::new("/usr/bin/curl")
        .args(["--silent", "--show-error", "--fail", "--location", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--speed-limit", "1024", "--speed-time", "30"])
        .args(["--user-agent", &format!("SSHL/{}", super::current_version())])
        .arg("--output")
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::Cancelled);
        }
        if child.try_wait().map_err(|error| error.to_string())?.is_some() {
            break;
        }
        progress(std::fs::metadata(dest).map(|meta| meta.len()).unwrap_or(0));
        std::thread::sleep(Duration::from_millis(100));
    }
    let output = child.wait_with_output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(Failure::Error(String::from_utf8_lossy(&output.stderr).trim().to_string()));
    }
    Ok(())
}

/// 解压之前看一遍 zip 里有什么（`zipinfo -1` 列名字，`zipinfo` 默认格式每行开头是 Unix 权限位）。
fn check_entries(zip: &Path) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let output = Command::new("/usr/bin/zipinfo").args(args).arg(zip).output().map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(tr!("解压失败：{}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    entries_ok(&run(&["-1"])?, &run(&[])?)
}

/// 只能是 SSHL.app 下面的普通文件和目录：没有绝对路径、没有 `..`，没有符号链接（解压时顺着它能写到别处），
/// 也不能是空的。`names` 是 `zipinfo -1` 的输出，`listing` 是 `zipinfo` 默认格式的（头尾两行是摘要）。
fn entries_ok(names: &str, listing: &str) -> Result<(), String> {
    let mut count = 0;
    for name in names.lines().filter(|line| !line.is_empty()) {
        count += 1;
        let inside = name == "SSHL.app/" || name.starts_with("SSHL.app/");
        if !inside || name.split('/').any(|part| part == "..") {
            return Err(tr!("安装包里有不该有的东西：{}", name));
        }
    }
    if count == 0 {
        return Err(tr!("安装包是空的").into());
    }
    for line in listing.lines() {
        let Some(mode) = line.split_whitespace().next().filter(|mode| mode.len() == 10) else { continue };
        let kind = mode.as_bytes()[0];
        if !b"-dlbcps".contains(&kind) || !mode[1..].bytes().all(|b| b"rwxsStT-".contains(&b)) {
            continue;
        }
        if kind != b'-' && kind != b'd' {
            return Err(tr!("安装包里有不该有的东西：{}", line.trim()));
        }
    }
    Ok(())
}

/// 解压到 `dir`，返回里面的 SSHL.app。
fn unpack(zip: &Path, dir: &Path) -> Result<PathBuf, String> {
    let output = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(dir).output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(tr!("解压失败：{}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    only_files_and_dirs(dir, dir)?;
    let app = dir.join("SSHL.app");
    if !app.join("Contents/MacOS/sshl").is_file() {
        return Err(tr!("安装包里没有 SSHL.app").into());
    }
    Ok(app)
}

/// 解出来的只能是普通文件和目录（不顺着链接走）。
fn only_files_and_dirs(root: &Path, dir: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let kind = entry.file_type().map_err(|error| error.to_string())?;
        if kind.is_dir() {
            only_files_and_dirs(root, &entry.path())?;
        } else if !kind.is_file() {
            let path = entry.path();
            return Err(tr!("安装包里有不该有的东西：{}", path.strip_prefix(root).unwrap_or(&path).display()));
        }
    }
    Ok(())
}

/// 签名对得上（[`requirement`]）、版本号正是要装的那个。
fn verify(app: &Path, team: &str, version: Version) -> Result<(), String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R"])
        .arg(requirement(team))
        .arg(app)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(tr!("新版本的签名核对不上，没有安装：{}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    let shown = bundle_version(app).ok_or_else(|| tr!("读不到新版本的版本号").to_string())?;
    if super::parse_version(&shown) != Some(version) {
        let (major, minor, patch) = version;
        return Err(tr!("下载到的是 {}，不是 {}", shown, format!("{major}.{minor}.{patch}")));
    }
    Ok(())
}

fn bundle_version(app: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .ok()?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !version.is_empty()).then_some(version)
}

/// 把 `current`（正在运行的 SSHL.app）换成 `new`。见模块说明。
fn replace(current: &Path, new: &Path) -> Result<(), String> {
    let parent = current.parent().ok_or_else(|| tr!("换不掉 SSHL.app：{}", current.display()).to_string())?;
    let name = current.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let staged = parent.join(format!(".{name}.update-{stamp:x}"));
    let old = parent.join(format!(".{name}.old-{stamp:x}"));
    if !writable(parent) {
        return replace_as_admin(current, new, &staged, &old);
    }
    let failed = |error: &dyn std::fmt::Display| tr!("换不掉 SSHL.app：{}", error).to_string();
    let copy = Command::new("/usr/bin/ditto").arg(new).arg(&staged).output().map_err(|error| failed(&error))?;
    if !copy.status.success() {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(failed(&String::from_utf8_lossy(&copy.stderr).trim()));
    }
    if let Err(error) = std::fs::rename(current, &old) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(failed(&error));
    }
    if let Err(error) = std::fs::rename(&staged, current) {
        let _ = std::fs::rename(&old, current);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(failed(&error));
    }
    if let Err(error) = std::fs::remove_dir_all(&old) {
        tracing::warn!("old app left at {}: {error}", old.display());
    }
    Ok(())
}

fn writable(dir: &Path) -> bool {
    let Some(path) = c_path(dir) else { return false };
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

fn c_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

/// 目录的访达信息里 fdFlags（第 8、9 字节，大端）的 kHasCustomIcon（0x0400）：「有自定义图标」。
const HAS_CUSTOM_ICON: u8 = 0x04;
const FINDER_INFO: &std::ffi::CStr = c"com.apple.FinderInfo";

/// 装好的 SSHL 上有访达自定义图标（deploy.sh 设的，绕开系统给深色圆角底渲染的那圈光环）就带到新版本上：
/// 发布包里没有，不带的话更新后又是系统渲染的那个。只带图标本身：包里的 `Icon\r`（图标在它的资源分支里，
/// 复制时扩展属性一起拷）和目录上「有自定义图标」那一位。在核对签名之后做（`codesign --strict` 不认包里的这些东西），
/// 之后 ditto 换包时照样带着。
fn carry_custom_icon(current: &Path, new: &Path) -> io::Result<()> {
    let icon = current.join("Icon\r");
    let custom = finder_info(current).is_some_and(|info| info[8] & HAS_CUSTOM_ICON != 0);
    if !custom || !icon.is_file() {
        return Ok(());
    }
    std::fs::copy(&icon, new.join("Icon\r"))?;
    let mut info = finder_info(new).unwrap_or([0; 32]);
    info[8] |= HAS_CUSTOM_ICON;
    let path = c_path(new).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    match unsafe { libc::setxattr(path.as_ptr(), FINDER_INFO.as_ptr(), info.as_ptr().cast(), info.len(), 0, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn finder_info(path: &Path) -> Option<[u8; 32]> {
    let path = c_path(path)?;
    let mut info = [0u8; 32];
    let read = unsafe { libc::getxattr(path.as_ptr(), FINDER_INFO.as_ptr(), info.as_mut_ptr().cast(), info.len(), 0, 0) };
    (read == 32).then_some(info)
}

/// 同 [`replace`]，在系统的授权框里以管理员身份做。点了取消算失败（没有换）。
fn replace_as_admin(current: &Path, new: &Path, staged: &Path, old: &Path) -> Result<(), String> {
    match crate::launchers::as_admin(&admin_script(current, new, staged, old)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(tr!("没有输入管理员密码，没有安装").into()),
        Err(error) => Err(tr!("换不掉 SSHL.app：{}", error)),
    }
}

/// 授权框里跑的那段 sh：拷新的、让开旧的，任何一步不成就删掉拷了一半的新包；换上之后删旧包没删掉不算失败（新的已经就位）。
fn admin_script(current: &Path, new: &Path, staged: &Path, old: &Path) -> String {
    let q = crate::launchers::shell_quote;
    let (current, new, staged, old) = (q(current), q(new), q(staged), q(old));
    format!(
        "{{ /usr/bin/ditto {new} {staged} && /bin/mv {current} {old}; }} || {{ /bin/rm -rf {staged}; exit 1; }}; \
/bin/mv {staged} {current} || {{ /bin/mv {old} {current}; /bin/rm -rf {staged}; exit 1; }}; /bin/rm -rf {old} || true"
    )
}

/// 退出后打开新版：一个脱离 SSHL 的小脚本等这个进程退出（最多 30 秒）再 `open`。开着测试口时只记日志、不打开（同点链接）。
pub fn relaunch_after_exit(app: &Path) -> io::Result<()> {
    tracing::info!("relaunch: {}", app.display());
    if crate::test_hook_on() {
        return Ok(());
    }
    relaunch_command(std::process::id(), app, "/usr/bin/open").spawn().map(drop)
}

const RELAUNCH: &str = r#"i=0; while kill -0 "$1" 2>/dev/null && [ "$i" -lt 300 ]; do sleep 0.1; i=$((i+1)); done; exec "$2" "$3""#;

fn relaunch_command(pid: u32, app: &Path, opener: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", RELAUNCH, "sh", &pid.to_string(), opener]).arg(app);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // 自己一个会话：SSHL 退出时不跟着收到挂断信号
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sshl-install-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    /// 只认 release.sh 打的那个 zip，地址正是本仓库这个版本的下载地址。
    #[test]
    fn the_macos_zip_of_this_repository_is_picked() {
        let good = serde_json::json!({
            "name": "SSHL-v0.7.11-macos.zip", "size": 13017893,
            "browser_download_url": "https://github.com/qfdk/sshl/releases/download/v0.7.11/SSHL-v0.7.11-macos.zip"
        });
        let assets = serde_json::json!([{"name": "notes.txt", "size": 3, "browser_download_url": "https://github.com/qfdk/sshl/releases/download/v0.7.11/notes.txt"}, good]);
        assert_eq!(
            pick_asset(&assets, "v0.7.11"),
            Some(Asset { url: "https://github.com/qfdk/sshl/releases/download/v0.7.11/SSHL-v0.7.11-macos.zip".into(), size: 13017893 })
        );
        let with = |field: &str, value: serde_json::Value| {
            let mut asset = good.clone();
            asset[field] = value;
            serde_json::json!([asset])
        };
        assert_eq!(pick_asset(&with("browser_download_url", "https://evil.example/SSHL-v0.7.11-macos.zip".into()), "v0.7.11"), None, "别的地方的不要");
        assert_eq!(
            pick_asset(&with("browser_download_url", "https://github.com/qfdk/sshl/releases/download/v0.7.10/SSHL-v0.7.11-macos.zip".into()), "v0.7.11"),
            None,
            "别的版本下的不要"
        );
        assert_eq!(pick_asset(&with("size", 0.into()), "v0.7.11"), None);
        assert_eq!(pick_asset(&serde_json::json!([]), "v0.7.11"), None);
        assert_eq!(pick_asset(&serde_json::Value::Null, "v0.7.11"), None);
    }

    #[test]
    fn the_team_id_comes_from_codesign_and_ad_hoc_has_none() {
        let developer = "Executable=/Applications/SSHL.app/Contents/MacOS/sshl\nIdentifier=me.qfdk.sshl\nAuthority=Developer ID Application: X (AB12CD34EF)\nTeamIdentifier=AB12CD34EF\n";
        assert_eq!(parse_team_id(developer).as_deref(), Some("AB12CD34EF"));
        assert_eq!(parse_team_id("Identifier=sshl\nSignature=adhoc\nTeamIdentifier=not set\n"), None);
        assert_eq!(parse_team_id("Identifier=sshl\n"), None);
        assert_eq!(parse_team_id("TeamIdentifier=AB\" or anchor apple\n"), None, "拼进签名要求的只能是字母数字");
        assert_eq!(requirement("AB12CD34EF"), "=anchor apple generic and identifier \"me.qfdk.sshl\" and certificate leaf[subject.OU] = \"AB12CD34EF\"");
    }

    /// 发布包里只有 SSHL.app 下面的普通文件和目录；`..`、绝对路径、别的顶层目录、符号链接、空包都不收。
    #[test]
    fn only_plain_files_inside_sshl_app_are_unpacked() {
        let names = "SSHL.app/\nSSHL.app/Contents/\nSSHL.app/Contents/MacOS/sshl\nSSHL.app/Contents/Helpers/Open in SSHL.app/Contents/Info.plist\n";
        let listing = "Archive:  SSHL.zip\nZip file size: 13017893 bytes, number of entries: 4\n\
drwxr-xr-x  2.1 unx        0 bx stor 26-Nov-25 09:27 SSHL.app/\n\
drwxr-xr-x  2.1 unx        0 bx stor 26-Nov-25 09:28 SSHL.app/Contents/\n\
-rwxr-xr-x  2.1 unx  2048000 bX defN 26-Nov-25 09:27 SSHL.app/Contents/MacOS/sshl\n\
-rw-r--r--  2.1 unx     1674 bX defN 26-Nov-25 09:27 SSHL.app/Contents/Helpers/Open in SSHL.app/Contents/Info.plist\n\
4 files, 2049674 bytes uncompressed, 13012299 bytes compressed:  56.5%\n";
        assert_eq!(entries_ok(names, listing), Ok(()));
        for bad in ["SSHL.app/../../.zshrc", "/etc/x", "Other.app/Contents/x", "SSHL.appx/y", "../SSHL.app/x"] {
            assert!(entries_ok(&format!("{names}{bad}\n"), listing).is_err(), "{bad}");
        }
        let link = listing.replace("-rwxr-xr-x  2.1 unx  2048000", "lrwxr-xr-x  2.1 unx       12");
        assert!(entries_ok(names, &link).is_err(), "符号链接不收");
        assert!(entries_ok("", "Archive:  SSHL.zip\n").is_err(), "空包不收");
    }

    /// zipinfo 列出来的文字骗得过：建档系统写成 FAT 的条目不显示 Unix 权限位，符号链接看着像普通文件，ditto 照样解成链接。
    /// 解完按文件系统再看一遍，有链接就不装。
    #[test]
    fn a_symlink_disguised_in_the_zip_is_caught_after_unpacking() {
        let dir = scratch("disguised");
        let app = dir.join("src/SSHL.app");
        fake_app(&app, "new");
        std::os::unix::fs::symlink("/etc", app.join("Contents/etc")).unwrap();
        let zip = dir.join("SSHL.zip");
        assert!(Command::new("/usr/bin/ditto").args(["-c", "-k", "--keepParent"]).arg(&app).arg(&zip).status().unwrap().success());
        // 中央目录里每个条目头（PK\1\2）的第 6 个字节是建档系统：3 = Unix，0 = MS-DOS（FAT）
        let mut bytes = std::fs::read(&zip).unwrap();
        for i in 0..bytes.len() - 4 {
            if bytes[i..i + 4] == b"PK\x01\x02"[..] {
                bytes[i + 5] = 0;
            }
        }
        std::fs::write(&zip, bytes).unwrap();
        assert_eq!(check_entries(&zip), Ok(()), "zipinfo 列出来看不出是链接");
        let unpacked = unpack(&zip, &dir.join("new"));
        assert!(unpacked.is_err(), "{unpacked:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 新包拷到一半失败（这里是有个文件读不了）：两条路（自己换、授权框里换）都不在 SSHL.app 旁边留下拷了一半的隐藏目录，原来的不动。
    #[test]
    fn a_copy_that_fails_halfway_leaves_nothing_behind() {
        let dir = scratch("half-copy");
        let current = dir.join("Applications/SSHL.app");
        let new = dir.join("cache/new/SSHL.app");
        fake_app(&current, "old");
        fake_app(&new, "new");
        let secret = new.join("Contents/Resources/secret");
        std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
        std::fs::write(&secret, "x").unwrap();
        std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        let left = || -> Vec<_> { std::fs::read_dir(dir.join("Applications")).unwrap().map(|entry| entry.unwrap().file_name()).collect() };

        assert!(replace(&current, &new).is_err());
        assert_eq!(left(), ["SSHL.app"]);

        let (staged, old) = (dir.join("Applications/.SSHL.app.update-1"), dir.join("Applications/.SSHL.app.old-1"));
        let status = Command::new("/bin/sh").arg("-c").arg(admin_script(&current, &new, &staged, &old)).status().unwrap();
        assert!(!status.success());
        assert_eq!(left(), ["SSHL.app"], "授权框里那条也不留");
        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/sshl")).unwrap(), "old");

        std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let status = Command::new("/bin/sh").arg("-c").arg(admin_script(&current, &new, &staged, &old)).status().unwrap();
        assert!(status.success());
        assert_eq!(left(), ["SSHL.app"]);
        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/sshl")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 点了取消：curl 被杀掉，什么都不留。
    #[test]
    fn a_cancelled_download_stops_at_once() {
        let dir = scratch("cancel");
        let started = std::time::Instant::now();
        let result = download("https://10.255.255.1/SSHL.zip", &dir.join("SSHL.zip"), &AtomicBool::new(true), &|_| {});
        assert_eq!(result, Err(Failure::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2), "不等连接超时");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fake_app(at: &Path, marker: &str) {
        std::fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        std::fs::write(at.join("Contents/MacOS/sshl"), marker).unwrap();
    }

    /// 换完：原来的位置上是新的，旁边不留临时的、旧的；新的不在原来的地方也没关系（拷过去的）。
    #[test]
    fn the_running_app_is_replaced_in_place_without_leftovers() {
        let dir = scratch("replace");
        let current = dir.join("Applications/SSHL.app");
        let new = dir.join("cache/new/SSHL.app");
        fake_app(&current, "old");
        fake_app(&new, "new");
        replace(&current, &new).unwrap();
        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/sshl")).unwrap(), "new");
        let left: Vec<_> = std::fs::read_dir(dir.join("Applications")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["SSHL.app"], "不留 .SSHL.app.update-… / .SSHL.app.old-…");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 新包拷不过去（这里是根本不存在）：原来的一点不动。
    #[test]
    fn a_failed_replace_leaves_the_running_app_alone() {
        let dir = scratch("replace-fail");
        let current = dir.join("Applications/SSHL.app");
        fake_app(&current, "old");
        assert!(replace(&current, &dir.join("missing/SSHL.app")).is_err());
        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/sshl")).unwrap(), "old");
        let left: Vec<_> = std::fs::read_dir(dir.join("Applications")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["SSHL.app"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn set_xattr(path: &Path, name: &str, value: &[u8]) {
        let (path, name) = (c_path(path).unwrap(), std::ffi::CString::new(name).unwrap());
        assert_eq!(unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) }, 0);
    }

    fn get_xattr(path: &Path, name: &str) -> Option<Vec<u8>> {
        let output = Command::new("/usr/bin/xattr").args(["-px", name]).arg(path).output().unwrap();
        output.status.success().then(|| {
            let hex: String = String::from_utf8_lossy(&output.stdout).split_whitespace().collect();
            (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
        })
    }

    /// deploy.sh 给装好的 SSHL 设了访达自定义图标：更新后新版本上还是它（包里的 Icon\r 带着资源分支、目录上「有自定义图标」那一位），
    /// 不会换回系统渲染的那个。
    #[test]
    fn the_custom_icon_survives_the_update() {
        let dir = scratch("icon");
        let current = dir.join("Applications/SSHL.app");
        let new = dir.join("cache/new/SSHL.app");
        fake_app(&current, "old");
        fake_app(&new, "new");
        let fork: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(current.join("Icon\r"), b"").unwrap();
        set_xattr(&current.join("Icon\r"), "com.apple.ResourceFork", &fork);
        let mut info = [0u8; 32];
        info[8] = 0x04;
        info[10] = 0x12;
        set_xattr(&current, "com.apple.FinderInfo", &info);

        carry_custom_icon(&current, &new).unwrap();
        replace(&current, &new).unwrap();

        assert_eq!(std::fs::read_to_string(current.join("Contents/MacOS/sshl")).unwrap(), "new");
        assert_eq!(get_xattr(&current.join("Icon\r"), "com.apple.ResourceFork"), Some(fork), "图标原样带过来");
        let flags = get_xattr(&current, "com.apple.FinderInfo").expect("目录上有 FinderInfo");
        assert_eq!(flags[8] & 0x04, 0x04, "「有自定义图标」那一位");
        assert_eq!(flags[10], 0, "只带图标那一位，不抄旧包的别的访达信息");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 没设自定义图标（发布包装的）：新版本上也不多出图标文件和标记。
    #[test]
    fn no_custom_icon_is_added_when_there_was_none() {
        let dir = scratch("no-icon");
        let current = dir.join("Applications/SSHL.app");
        let new = dir.join("cache/new/SSHL.app");
        fake_app(&current, "old");
        fake_app(&new, "new");
        std::fs::write(current.join("Icon\r"), b"").unwrap();
        carry_custom_icon(&current, &new).unwrap();
        assert!(!new.join("Icon\r").exists(), "目录上没有那一位：留下的 Icon\\r 不算自定义图标");
        assert_eq!(get_xattr(&new, "com.apple.FinderInfo"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 重启脚本：等那个进程退出了才打开（这里用 touch 代替 open），而且自己一个会话。
    #[test]
    fn the_new_version_is_opened_only_after_this_process_exits() {
        let dir = scratch("relaunch");
        let marker = dir.join("opened");
        let mut running = Command::new("/bin/sleep").arg("0.6").spawn().unwrap();
        let mut helper = relaunch_command(running.id(), &marker, "/usr/bin/touch").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!marker.exists(), "那个进程还在：不打开");
        running.wait().unwrap();
        assert!(helper.wait().unwrap().success());
        assert!(marker.exists(), "退出后打开了");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
