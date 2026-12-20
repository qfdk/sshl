// SFTP backend — russh-sftp on top of an existing SSH session.
// Per-session SftpSession is cached on SshSession.sftp to avoid Channel accumulation
// (mirrors Electron-side fix in commits 8cb552c / a819e15).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt};
use russh_sftp::client::fs::Metadata;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use serde::Serialize;
use crate::events::{CoreEvent, Events};
use tokio::io::AsyncWriteExt;

use crate::config_store::load_secret;
use crate::shell_command::{self, quote as shell_quote};
use crate::terminal_user::{self, Elevation, Via};
use crate::error::{AppError, AppResult};
use crate::sftp_stall::{self, Sftp};
use crate::ssh::SshSession;
use crate::state::AppState;

/// 单次 SFTP 读/写的块大小 = OpenSSH sftp-server 的 max-read/write-length（256KiB − 1KiB），
/// 每块恰好一个 SFTP 请求。russh-sftp 的读是一问一答（等到回复才发下一个 READ），
/// 吞吐 ≈ 块大小 / RTT：64KB 时 50ms RTT 下只有 ~1.3MB/s。写有 8 路 pipeline，
/// 块越大在途数据越多（8 × 255KB ≈ 服务端给的 2MB 通道窗口）。
const TRANSFER_CHUNK: usize = 255 * 1024;

/// 符号链接 STAT 的并发度。每个 STAT 一个 RTT，russh-sftp 按请求 id 分发响应，可并发；
/// 串行时 /usr/lib 这类几百个 .so 链接的目录要几百个 RTT。
const SYMLINK_STAT_CONCURRENCY: usize = 32;

/// 上传时一条 SFTP 通道上同时在途的数据上限。上传方向的窗口由服务端给（OpenSSH session 通道 2MB），
/// 与我们的 CONNECTION_WINDOW 无关；russh-sftp 的 8 路写 pipeline × 块正好填满它。再多也只是在窗口外
/// 排队，还让排在后面的请求（OPEN / CLOSE 的回复）更晚才到。
const UPLOAD_IN_FLIGHT_BYTES: u64 = 8 * TRANSFER_CHUNK as u64;

/// 大文件分段并发下载的段数。单句柄下载一问一答（吞吐 ≈ 块大小 / RTT），开 N 个句柄读不相交区间，
/// 在途 READ 就是 N 个。下载方向的窗口是我们给的 CONNECTION_WINDOW（8MB）。
/// 50ms RTT、100MB 实测（bench_segment_count，release）：8 段 3.7–4.0s、16 段 2.4s、24 段 2.3s、32 段 2.2–2.4s，
/// 16 段之后只再快几个百分点，在途量却翻倍（排在后面的请求等得更久），所以取 16。
const DOWNLOAD_SEGMENTS: usize = 16;

/// 下载时一条 SFTP 通道上同时在途的数据上限 = 分段下载的在途量（段数 × 块），
/// 不超过下载方向的通道窗口；目录下载的小文件也按它限。
const DOWNLOAD_IN_FLIGHT_BYTES: u64 = DOWNLOAD_SEGMENTS as u64 * TRANSFER_CHUNK as u64;

/// 小于此大小走单句柄流式下载。按 RTT 算（块 = TRANSFER_CHUNK）：单句柄 = open + ⌈S/块⌉ 个 READ +
/// 1 个读到 EOF 的 READ；分段 = 段 0 open → 其余段 open → 每段 ⌈S/(段数·块)⌉ 个 READ（只有最后一段
/// 多读一次 EOF）。2 块时两者打平、分段还多开句柄；4 块时分段 4 个 RTT 对单句柄 6 个。再往上调
/// 只会让 1–2MB 的文件白等往返，所以保持 4 块（≈1MB）。
const SEGMENTED_DOWNLOAD_MIN: u64 = 4 * TRANSFER_CHUNK as u64;

/// 目录上传同时在传的文件数上限。小文件的耗时几乎全是 open / 读写 / close 的往返（各一个 RTT），
/// 串行时几千个小文件就是几千轮往返；数据量另由 *_IN_FLIGHT_BYTES 限，这里限的是同时开着的句柄数
/// （远端远低于 OpenSSH 的 1019，本地远低于 macOS 默认 256 个 fd）。50ms RTT、3000 个小文件实测：
/// 16 路上传 / 下载 33s / 36s，32 路 17s / 19s。下载另算，见 [`download_concurrency`]。
const DIR_FILE_CONCURRENCY: usize = 32;

/// 一批小文件下载同时在传的个数（列目录也按它并着列）。耗时几乎全是往返，个数翻倍、时间差不多减半（50ms RTT、
/// 3000 个小文件，release，bench_small_files：每个文件三个往返时 32 路 19.7s、64 路 11.9s、128 路 7.6s；
/// 两个往返时 128 路 4.9s、256 路 3.3s）。限的是服务器上同时开着的句柄：服务器通告了上限
/// （OpenSSH 8.5 起的 limits 扩展，一般 1019）时最多用它的一半——russh-sftp 等到 CLOSE 的回复才给计数减一，
/// 下一个文件的 OPEN 发出去时上一个的句柄还算着，最多同时算两倍，超了它在本地就拒绝 open；再留几个给
/// 同一条会话上的列目录、编辑器。没通告的（老 OpenSSH、别家的服务器）不知道能开多少，用 64：CLOSE 排在下一个
/// OPEN 前面发（见 close_in_background），服务器上同时开着的不超过这个数，和以前 32 路时最坏的情况一样。
/// 本地不按它占文件描述符：小文件读完了才落盘（见 [`write_local`]）。
const DOWNLOAD_CONCURRENCY: usize = 256;
const DOWNLOAD_CONCURRENCY_UNKNOWN_SERVER: usize = 64;
/// 服务器通告的句柄上限里留给别的操作的个数。
const HANDLES_KEPT_FREE: u64 = 8;

fn download_concurrency(sftp: &SftpSession) -> usize {
    concurrency_within(sftp.limits().and_then(|limits| limits.open_handles))
}

fn concurrency_within(open_handles: Option<u64>) -> usize {
    match open_handles {
        Some(handles) => (handles.saturating_sub(HANDLES_KEPT_FREE) / 2).clamp(1, DOWNLOAD_CONCURRENCY as u64) as usize,
        None => DOWNLOAD_CONCURRENCY_UNKNOWN_SERVER,
    }
}

/// 没通告读长度上限的服务器，一次 READ 要这么多：协议只说服务器应该读得了 32768 字节（draft-ietf-secsh-filexfer-02 第 3 节），
/// OpenSSH 自己的 sftp 客户端也按这么大一块要。OpenSSH 8.5 以前的 sftp-server（CentOS 7、RHEL 8、Ubuntu 20.04、Debian 10）
/// 不管要多少最多给 64KB，照 255KB 要的话第二块就接不上了。
const UNADVERTISED_READ_LEN: u64 = 32 * 1024;

/// 小文件第一轮读（[`first_flight`]）最多并着要这么多块：没通告上限的服务器上，不到 SEGMENTED_DOWNLOAD_MIN 的文件正好都在这个数以内。
/// 服务器通告的读长度小得离谱（一块几个字节）时也只并着要开头这些，后面照旧一块块读，不照它说的一次发几十万个请求。
const FLIGHT_BLOCKS: u64 = SEGMENTED_DOWNLOAD_MIN.div_ceil(UNADVERTISED_READ_LEN);

/// 小文件第一轮读每个 READ 要多少：服务器一次给得出的量，这样各块正好首尾相接。
fn read_step(sftp: &SftpSession) -> u64 {
    step_within(sftp.limits().and_then(|limits| limits.read_len))
}

fn step_within(read_len: Option<u64>) -> u64 {
    read_len.unwrap_or(UNADVERTISED_READ_LEN).clamp(1, TRANSFER_CHUNK as u64)
}

/// 目录上传时同一层内建目录、列链接指向的并发度。每个 MKDIR 一个 RTT，请求和回复都很小。
/// 下载时列远端目录另按 [`download_concurrency`]。
const DIR_OP_CONCURRENCY: usize = 32;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub size: u64,
    #[serde(rename = "modifyTime")]
    pub modified: Option<u64>,
    pub permissions: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub session_id: String,
    pub remote_path: String,
    pub transferred: u64,
    pub total: u64,
    /// 目录传输才带：已完成 / 总文件数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_total: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadProgress {
    pub session_id: String,
    pub remote_path: String,
    pub transferred: u64,
    pub total: u64,
    /// 目录传输才带：已完成 / 总文件数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_total: Option<u64>,
}

/// 缓存里还能用的会话：通道卡死 / 关闭过的（在等的请求已全部报错）不再复用，由 sftp_for 按当前身份重开。
fn live(cache: &Option<Arc<Sftp>>) -> Option<Arc<Sftp>> {
    cache.as_ref().filter(|s| !s.is_dead()).cloned()
}

async fn sftp_for(session: &Arc<SshSession>) -> AppResult<Arc<Sftp>> {
    loop {
        if let Some(s) = live(&*session.sftp.lock().await) {
            return Ok(s);
        }
        // Open new SFTP subsystem channel and cache it.
        let channel = open_exec_channel(session).await?;
        // 身份和它的代数一起读（file_switch_user 在身份的锁里加代数）
        let (generation, elevation) = {
            let elevation = session.elevation.lock().await;
            (session.identity_generation.load(Ordering::SeqCst), elevation.clone())
        };
        let sftp = match elevation {
            // 终端切换了用户：以他的身份起 sftp-server（缓存的会话断了也按同一身份重开）
            Some(e) => open_sftp_as(channel, &session.username, &e.user, e.via, e.password.as_deref()).await?,
            None => {
                channel.request_subsystem(true, "sftp").await
                    .map_err(|e| AppError::Sftp(format!("request sftp subsystem: {e}")))?;
                new_sftp(channel).await?
            }
        };
        let mut cache = session.sftp.lock().await;
        let now = session.identity_generation.load(Ordering::SeqCst);
        if let Some(sftp) = settle_opened(&mut cache, Arc::new(sftp), generation, now, |s| !s.is_dead()) {
            return Ok(sftp);
        }
        // 打开期间文件管理换了身份：这个是换之前的身份的，扔掉，按现在的身份重来
    }
}

/// sftp_for 打开的新会话放不放进缓存、这次用哪个。打开要 0.1–20 秒（以别人的身份起 sftp-server 还要等 su / sudo），
/// 这期间：别人已放好能用的会话（并发的 sftp_for，或 file_switch_user 刚切换过身份）→ 以缓存里的为准；
/// 文件管理换了身份（代数 `opened_for` ≠ `now`）→ 不放、返回 None 重来：放进去的话之后列目录、上传都以旧身份跑
/// （比如切回登录用户后还是 root），界面却以为已经换过来了。
fn settle_opened<T: Clone>(cache: &mut Option<T>, opened: T, opened_for: u64, now: u64, live: impl Fn(&T) -> bool) -> Option<T> {
    if let Some(existing) = cache.as_ref().filter(|s| live(s)) {
        return Some(existing.clone());
    }
    if opened_for != now {
        return None;
    }
    *cache = Some(opened.clone());
    Some(opened)
}

async fn new_sftp(channel: russh::Channel<russh::client::Msg>) -> AppResult<Sftp> {
    sftp_stall::open(channel.into_stream(), SFTP_STALL, SFTP_REQUEST_TIMEOUT_SECS).await
        .map_err(|e| AppError::Sftp(format!("sftp init: {e}")))
}

/// SFTP 通道卡死判定（见 sftp_stall）：有请求在等、这么久一个字节都没收到，就判通道失效，在等的和之后的请求
/// 全部报错，sftp_for 下次重开。只要还在收数据就不算，所以分段下载、目录并发传输让 DOWNLOAD_IN_FLIGHT_BYTES
/// （≈4MB）同时在途、慢链路上排在后面的请求要等几分钟，也不会误报。上传方向收到的只有写确认，
/// 两个确认之间隔一个块的发送时间：链路不慢于 TRANSFER_CHUNK / 60s ≈ 4.3KB/s 就不会误报。
const SFTP_STALL: Duration = Duration::from_secs(60);

/// russh-sftp 自己的单请求超时（从发出起计时，写请求不计时），只作兜底：服务端漏回某个请求、通道却一直有数据。
/// 排在满额在途数据后面的请求在 4MB / 3600s ≈ 1.1KB/s 的链路上才会撞上它，比卡死判定能容忍的还慢。
const SFTP_REQUEST_TIMEOUT_SECS: u64 = 3600;

/// 在 exec 通道上以 `user` 身份起 sftp-server（见 terminal_user::sftp_server_script），返回 SFTP 会话。
/// 等到 stderr 出现密码提示才写密码、出现就绪标记才开始 SFTP 协议：免密 sudo 不会把密码误当成 SFTP 数据，
/// 密码错（sudo 再次提示 / su 报 Authentication failure）在协议开始前就能识别。
/// su 没给密码时要不要先拦下来：普通用户空密码跑 su 会在服务器认证日志里记一次失败（多了可能锁号）；
/// 但 SSH 登录用户是 root 时 su 到谁都不要密码、也不记失败——root 登录后 `su - 某人`，文件管理要能直接跟过去，
/// 上传的文件归那个人，而不是弹框要一个他多半没设的密码。
fn su_needs_password(via: Via, password: Option<&str>, login_user: &str) -> bool {
    via == Via::Su && password.is_none() && login_user != "root"
}

async fn open_sftp_as(
    mut channel: russh::Channel<russh::client::Msg>,
    login_user: &str,
    user: &str,
    via: Via,
    password: Option<&str>,
) -> AppResult<Sftp> {
    if su_needs_password(via, password, login_user) {
        // 没密码就不跑 su：空密码同样会记一次认证失败。先看他的登录 shell：是 nologin 的话不是 root 跟不过去，
        // 直接说清楚，不去要一个他多半根本没有的密码（这条通道上跑完就关了，不用再关）
        let (_, out, _) = exec_capture(channel, &terminal_user::login_shell_check(user), None).await?;
        return Err(AppError::Other(match terminal_user::su_refusal(user, &out) {
            Some(why) => format!("SUDO_FAILED: {why}"),
            None => format!("SUDO_PASSWORD_REQUIRED: {}", crate::tr!("需要 {} 的密码", user)),
        }));
    }
    if let Err(e) = wait_for_sftp_ready(&mut channel, user, via, password).await {
        // russh 的 Channel 丢弃时不会关通道：不显式关，密码错后 sudo 会一直等第二次输入、
        // 占着该用户的 sudo 时间戳锁，之后所有 sudo 都卡住
        let _ = channel.eof().await;
        let _ = channel.close().await;
        return Err(e);
    }
    new_sftp(channel).await
}

async fn wait_for_sftp_ready(
    channel: &mut russh::Channel<russh::client::Msg>,
    user: &str,
    via: Via,
    password: Option<&str>,
) -> AppResult<()> {
    let cmd = terminal_user::run_as_command(user, via, password.is_some(), &terminal_user::sftp_server_script());
    channel.exec(true, shell_command::remote(&cmd).as_bytes()).await
        .map_err(|e| AppError::Ssh(format!("exec: {e}")))?;
    let prompt = if via == Via::Sudo { terminal_user::SUDO_PROMPT } else { terminal_user::SU_PROMPT };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let (mut log, mut answered) = (String::new(), 0usize);
    loop {
        let Ok(msg) = tokio::time::timeout_at(deadline, channel.wait()).await else {
            return Err(AppError::Other(format!("SUDO_FAILED: {}", crate::tr!("切换到 {} 超时 {}", user, terminal_user::clean_auth_noise(&log)))));
        };
        match msg {
            Some(russh::ChannelMsg::Data { data }) | Some(russh::ChannelMsg::ExtendedData { data, .. }) => {
                log.push_str(&String::from_utf8_lossy(&data));
                if log.contains(terminal_user::SFTP_READY) {
                    return Ok(());
                }
                let prompts = log.matches(prompt).count();
                if prompts > answered {
                    if answered > 0 {
                        return Err(AppError::Other(format!("SUDO_PASSWORD_INCORRECT: {}", terminal_user::clean_auth_noise(&log))));
                    }
                    let pw = password.ok_or_else(|| AppError::Other(format!("SUDO_PASSWORD_REQUIRED: {}", crate::tr!("需要密码"))))?;
                    channel.data(format!("{pw}\n").as_bytes()).await
                        .map_err(|e| AppError::Ssh(format!("exec stdin: {e}")))?;
                    answered = prompts;
                }
            }
            Some(russh::ChannelMsg::ExitStatus { .. }) | Some(russh::ChannelMsg::Eof) | Some(russh::ChannelMsg::Close) | None => {
                if log.contains(terminal_user::NO_SFTP_SERVER) {
                    return Err(AppError::Other(format!("SUDO_FAILED: {}", crate::tr!("服务器上找不到 sftp-server，无法以该用户身份管理文件"))));
                }
                if let Some(why) = terminal_user::su_refusal(user, &log) {
                    return Err(AppError::Other(format!("SUDO_FAILED: {why}")));
                }
                let text = terminal_user::clean_auth_noise(&log);
                let marker = if via == Via::Sudo { sudo_failure(&text) } else { terminal_user::su_failure(&text) };
                return Err(AppError::Other(format!("{marker}: {text}")));
            }
            _ => {}
        }
    }
}

/// 以文件管理当前身份跑一条命令（删除 / chmod / chown）：终端切换过用户就经 su / sudo 以他身份执行。
pub(crate) async fn exec_as_file_user(session: &SshSession, cmd: &str) -> AppResult<(u32, String, String)> {
    exec_as_file_user_watching(session, cmd, &mut |_| {}).await
}

/// 同 [`exec_as_file_user`]，stdout 边到边交给 `on_stdout`（见 [`exec_capture_watching`]）。
pub(crate) async fn exec_as_file_user_watching(
    session: &SshSession,
    cmd: &str,
    on_stdout: &mut (dyn FnMut(&[u8]) + Send),
) -> AppResult<(u32, String, String)> {
    let elevation = session.elevation.lock().await.clone();
    let channel = open_exec_channel(session).await?;
    let Some(e) = elevation else { return exec_capture_watching(channel, cmd, None, on_stdout).await };
    let input = e.password.as_ref().map(|p| format!("{p}\n"));
    let wrapped = terminal_user::run_as_command(&e.user, e.via, e.password.is_some(), cmd);
    let (status, out, err) = exec_capture_watching(channel, &wrapped, input.as_deref().map(str::as_bytes), on_stdout).await?;
    let err = terminal_user::su_refusal(&e.user, &err).unwrap_or_else(|| terminal_user::clean_auth_noise(&err));
    Ok((status, terminal_user::clean_auth_noise(&out), err))
}

pub(crate) async fn run_as_file_user(session: &SshSession, cmd: &str) -> AppResult<String> {
    let (status, out, err) = exec_as_file_user(session, cmd).await?;
    if status != 0 {
        return Err(AppError::Other(if err.is_empty() { format!("`{cmd}` exited {status}") } else { err }));
    }
    Ok(out)
}

/// Read a small text file via SFTP and parse `colon:separated:fields` lines,
/// extracting `(name, id)` from `name:_:id:...`. Used for /etc/passwd and /etc/group.
async fn load_id_map(sftp: &SftpSession, path: &str) -> Option<HashMap<u32, String>> {
    use tokio::io::AsyncReadExt;
    let mut file = sftp.open(path).await.ok()?;
    let mut buf = Vec::with_capacity(8 * 1024);
    let read = file.read_to_end(&mut buf).await;
    close_in_background(file);
    read.ok()?;
    Some(parse_id_map(&String::from_utf8_lossy(&buf)))
}

/// 解析 `name:_:id:...` 形式（/etc/passwd、/etc/group）为 id→name 映射。
/// 坏行（字段缺失、id 非数字）跳过而非整体失败。
fn parse_id_map(text: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') { continue; }
        let mut parts = line.splitn(4, ':');
        let (Some(name), Some(_), Some(id_str)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let Ok(id) = id_str.parse::<u32>() {
            map.insert(id, name.to_string());
        }
    }
    map
}

async fn passwd_map(session: &Arc<SshSession>, sftp: &SftpSession) -> Arc<HashMap<u32, String>> {
    {
        let cache = session.passwd_cache.lock().await;
        if let Some(m) = cache.as_ref() { return m.clone(); }
    }
    let map = Arc::new(load_id_map(sftp, "/etc/passwd").await.unwrap_or_default());
    let mut cache = session.passwd_cache.lock().await;
    *cache = Some(map.clone());
    map
}

async fn group_map(session: &Arc<SshSession>, sftp: &SftpSession) -> Arc<HashMap<u32, String>> {
    {
        let cache = session.group_cache.lock().await;
        if let Some(m) = cache.as_ref() { return m.clone(); }
    }
    let map = Arc::new(load_id_map(sftp, "/etc/group").await.unwrap_or_default());
    let mut cache = session.group_cache.lock().await;
    *cache = Some(map.clone());
    map
}

fn join_remote(base: &str, name: &str) -> String {
    if base == "/" {
        format!("/{}", name)
    } else if base.ends_with('/') {
        format!("{}{}", base, name)
    } else {
        format!("{}/{}", base, name)
    }
}

/// 对符号链接条目跟随一次 STAT，让 size / is_directory 反映目标；保持原顺序。
/// STAT 失败（悬空链接等）时保留链接自身的元数据。
async fn follow_symlinks<F, Fut>(
    entries: Vec<(String, String, Metadata)>,
    stat: F,
) -> Vec<(String, String, Metadata)>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Option<Metadata>>,
{
    stream::iter(entries)
        .map(|(name, full, meta)| {
            // POSIX S_IFLNK = 0o120000, S_IFMT = 0o170000.
            let is_symlink = meta.permissions.map(|p| p & 0o170000 == 0o120000).unwrap_or(false);
            let target = is_symlink.then(|| stat(full.clone()));
            async move {
                let meta = match target {
                    Some(fut) => fut.await.unwrap_or(meta),
                    None => meta,
                };
                (name, full, meta)
            }
        })
        .buffered(SYMLINK_STAT_CONCURRENCY)
        .collect()
        .await
}

pub async fn file_list(
    state: &AppState,
    session_id: String,
    path: String,
) -> AppResult<Vec<RemoteEntry>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    // read_dir 与首次加载 /etc/passwd、/etc/group 互不依赖，并发发出省掉两轮往返。
    let (entries, users, groups) = tokio::join!(
        sftp.read_dir(&path),
        passwd_map(&session, &sftp),
        group_map(&session, &sftp),
    );
    let entries = entries.map_err(|e| AppError::Sftp(format!("read_dir {path}: {e}")))?;
    let listed: Vec<(String, String, Metadata)> = entries
        .filter_map(|e| {
            let name = e.file_name();
            // 带 `/` 的名字不列出来（见 plain_name）：对它做下载、删除、改名，路径都会指到别处去
            if !plain_name(&name) { return None; }
            let full = join_remote(&path, &name);
            Some((name, full, e.metadata()))
        })
        .collect();
    let sftp_ref = &sftp;
    let resolved = follow_symlinks(listed, |full| async move {
        sftp_ref.metadata(full).await.ok()
    }).await;
    let mut out: Vec<RemoteEntry> = Vec::with_capacity(resolved.len());
    for (name, full, meta) in resolved {
        out.push(RemoteEntry {
            path: full,
            is_directory: meta.is_dir(),
            size: meta.size.unwrap_or(0),
            // mtime is seconds since epoch; JS Date() wants milliseconds.
            modified: meta.mtime.map(|s| s as u64 * 1000),
            permissions: meta.permissions.unwrap_or(0),
            owner: meta.uid
                .map(|u| users.get(&u).cloned().unwrap_or_else(|| u.to_string()))
                .unwrap_or_default(),
            group: meta.gid
                .map(|g| groups.get(&g).cloned().unwrap_or_else(|| g.to_string()))
                .unwrap_or_default(),
            name,
        });
    }
    Ok(out)
}

/// 远程 home = SFTP 服务端的初始工作目录（OpenSSH sftp 客户端也是 realpath "." 取初始目录）。
/// 不用 exec `echo $HOME`：省一个 exec 通道和远端一次 shell 启动，SFTP 会话反正要开；
/// 只允许 SFTP（ForceCommand internal-sftp）的服务器上 exec 会失败，这里照样能拿到。
pub async fn file_remote_home(
    state: &AppState,
    session_id: String,
) -> AppResult<String> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    sftp.canonicalize(".").await
        .map_err(|e| AppError::Sftp(format!("realpath .: {e}")))
}

/// 远程路径是否已存在（以文件管理当前身份看）：None = 不存在或看不到，Some(是不是目录)。
/// 跟随符号链接（指向目录的算目录），坏链接算已存在的文件。上传前问「覆盖还是跳过」用。
pub async fn file_remote_exists(state: &AppState, session_id: String, path: String) -> AppResult<Option<bool>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    Ok(remote_exists(&sftp, &path).await)
}

async fn remote_exists(sftp: &SftpSession, path: &str) -> Option<bool> {
    match sftp.metadata(path).await {
        Ok(meta) => Some(meta.permissions.map(|mode| mode & 0o170000) == Some(0o040000)),
        Err(_) => sftp.symlink_metadata(path).await.ok().map(|_| false),
    }
}

pub async fn file_upload(
    events: &Events,
    state: &AppState,
    session_id: String,
    local_path: String,
    remote_path: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    upload_file_to(events, &sftp, &session_id, &local_path, &remote_path, &remote_path).await
}

/// 上传单个文件到 `remote_path`；进度事件按 `progress_path` 上报（sudo 上传写暂存区，但进度仍报目标路径）。
async fn upload_file_to(
    events: &Events,
    sftp: &SftpSession,
    session_id: &str,
    local_path: &str,
    remote_path: &str,
    progress_path: &str,
) -> AppResult<()> {
    let total = local_regular_file_len(local_path).await?;
    // 进度事件按 100ms 节流，避免大文件刷爆 webview 事件队列（与下载侧一致）。
    let mut last_emit = std::time::Instant::now();
    upload_file(sftp, local_path, remote_path, |transferred| {
        if last_emit.elapsed() >= std::time::Duration::from_millis(100) {
            emit_upload_progress(events, UploadProgress {
                session_id: session_id.to_string(),
                remote_path: progress_path.to_string(),
                transferred,
                total,
                files_done: None,
                files_total: None,
            });
            last_emit = std::time::Instant::now();
        }
    }).await?;
    // 收尾事件：保证进度条最终走到 100%（节流可能漏掉最后一段）。
    emit_upload_progress(events, UploadProgress {
        session_id: session_id.to_string(),
        remote_path: progress_path.to_string(),
        transferred: total,
        total,
        files_done: None,
        files_total: None,
    });
    Ok(())
}

/// 单个文件传输只传普通文件（跟随链接：指向普通文件的链接传它指向的内容），先看类型、不是就不打开：命名管道一打开就等着有人来写，
/// 停止开关只在两块数据之间看、打断不了，整个传输队列跟着卡住；设备文件读不完。文件夹传输本来就跳过这些（见 [`scan_local`]）。
/// 返回文件大小。
async fn local_regular_file_len(path: &str) -> AppResult<u64> {
    let meta = tokio::fs::metadata(path).await?;
    if !meta.is_file() {
        return Err(AppError::not_regular_file(path));
    }
    Ok(meta.len())
}

/// 远程路径拆成（父目录, 名字）。"/a/b/" → ("/a", "b")，"/x" → ("/", "x")。
fn split_remote(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_end_matches('/');
    let idx = trimmed.rfind('/')?;
    let name = &trimmed[idx + 1..];
    if name.is_empty() {
        return None;
    }
    let dir = if idx == 0 { "/" } else { &trimmed[..idx] };
    Some((dir.to_string(), name.to_string()))
}

/// `need_user` 自己的已保存密码标识：登录用户的就是连接密码，否则找以用户名保存的账号密码（`acct:<用户名>`）。
/// 只认这一份，不拿其他已保存的密码去试（每次试错都会记进服务器的认证日志、可能触发锁定）。
fn saved_password_for(connection_id: Option<&str>, login_user: &str, need_user: &str, has: impl Fn(&str, &str) -> bool) -> Option<String> {
    let cid = connection_id?;
    let login = (need_user == login_user).then(|| "password".to_string());
    login.into_iter().chain([format!("acct:{need_user}")]).find(|kind| has(cid, kind))
}

/// 本次 sudo 用哪份密码：点选的已保存密码（`credential` = "password" / "acct:<账号>"，只传标识，
/// 后端解密，不经过渲染层）> 手动输入 > 无（`sudo -n`）。用谁的密码由前端按 `file_sudo_identity` 决定。
fn pick_sudo_password(
    connection_id: Option<&str>,
    credential: Option<&str>,
    typed: Option<String>,
    load: impl Fn(&str, &str) -> Option<String>,
) -> AppResult<Option<String>> {
    if let Some(kind) = credential {
        let cid = connection_id.ok_or_else(|| AppError::Other(crate::tr!("当前连接未保存，没有已保存的密码").into()))?;
        return load(cid, kind).map(Some).ok_or_else(|| AppError::Other(crate::tr!("未找到对应的已保存密码").into()));
    }
    Ok(typed.filter(|p| !p.is_empty()))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SudoIdentity {
    /// 登录用户名：sudo 要的就是这个用户的密码。
    pub user: String,
    /// 该用户自己的已保存密码标识，没有为 None。
    pub credential: Option<String>,
}

/// sudo 上传前先确认当前登录用户是谁、有没有保存他自己的密码。
pub async fn file_sudo_identity(state: &AppState, session_id: String) -> AppResult<SudoIdentity> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let credential = saved_password_for(session.connection_id.as_deref(), &session.username, &session.username, crate::crypto_store::has);
    Ok(SudoIdentity { user: session.username.clone(), credential })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalIdentity {
    pub login_user: String,
    /// 终端此刻的用户（su / sudo -i 之后）。
    pub user: String,
    /// 怎么切过去的："su"（要 user 的密码）/ "sudo"（要登录用户的密码）；没切换为 None。
    pub via: Option<&'static str>,
    /// 这次需要的那份密码有没有保存：su → user 的，sudo / 未切换 → 登录用户的。
    pub credential: Option<String>,
    /// 文件管理当前以谁的身份运行。
    pub file_user: String,
}

/// uid → 用户名：先查已缓存的 /etc/passwd，没有再问服务器（getent 也覆盖 LDAP 等）。
async fn user_name(session: &SshSession, uid: u32) -> String {
    if let Some(name) = session.passwd_cache.lock().await.as_ref().and_then(|m| m.get(&uid).cloned()) {
        return name;
    }
    if uid == 0 {
        return "root".into();
    }
    if let Ok(channel) = open_exec_channel(session).await {
        // 管道的退出码是 cut 的：getent 查不到时用 grep . 让它失败，才会退到 id -nu
        let cmd = format!("getent passwd {uid} 2>/dev/null | cut -d: -f1 | grep . || id -nu {uid}");
        if let Ok((_, out, _)) = exec_capture(channel, &cmd, None).await {
            let name = out.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    uid.to_string()
}

/// 终端此刻是谁（见 terminal_user）。文件管理据此决定是否切换身份。
pub async fn file_terminal_user(state: &AppState, session_id: String) -> AppResult<TerminalIdentity> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let login_user = session.username.clone();
    let file_user = session.elevation.lock().await.as_ref().map_or_else(|| login_user.clone(), |e| e.user.clone());
    // 探测一律以登录用户身份跑（exec 的 $PPID 才是这条连接的 sshd 会话进程）
    let (_, out, _) = exec_capture(open_exec_channel(&session).await?, terminal_user::PROBE_COMMAND, None).await?;
    let found = terminal_user::parse_probe(&out).and_then(|(sshd, procs)| terminal_user::terminal_user(sshd, &procs));
    let (user, via) = match found {
        Some((uid, Some(via))) => (user_name(&session, uid).await, Some(via)),
        _ => (login_user.clone(), None),
    };
    let need = if via == Some(Via::Su) { user.as_str() } else { login_user.as_str() };
    let credential = saved_password_for(session.connection_id.as_deref(), &login_user, need, crate::crypto_store::has);
    Ok(TerminalIdentity { login_user, user, via: via.map(Via::as_str), credential, file_user })
}

/// 终端此刻所在的目录（最深那个 shell 的 cwd），以文件管理当前身份读：终端成了 root 而文件管理还没跟过去时读不到。
/// 读不到（没权限、看不到进程、服务器既没 /proc 也没 lsof）为 None。
pub async fn file_terminal_cwd(state: &AppState, session_id: String) -> AppResult<Option<String>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let (_, out, _) = exec_capture(open_exec_channel(&session).await?, terminal_user::PROBE_COMMAND, None).await?;
    let Some(shell) = terminal_user::parse_probe(&out).and_then(|(sshd, procs)| terminal_user::terminal_shell(sshd, &procs)) else {
        return Ok(None);
    };
    let out = run_as_file_user(&session, &terminal_user::cwd_command(shell.pid)).await.unwrap_or_default();
    Ok(terminal_user::parse_cwd(&out))
}

/// 切换文件管理的身份。`user` 为 None 或登录用户 → 回到登录用户；否则以 `via`（su / sudo）切过去，
/// 密码：点选的已保存密码 > 手动输入 > 无（仅免密 sudo）。成功后这条连接的 SFTP、删除、chmod、chown 都以新身份进行。
pub async fn file_switch_user(
    state: &AppState,
    session_id: String,
    user: Option<String>,
    via: Option<String>,
    password: Option<String>,
    credential: Option<String>,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let Some(user) = user.filter(|u| *u != session.username) else {
        set_identity(&session, None, None).await;
        return Ok(());
    };
    let via = if via.as_deref() == Some("sudo") { Via::Sudo } else { Via::Su };
    let password = pick_sudo_password(session.connection_id.as_deref(), credential.as_deref(), password, load_secret)?;
    let sftp = open_sftp_as(open_exec_channel(&session).await?, &session.username, &user, via, password.as_deref()).await?;
    set_identity(&session, Some(Arc::new(Elevation { user, via, password })), Some(Arc::new(sftp))).await;
    Ok(())
}

/// 身份、代数、缓存的 SFTP 会话一起换（先拿缓存的锁、再拿身份的锁）：sftp_for 在缓存的锁里比代数，
/// 看到的要么全是旧的、要么全是新的（见 [`settle_opened`]）。
async fn set_identity(session: &SshSession, elevation: Option<Arc<Elevation>>, sftp: Option<Arc<Sftp>>) {
    let mut cache = session.sftp.lock().await;
    *session.elevation.lock().await = elevation;
    session.identity_generation.fetch_add(1, Ordering::SeqCst);
    *cache = sftp;
}

/// 以文件管理当前身份跑命令（远程删除用）。
pub async fn file_shell(state: &AppState, session_id: String, command: String) -> AppResult<String> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    run_as_file_user(&session, &command).await
}

/// sudo_prepare_command 建暂存区失败时的退出码（`sudo true` 自身失败只会是 1，sh 找不到命令是 126/127）。
const STAGING_FAILED: u32 = 3;

/// sudo 上传第一步，一条 exec：先验 sudo 能不能用（密码对不对、有没有权限；`sudo true` 不做任何事，
/// 放在上传之前，密码错不会白传一遍大文件），过了再以登录用户身份建暂存区，stdout 即其路径。
/// /var/tmp 落盘（/tmp 常是内存盘，大文件会撑满），不可用再退回 /tmp。mktemp -d 建出来即 0700。
/// sudo 失败按 sudo 的退出码退出，建暂存区失败退出 STAGING_FAILED，见 staging_from_prepare。
/// 包一层 sh：登录 shell 不一定是 POSIX sh。
fn sudo_prepare_command(with_password: bool) -> String {
    let auth = if with_password { "-S -p \"\"" } else { "-n" };
    format!(
        "sh -c 'LC_ALL=C sudo {auth} true || exit; \
         mktemp -d /var/tmp/.sshl-upload.XXXXXXXX 2>/dev/null || mktemp -d /tmp/.sshl-upload.XXXXXXXX || exit {STAGING_FAILED}'"
    )
}

/// sudo_prepare_command 的结果 → 暂存区路径。sudo 失败带上前端认的 SUDO_* 标记，建暂存区失败不带。
fn staging_from_prepare(status: u32, out: &str, err: &str) -> AppResult<String> {
    let staging = out.trim();
    if status == STAGING_FAILED || (status == 0 && staging.is_empty()) {
        return Err(AppError::Other(crate::tr!("创建暂存目录失败: {}", err.trim())));
    }
    if status != 0 {
        return Err(AppError::Other(format!("{}: {}", sudo_failure(err), err.trim())));
    }
    Ok(staging.to_string())
}

/// 登录用户没有目标目录写权限时的上传（前端在普通上传报 Permission denied 后、用户确认才调用）：
/// 1) 先验 sudo、建 0700 暂存区（sudo_prepare_command）；2) 以登录用户身份传到暂存区；
/// 3) sudo 以目标目录属主身份解包到位，无论成败都删暂存区（sudo_extract_command）。共两条 exec。
///
/// sudo 密码：前端传入 > 连接保存的登录密码 > 免密 sudo（-n）。
// 参数都是界面一次调用带来的，没有可复用的组合，不为凑数包结构体
#[allow(clippy::too_many_arguments)]
pub async fn file_upload_sudo(
    events: &Events,
    state: &AppState,
    session_id: String,
    local_path: String,
    remote_path: String,
    is_directory: bool,
    sudo_password: Option<String>,
    credential: Option<String>,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    let (dest_dir, name) = split_remote(&remote_path)
        .ok_or_else(|| AppError::Other(crate::tr!("无效的上传路径: {}", remote_path)))?;
    let password = pick_sudo_password(session.connection_id.as_deref(), credential.as_deref(), sudo_password, load_secret)?;
    let input = password.as_ref().map(|p| format!("{p}\n"));
    let stdin = input.as_deref().map(str::as_bytes);

    let (status, out, err) = exec_capture(open_exec_channel(&session).await?, &sudo_prepare_command(password.is_some()), stdin).await?;
    let staging = staging_from_prepare(status, &out, &err)?;

    let extracted = async {
        let staged = join_remote(&staging, &name);
        if is_directory {
            upload_tree_to(events, &sftp, &session_id, &local_path, &staged, &remote_path).await?;
        } else {
            upload_file_to(events, &sftp, &session_id, &local_path, &staged, &remote_path).await?;
        }
        let cmd = sudo_extract_command(password.is_some(), &staging, &dest_dir, &name);
        exec_capture(open_exec_channel(&session).await?, &cmd, stdin).await
    }.await;
    let (status, _, err) = match extracted {
        Ok(done) => done,
        Err(e) => {
            // 没走到「解包 + 删暂存区」那条命令（上传失败 / 通道出错）：单独删暂存区
            if let Ok(channel) = open_exec_channel(&session).await {
                let _ = exec_capture(channel, &format!("rm -rf -- {}", shell_quote(&staging)), None).await;
            }
            return Err(e);
        }
    };
    if status != 0 {
        return Err(AppError::Other(format!("{}: {}", sudo_failure(&err), err.trim())));
    }
    Ok(())
}

/// 编辑器存回一个登录用户没有写权限的文件（用户确认用 sudo 之后）：先验 sudo、建 0700 暂存区，以登录用户把内容传进去，
/// 再以 root 写进原来那个文件（[`sudo_write_command`]）。不像 [`file_upload_sudo`] 那样解包成目录属主的新文件：
/// 改的是 /etc/nginx/nginx.conf 这类文件，属主、权限都要原样。sudo 密码同 [`file_upload_sudo`]。
pub async fn file_save_sudo(
    events: &Events,
    state: &AppState,
    session_id: String,
    local_path: String,
    remote_path: String,
    sudo_password: Option<String>,
    credential: Option<String>,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    let password = pick_sudo_password(session.connection_id.as_deref(), credential.as_deref(), sudo_password, load_secret)?;
    let input = password.as_ref().map(|p| format!("{p}\n"));
    let stdin = input.as_deref().map(str::as_bytes);

    let (status, out, err) = exec_capture(open_exec_channel(&session).await?, &sudo_prepare_command(password.is_some()), stdin).await?;
    let staging = staging_from_prepare(status, &out, &err)?;

    let written = async {
        let staged = join_remote(&staging, "content");
        upload_file_to(events, &sftp, &session_id, &local_path, &staged, &remote_path).await?;
        let cmd = sudo_write_command(password.is_some(), &staging, &staged, &remote_path);
        exec_capture(open_exec_channel(&session).await?, &cmd, stdin).await
    }.await;
    let (status, _, err) = match written {
        Ok(done) => done,
        Err(e) => {
            // 没走到「写回 + 删暂存区」那条命令（传暂存失败 / 通道出错）：单独删暂存区
            if let Ok(channel) = open_exec_channel(&session).await {
                let _ = exec_capture(channel, &format!("rm -rf -- {}", shell_quote(&staging)), None).await;
            }
            return Err(e);
        }
    };
    if status != 0 {
        return Err(AppError::Other(format!("{}: {}", sudo_failure(&err), err.trim())));
    }
    Ok(())
}

/// 上传一个本地文件到 `remote_path`（新建或截断）。`on_progress` 接收累计已传字节数，调用方负责节流。
/// 读本地文件、写远端或收尾任一步出错，远端句柄照样关掉（见 close_in_background）。
/// 上传一个文件。先写同目录的隐藏临时文件 `.<名字>.<随机>.sshl-part`，传完再换成目标名：中途断线、出错、
/// 点停止，服务器上原有的同名文件都还是完整的旧内容，临时文件删掉。覆盖时沿用原文件的权限位。
/// 换名得到的是一个新文件、属主是自己、属组是自己的主组：属组不一样时先把临时文件改到原来的组（见 [`Swap`]）。
/// 目标是符号链接（要写进它指向的文件）、不归自己所有（属主不能变）、属组改不过去（自己不在那个组里），
/// 或者目录里建不了临时文件（目录不可写但文件本身可写；名字长的临时文件名会截短，见 PART_NAME_MAX）时，照旧直接写进目标。
async fn upload_file(
    sftp: &SftpSession,
    local_path: &str,
    remote_path: &str,
    on_progress: impl FnMut(u64),
) -> AppResult<()> {
    let existing = sftp.symlink_metadata(remote_path).await.ok();
    // 按类型位判断（russh-sftp 的 is_regular 用 contains，符号链接 0o120000 也算成普通文件）
    if existing.as_ref().is_some_and(|meta| meta.permissions.map(|mode| mode & 0o170000) != Some(0o100000)) {
        return upload_in_place(sftp, local_path, remote_path, on_progress).await;
    }
    // 覆盖时临时文件从建出来起就是原文件的权限：先按默认权限建、传完再改的话，原来只有自己能读的文件（0600 的 .env）
    // 在传的这段时间里别的用户也读得到新内容
    let mode = existing.as_ref().and_then(|meta| meta.permissions).map(|mode| mode & 0o7777);
    let Some((part, mut file)) = create_remote_part(sftp, remote_path, mode).await else {
        return upload_in_place(sftp, local_path, remote_path, on_progress).await;
    };
    if let Some(meta) = &existing {
        let ready = match swap_for(meta, file.metadata().await.ok().as_ref()) {
            Swap::Ready => true,
            // 在写内容之前改：传的途中新内容也只有原来那个组读得到
            Swap::Regroup { uid, gid } => {
                let attrs = russh_sftp::protocol::FileAttributes { uid: Some(uid), gid: Some(gid), ..Default::default() };
                file.set_metadata(attrs).await.is_ok()
            }
            Swap::InPlace => false,
        };
        if !ready {
            close_in_background(file);
            let _ = sftp.remove_file(&part).await;
            return upload_in_place(sftp, local_path, remote_path, on_progress).await;
        }
    }
    let written = async {
        stream_to_remote(local_path, &mut file, remote_path, on_progress).await?;
        // 服务器的 umask 可能把建文件时给的权限削掉几位（0664 → 0644）：补回原样。改的是已经打开的这个文件（fsetstat）；
        // 按路径改的话，以 root 传文件时目录里别的用户可以把临时文件换成指向 /etc/shadow 的符号链接，权限就改到那上面去了
        if let Some(mode) = mode {
            let attrs = russh_sftp::protocol::FileAttributes { permissions: Some(mode), ..Default::default() };
            let _ = file.set_metadata(attrs).await;
        }
        file.shutdown().await
            .map_err(|e| AppError::Sftp(format!("close {remote_path}: {e}")))
    }.await;
    if let Err(e) = written {
        close_in_background(file);
        let _ = sftp.remove_file(&part).await;
        return Err(e);
    }
    // SFTP 的 rename 不覆盖已有文件（OpenSSH 用 link + unlink）：先删旧的再换名，空档只在这两个请求之间
    if existing.is_some() {
        if let Err(e) = sftp.remove_file(remote_path).await {
            let _ = sftp.remove_file(&part).await;
            return Err(AppError::Sftp(format!("replace {remote_path}: {e}")));
        }
    }
    // 旧文件已经删了：换名失败时留着临时文件（里面是完整的新内容），报错里给出它的位置
    sftp.rename(&part, remote_path).await
        .map_err(|e| AppError::Sftp(format!("rename {part} -> {remote_path}: {e}")))
}

/// 覆盖上传时，临时文件能不能换过去顶替原文件：换过去的就是这个新文件，属主、属组都要和原来一样
/// （/var/www/app/.env 是 deploy:www-data 0640，换成 deploy:deploy 的话网站就读不了了）。
#[derive(Debug, PartialEq, Eq)]
enum Swap {
    /// 已经一样了。
    Ready,
    /// 属主一样、属组不一样：先把临时文件改到原来的组（自己不在那个组里就改不了，改为直接写进目标）。
    /// uid 一起给（就是原来的属主）：SFTP 里属主、属组是同一个字段，只给 gid 的话 uid 会按 0 发出去。
    Regroup { uid: u32, gid: u32 },
    /// 属主不一样（或者看不到）：属主改不了，只能直接写进目标。
    InPlace,
}

/// `existing` 是原文件，`created` 是刚建好的临时文件（读不到为 None）。
fn swap_for(existing: &Metadata, created: Option<&Metadata>) -> Swap {
    let (Some(uid), Some(created)) = (existing.uid, created) else { return Swap::InPlace };
    if created.uid != Some(uid) {
        return Swap::InPlace;
    }
    match existing.gid {
        Some(gid) if created.gid != Some(gid) => Swap::Regroup { uid, gid },
        _ => Swap::Ready,
    }
}

/// 临时文件名 `.<原名>.<8 位十六进制>.sshl-part` 里原名那段最多这么多字节：整个名字不超过 255 字节（NAME_MAX；
/// Linux 按字节算，macOS 按字算，取严的）。原名长的截短，不然临时文件建不出来：下载整个失败，上传只能直接写进目标。
const PART_NAME_MAX: usize = 255 - ".".len() - ".00000000.sshl-part".len();

/// 原名在临时文件名里用多长（字节）：最多 PART_NAME_MAX，不切开一个字（UTF-8 的后续字节是 0b10xxxxxx，退到字的开头）。
fn part_name_len(name: &[u8]) -> usize {
    if name.len() <= PART_NAME_MAX {
        return name.len();
    }
    let mut end = PART_NAME_MAX;
    while end > 0 && name[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    end
}

/// 在目标旁边新建临时文件（不覆盖已有的）；建不了返回 None，调用方改为直接写目标。
/// `mode`：建出来就用这个权限（覆盖已有文件时是它的权限位）；None = 新文件，照服务器的默认。
async fn create_remote_part(sftp: &SftpSession, remote_path: &str, mode: Option<u32>) -> Option<(String, russh_sftp::client::fs::File)> {
    let (dir, name) = split_remote(remote_path)?;
    let name = &name[..part_name_len(name.as_bytes())];
    let part = format!("{}/.{name}.{:08x}.sshl-part", dir.trim_end_matches('/'), rand::random::<u32>());
    let attrs = russh_sftp::protocol::FileAttributes { permissions: mode, ..Default::default() };
    let file = sftp.open_with_flags_and_attributes(&part, OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE, attrs).await.ok()?;
    Some((part, file))
}

/// 直接写进目标（截断后写）。
async fn upload_in_place(
    sftp: &SftpSession,
    local_path: &str,
    remote_path: &str,
    on_progress: impl FnMut(u64),
) -> AppResult<()> {
    let mut file = sftp.open_with_flags(
        remote_path,
        OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
    ).await.map_err(|e| AppError::Sftp(format!("open remote {remote_path}: {e}")))?;
    let result = async {
        stream_to_remote(local_path, &mut file, remote_path, on_progress).await?;
        file.shutdown().await
            .map_err(|e| AppError::Sftp(format!("close {remote_path}: {e}")))
    }.await;
    if result.is_err() {
        close_in_background(file);
    }
    result
}

/// 分块从本地文件流式写入 SFTP 远端句柄，避免大文件一次性读进内存。
/// 下载侧本来就是 64KB 流式的，上传侧此前用 `fs::read` 全量加载，几 GB 文件会 OOM。
/// `on_progress` 接收累计已传字节数，调用方负责节流。
async fn stream_to_remote<W>(
    local_path: &str,
    file: &mut W,
    remote_path: &str,
    mut on_progress: impl FnMut(u64),
) -> AppResult<()>
where
    W: AsyncWriteExt + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut local = tokio::fs::File::open(local_path).await?;
    let mut buf = vec![0u8; TRANSFER_CHUNK];
    let mut transferred: u64 = 0;
    loop {
        check_cancelled()?;
        let n = local.read(&mut buf).await?;
        if n == 0 { break; }
        file.write_all(&buf[..n]).await
            .map_err(|e| AppError::Sftp(format!("write {remote_path}: {e}")))?;
        transferred += n as u64;
        on_progress(transferred);
    }
    Ok(())
}

/// 与 `stream_to_remote` 对称：分块把 SFTP 远端句柄流式写进本地文件，返回累计字节数。
/// `on_progress` 接收累计已传字节数，调用方负责节流。
async fn stream_to_local<R, W>(
    remote: &mut R,
    local: &mut W,
    remote_path: &str,
    mut on_progress: impl FnMut(u64),
) -> AppResult<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: AsyncWriteExt + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = vec![0u8; TRANSFER_CHUNK];
    let mut transferred: u64 = 0;
    loop {
        check_cancelled()?;
        let n = remote.read(&mut buf).await
            .map_err(|e| AppError::Sftp(format!("read {remote_path}: {e}")))?;
        if n == 0 { break; }
        local.write_all(&buf[..n]).await?;
        transferred += n as u64;
        on_progress(transferred);
    }
    local.flush().await?;
    Ok(transferred)
}

tokio::task_local! {
    /// 当前传输的停止开关：界面点「停止」时置位，读写循环每传一块检查一次。
    static CANCEL: Arc<AtomicBool>;
}

/// 在能停止的传输里跑 `fut`：`flag` 置位后，读写在下一块时以 `AppError::Cancelled` 结束，
/// 和出错一样清掉临时文件、关好句柄（上传不动服务器上原有的同名文件，下载不动本地的）。
/// 传输里的并发都在同一个任务里（join_all / FuturesUnordered），都看得到这个开关。
pub async fn cancellable<F: Future>(flag: Arc<AtomicBool>, fut: F) -> F::Output {
    CANCEL.scope(flag, fut).await
}

fn check_cancelled() -> AppResult<()> {
    if CANCEL.try_with(|flag| flag.load(Ordering::Relaxed)).unwrap_or(false) {
        return Err(AppError::Cancelled);
    }
    Ok(())
}

/// 关掉用完的远端句柄，不等回复。只 drop 也会发 CLOSE，但 russh-sftp 只有等到 CLOSE 的回复才给已开句柄
/// 计数减一，drop 掉的句柄永远占着计数：服务端声明了句柄上限（OpenSSH limits 扩展为 1019）时，同一 SFTP
/// 会话累计下载约一千个文件后，open / 列目录全部报 "handle limit reached"，只能重连。
/// 写失败过的句柄，shutdown 先逐个取排队的写确认、遇到失败的就报错返回（已取出的出队），这一次不发 CLOSE；
/// 写确认至多 max_concurrent_writes 个，所以多试几次，最后一次一定轮到 CLOSE。
/// CLOSE 在这里就发出去（先推一步，回复才交给后台去等）：它排在调用方接下来发的请求前面，服务器先关这个、再开下一个，
/// 同时开着的句柄不超过同时在传的文件数。整个交给后台任务的话，下一个文件的 OPEN 常常抢在前面，服务器上最多开着两倍：
/// OpenSSH 同时开到第 129 个句柄时（见 vendor/README.md 的 russh-sftp 补丁一），别家的服务器开到它自己的上限时就出错。
fn close_in_background(mut file: russh_sftp::client::fs::File) {
    use futures::FutureExt;
    let attempts = russh_sftp::client::Config::default().max_concurrent_writes + 1;
    let mut closing = Box::pin(async move {
        for _ in 0..attempts {
            if file.shutdown().await.is_ok() {
                break;
            }
        }
    });
    if (&mut closing).now_or_never().is_none() {
        tokio::spawn(closing);
    }
}

/// 下载的临时文件：与目标同目录的隐藏文件 `.<名字>.<随机>.sshl-part`，写完（各写句柄都已 flush）commit 时才
/// rename 成最终名（同目录 rename 原子，覆盖已有的同名文件）。没 commit 就被丢弃——读写出错、通道卡死报错、
/// 下载 future 被取消——时删掉它：失败的下载不留下和完整文件同名的残片，原有的同名文件也原样保留。
/// 名字总带随机段（O_EXCL 新建，撞了再换）：固定的 `.<名字>.sshl-part` 可能正好是目录下载里另一个远端文件的名字，
/// 那个文件下完 rename 过来会顶掉正在写的临时文件。
struct PartFile {
    path: PathBuf,
    committed: bool,
}

impl PartFile {
    /// `mode`：服务器上那个文件的权限位。新文件照它建（同 OpenSSH 的 sftp get：0600 的私钥、.env 下下来也只有自己能读，
    /// 可执行的还能执行），自己总能写，照样受 umask 管；不知道（None）按默认的 0666。覆盖已有文件时 commit 换成它原来的权限。
    async fn create(target: &Path, mode: Option<u32>) -> AppResult<(Self, tokio::fs::File)> {
        let target = target.to_path_buf();
        let (part, file) = local_io(move || Self::create_blocking(&target, mode)).await?;
        Ok((part, tokio::fs::File::from_std(file)))
    }

    fn create_blocking(target: &Path, mode: Option<u32>) -> AppResult<(Self, std::fs::File)> {
        let mode = mode.map_or(0o666, |mode| mode & 0o777 | 0o200);
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        let name = target.file_name()
            .ok_or_else(|| AppError::Other(crate::tr!("无效的下载路径: {}", target.display())))?;
        let name = std::ffi::OsStr::from_bytes(&name.as_bytes()[..part_name_len(name.as_bytes())]);
        loop {
            let mut part = std::ffi::OsString::from(".");
            part.push(name);
            part.push(format!(".{:08x}.sshl-part", rand::random::<u32>()));
            let path = target.with_file_name(part);
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&path) {
                Ok(file) => return Ok((Self { path, committed: false }, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// 下完换成最终名。覆盖已有文件时沿用它的权限位（可执行脚本不丢 +x）；目标是符号链接时照旧写进链接指向的文件，
    /// 不把链接本身换成普通文件——指向的文件可能在别的目录 / 卷上，rename 不过去，只能拷进去（这一步非原子，同改动前）。
    async fn commit(self, target: &Path) -> AppResult<()> {
        let target = target.to_path_buf();
        local_io(move || self.commit_blocking(&target)).await
    }

    fn commit_blocking(mut self, target: &Path) -> AppResult<()> {
        match std::fs::symlink_metadata(target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let mut src = std::fs::File::open(&self.path)?;
                // 不用 fs::copy：它会把临时文件的权限也拷到目标上
                let mut dst = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(target)?;
                std::io::copy(&mut src, &mut dst)?;
                // 临时文件交给 Drop 删
                return Ok(());
            }
            Ok(meta) => {
                let _ = std::fs::set_permissions(&self.path, meta.permissions());
            }
            Err(_) => {}
        }
        std::fs::rename(&self.path, target)?;
        self.committed = true;
        Ok(())
    }
}

/// 本地文件操作放到阻塞线程上做（同 tokio::fs，只是几步合成一次）。
async fn local_io<T: Send + 'static>(work: impl FnOnce() -> AppResult<T> + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| AppError::Other(format!("local file task: {e}")))?
}

/// 同时在落盘的小文件个数：建临时文件、写、换名在一个阻塞任务里做完，文件描述符只在这期间开着。
/// 一批回复同时到（一个 TCP 包里几十个文件的内容）时不各起一个线程、各占一个描述符：macOS 给图形应用的上限是 256 个。
static LOCAL_WRITES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

/// 把已经读进内存的小文件写到 `target`：先写临时文件再换成最终名（见 PartFile）。
async fn write_local(target: &Path, mode: Option<u32>, chunks: Vec<Vec<u8>>) -> AppResult<()> {
    let _writing = LOCAL_WRITES.acquire().await.map_err(|e| AppError::Other(format!("local file task: {e}")))?;
    let target = target.to_path_buf();
    local_io(move || {
        use std::io::Write;
        let (part, mut file) = PartFile::create_blocking(&target, mode)?;
        for chunk in &chunks {
            file.write_all(chunk)?;
        }
        drop(file);
        part.commit_blocking(&target)
    })
    .await
}

/// 小文件的第一轮读：读到的各块（首尾相接，从 0 开始）、一共多少字节、是不是已经读到头。
struct Flight {
    chunks: Vec<Vec<u8>>,
    len: u64,
    eof: bool,
}

/// 小文件打开以后的第一轮：照列目录时的大小 `expected`，把各块的 READ 和「末尾再读一次」同时发出去，一个往返全回来。
/// 一问一答的话，再小的文件也要读两次（第二次才答 EOF），白等一个往返；几块的文件一块等一个往返。
/// 是不是读完了只认服务器答的 EOF，不信 `expected`、也不把「读到的比要的少」当成到头：文件可能在列目录之后变长、
/// 被换成更大的，有的服务器一次给不满。每个 READ 要 `step` 字节（见 [`read_step`]）。回复按偏移接：哪一块接不上
/// 前面读到的末尾（前一块没给满、文件变短了或变长了），它和后面的都不要，`eof` 为 false，调用方从 `len` 接着一块块读。
/// `read_at(偏移, 长度)`：读到的字节，到头了为 None。
async fn first_flight<R, Fut, E>(step: u64, expected: u64, read_at: R) -> Result<Flight, E>
where
    R: Fn(u64, u32) -> Fut,
    Fut: Future<Output = Result<Option<Vec<u8>>, E>>,
{
    let step = step.clamp(1, u32::MAX as u64);
    let blocks = expected.div_ceil(step);
    let mut offsets: Vec<u64> = (0..blocks.min(FLIGHT_BLOCKS)).map(|i| i * step).collect();
    if blocks <= FLIGHT_BLOCKS {
        offsets.push(expected);
    }
    let replies = futures::future::join_all(offsets.iter().map(|&offset| read_at(offset, step as u32))).await;
    let mut flight = Flight { chunks: Vec::new(), len: 0, eof: false };
    for (offset, reply) in offsets.into_iter().zip(replies) {
        if offset != flight.len {
            break;
        }
        match reply? {
            Some(data) => {
                flight.len += data.len() as u64;
                flight.chunks.push(data);
            }
            None => {
                flight.eof = true;
                break;
            }
        }
    }
    Ok(flight)
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 单句柄下载到 `local_path`（小文件），返回累计字节数。两个往返：打开，再一轮把整个文件读回来（见 [`first_flight`]），
/// 读进内存后落盘（先写临时文件再换成最终名，见 PartFile）。`expected` 是列目录 / stat 时的大小，`mode` 是服务器上
/// 这个文件的权限位（见 [`PartFile::create`]）。第一轮没读到头（文件变了、服务器一次给不满、大小不知道）就接着一块块读，
/// 边读边写：不管文件实际多大，内存里最多是第一轮那几块。
async fn download_small(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &Path,
    mode: Option<u32>,
    expected: u64,
    mut on_progress: impl FnMut(u64),
) -> AppResult<u64> {
    use tokio::io::AsyncSeekExt;
    let mut remote = sftp.open(remote_path).await
        .map_err(|e| AppError::Sftp(format!("open remote {remote_path}: {e}")))?;
    let result = async {
        let flight = first_flight(read_step(sftp), expected, |offset, len| remote.read_at(offset, len)).await
            .map_err(|e| AppError::Sftp(format!("read {remote_path}: {e}")))?;
        check_cancelled()?;
        on_progress(flight.len);
        if flight.eof {
            write_local(local_path, mode, flight.chunks).await?;
            return Ok(flight.len);
        }
        let (part, mut local) = PartFile::create(local_path, mode).await?;
        for chunk in &flight.chunks {
            local.write_all(chunk).await?;
        }
        remote.seek(std::io::SeekFrom::Start(flight.len)).await
            .map_err(|e| AppError::Sftp(format!("seek {remote_path}: {e}")))?;
        let rest = stream_to_local(&mut remote, &mut local, remote_path, |read| on_progress(flight.len + read)).await?;
        part.commit(local_path).await?;
        Ok(flight.len + rest)
    }.await;
    close_in_background(remote);
    result
}

/// 把 [0, total) 切成至多 `segments` 段，段长按 TRANSFER_CHUNK 对齐，让每个 READ 都是整块。
fn segment_ranges(total: u64, segments: usize) -> Vec<(u64, u64)> {
    let chunk = TRANSFER_CHUNK as u64;
    let per = total.div_ceil(segments.max(1) as u64).div_ceil(chunk).max(1) * chunk;
    (0..segments as u64)
        .map(|i| (i * per, ((i + 1) * per).min(total)))
        .filter(|(start, end)| start < end)
        .collect()
}

/// 分段并发下载：段 0 用调用方已打开的远端句柄 `first`，其余段用 `open_remote` 各开一个；
/// 本地各段都用 `open_local` 开独立句柄。seek 到段首后顺序读写，返回累计字节数。本地文件不预分配长度——
/// 各段写到自己的偏移，最终长度自然等于实际写到的末尾。非最后一段提前 EOF 说明文件在下载中变短，
/// 直接报错，不留下零填充的空洞；最后一段不设上界读到 EOF。每段的远端句柄用完交给 `release` 关闭。
/// 任一段出错，其余段读完手上这一块就停，等各段都交还句柄才返回第一个错误：直接丢弃在途的段会漏关它们的句柄。
// 打开 / 释放句柄的回调各管一端，测试里要单独替换，合成结构体反而难读
#[allow(clippy::too_many_arguments)]
async fn download_segmented<R, W, OR, ORF, OL, OLF>(
    total: u64,
    segments: usize,
    first: R,
    open_remote: OR,
    open_local: OL,
    release: impl Fn(R),
    remote_path: &str,
    on_progress: impl Fn(u64),
) -> AppResult<u64>
where
    R: tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin,
    W: AsyncWriteExt + tokio::io::AsyncSeek + Unpin,
    OR: Fn() -> ORF,
    ORF: Future<Output = AppResult<R>>,
    OL: Fn() -> OLF,
    OLF: Future<Output = AppResult<W>>,
{
    use std::io::SeekFrom;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let ranges = segment_ranges(total, segments);
    let last = ranges.len().saturating_sub(1);
    let transferred = AtomicU64::new(0);
    let failed = AtomicBool::new(false);
    let (open_remote, open_local, release, transferred_ref, failed_ref, on_progress) =
        (&open_remote, &open_local, &release, &transferred, &failed, &on_progress);
    let mut first = Some(first);
    let workers: Vec<_> = ranges.into_iter().enumerate().map(|(i, (start, end))| {
        let opened = first.take();
        let segment = async move {
            let mut remote = match opened {
                Some(remote) => remote,
                None => open_remote().await?,
            };
            let result = async {
                let mut local = open_local().await?;
                remote.seek(SeekFrom::Start(start)).await
                    .map_err(|e| AppError::Sftp(format!("seek {remote_path}: {e}")))?;
                local.seek(SeekFrom::Start(start)).await?;
                let mut buf = vec![0u8; TRANSFER_CHUNK];
                let mut pos = start;
                // 别的段出错了就不再读：整个下载反正要报错
                while !failed_ref.load(Ordering::Relaxed) {
                    check_cancelled()?;
                    let want = if i == last {
                        TRANSFER_CHUNK
                    } else {
                        (end - pos).min(TRANSFER_CHUNK as u64) as usize
                    };
                    if want == 0 { break; }
                    let n = remote.read(&mut buf[..want]).await
                        .map_err(|e| AppError::Sftp(format!("read {remote_path}: {e}")))?;
                    if n == 0 {
                        if i != last {
                            return Err(AppError::Sftp(format!(
                                "{remote_path} shrank during download (EOF at {pos}, expected {end})"
                            )));
                        }
                        break;
                    }
                    local.write_all(&buf[..n]).await?;
                    pos += n as u64;
                    on_progress(transferred_ref.fetch_add(n as u64, Ordering::Relaxed) + n as u64);
                }
                local.flush().await?;
                Ok::<(), AppError>(())
            }.await;
            release(remote);
            result
        };
        async move {
            let result = segment.await;
            if result.is_err() {
                failed_ref.store(true, Ordering::Relaxed);
            }
            result
        }
    }).collect();
    // 没有段（total = 0）时段 0 的句柄没人用
    if let Some(unused) = first {
        release(unused);
    }
    for result in futures::future::join_all(workers).await {
        result?;
    }
    Ok(transferred.into_inner())
}

/// 大文件分段下载到 `local_path`。先开段 0 的远端句柄，成功了才建本地的临时文件：能 stat 但没有读权限
/// （如 root 的大日志）时本地什么都不动。这个句柄就是段 0，不再单独探测一次（省一对 open / close）；
/// 其余段之后各自打开。各段并发写同一个临时文件，全部下完才换成最终名（见 PartFile）。
async fn download_large(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &Path,
    mode: Option<u32>,
    total: u64,
    on_progress: impl Fn(u64),
) -> AppResult<u64> {
    let first = sftp.open(remote_path).await
        .map_err(|e| AppError::Sftp(format!("open remote {remote_path}: {e}")))?;
    let part = match PartFile::create(local_path, mode).await {
        Ok((part, _)) => part,
        Err(e) => {
            close_in_background(first);
            return Err(e);
        }
    };
    let part_path = part.path.as_path();
    let transferred = download_segmented(
        total,
        DOWNLOAD_SEGMENTS,
        first,
        move || async move {
            sftp.open(remote_path).await
                .map_err(|e| AppError::Sftp(format!("open remote {remote_path}: {e}")))
        },
        move || async move {
            Ok(tokio::fs::OpenOptions::new().write(true).open(part_path).await?)
        },
        close_in_background,
        remote_path,
        on_progress,
    ).await?;
    part.commit(local_path).await?;
    Ok(transferred)
}

/// 一批要下载的文件：小文件至多 `concurrency` 个同时传，按在途字节预算并发（整个文件一轮读回来，在途的就是它的大小）；
/// ≥ SEGMENTED_DOWNLOAD_MIN 的大文件在小文件之后逐个分段下载（自带 DOWNLOAD_SEGMENTS 路 READ）。
/// 两批不重叠，在途 READ 始终 ≤ DOWNLOAD_IN_FLIGHT_BYTES，与单文件分段下载持平。
async fn download_dir_files<T, FS, FutS, FL, FutL>(
    files: Vec<(T, u64)>,
    concurrency: usize,
    small: FS,
    large: FL,
) -> AppResult<()>
where
    FS: Fn(T) -> FutS,
    FutS: Future<Output = AppResult<()>>,
    FL: Fn(T, u64) -> FutL,
    FutL: Future<Output = AppResult<()>>,
{
    let (large_files, small_files): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|(_, size)| *size >= SEGMENTED_DOWNLOAD_MIN);
    transfer_with_budget(small_files, concurrency, DOWNLOAD_IN_FLIGHT_BYTES, small).await?;
    for (item, size) in large_files {
        large(item, size).await?;
    }
    Ok(())
}

/// 并发处理一批 (文件, 在途字节)，按原顺序放行：同时在传的不超过 `max_files` 个，在途字节之和不超过
/// `budget`（超过 budget 的按 budget 计，即独占）；队首放不下就等前面的传完。出错后不再放行新的，
/// 等在传的都结束再返回第一个错误：直接丢弃在传的 future 会漏关它们开着的远端句柄（在途数据受 budget 限，等不了多久）。
async fn transfer_with_budget<T, F, Fut>(
    items: Vec<(T, u64)>,
    max_files: usize,
    budget: u64,
    transfer: F,
) -> AppResult<()>
where
    F: Fn(T) -> Fut,
    Fut: Future<Output = AppResult<()>>,
{
    let transfer = &transfer;
    let mut queue = items.into_iter().map(|(item, cost)| (item, cost.min(budget))).peekable();
    let mut running = stream::FuturesUnordered::new();
    let mut used = 0;
    let mut failed = None;
    loop {
        // 没有在传的时候队首一定放得下（cost 已截到 budget），所以不会空转
        while failed.is_none() && running.len() < max_files.max(1) && queue.peek().is_some_and(|(_, cost)| used + cost <= budget) {
            let (item, cost) = queue.next().unwrap();
            used += cost;
            running.push(async move { transfer(item).await.map(|()| cost) });
        }
        match running.next().await {
            Some(Ok(cost)) => used -= cost,
            Some(Err(e)) => {
                failed.get_or_insert(e);
            }
            None => return failed.map_or(Ok(()), Err),
        }
    }
}

/// 按层建目录：同层并发（父目录都在上一层），层与层之间按顺序；任一失败即停。
async fn create_dir_levels<'a, D, F, Fut>(levels: &'a [Vec<D>], create: F) -> AppResult<()>
where
    F: Fn(&'a D) -> Fut,
    Fut: Future<Output = AppResult<()>>,
{
    use futures::TryStreamExt;
    for level in levels {
        stream::iter(level).map(Ok).try_for_each_concurrent(DIR_OP_CONCURRENCY, &create).await?;
    }
    Ok(())
}

pub async fn file_download(
    events: &Events,
    state: &AppState,
    session_id: String,
    remote_path: String,
    local_path: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    download_file_to(events, &sftp, &session_id, remote_path, local_path).await
}

/// 下载单个文件到 `local_path`。只下普通文件（跟随链接，同 [`local_regular_file_len`]）：服务器上的命名管道一打开，
/// sftp-server 就卡在那儿等写的人，整个 SFTP 会话等到停滞超时（`SFTP_STALL`）才报错。服务器没给类型时照常下。
async fn download_file_to(
    events: &Events,
    sftp: &SftpSession,
    session_id: &str,
    remote_path: String,
    local_path: String,
) -> AppResult<()> {
    let meta = sftp.metadata(&remote_path).await
        .map_err(|e| AppError::Sftp(format!("stat {remote_path}: {e}")))?;
    if meta.permissions.is_some_and(|mode| mode & 0o170000 != 0o100000) {
        return Err(AppError::not_regular_file(&remote_path));
    }
    let total = meta.size.unwrap_or(0);

    if let Some(parent) = Path::new(&local_path).parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    // 进度事件按 100ms 节流：每块一次 emit 会让 1GB 文件产生上万次 IPC + 字符串 clone，
    // 淹没 webview 事件队列。只在间隔过去或传输完成时才 emit。
    // 分段下载时各段并发回调，节流时间戳放 Mutex 里共享。
    let last_emit = std::sync::Mutex::new(std::time::Instant::now());
    let on_progress = |transferred: u64| {
        let mut last = last_emit.lock().unwrap();
        if last.elapsed() >= std::time::Duration::from_millis(100) {
            emit_download_progress(events, DownloadProgress {
                session_id: session_id.to_string(),
                remote_path: remote_path.clone(),
                transferred,
                total,
                files_done: None,
                files_total: None,
            });
            *last = std::time::Instant::now();
        }
    };
    let transferred = if total >= SEGMENTED_DOWNLOAD_MIN {
        download_large(sftp, &remote_path, Path::new(&local_path), meta.permissions, total, &on_progress).await?
    } else {
        download_small(sftp, &remote_path, Path::new(&local_path), meta.permissions, total, &on_progress).await?
    };
    // 收尾事件：保证进度条最终走到 100%（节流可能漏掉最后一段）。
    emit_download_progress(events, DownloadProgress {
        session_id: session_id.to_string(),
        remote_path,
        transferred,
        total,
        files_done: None,
        files_total: None,
    });
    Ok(())
}

pub async fn file_create_remote_directory(
    state: &AppState,
    session_id: String,
    remote_path: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    create_remote_dir_all(&sftp, &remote_path).await
}

/// mkdir -p：一级级建，已有的目录不算错。最后要的那个目录没有（没写权限、同名的是文件）就报错：
/// 新建文件夹对话框靠它弹「新建文件夹失败」，以前一律返回成功，框关了、文件夹却没建出来。
async fn create_remote_dir_all(sftp: &SftpSession, remote_path: &str) -> AppResult<()> {
    let mut accum = String::new();
    let mut last = Ok(());
    for part in remote_path.split('/') {
        if part.is_empty() { accum.push('/'); continue; }
        if !accum.ends_with('/') { accum.push('/'); }
        accum.push_str(part);
        // 中间几级已经有了（报「已存在」）照常往下建，成不成看最后一级
        last = sftp.create_dir(&accum).await;
    }
    let Err(e) = last else { return Ok(()) };
    match sftp.metadata(remote_path).await {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(AppError::name_taken(remote_path)),
        Err(_) => Err(AppError::Sftp(format!("mkdir {remote_path}: {e}"))),
    }
}

/// 目录传输进度事件的节流间隔（与单文件传输一致）。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// 目录传输计划：先完整遍历，拿到全部子目录和每个文件的大小，才有总量和百分比；
/// 遍历结果直接用于传输，不重复列目录。dirs 按层分组（第 0 层是根，每层的父目录都在上一层），
/// files 为 (源, 目标, 字节数)，顺序同逐层遍历。
struct DirPlan<S, D> {
    dirs: Vec<Vec<D>>,
    files: Vec<(S, D, u64)>,
}

impl<S, D> DirPlan<S, D> {
    fn total_bytes(&self) -> u64 {
        self.files.iter().map(|(_, _, size)| size).sum()
    }
}

/// 上传前遍历本地目录。整棵树在一个阻塞任务里用 std::fs 走完（tokio::fs 每条元数据都各起一次
/// spawn_blocking）；目录判断用 DirEntry 的类型（不跟随符号链接，多数文件系统不用额外 stat），
/// 只对文件取大小，跟随符号链接取目标的，与实际传输的字节数一致。
/// 只传普通文件（下载同样，见 [`list_remote_dir`]）：指向文件的链接传它指向的内容；指向目录的链接（pnpm 的 node_modules、
/// 框架包里的 Versions/Current）、坏链接、命名管道、套接字跳过——以前读目录报 EISDIR、打开坏链接报错，整个上传失败，
/// 打开命名管道则一直等写的人，上传卡死。
async fn scan_local(local: PathBuf, remote: String) -> AppResult<DirPlan<PathBuf, String>> {
    tokio::task::spawn_blocking(move || {
        let mut plan = DirPlan { dirs: vec![vec![remote.clone()]], files: Vec::new() };
        let mut level = vec![(local, remote)];
        while !level.is_empty() {
            let mut next = Vec::new();
            for (dir_local, dir_remote) in &level {
                for entry in std::fs::read_dir(dir_local)? {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    let (child_local, child_remote) = (entry.path(), join_remote(dir_remote, &name));
                    if entry.file_type()?.is_dir() {
                        next.push((child_local, child_remote));
                    } else if let Some(meta) = std::fs::metadata(&child_local).ok().filter(|meta| meta.is_file()) {
                        plan.files.push((child_local, child_remote, meta.len()));
                    }
                }
            }
            if !next.is_empty() {
                plan.dirs.push(next.iter().map(|(_, remote)| remote.clone()).collect());
            }
            level = next;
        }
        Ok(plan)
    })
    .await
    .map_err(|e| AppError::Other(format!("scan local directory: {e}")))?
}

/// 目录列表里的名字能不能当一个文件名用。名字是服务器给的，真实的文件名里不会有 `/`：带 `/` 的
/// （`../../.zshrc`、`/Users/me/.ssh/authorized_keys`）拼到本地路径上会落到目标目录外面，绝对路径还会整个顶掉目标目录。
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// 列目录时最多并着发这么多个 READDIR（见 [`read_dir_batches`]）。
const READDIR_AHEAD: usize = 32;

/// 把一个目录列完：`readdir()` 要下一批目录项，没有了为 None。服务器一批只给一部分（OpenSSH 一批最多 100 项），
/// 一问一答的话每批等一个往返，末了还要再等一个才知道没有了：一万个文件的目录是 101 个往返。
/// 这里几个 READDIR 一起发，从 2 个起（一般的目录正好：一个拿到全部、一个拿到「没有了」），没列完就翻倍，
/// 到 READDIR_AHEAD 为止；多要的只是多收几句「没有了」。同一个句柄上的请求，协议要求服务器照收到的先后处理、
/// 结果同一问一答时一样（draft-ietf-secsh-filexfer-02 第 6.1 节）；回复这里照发的先后接。
async fn read_dir_batches<T, R, Fut, E>(readdir: R) -> Result<Vec<T>, E>
where
    R: Fn() -> Fut,
    Fut: Future<Output = Result<Option<Vec<T>>, E>>,
{
    let mut entries = Vec::new();
    let mut ahead = 2;
    loop {
        for batch in futures::future::join_all((0..ahead).map(|_| readdir())).await {
            match batch? {
                Some(batch) => entries.extend(batch),
                None => return Ok(entries),
            }
        }
        ahead = (ahead * 2).min(READDIR_AHEAD);
    }
}

/// 一个远端目录里的全部项（名字, 属性），不含 `.` 和 `..`。同 russh-sftp 的 read_dir，少等几个往返：
/// READDIR 几个一起发（见 [`read_dir_batches`]），关目录句柄的回复不等（请求照样先发出去，见 close_in_background）。
/// 一般的目录两个往返（原来四个），一万个文件的八个（原来一百零三个）。
async fn read_dir_ahead(sftp: &SftpSession, dir: &str) -> Result<Vec<(String, Metadata)>, russh_sftp::client::error::Error> {
    use futures::FutureExt;
    use russh_sftp::client::error::Error;
    use russh_sftp::protocol::StatusCode;
    let raw = sftp.raw();
    let handle = raw.opendir(dir).await?.handle;
    let listed = read_dir_batches(|| async {
        match raw.readdir(handle.as_str()).await {
            // 空的一批也当成没有了：照协议不会有，真有的话一直要下去没完
            Ok(batch) if batch.files.is_empty() => Ok(None),
            Ok(batch) => Ok(Some(batch.files)),
            Err(Error::Status(status)) if status.status_code == StatusCode::Eof => Ok(None),
            Err(e) => Err(e),
        }
    })
    .await;
    let raw = raw.clone();
    let mut closing = Box::pin(async move {
        let _ = raw.close(handle).await;
    });
    if (&mut closing).now_or_never().is_none() {
        tokio::spawn(closing);
    }
    Ok(listed?.into_iter().filter(|file| file.filename != "." && file.filename != "..").map(|file| (file.filename, file.attrs)).collect())
}

/// 列一个远端目录：(名称, 是否目录, 字节数, 权限位)，供 scan_remote 用。同上传（[`scan_local`]）只要目录和普通文件：
/// 指向文件的符号链接按它指向的文件算（大小、权限都是那个文件的）；指向目录的链接（`lib64 -> lib`、`current -> releases/…`，
/// 跟进去可能绕回上层）、坏链接、命名管道、套接字、设备不列——以前当成文件去下：读目录报错、打不开坏链接，整个下载失败；
/// 打开命名管道时 sftp-server 一直等写的人，整条 SFTP 会话卡住。
async fn list_remote_dir(sftp: &SftpSession, dir: String) -> AppResult<Vec<(String, bool, u64, Option<u32>)>> {
    const TYPE: u32 = 0o170000;
    let entries = read_dir_ahead(sftp, &dir).await
        .map_err(|e| AppError::Sftp(format!("read_dir {dir}: {e}")))?;
    let listed: Vec<(String, String, Metadata)> = entries.into_iter().map(|(name, meta)| {
        let full = join_remote(&dir, &name);
        (name, full, meta)
    }).collect();
    let links: Vec<bool> = listed.iter().map(|(_, _, meta)| meta.permissions.is_some_and(|mode| mode & TYPE == 0o120000)).collect();
    let resolved = follow_symlinks(listed, |full| async move { sftp.metadata(full).await.ok() }).await;
    Ok(resolved.into_iter().zip(links).filter_map(|((name, _, meta), link)| {
        let is_dir = match meta.permissions.map(|mode| mode & TYPE) {
            // 不给类型的服务器：照旧按文件下
            None => false,
            Some(0o040000) if !link => true,
            Some(0o100000) => false,
            _ => return None,
        };
        Some((name, is_dir, meta.size.unwrap_or(0), meta.permissions))
    }).collect())
}

/// 下载前遍历远端目录。`list` 列出一个远端目录的 (名称, 是否目录, 字节数)。
/// 逐层遍历，同层各目录并发列（至多 `concurrency` 个，每次两个 RTT），结果仍按列表顺序处理，与逐个遍历的顺序一致。
/// 某个目录列失败（或点了停止）后不再开始新的，等在列的都结束再返回错误：直接丢弃会漏关它们开着的远端目录句柄。
async fn scan_remote<L, Fut>(remote: String, local: PathBuf, concurrency: usize, list: L) -> AppResult<DirPlan<String, PathBuf>>
where
    L: Fn(String) -> Fut,
    Fut: Future<Output = AppResult<Vec<(String, bool, u64)>>>,
{
    let list = &list;
    let mut plan = DirPlan { dirs: vec![vec![local.clone()]], files: Vec::new() };
    let mut level = vec![(remote, local)];
    while !level.is_empty() {
        let failed = AtomicBool::new(false);
        let failed = &failed;
        let dirs: Vec<String> = level.iter().map(|(dir_remote, _)| dir_remote.clone()).collect();
        let listings: Vec<_> = stream::iter(dirs)
            .map(|dir| async move {
                // 已有目录列失败，整次遍历都要报错：还没开始的不再列（结果用不上）
                if failed.load(Ordering::Relaxed) {
                    return Ok(Vec::new());
                }
                // 目录很多的树光遍历就要一阵子：点了停止，从下一个目录起就不列了
                let listing = match check_cancelled() {
                    Ok(()) => list(dir).await,
                    Err(stopped) => Err(stopped),
                };
                if listing.is_err() {
                    failed.store(true, Ordering::Relaxed);
                }
                listing
            })
            .buffered(concurrency.max(1))
            .collect()
            .await;
        let listings = listings.into_iter().collect::<AppResult<Vec<_>>>()?;
        let mut next = Vec::new();
        for ((dir_remote, dir_local), entries) in level.iter().zip(listings) {
            for (name, is_dir, size) in entries {
                if name == "." || name == ".." { continue; }
                // 一个不对就整次不下：服务器在骗人，别的文件也不可信
                if !plain_name(&name) {
                    return Err(AppError::Sftp(crate::tr!("服务器给出了不合法的文件名：{}", name.escape_debug().to_string())));
                }
                let (child_remote, child_local) = (join_remote(dir_remote, &name), dir_local.join(&name));
                if is_dir {
                    next.push((child_remote, child_local));
                } else {
                    plan.files.push((child_remote, child_local, size));
                }
            }
        }
        if !next.is_empty() {
            plan.dirs.push(next.iter().map(|(_, local)| local.clone()).collect());
        }
        level = next;
    }
    Ok(plan)
}

/// 目录传输的整体进度。各文件回报自己的累计字节，这里换算成增量累加到全目录；
/// 按 interval 节流回调 (已传字节, 已完成文件数)，finish 时无条件再回调一次，保证进度走到终点。
struct DirProgress<F: Fn(u64, u64)> {
    interval: Duration,
    transferred: AtomicU64,
    files_done: AtomicU64,
    last_emit: Mutex<Instant>,
    emit: F,
}

impl<F: Fn(u64, u64)> DirProgress<F> {
    fn new(interval: Duration, emit: F) -> Self {
        Self {
            interval,
            transferred: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            last_emit: Mutex::new(Instant::now()),
            emit,
        }
    }

    /// 单个文件的进度回调，参数是该文件的累计字节数。
    fn file(&self) -> impl Fn(u64) + '_ {
        let seen = AtomicU64::new(0);
        move |current| {
            let delta = current.saturating_sub(seen.swap(current, Ordering::Relaxed));
            self.transferred.fetch_add(delta, Ordering::Relaxed);
            self.maybe_emit();
        }
    }

    fn file_done(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
        self.maybe_emit();
    }

    fn maybe_emit(&self) {
        let mut last = self.last_emit.lock().unwrap();
        if last.elapsed() >= self.interval {
            *last = Instant::now();
            drop(last);
            self.finish();
        }
    }

    fn finish(&self) {
        (self.emit)(self.transferred.load(Ordering::Relaxed), self.files_done.load(Ordering::Relaxed));
    }
}

pub async fn file_upload_directory(
    events: &Events,
    state: &AppState,
    session_id: String,
    local_path: String,
    remote_path: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    upload_tree_to(events, &sftp, &session_id, &local_path, &remote_path, &remote_path).await
}

/// 目录传输的进度快照，交给调用方转成上传 / 下载进度事件。
#[derive(Debug, Clone, Copy)]
struct DirCounts {
    transferred: u64,
    total: u64,
    files_done: u64,
    files_total: u64,
}

/// 上传整个本地目录到 `remote_path`；进度事件按 `progress_path` 上报。
async fn upload_tree_to(
    events: &Events,
    sftp: &SftpSession,
    session_id: &str,
    local_path: &str,
    remote_path: &str,
    progress_path: &str,
) -> AppResult<()> {
    upload_tree(sftp, local_path, remote_path, |c| {
        emit_upload_progress(events, UploadProgress {
            session_id: session_id.to_string(),
            remote_path: progress_path.to_string(),
            transferred: c.transferred,
            total: c.total,
            files_done: Some(c.files_done),
            files_total: Some(c.files_total),
        });
    }).await
}

/// 上传整个本地目录到 `remote_path`，进度按 PROGRESS_INTERVAL 节流交给 `emit`。
async fn upload_tree(
    sftp: &SftpSession,
    local_path: &str,
    remote_path: &str,
    emit: impl Fn(DirCounts),
) -> AppResult<()> {
    let plan = scan_local(PathBuf::from(local_path), remote_path.to_string()).await?;
    create_dir_levels(&plan.dirs, |dir: &String| async move {
        // mkdir -p 语义：已存在的目录不算错。其他失败（如 Permission denied）要报出来，
        // 否则后面开文件只会报 No such file，前端认不出权限问题，不会提示改用 sudo。
        let Err(e) = sftp.create_dir(dir).await else { return Ok(()) };
        match sftp.metadata(dir).await {
            Ok(meta) if meta.is_dir() => Ok(()),
            _ => Err(AppError::Sftp(format!("mkdir {dir}: {e}"))),
        }
    }).await?;
    let (total, files_total) = (plan.total_bytes(), plan.files.len() as u64);
    let progress = DirProgress::new(PROGRESS_INTERVAL, |transferred, files_done| {
        emit(DirCounts { transferred, total, files_done, files_total });
    });
    let (sftp_ref, progress_ref) = (&sftp, &progress);
    // 一个文件的在途写入至多 russh-sftp 的 8 路 pipeline × 块 ≈ UPLOAD_IN_FLIGHT_BYTES，按文件大小计（大文件独占）
    let files = plan.files.into_iter().map(|(local, remote, size)| ((local, remote), size)).collect();
    transfer_with_budget(files, DIR_FILE_CONCURRENCY, UPLOAD_IN_FLIGHT_BYTES, |(local, remote): (PathBuf, String)| async move {
        upload_file(sftp_ref, &local.to_string_lossy(), &remote, progress_ref.file()).await?;
        progress_ref.file_done();
        Ok(())
    }).await?;
    progress.finish();
    Ok(())
}

pub async fn file_download_directory(
    events: &Events,
    state: &AppState,
    session_id: String,
    remote_path: String,
    local_path: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    download_tree(&sftp, &remote_path, &local_path, |c| {
        emit_download_progress(events, DownloadProgress {
            session_id: session_id.clone(),
            remote_path: remote_path.clone(),
            transferred: c.transferred,
            total: c.total,
            files_done: Some(c.files_done),
            files_total: Some(c.files_total),
        });
    }).await
}

/// 下载整个远端目录到 `local_path`，进度按 PROGRESS_INTERVAL 节流交给 `emit`。
async fn download_tree(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &str,
    emit: impl Fn(DirCounts),
) -> AppResult<()> {
    let sftp_ref = sftp;
    let concurrency = download_concurrency(sftp);
    // 各文件在服务器上的权限位（列目录时就有）：本地文件照它建，见 PartFile::create
    let modes = Mutex::new(HashMap::new());
    let modes_ref = &modes;
    let plan = scan_remote(remote_path.to_string(), PathBuf::from(local_path), concurrency, |dir| async move {
        let entries = list_remote_dir(sftp_ref, dir.clone()).await?;
        let mut modes = modes_ref.lock().unwrap();
        Ok(entries.into_iter().map(|(name, is_dir, size, mode)| {
            if let Some(mode) = mode {
                modes.insert(join_remote(&dir, &name), mode);
            }
            (name, is_dir, size)
        }).collect())
    }).await?;
    let modes = modes.into_inner().unwrap();
    let modes_ref = &modes;
    for dir in plan.dirs.iter().flatten() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let (total, files_total) = (plan.total_bytes(), plan.files.len() as u64);
    let progress = DirProgress::new(PROGRESS_INTERVAL, |transferred, files_done| {
        emit(DirCounts { transferred, total, files_done, files_total });
    });
    let progress_ref = &progress;
    download_dir_files(
        plan.files.into_iter().map(|(remote, local, size)| ((remote, local, size), size)).collect(),
        concurrency,
        |(remote, local, size): (String, PathBuf, u64)| async move {
            download_small(sftp_ref, &remote, &local, modes_ref.get(&remote).copied(), size, progress_ref.file()).await?;
            progress_ref.file_done();
            Ok(())
        },
        |(remote, local, _): (String, PathBuf, u64), size| async move {
            download_large(sftp_ref, &remote, &local, modes_ref.get(&remote).copied(), size, progress_ref.file()).await?;
            progress_ref.file_done();
            Ok(())
        },
    ).await?;
    progress.finish();
    Ok(())
}

/// 一批下载里没下成的一个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedDownload {
    pub remote_path: String,
    /// 为什么（给用户看的，说得出是哪个文件）。
    pub reason: String,
}

/// 一批文件各下到各自的地方（文件管理里多选的文件）：`files` 是（远程路径, 本地路径）。同文件夹下载一样并着下——
/// 一个一个下的话每个文件四个往返排着队等：往返 50 毫秒时 100 个小文件实测 22.7 秒，并着下 0.19 秒。
/// 哪个文件下不了（没权限、没了、不是普通文件、本地写不进去）记下来接着下别的，末了一起交回去，不为一个文件丢下其余的；
/// 点了停止、连接没了才整个结束。进度同文件夹下载（字节数、几个文件里的第几个），只是没有哪一个路径可报：`remote_path` 是空的。
pub async fn file_download_files(
    events: &Events,
    state: &AppState,
    session_id: String,
    files: Vec<(String, String)>,
) -> AppResult<Vec<FailedDownload>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    let files = files.into_iter().map(|(remote, local)| (remote, PathBuf::from(local))).collect();
    download_files(&sftp, || sftp.is_dead(), files, |c| {
        emit_download_progress(events, DownloadProgress {
            session_id: session_id.clone(),
            remote_path: String::new(),
            transferred: c.transferred,
            total: c.total,
            files_done: Some(c.files_done),
            files_total: Some(c.files_total),
        });
    }).await
}

/// 一批下载开始前各文件先 STAT 一次（类型、大小、权限位），最多这么多个同时在途：STAT 不占句柄，请求和回复各一百来个字节。
const STAT_AHEAD: usize = 512;

/// 见 [`file_download_files`]。`dead()`：这条 SFTP 会话是不是已经不能用了（之后的请求全都立刻报错，不必一个个记下来）。
async fn download_files(
    sftp: &SftpSession,
    dead: impl Fn() -> bool,
    files: Vec<(String, PathBuf)>,
    emit: impl Fn(DirCounts),
) -> AppResult<Vec<FailedDownload>> {
    struct Found {
        remote: String,
        local: PathBuf,
        mode: Option<u32>,
        size: u64,
    }
    let failed = Mutex::new(Vec::new());
    // 这个文件下不了：是它自己的事就记下来（别的照下），停止了、连接没了就整批结束
    let give_up = |remote: &str, local: &Path, error: AppError| -> AppResult<()> {
        if matches!(error, AppError::Cancelled) || dead() {
            return Err(error);
        }
        let reason = match &error {
            // 服务器那头的错都带着远程路径；本地写不进去的只有系统的一句话，补上是哪个文件
            AppError::Io(e) => format!("{}: {e}", local.display()),
            other => other.to_string(),
        };
        failed.lock().unwrap().push(FailedDownload { remote_path: remote.to_string(), reason });
        Ok(())
    };
    let give_up = &give_up;

    // 只下普通文件，先看类型再打开（同 download_file_to）；大小、权限位这时候一起拿到
    let stats: Vec<_> = stream::iter(files)
        .map(|(remote, local)| async move {
            let meta = match check_cancelled() {
                Ok(()) => sftp.metadata(&remote).await.map_err(|e| AppError::Sftp(format!("stat {remote}: {e}"))),
                Err(stopped) => Err(stopped),
            };
            (remote, local, meta)
        })
        .buffered(STAT_AHEAD)
        .collect()
        .await;
    let mut found = Vec::with_capacity(stats.len());
    for (remote, local, meta) in stats {
        match meta {
            Ok(meta) if meta.permissions.is_some_and(|mode| mode & 0o170000 != 0o100000) => give_up(&remote, &local, AppError::not_regular_file(&remote))?,
            Ok(meta) => found.push(Found { remote, local, mode: meta.permissions, size: meta.size.unwrap_or(0) }),
            Err(error) => give_up(&remote, &local, error)?,
        }
    }

    let mut folders: Vec<&Path> = found.iter().filter_map(|file| file.local.parent()).collect();
    folders.sort_unstable();
    folders.dedup();
    for folder in folders {
        tokio::fs::create_dir_all(folder).await.ok();
    }

    let (total, files_total) = (found.iter().map(|file| file.size).sum(), found.len() as u64);
    let progress = DirProgress::new(PROGRESS_INTERVAL, |transferred, files_done| {
        emit(DirCounts { transferred, total, files_done, files_total });
    });
    let progress_ref = &progress;
    download_dir_files(
        found.into_iter().map(|file| { let size = file.size; (file, size) }).collect(),
        download_concurrency(sftp),
        |file: Found| async move {
            let done = download_small(sftp, &file.remote, &file.local, file.mode, file.size, progress_ref.file()).await;
            progress_ref.file_done();
            done.map(|_| ()).or_else(|error| give_up(&file.remote, &file.local, error))
        },
        |file: Found, size| async move {
            let done = download_large(sftp, &file.remote, &file.local, file.mode, size, progress_ref.file()).await;
            progress_ref.file_done();
            done.map(|_| ()).or_else(|error| give_up(&file.remote, &file.local, error))
        },
    ).await?;
    progress.finish();
    Ok(failed.into_inner().unwrap())
}

/// 磁盘页：目录里直接放着的、不是目录的东西（名字, 大小）。符号链接不跟随（同 du、本机的扫描）：只算链接自己，
/// 不然指向大文件的链接（`/boot/vmlinuz`、`/usr/lib` 里的 .so）按目标的大小排进「最大的文件」，其实几乎不占地方。
/// 以文件管理当前身份列。
pub async fn file_sizes(state: &AppState, session_id: String, path: String) -> AppResult<Vec<(String, u64)>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    list_file_sizes(&sftp, &path).await
}

async fn list_file_sizes(sftp: &SftpSession, path: &str) -> AppResult<Vec<(String, u64)>> {
    let entries = sftp.read_dir(path).await
        .map_err(|e| AppError::Sftp(format!("read_dir {path}: {e}")))?;
    Ok(entries
        .filter_map(|e| {
            let (name, meta) = (e.file_name(), e.metadata());
            (plain_name(&name) && !meta.is_dir()).then(|| (name, meta.size.unwrap_or(0)))
        })
        .collect())
}

/// 服务器上一个文件此刻的样子（大小 + 修改时间，秒）：打开编辑的文件传回去之前比一比，看这期间有没有被别人改过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteStamp {
    pub size: u64,
    pub modified: Option<u32>,
}

/// 不在了（或看不到）是 None。跟随符号链接，同下载、上传。
pub async fn file_remote_stamp(state: &AppState, session_id: String, path: String) -> AppResult<Option<RemoteStamp>> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    Ok(remote_stamp(&sftp, &path).await)
}

async fn remote_stamp(sftp: &SftpSession, path: &str) -> Option<RemoteStamp> {
    let meta = sftp.metadata(path).await.ok()?;
    Some(RemoteStamp { size: meta.size.unwrap_or(0), modified: meta.mtime })
}

/// 改名（以文件管理当前身份：终端 sudo -i 之后就是 root）。
pub async fn file_rename(state: &AppState, session_id: String, from: String, to: String) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let sftp = sftp_for(&session).await?;
    rename_remote(&sftp, &from, &to).await
}

/// SFTP 的 rename 本来就不覆盖已有的（OpenSSH 先 link 再 unlink），先看一眼目标是为了报得清楚，
/// 不然只有一句「Failure」。只差大小写的不先看：不分大小写的服务器（macOS）上目标就是它自己，交给服务器判断。
async fn rename_remote(sftp: &SftpSession, from: &str, to: &str) -> AppResult<()> {
    if from.to_lowercase() != to.to_lowercase() && remote_exists(sftp, to).await.is_some() {
        return Err(AppError::name_taken(to));
    }
    sftp.rename(from, to).await.map_err(|e| AppError::Sftp(format!("rename: {e}")))
}

pub async fn file_change_permissions(
    state: &AppState,
    session_id: String,
    remote_path: String,
    permissions: u32,
) -> AppResult<()> {
    // Run via shell exec — russh-sftp's set_metadata API surface varies across versions
    // and chmod via `chmod` is universally portable.
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    run_as_file_user(&session, &chmod_command(permissions, &remote_path)).await.map(drop)
}

/// 模式一律写 5 位（`00775`、`02775`）：GNU chmod 遇到 3、4 位的数字模式时保留目录原来的 setuid / setgid，
/// 去掉它们要多写一个前导 0。BSD / macOS、BusyBox 的 chmod 照样当八进制读。
fn chmod_command(permissions: u32, path: &str) -> String {
    format!("chmod {:05o} {}", permissions, shell_quote(path))
}

pub async fn file_change_owner(
    state: &AppState,
    session_id: String,
    remote_path: String,
    owner: String,
    group: String,
) -> AppResult<()> {
    let session = state.get(&session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.clone()))?;
    let cmd = format!(
        "chown {}:{} {}",
        shell_quote(&owner),
        shell_quote(&group),
        shell_quote(&remote_path)
    );
    run_as_file_user(&session, &cmd).await.map(drop)
}

/// sudo 上传最后一步，一条 exec：把暂存区里的条目 `name` 以**目标目录属主**的身份解包进 `dest_dir`，
/// 然后无论成败（含 sudo 认证失败）都以登录用户身份删掉暂存区，退出码和 stderr 仍是解包那一步的。
/// root 读暂存区（0700，属于登录用户），`sudo -u #<属主 uid> tar x` 写入：新文件直接归属主、
/// 目录里已有文件的属主不变。只打包条目本身（不带 "."），否则解包会把目标目录权限改成暂存区的 0700。
/// GNU tar 解包默认会改写已存在目录的权限（合并上传时把属主原来的 755 改成 775），加 --no-overwrite-dir；
/// BSD tar 本就不改、也不认这个参数，所以只对 GNU 加。
/// 属主是 root 时解包端的 tar 以 root 跑，GNU / BSD / busybox tar 对 root 默认还原归档里的属主（暂存区属登录用户）
/// 和原样权限；--no-same-owner --no-same-permissions（三者都认）让结果等同属主自己建：归属主、权限按 umask。
/// stat 先试 GNU（-c），再回落 BSD（-f）。LC_ALL=C 让 sudo 的报错保持英文，便于识别。
/// 管道的退出码只看解包端，打包端失败（条目读不了等）时解包端拿到空 / 不完整的归档照样返回 0。
/// 远端 sh 可能是 dash / busybox ash，不靠 pipefail：打包端失败时经 fd 3 把退出码带出来，
/// 解包端失败优先报解包端的退出码，其次报打包端的。
/// 编辑器 sudo 存回的那条命令：以 root 把暂存的内容（`staged`）写进 `target` 原来那个文件（`cat > 目标`，同 sudoedit 存回）：
/// 属主、属组、权限、ACL 都不变，inode 也不变。只写已有的普通文件，跟随链接（同打开时读的那个）；不在了不建出新文件。
/// 无论成败都删暂存区（`staging`）。
fn sudo_write_command(with_password: bool, staging: &str, staged: &str, target: &str) -> String {
    let auth = if with_password { "-S -p \"\"" } else { "-n" };
    // 以 root 跑：$1 暂存的内容、$2 目标
    let write = "[ -f \"$2\" ] || { echo \"not a regular file: $2\" >&2; exit 1; }; cat -- \"$1\" > \"$2\"";
    // 以登录用户跑，$3 是上面的脚本，$4 暂存区
    let outer = format!(
        "LC_ALL=C sudo {auth} sh -c \"$3\" sshl-sudo \"$1\" \"$2\"; st=$?; rm -rf -- \"$4\" 2>/dev/null; exit $st"
    );
    format!(
        "sh -c '{outer}' sshl-save {} {} '{write}' {}",
        shell_quote(staged),
        shell_quote(target),
        shell_quote(staging),
    )
}

fn sudo_extract_command(with_password: bool, staging: &str, dest_dir: &str, name: &str) -> String {
    let auth = if with_password { "-S -p \"\"" } else { "-n" };
    // 以 root 跑：$1 暂存区、$2 目标目录、$3 条目名
    let extract = "set -e; uid=$(stat -c %u -- \"$2\" 2>/dev/null || stat -f %u -- \"$2\"); \
                   keep=; tar --version 2>/dev/null | grep -q GNU && keep=--no-overwrite-dir; \
                   p=$( { { tar -C \"$1\" -cf - -- \"$3\" 3>&- || echo $? >&3; } \
                   | sudo -u \"#$uid\" tar -C \"$2\" --no-same-owner --no-same-permissions $keep -xf - 3>&- >&2; } 3>&1 ) \
                   || exit; exit ${p:-0}";
    // 以登录用户跑，$4 是上面的脚本
    let outer = format!(
        "LC_ALL=C sudo {auth} sh -c \"$4\" sshl-sudo \"$1\" \"$2\" \"$3\"; st=$?; rm -rf -- \"$1\" 2>/dev/null; exit $st"
    );
    format!(
        "sh -c '{outer}' sshl-upload {} {} {} '{extract}'",
        shell_quote(staging),
        shell_quote(dest_dir),
        shell_quote(name),
    )
}

/// 把 sudo 失败的 stderr 归成前端可识别的标记（前端据此决定是否弹框要密码）。
fn sudo_failure(stderr: &str) -> &'static str {
    let s = stderr.to_ascii_lowercase();
    if s.contains("incorrect password") || s.contains("sorry, try again") {
        "SUDO_PASSWORD_INCORRECT"
    } else if s.contains("a password is required") || s.contains("no password was provided") || s.contains("a terminal is required") {
        "SUDO_PASSWORD_REQUIRED"
    } else if s.contains("not in the sudoers") || s.contains("is not allowed to") {
        "SUDO_NOT_ALLOWED"
    } else if s.contains("must have a tty") {
        "SUDO_TTY_REQUIRED"
    } else {
        "SUDO_FAILED"
    }
}

/// 跑一条命令（POSIX sh 脚本，登录 shell 是 fish / csh 也照样由 sh 跑，见 [`shell_command::remote`]）：
/// 可选写入 stdin（写完即 EOF），收集退出码和 stdout/stderr。
pub(crate) async fn exec_capture(
    channel: russh::Channel<russh::client::Msg>,
    cmd: &str,
    stdin: Option<&[u8]>,
) -> AppResult<(u32, String, String)> {
    exec_capture_watching(channel, cmd, stdin, &mut |_| {}).await
}

/// 同 [`exec_capture`]，stdout 每到一块就先交给 `on_stdout`：长命令要边跑边看（磁盘扫描先拿到 du 的进程号，好中途停下）。
pub(crate) async fn exec_capture_watching(
    mut channel: russh::Channel<russh::client::Msg>,
    cmd: &str,
    stdin: Option<&[u8]>,
    on_stdout: &mut (dyn FnMut(&[u8]) + Send),
) -> AppResult<(u32, String, String)> {
    channel.exec(true, shell_command::remote(cmd).as_bytes()).await
        .map_err(|e| AppError::Ssh(format!("exec: {e}")))?;
    if let Some(input) = stdin {
        channel.data(input).await
            .map_err(|e| AppError::Ssh(format!("exec stdin: {e}")))?;
    }
    channel.eof().await
        .map_err(|e| AppError::Ssh(format!("exec eof: {e}")))?;
    let (mut out, mut err, mut status) = (Vec::new(), Vec::new(), None);
    while let Some(msg) = channel.wait().await {
        match msg {
            russh::ChannelMsg::Data { data } => {
                on_stdout(&data);
                out.extend_from_slice(&data);
            }
            russh::ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
            russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            russh::ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok((
        status.unwrap_or(255),
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    ))
}

async fn open_exec_channel(session: &SshSession) -> AppResult<russh::Channel<russh::client::Msg>> {
    session.handle.channel_open_session().await
        .map_err(|e| AppError::Sftp(format!("open exec channel: {e}")))
}

pub fn emit_download_progress(events: &Events, payload: DownloadProgress) {
    events.emit(CoreEvent::DownloadProgress(payload));
}

pub fn emit_upload_progress(events: &Events, payload: UploadProgress) {
    events.emit(CoreEvent::UploadProgress(payload));
}

#[cfg(test)]
mod tests {
    /// GNU chmod 遇到 3、4 位的数字模式时保留目录的 setuid / setgid（要清掉得写成 5 位，前面多一个 0）：
    /// 权限对话框里去掉 2775 目录的 setgid 发的是 `chmod 775`，setgid 悄悄留着。一律写 5 位（BSD / macOS、BusyBox 照样读成八进制）。
    #[test]
    fn chmod_always_spells_out_the_special_bits() {
        use super::chmod_command;
        assert_eq!(chmod_command(0o775, "/srv/shared"), "chmod 00775 '/srv/shared'");
        assert_eq!(chmod_command(0o2775, "/srv/shared"), "chmod 02775 '/srv/shared'");
        assert_eq!(chmod_command(0o4755, "/usr/bin/x"), "chmod 04755 '/usr/bin/x'");
        assert_eq!(chmod_command(0o644, "/a/it's"), r"chmod 00644 '/a/it'\''s'");
        assert_eq!(chmod_command(0, "/x"), "chmod 00000 '/x'");
    }

    /// 以 root 打开 SFTP 要等 sudo（最多 20 秒），这期间用户切回了登录用户（file_switch_user(None) 清了缓存、代数加一）：
    /// 打开好的 root 会话不能放进缓存，否则之后列目录、上传都以 root 跑，界面却以为是登录用户。
    #[test]
    fn a_session_opened_for_an_old_identity_is_not_cached() {
        use super::settle_opened;
        let live = |s: &&str| !s.ends_with("dead");
        // 身份没换：放进缓存、这次就用它
        let mut cache = None;
        assert_eq!(settle_opened(&mut cache, "plain", 3, 3, live), Some("plain"));
        assert_eq!(cache, Some("plain"));
        // 打开期间换了身份、缓存已清空：不放，重来
        let mut cache = None;
        assert_eq!(settle_opened(&mut cache, "root", 3, 4, live), None);
        assert_eq!(cache, None, "root 的会话没进缓存");
        // 换身份时已放好新身份的会话：用它
        let mut cache = Some("login");
        assert_eq!(settle_opened(&mut cache, "root", 3, 4, live), Some("login"));
        assert_eq!(cache, Some("login"));
        // 缓存里的已失效、身份没换：换成新打开的
        let mut cache = Some("old dead");
        assert_eq!(settle_opened(&mut cache, "plain", 5, 5, live), Some("plain"));
        assert_eq!(cache, Some("plain"));
        // 缓存里的已失效、身份也换了：都不用
        let mut cache = Some("old dead");
        assert_eq!(settle_opened(&mut cache, "root", 5, 6, live), None);
        assert_eq!(cache, Some("old dead"));
    }

    #[test]
    fn su_without_password_is_only_blocked_for_non_root_logins() {
        // 普通用户登录：su 不给密码先拦下（免得服务器记一次认证失败）
        assert!(su_needs_password(Via::Su, None, "ubuntu"));
        // root 登录：su 到谁都不要密码，直接跑
        assert!(!su_needs_password(Via::Su, None, "root"));
        // 给了密码、或走 sudo（-n 失败不记认证失败）都不拦
        assert!(!su_needs_password(Via::Su, Some("pw"), "ubuntu"));
        assert!(!su_needs_password(Via::Sudo, None, "ubuntu"));
    }

    use super::{
        concurrency_within, create_dir_levels, download_dir_files, download_segmented, first_flight, follow_symlinks, join_remote, parse_id_map,
        read_dir_batches, scan_local, scan_remote, segment_ranges, shell_quote, step_within, stream_to_local, stream_to_remote,
        pick_sudo_password, saved_password_for, split_remote, sudo_extract_command, sudo_failure, transfer_with_budget, DirProgress,
        DIR_FILE_CONCURRENCY, DIR_OP_CONCURRENCY, DOWNLOAD_CONCURRENCY, DOWNLOAD_CONCURRENCY_UNKNOWN_SERVER, DOWNLOAD_IN_FLIGHT_BYTES,
        DOWNLOAD_SEGMENTS, FLIGHT_BLOCKS, HANDLES_KEPT_FREE, READDIR_AHEAD, SEGMENTED_DOWNLOAD_MIN, SFTP_REQUEST_TIMEOUT_SECS, SFTP_STALL,
        TRANSFER_CHUNK, UNADVERTISED_READ_LEN, UPLOAD_IN_FLIGHT_BYTES,
    };
    use super::{staging_from_prepare, su_needs_password, sudo_prepare_command, sudo_write_command, Via};

    /// 覆盖上传：临时文件的属主、属组和原文件一样才能直接换过去；属组不一样先改组，属主不一样只能直接写进目标。
    #[test]
    fn an_overwrite_swap_keeps_the_owner_and_the_group() {
        use super::{swap_for, Swap};
        let meta = |uid, gid| russh_sftp::client::fs::Metadata { uid, gid, ..Default::default() };
        // deploy:www-data 的 .env，临时文件建出来是 deploy:deploy
        assert_eq!(swap_for(&meta(Some(1000), Some(33)), Some(&meta(Some(1000), Some(1000)))), Swap::Regroup { uid: 1000, gid: 33 });
        // 目录带 setgid（或 BSD）：临时文件本来就是那个组
        assert_eq!(swap_for(&meta(Some(1000), Some(33)), Some(&meta(Some(1000), Some(33)))), Swap::Ready);
        // 别人的文件、看不到属主、读不到临时文件：直接写
        assert_eq!(swap_for(&meta(Some(33), Some(33)), Some(&meta(Some(1000), Some(33)))), Swap::InPlace);
        assert_eq!(swap_for(&meta(None, None), Some(&meta(Some(1000), Some(1000)))), Swap::InPlace);
        assert_eq!(swap_for(&meta(Some(1000), Some(33)), None), Swap::InPlace);
    }

    /// 假 sudo：按真 sudo 的参数形态吃掉 -S（读一行密码，"wrong" 按密码错处理）/-p ''/-n/-u 用户，然后原样执行命令。
    /// 用来在本机跑通 sudo_prepare_command / sudo_extract_command 生成的整条 shell（引号、tar、stat 回落）。
    fn run_with_fake_sudo(cmd: &str, stdin: &[u8]) -> std::process::Output {
        run_with_fakes(cmd, stdin, &[])
    }

    /// 同 run_with_fake_sudo，另把 `fakes`（命令名, sh 脚本体）作为假命令放进 PATH。
    fn run_with_fakes(cmd: &str, stdin: &[u8], fakes: &[(&str, &str)]) -> std::process::Output {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let bin = std::env::temp_dir().join(format!("sshl-fake-sudo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&bin).unwrap();
        let sudo = "while [ $# -gt 0 ]; do case \"$1\" in \
                    -S) read -r _pw; if [ \"$_pw\" = wrong ]; then printf 'Sorry, try again.\\nsudo: 1 incorrect password attempt\\n' >&2; exit 1; fi; shift;; \
                    -p|-u) shift 2;; -n) shift;; *) break;; esac; done\nexec \"$@\"";
        for (name, body) in [("sudo", sudo)].iter().chain(fakes) {
            let file = bin.join(name);
            std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        let mut child = std::process::Command::new("sh").arg("-c").arg(cmd).env("PATH", path)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
            .spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let out = child.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(&bin);
        out
    }

    #[test]
    fn sudo_extract_places_file_with_awkward_name_into_target_dir() {
        let root = std::env::temp_dir().join(format!("sshl-sudo-{}", uuid::Uuid::new_v4()));
        let (staging, dest) = (root.join("staging"), root.join("dest dir"));
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(staging.join("it's a file.txt"), b"hello").unwrap();
        let cmd = sudo_extract_command(true, &staging.to_string_lossy(), &dest.to_string_lossy(), "it's a file.txt");
        let out = run_with_fake_sudo(&cmd, b"secret\n");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(dest.join("it's a file.txt")).unwrap(), b"hello");
        assert!(!staging.exists(), "解包后同一条命令删掉暂存区");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sudo_extract_removes_staging_even_when_sudo_or_extract_fails() {
        let root = std::env::temp_dir().join(format!("sshl-sudo-{}", uuid::Uuid::new_v4()));
        let (staging, dest) = (root.join("staging"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        let run = |dest: &std::path::Path, stdin: &[u8]| {
            std::fs::create_dir_all(&staging).unwrap();
            std::fs::write(staging.join("f.txt"), b"x").unwrap();
            let cmd = sudo_extract_command(true, &staging.to_string_lossy(), &dest.to_string_lossy(), "f.txt");
            let out = run_with_fake_sudo(&cmd, stdin);
            (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
        };
        // sudo 认证失败：解包没跑，暂存区照样删，报错仍能认出是密码错
        let (code, err) = run(&dest, b"wrong\n");
        assert_ne!(code, Some(0));
        assert_eq!(sudo_failure(&err), "SUDO_PASSWORD_INCORRECT", "{err}");
        assert!(!staging.exists(), "sudo 失败也要删暂存区");
        assert!(!dest.join("f.txt").exists());
        // sudo 过了、解包失败（目标目录不存在）：暂存区照样删，退出码仍是失败
        let (code, err) = run(&root.join("missing"), b"secret\n");
        assert_ne!(code, Some(0), "{err}");
        assert_eq!(sudo_failure(&err), "SUDO_FAILED", "{err}");
        assert!(!staging.exists(), "解包失败也要删暂存区");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 打包端（左边的 tar -c）失败时，解包端拿到空 / 不完整的归档照样返回 0；没有 pipefail 就会误报成功。
    #[test]
    fn sudo_extract_reports_failure_when_packing_fails() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("sshl-sudo-{}", uuid::Uuid::new_v4()));
        let (staging, dest) = (root.join("staging"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        let run = |name: &str| {
            let cmd = sudo_extract_command(true, &staging.to_string_lossy(), &dest.to_string_lossy(), name);
            let out = run_with_fake_sudo(&cmd, b"secret\n");
            (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
        };
        // 条目整个打不出来：解包端拿到空归档
        std::fs::create_dir_all(&staging).unwrap();
        let (code, err) = run("missing.txt");
        assert_ne!(code, Some(0), "打包失败不能报成功：{err}");
        assert!(err.contains("missing.txt"), "stderr 带打包端的报错：{err}");
        assert_eq!(sudo_failure(&err), "SUDO_FAILED", "{err}");
        assert!(!staging.exists(), "打包失败也要删暂存区");
        // 目录里有一个读不了的文件（假 sudo 不提权，非 root 跑测试时读不了 000 的文件）：其余文件照常解出来，但要报失败
        std::fs::create_dir_all(staging.join("dir")).unwrap();
        std::fs::write(staging.join("dir/a.txt"), b"A").unwrap();
        std::fs::write(staging.join("dir/b.txt"), b"B").unwrap();
        std::fs::set_permissions(staging.join("dir/b.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(staging.join("dir/b.txt")).is_err() {
            let (code, err) = run("dir");
            assert_ne!(code, Some(0), "打包端部分失败不能报成功：{err}");
            assert!(err.contains("b.txt"), "{err}");
            assert!(!staging.exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    fn prepare_result(out: &std::process::Output) -> crate::error::AppResult<String> {
        let status = out.status.code().map_or(255, |c| c as u32);
        staging_from_prepare(status, &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
    }

    #[test]
    fn sudo_prepare_checks_sudo_then_creates_private_staging_in_var_tmp() {
        use std::os::unix::fs::PermissionsExt;
        let out = run_with_fake_sudo(&sudo_prepare_command(true), b"secret\n");
        let staging = prepare_result(&out).unwrap();
        assert!(staging.starts_with("/var/tmp/.sshl-upload."), "{staging}");
        let mode = std::fs::metadata(&staging).unwrap().permissions().mode();
        std::fs::remove_dir(&staging).unwrap();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn sudo_prepare_tells_sudo_failure_from_staging_failure() {
        let ran = std::env::temp_dir().join(format!("sshl-mktemp-ran-{}", uuid::Uuid::new_v4()));
        let fake_mktemp = format!("touch {}; echo /var/tmp/.sshl-upload.fake", shell_quote(&ran.to_string_lossy()));
        // sudo 没过：不建暂存区，报 sudo 的错
        let out = run_with_fakes(&sudo_prepare_command(true), b"wrong\n", &[("mktemp", &fake_mktemp)]);
        let err = prepare_result(&out).unwrap_err().to_string();
        assert!(err.starts_with("SUDO_PASSWORD_INCORRECT: "), "{err}");
        assert!(!ran.exists(), "sudo 没过就不该建暂存区");
        let out = run_with_fakes(&sudo_prepare_command(false), b"", &[("mktemp", &fake_mktemp)]);
        assert_eq!(prepare_result(&out).unwrap(), "/var/tmp/.sshl-upload.fake");
        assert!(ran.exists());
        let _ = std::fs::remove_file(&ran);
        // sudo 过了、/var/tmp 和 /tmp 都建不了：报建暂存区失败，不带 SUDO_ 标记（前端不会当成要密码）
        let out = run_with_fakes(&sudo_prepare_command(true), b"secret\n", &[("mktemp", "echo 'mktemp: boom' >&2; exit 1")]);
        let err = prepare_result(&out).unwrap_err().to_string();
        assert!(err.starts_with("创建暂存目录失败: ") && err.contains("mktemp: boom"), "{err}");
        assert!(!err.contains("SUDO_"), "{err}");
    }

    #[test]
    fn sudo_extract_merges_directory_tree_without_touching_target_dir_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("sshl-sudo-{}", uuid::Uuid::new_v4()));
        let (staging, dest) = (root.join("staging"), root.join("dest"));
        std::fs::create_dir_all(staging.join("my dir/sub")).unwrap();
        std::fs::write(staging.join("my dir/sub/a.txt"), b"A").unwrap();
        std::fs::create_dir_all(dest.join("my dir")).unwrap();
        std::fs::write(dest.join("my dir/keep.txt"), b"K").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
        // 真实暂存区由 mktemp -d 建，是 0700。
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cmd = sudo_extract_command(false, &staging.to_string_lossy(), &dest.to_string_lossy(), "my dir");
        let out = run_with_fake_sudo(&cmd, b"");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(dest.join("my dir/sub/a.txt")).unwrap(), b"A");
        // 合并进已有目录：原有文件保留；只打包条目本身，不带 "."，目标目录的权限不会被改成暂存区的 0700。
        assert_eq!(std::fs::read(dest.join("my dir/keep.txt")).unwrap(), b"K");
        assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 编辑器用 sudo 存回：内容写进原来那个文件（同 sudoedit），权限、inode 都不变（不像 sudo 上传那样解包成新文件、权限按 umask），
    /// 写完删暂存区。
    #[test]
    fn sudo_save_writes_into_the_file_and_keeps_its_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = std::env::temp_dir().join(format!("sshl-save-{}", uuid::Uuid::new_v4()));
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let target = root.join("it's app.conf");
        std::fs::write(&target, b"old\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let inode = std::fs::metadata(&target).unwrap().ino();
        let staged = staging.join("content");
        std::fs::write(&staged, "new 内容 $HOME `id`\n").unwrap();
        let cmd = sudo_write_command(true, &staging.to_string_lossy(), &staged.to_string_lossy(), &target.to_string_lossy());
        let out = run_with_fake_sudo(&cmd, b"secret\n");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new 内容 $HOME `id`\n");
        let meta = std::fs::metadata(&target).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o640, "权限不变");
        assert_eq!(meta.ino(), inode, "写进原来那个文件，不是换成新文件");
        assert!(!staging.exists(), "写完删暂存区");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 存回的是链接（/etc/nginx/sites-enabled/acme → ../sites-available/acme）：写进它指向的文件，链接还是链接（同打开时读的那个）。
    #[test]
    fn sudo_save_writes_through_a_symlink() {
        let root = std::env::temp_dir().join(format!("sshl-save-{}", uuid::Uuid::new_v4()));
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(root.join("real.conf"), b"old").unwrap();
        std::os::unix::fs::symlink("real.conf", root.join("link.conf")).unwrap();
        let staged = staging.join("content");
        std::fs::write(&staged, b"new").unwrap();
        let cmd = sudo_write_command(false, &staging.to_string_lossy(), &staged.to_string_lossy(), &root.join("link.conf").to_string_lossy());
        let out = run_with_fake_sudo(&cmd, b"");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(root.join("real.conf")).unwrap(), b"new");
        assert!(std::fs::symlink_metadata(root.join("link.conf")).unwrap().file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// sudo 没过、文件已经不在了（或不是普通文件）：什么都不写、不建出新文件，暂存区照样删，报错认得出是哪种。
    #[test]
    fn sudo_save_leaves_the_target_alone_when_it_fails() {
        let root = std::env::temp_dir().join(format!("sshl-save-{}", uuid::Uuid::new_v4()));
        let (staging, target) = (root.join("staging"), root.join("app.conf"));
        let run = |target: &std::path::Path, stdin: &[u8]| {
            std::fs::create_dir_all(&staging).unwrap();
            let staged = staging.join("content");
            std::fs::write(&staged, b"new").unwrap();
            let cmd = sudo_write_command(true, &staging.to_string_lossy(), &staged.to_string_lossy(), &target.to_string_lossy());
            let out = run_with_fake_sudo(&cmd, stdin);
            (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
        };
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&target, b"old").unwrap();
        let (code, err) = run(&target, b"wrong\n");
        assert_ne!(code, Some(0));
        assert_eq!(sudo_failure(&err), "SUDO_PASSWORD_INCORRECT", "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!staging.exists(), "sudo 失败也删暂存区");
        let missing = root.join("gone.conf");
        let (code, err) = run(&missing, b"secret\n");
        assert_ne!(code, Some(0));
        assert!(err.contains("gone.conf"), "{err}");
        assert!(!missing.exists(), "不在了就不建出来");
        assert!(!staging.exists());
        let (code, _) = run(&root, b"secret\n");
        assert_ne!(code, Some(0), "目录不是普通文件");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sudo_extract_uses_non_interactive_sudo_without_password() {
        for cmd in [sudo_extract_command(false, "/tmp/s", "/home/bob", "f"), sudo_prepare_command(false), sudo_write_command(false, "/tmp/s", "/tmp/s/c", "/etc/f")] {
            assert!(cmd.contains("sudo -n "), "{cmd}");
            assert!(!cmd.contains("-S"), "{cmd}");
        }
        // 密码经 stdin 只给一次 sudo -S（root 里那层 sudo -u 不要密码）
        for cmd in [sudo_extract_command(true, "/tmp/s", "/home/bob", "f"), sudo_prepare_command(true), sudo_write_command(true, "/tmp/s", "/tmp/s/c", "/etc/f")] {
            assert_eq!(cmd.matches("sudo -S -p \"\" ").count(), 1, "{cmd}");
        }
    }

    /// 真实 Linux（GNU tar/stat + 真 sudo）上的 sudo 上传：
    /// `docker build -t sshl-sudo-test -f tests/fixtures-sudo.Dockerfile tests && docker run -d --rm -p 127.0.0.1:2223:22 sshl-sudo-test` 后
    /// `SSHL_SUDO_IT=127.0.0.1:2223 cargo test --lib sudo_upload_against_real_linux -- --ignored`
    #[tokio::test]
    #[ignore = "需要 SSHL_SUDO_IT=host:port 指向 sudo 测试容器"]
    async fn sudo_upload_against_real_linux() {
        use super::exec_capture;
        let Ok(target) = std::env::var("SSHL_SUDO_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        type H = std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>>;
        async fn exec(h: &H, cmd: &str, stdin: Option<&[u8]>) -> (u32, String, String) {
            let ch = h.channel_open_session().await.unwrap();
            exec_capture(ch, cmd, stdin).await.unwrap()
        }
        async fn fill(h: &H, staging: &str) {
            let (st, _, err) = exec(h, &format!(
                "cd {0} && printf hi > \"it's a.txt\" && mkdir -p existing/sub && printf new > existing/sub/new.txt",
                shell_quote(staging)), None).await;
            assert_eq!(st, 0, "{err}");
        }
        // 第一步（同 file_upload_sudo）：sudo 预检 + 以登录用户建 0700 暂存区，再放进要上传的东西
        async fn stage(h: &H, user: &str, stdin: Option<&[u8]>) -> String {
            let (st, out, err) = exec(h, &sudo_prepare_command(stdin.is_some()), stdin).await;
            let s = staging_from_prepare(st, &out, &err).unwrap();
            assert!(s.starts_with("/var/tmp/.sshl-upload."), "/var/tmp 优先：{s}");
            let (_, owner, _) = exec(h, &format!("stat -c '%U %a' {}", shell_quote(&s)), None).await;
            assert_eq!(owner.trim(), format!("{user} 700"));
            fill(h, &s).await;
            s
        }
        async fn gone(h: &H, path: &str) -> bool {
            exec(h, &format!("test -e {}", shell_quote(path)), None).await.0 != 0
        }
        let dest = "/home/bob/uploads";
        let alice = crate::ssh::do_handshake(host, port, "alice", crate::ssh::Credentials::Password("alicepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        assert_ne!(exec(&alice, "touch /home/bob/uploads/x", None).await.0, 0, "前提：alice 不能直接写 bob 的目录");

        // 上传前的 sudo 预检：密码错 / 没给密码在传文件之前就能识别，且不建暂存区
        let (st, out, err) = exec(&alice, &sudo_prepare_command(true), Some(b"wrong\n")).await;
        assert_eq!(sudo_failure(&err), "SUDO_PASSWORD_INCORRECT", "{err}");
        assert!(staging_from_prepare(st, &out, &err).unwrap_err().to_string().starts_with("SUDO_PASSWORD_INCORRECT: "));
        assert_eq!(out, "", "sudo 没过不建暂存区");
        let (st, out, err) = exec(&alice, &sudo_prepare_command(false), None).await;
        assert!(staging_from_prepare(st, &out, &err).unwrap_err().to_string().starts_with("SUDO_PASSWORD_REQUIRED: "), "{err}");

        // 解包和删暂存区是同一条命令：sudo 失败、解包失败、成功，暂存区都会被删
        let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
        let (st, _, err) = exec(&alice, &sudo_extract_command(true, &staging, dest, "it's a.txt"), Some(b"wrong\n")).await;
        assert_ne!(st, 0);
        assert_eq!(sudo_failure(&err), "SUDO_PASSWORD_INCORRECT", "{err}");
        assert!(gone(&alice, &staging).await, "sudo 失败也删暂存区");
        let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
        let (st, _, err) = exec(&alice, &sudo_extract_command(false, &staging, dest, "it's a.txt"), None).await;
        assert_ne!(st, 0);
        assert_eq!(sudo_failure(&err), "SUDO_PASSWORD_REQUIRED", "{err}");
        assert!(gone(&alice, &staging).await);
        let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
        let (st, _, err) = exec(&alice, &sudo_extract_command(true, &staging, "/home/bob/missing", "it's a.txt"), Some(b"alicepw\n")).await;
        assert_ne!(st, 0, "解包失败要报出来");
        assert_eq!(sudo_failure(&err), "SUDO_FAILED", "{err}");
        assert!(gone(&alice, &staging).await, "解包失败也删暂存区");
        // 打包端失败（暂存区里没有这个条目）：GNU tar 解包空归档返回 0，不能因此报成功
        let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
        let (st, _, err) = exec(&alice, &sudo_extract_command(true, &staging, dest, "not-staged.txt"), Some(b"alicepw\n")).await;
        assert_ne!(st, 0, "打包失败要报出来：{err}");
        assert!(err.contains("not-staged.txt"), "{err}");
        assert_eq!(sudo_failure(&err), "SUDO_FAILED", "{err}");
        assert!(gone(&alice, &staging).await, "打包失败也删暂存区");
        for name in ["it's a.txt", "existing"] {
            let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
            let (st, _, err) = exec(&alice, &sudo_extract_command(true, &staging, dest, name), Some(b"alicepw\n")).await;
            assert_eq!(st, 0, "{name}: {err}");
            assert!(gone(&alice, &staging).await);
        }
        let (_, out, _) = exec(&alice, "cd /home/bob/uploads && stat -c '%U %a %n' . existing existing/keep.txt existing/sub existing/sub/new.txt \"it's a.txt\" && cat \"it's a.txt\" existing/sub/new.txt", None).await;
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "bob 755 .", "目标目录权限不能变：{out}");
        assert_eq!(lines[1], "bob 755 existing", "合并进已有目录时不能改它的权限：{out}");
        assert!(lines[2].starts_with("bob ") && lines[2].ends_with(" existing/keep.txt"), "{out}");
        assert!(lines[3].starts_with("bob ") && lines[4].starts_with("bob ") && lines[5].starts_with("bob "), "新文件归目录属主：{out}");
        assert_eq!(lines[6], "hinew", "{out}");

        // 目标目录属 root：解包端的 tar 以 root 跑，GNU tar 对 root 默认还原归档里的属主（暂存区是 alice 的）和原样权限。
        // 结果要等同于 root 自己建的：全归 root，权限按 umask（0666 → 644、0777 → 755）
        let root_dest = "/srv/sshl-root-dest";
        let (st, _, err) = exec(&alice, &format!(
            "sudo -S -p '' sh -c 'rm -rf {root_dest} && install -d -m 755 -o root -g root {root_dest}'"), Some(b"alicepw\n")).await;
        assert_eq!(st, 0, "{err}");
        let staging = stage(&alice, "alice", Some(b"alicepw\n")).await;
        let (st, _, err) = exec(&alice, &format!("cd {} && chmod 666 existing/sub/new.txt && chmod 777 existing/sub", shell_quote(&staging)), None).await;
        assert_eq!(st, 0, "{err}");
        let (st, _, err) = exec(&alice, &sudo_extract_command(true, &staging, root_dest, "existing"), Some(b"alicepw\n")).await;
        assert_eq!(st, 0, "{err}");
        assert!(gone(&alice, &staging).await);
        let (_, out, _) = exec(&alice, &format!("cd {root_dest} && stat -c '%U:%G %a %n' . existing existing/sub existing/sub/new.txt"), None).await;
        assert_eq!(out, "root:root 755 .\nroot:root 755 existing\nroot:root 755 existing/sub\nroot:root 644 existing/sub/new.txt\n",
            "目标目录属 root 时上传的条目全归 root、权限按 umask");

        let carol =crate::ssh::do_handshake(host, port, "carol", crate::ssh::Credentials::Password("carolpw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let (st, out, err) = exec(&carol, &sudo_prepare_command(true), Some(b"carolpw\n")).await;
        assert!(staging_from_prepare(st, &out, &err).unwrap_err().to_string().starts_with("SUDO_NOT_ALLOWED: "), "{err}");
        let (_, staging, _) = exec(&carol, "mktemp -d /var/tmp/.sshl-upload.XXXXXXXX", None).await;
        let staging = staging.trim().to_string();
        fill(&carol, &staging).await;
        let (_, _, err) = exec(&carol, &sudo_extract_command(true, &staging, dest, "it's a.txt"), Some(b"carolpw\n")).await;
        assert_eq!(sudo_failure(&err), "SUDO_NOT_ALLOWED", "{err}");
        assert!(gone(&carol, &staging).await);

        let dave = crate::ssh::do_handshake(host, port, "dave", crate::ssh::Credentials::Password("davepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let staging = stage(&dave, "dave", None).await;
        let (st, _, err) = exec(&dave, &sudo_extract_command(false, &staging, dest, "existing"), None).await;
        assert_eq!(st, 0, "免密 sudo 走 -n：{err}");
        assert!(gone(&dave, &staging).await);
    }

    /// 真实 Linux 上「文件管理跟随终端用户」：终端（带 pty 的交互 shell，同应用）里 su / sudo -i 之后，
    /// 能识别出当前用户和切换方式，并以他的身份起 SFTP、执行命令。容器同 sudo_upload_against_real_linux，
    /// `SSHL_SUDO_IT=127.0.0.1:2223 cargo test --lib follows_terminal_user_against_real_linux -- --ignored`
    #[tokio::test]
    #[ignore = "需要 SSHL_SUDO_IT=host:port 指向 sudo 测试容器"]
    async fn follows_terminal_user_against_real_linux() {
        use super::{exec_capture, open_sftp_as};
        use crate::terminal_user::{cwd_command, parse_cwd, parse_probe, run_as_command, terminal_shell, terminal_user, Via, PROBE_COMMAND};
        use tokio::io::AsyncWriteExt;
        let Ok(target) = std::env::var("SSHL_SUDO_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        type H = std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>>;
        type Ch = russh::Channel<russh::client::Msg>;
        async fn channel(h: &H) -> Ch {
            h.channel_open_session().await.unwrap()
        }
        async fn exec(h: &H, cmd: &str, stdin: Option<&[u8]>) -> (u32, String, String) {
            exec_capture(channel(h).await, cmd, stdin).await.unwrap()
        }
        async fn identify(h: &H) -> Option<(u32, Option<Via>)> {
            let (_, out, _) = exec(h, PROBE_COMMAND, None).await;
            parse_probe(&out).and_then(|(sshd, procs)| terminal_user(sshd, &procs))
        }
        // 终端所在目录：as = None 以登录用户读，Some((user, pw)) 以 su 切过去的用户读
        async fn cwd(h: &H, r#as: Option<(&str, &str)>) -> Option<String> {
            let (_, out, _) = exec(h, PROBE_COMMAND, None).await;
            let pid = parse_probe(&out).and_then(|(sshd, procs)| terminal_shell(sshd, &procs))?.pid;
            let out = match r#as {
                None => exec(h, &cwd_command(pid), None).await.1,
                Some((user, pw)) => exec(h, &run_as_command(user, Via::Su, true, &cwd_command(pid)), Some(format!("{pw}\n").as_bytes())).await.1,
            };
            parse_cwd(&out)
        }
        // 往终端里敲一行，等输出里出现 `until`
        async fn type_line(term: &mut Ch, line: &str, until: &str) {
            term.data(format!("{line}\n").as_bytes()).await.unwrap();
            let mut seen = String::new();
            let wait = async {
                while let Some(msg) = term.wait().await {
                    if let russh::ChannelMsg::Data { data } = msg {
                        seen.push_str(&String::from_utf8_lossy(&data));
                        if seen.contains(until) {
                            return;
                        }
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), wait).await
                .unwrap_or_else(|_| panic!("终端里等不到 {until:?}，已输出：{seen}"));
        }
        async fn sftp_err(h: &H, user: &str, via: Via, pw: Option<&str>) -> String {
            open_sftp_as(channel(h).await, "alice", user, via, pw).await.err().expect("应当失败").to_string()
        }

        let alice = crate::ssh::do_handshake(host, port, "alice", crate::ssh::Credentials::Password("alicepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let uid_of = |name: &'static str| { let alice = alice.clone(); async move { exec(&alice, &format!("id -u {name}"), None).await.1.trim().parse::<u32>().unwrap() } };
        let (alice_uid, bob_uid) = (uid_of("alice").await, uid_of("bob").await);
        let mut term = channel(&alice).await;
        term.request_pty(false, "xterm-256color", 120, 40, 0, 0, &[]).await.unwrap();
        term.request_shell(false).await.unwrap();
        type_line(&mut term, "echo ready", "ready").await;
        assert_eq!(identify(&alice).await, Some((alice_uid, None)), "没切换：就是登录用户");
        type_line(&mut term, "cd /usr/share && echo moved", "moved").await;
        assert_eq!(cwd(&alice, None).await.as_deref(), Some("/usr/share"), "文件管理跟随终端目录");

        // su - root
        type_line(&mut term, "su - root", "Password:").await;
        type_line(&mut term, "rootpw", "# ").await;
        assert_eq!(identify(&alice).await, Some((0, Some(Via::Su))));
        type_line(&mut term, "cd /etc", "# ").await;
        assert_eq!(cwd(&alice, None).await, None, "root 的 shell 以 alice 身份读不到");
        assert_eq!(cwd(&alice, Some(("root", "rootpw"))).await.as_deref(), Some("/etc"), "以 root 身份读得到");
        type_line(&mut term, "sleep 30 &", "# ").await;
        type_line(&mut term, "vim -u NONE /tmp/x 2>/dev/null || sleep 3", "").await;
        assert_eq!(identify(&alice).await, Some((0, Some(Via::Su))), "root shell 里开着程序 / 后台任务也还是 root");
        term.data(&b"\x1b:q!\n\x03"[..]).await.unwrap();

        // 以 root 起 SFTP：密码错 / 没给密码在协议开始前识别，且没给密码时根本不跑 su
        assert!(sftp_err(&alice, "root", Via::Su, Some("wrong")).await.contains("SUDO_PASSWORD_INCORRECT"));
        assert!(sftp_err(&alice, "root", Via::Su, None).await.contains("SUDO_PASSWORD_REQUIRED"));
        let sftp = open_sftp_as(channel(&alice).await, "alice", "root", Via::Su, Some("rootpw")).await.unwrap();
        assert_eq!(sftp.canonicalize(".").await.unwrap(), "/root", "主目录跟着变成 root 的");
        sftp.read_dir("/root").await.expect("能看到 root 的东西");
        let mut f = sftp.create("/home/bob/uploads/by-root.txt").await.expect("root 能写进 bob 的目录");
        f.write_all(b"root").await.unwrap();
        f.shutdown().await.unwrap();
        let (_, out, _) = exec(&alice, "stat -c %U /home/bob/uploads/by-root.txt", None).await;
        assert_eq!(out.trim(), "root", "以 root 上传，文件归 root");
        let (st, _, err) = exec(&alice, &run_as_command("root", Via::Su, true, "rm -f -- '/home/bob/uploads/by-root.txt'"), Some(b"rootpw\n")).await;
        assert_eq!(st, 0, "以 root 删除：{err}");
        assert_ne!(exec(&alice, "test -e /home/bob/uploads/by-root.txt", None).await.0, 0);

        // 回到 alice，再 sudo -i（要 alice 的密码）
        type_line(&mut term, "exit", "$ ").await;
        assert_eq!(identify(&alice).await, Some((alice_uid, None)));
        type_line(&mut term, "sudo -i", "password for alice").await;
        type_line(&mut term, "alicepw", "# ").await;
        assert_eq!(identify(&alice).await, Some((0, Some(Via::Sudo))));
        let err = sftp_err(&alice, "root", Via::Sudo, Some("wrong")).await;
        assert!(err.contains("SUDO_PASSWORD_INCORRECT"), "{err}");
        let err = sftp_err(&alice, "root", Via::Sudo, None).await;
        assert!(err.contains("SUDO_PASSWORD_REQUIRED"), "{err}");
        let sftp = open_sftp_as(channel(&alice).await, "alice", "root", Via::Sudo, Some("alicepw")).await.unwrap();
        assert_eq!(sftp.canonicalize(".").await.unwrap(), "/root");

        // su 成普通用户 bob：以 bob 身份，主目录是 bob 的
        type_line(&mut term, "exit", "$ ").await;
        type_line(&mut term, "su - bob", "Password:").await;
        type_line(&mut term, "bobpw", "$ ").await;
        assert_eq!(identify(&alice).await, Some((bob_uid, Some(Via::Su))));
        let sftp = open_sftp_as(channel(&alice).await, "alice", "bob", Via::Su, Some("bobpw")).await.unwrap();
        assert_eq!(sftp.canonicalize(".").await.unwrap(), "/home/bob");
    }

    /// 登录 shell 是 fish（容器里的 frank）：fish 的单引号里 `\'` `\\` 是转义，以前别人建的 `x\';命令;#` 删的时候
    /// fish 先删掉 `x''`、再以自己的身份跑后面的命令；服务、磁盘扫描的脚本（if / fi、case）在 fish 里根本跑不了。
    /// 走真实的代码路径（file_shell、file_change_permissions、file_change_owner、services、disk_usage::scan）：
    /// 删的 / 改的正好是那个文件，名字里的东西没跑，POSIX 的脚本照样跑得通。三遍：frank 自己；终端里 sudo -i 之后
    /// （认得出是 root：$PPID 还是 sshd 会话进程）文件管理经 sudo 切成 root；alice 经 su 切成 frank（目标用户的 shell 是 fish）。
    /// 容器同 sudo_upload_against_real_linux：`SSHL_SUDO_IT=127.0.0.1:2223 cargo test --lib fish_login_shell_against_real_linux -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "需要 SSHL_SUDO_IT=host:port 指向 sudo 测试容器"]
    async fn fish_login_shell_against_real_linux() {
        use super::{file_change_owner, file_change_permissions, file_list, file_shell, file_switch_user, file_terminal_user};
        use crate::server_info::Machine;
        use crate::ssh::SshSession;
        use crate::state::AppState;
        use std::sync::Arc;
        let Ok(target) = std::env::var("SSHL_SUDO_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        let login = |user: &'static str, pw: &'static str| async move {
            crate::ssh::do_handshake(host, port, user, crate::ssh::Credentials::Password(pw), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap()
        };
        type H = std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>>;
        /// 不经 core、原样发给登录 shell：(退出码, stdout)
        async fn raw(h: &H, cmd: &str) -> (Option<u32>, String) {
            let mut ch = h.channel_open_session().await.unwrap();
            ch.exec(true, cmd).await.unwrap();
            let (mut status, mut out) = (None, String::new());
            while let Some(msg) = ch.wait().await {
                match msg {
                    russh::ChannelMsg::Data { data } => out.push_str(&String::from_utf8_lossy(&data)),
                    russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                    russh::ChannelMsg::Close => break,
                    _ => {}
                }
            }
            (status, out)
        }
        // 名字里不能有 /：从家目录（两层以内）走到 /tmp 再建 pwned
        const PAYLOAD: &str = "cd ..;cd ..;cd tmp;touch pwned";
        async fn round(state: &AppState, sid: &str, chown_to: &str) {
            let sh = |cmd: String| file_shell(state, sid.to_string(), cmd);
            let names = [format!("x\\';{PAYLOAD};#"), format!("nl\n;{PAYLOAD};#"), format!("$({PAYLOAD})"), "`touch pwned`".into(), "a\\b".into(), "it's".into()];
            let base = sh("mktemp -d /tmp/sshl-fish.XXXXXX".into()).await.unwrap().trim().to_string();
            let create = names.iter().fold(format!("cd {} && : > \"x''\"", shell_quote(&base)), |cmd, name| format!("{cmd} && : > {}", shell_quote(name)));
            sh(create).await.unwrap();
            let listed = || async { file_list(state, sid.to_string(), base.clone()).await.unwrap() };
            let mut got: Vec<String> = listed().await.into_iter().map(|e| e.name).collect();
            let mut want: Vec<String> = names.iter().cloned().chain(["x''".to_string()]).collect();
            got.sort();
            want.sort();
            assert_eq!(got, want, "{sid}: 建出来的名字原样");

            let odd = join_remote(&base, &names[0]);
            file_change_permissions(state, sid.into(), odd.clone(), 0o640).await.unwrap();
            file_change_owner(state, sid.into(), odd, chown_to.into(), chown_to.into()).await.unwrap();
            let entry = listed().await.into_iter().find(|e| e.name == names[0]).unwrap();
            assert_eq!((entry.permissions & 0o7777, entry.owner.as_str()), (0o640, chown_to), "{sid}: 改的就是它");

            // 同界面的删除（files::delete::remote_delete_commands）
            let rm = names.iter().fold("rm -rf --".to_string(), |cmd, name| format!("{cmd} {}", shell_quote(&join_remote(&base, name))));
            sh(rm).await.unwrap();
            let left: Vec<String> = listed().await.into_iter().map(|e| e.name).collect();
            assert_eq!(left, ["x''"], "{sid}: 只删了点名的，隔壁的 x'' 还在");
            assert_eq!(sh("if [ -e /tmp/pwned ]; then echo injected; fi".into()).await.unwrap().trim(), "", "{sid}: 名字里的命令没跑");

            let machine = Machine::Remote(sid.into());
            assert_eq!(crate::services::services(state, &machine).await.unwrap(), None, "{sid}: 服务的脚本跑通了（容器里没有 systemd）");
            let tree = crate::disk_usage::scan(state, &machine, &base, Default::default()).await.unwrap();
            assert_eq!(tree.root(), base, "{sid}: 磁盘扫描跑通了");
            assert!(!crate::server_info::processes(state, &machine).await.unwrap().is_empty());
            sh(format!("rm -rf -- {}", shell_quote(&base))).await.unwrap();
        }

        let frank = login("frank", "frankpw").await;
        let (status, version) = raw(&frank, "echo $FISH_VERSION").await;
        assert_eq!(status, Some(0));
        assert!(!version.trim().is_empty(), "前提：frank 的登录 shell 是 fish");
        assert_ne!(raw(&frank, "if true; then echo x; fi").await.0, Some(0), "前提：不包一层的话 POSIX 脚本在 fish 里跑不了");

        let state = AppState::new();
        state.insert("frank".into(), Arc::new(SshSession::for_test(frank.clone(), "frank"))).await;
        round(&state, "frank", "frank").await;

        // 终端里 sudo -i：认得出是 root，文件管理经 sudo（frank 的 fish 解析外层）切过去
        let mut term = frank.channel_open_session().await.unwrap();
        term.request_pty(false, "xterm-256color", 120, 40, 0, 0, &[]).await.unwrap();
        term.request_shell(false).await.unwrap();
        let mut seen = String::new();
        for (line, until) in [("echo ready", "ready"), ("sudo -i", "password for frank"), ("frankpw", "# ")] {
            term.data(format!("{line}\n").as_bytes()).await.unwrap();
            let wait = async {
                while let Some(msg) = term.wait().await {
                    if let russh::ChannelMsg::Data { data } = msg {
                        seen.push_str(&String::from_utf8_lossy(&data));
                        if seen.contains(until) {
                            return;
                        }
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("终端里等不到 {until:?}：{seen}"));
            seen.clear();
        }
        let who = file_terminal_user(&state, "frank".into()).await.unwrap();
        assert_eq!((who.user.as_str(), who.via), ("root", Some("sudo")), "fish 下也认得出终端 sudo -i 了");
        file_switch_user(&state, "frank".into(), Some("root".into()), Some("sudo".into()), Some("frankpw".into()), None).await.unwrap();
        assert!(file_list(&state, "frank".into(), "/root".into()).await.is_ok(), "文件管理以 root 运行");
        round(&state, "frank", "bob").await;

        // alice（bash）经 su 切成 frank：su 的 -c 由 frank 的 fish 解析
        state.insert("alice".into(), Arc::new(SshSession::for_test(login("alice", "alicepw").await, "alice"))).await;
        file_switch_user(&state, "alice".into(), Some("frank".into()), Some("su".into()), Some("frankpw".into()), None).await.unwrap();
        assert_eq!(file_shell(&state, "alice".into(), "id -un".into()).await.unwrap().trim(), "frank");
        round(&state, "alice", "frank").await;
    }

    /// SSH 以 root 登录，终端里 `su -s /bin/bash www-data`（www-data 的登录 shell 是 /usr/sbin/nologin，`su www-data -c` 进不去）：
    /// 文件管理照样跟过去——认出是 www-data，以他的身份起 SFTP（主目录 /var/www，上传的文件归他）、执行命令、读终端目录，系统页的命令也以他跑。
    /// /etc/shells 里没有的 shell（sync 的 /bin/sync）一样绕开；登录 shell 正常的 bob 照旧。普通用户 alice 跟不过去：不要密码，直接说清楚。
    /// 容器同 sudo_upload_against_real_linux（要能以 root 登录 SSH）：
    /// `SSHL_SUDO_IT=127.0.0.1:2223 cargo test --lib nologin_account_against_real_linux -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "需要 SSHL_SUDO_IT=host:port 指向 sudo 测试容器"]
    async fn nologin_account_against_real_linux() {
        use super::{exec_capture, file_list, file_shell, file_switch_user, file_terminal_cwd, file_terminal_user, open_sftp_as};
        use crate::server_info::Machine;
        use crate::ssh::SshSession;
        use crate::state::AppState;
        use crate::terminal_user::Via;
        use std::sync::Arc;
        use tokio::io::AsyncWriteExt;
        let Ok(target) = std::env::var("SSHL_SUDO_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        let login = |user: &'static str, pw: &'static str| async move {
            crate::ssh::do_handshake(host, port, user, crate::ssh::Credentials::Password(pw), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap()
        };
        type H = std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>>;
        async fn exec(h: &H, cmd: &str) -> (u32, String, String) {
            exec_capture(h.channel_open_session().await.unwrap(), cmd, None).await.unwrap()
        }
        let root = login("root", "rootpw").await;
        assert_eq!(exec(&root, "getent passwd www-data | cut -d: -f7").await.1.trim(), "/usr/sbin/nologin", "前提");
        let (status, out, _) = exec(&root, "su www-data -c 'id -un'").await;
        assert!(status != 0 && out.contains("not available"), "前提：不绕开 nologin 的话 su 进不去：{out}");

        let state = AppState::new();
        state.insert("root".into(), Arc::new(SshSession::for_test(root.clone(), "root"))).await;
        let mut term = root.channel_open_session().await.unwrap();
        term.request_pty(false, "xterm-256color", 120, 40, 0, 0, &[]).await.unwrap();
        term.request_shell(false).await.unwrap();
        let mut seen = String::new();
        for (line, until) in [("echo ready", "ready"), ("su -s /bin/bash www-data", ""), ("cd /tmp && echo who=$(id -un)", "who=www-data")] {
            term.data(format!("{line}\n").as_bytes()).await.unwrap();
            let wait = async {
                while let Some(msg) = term.wait().await {
                    if let russh::ChannelMsg::Data { data } = msg {
                        seen.push_str(&String::from_utf8_lossy(&data));
                        if seen.contains(until) {
                            return;
                        }
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("终端里等不到 {until:?}：{seen}"));
            seen.clear();
        }
        let who = file_terminal_user(&state, "root".into()).await.unwrap();
        assert_eq!((who.user.as_str(), who.via), ("www-data", Some("su")), "认出终端是 www-data");
        // root 跑 su 不要密码，同应用：不带密码切
        file_switch_user(&state, "root".into(), Some("www-data".into()), Some("su".into()), None, None).await.unwrap();
        assert_eq!(file_shell(&state, "root".into(), "id -un".into()).await.unwrap().trim(), "www-data");
        assert_eq!(file_terminal_cwd(&state, "root".into()).await.unwrap().as_deref(), Some("/tmp"), "以 www-data 读终端目录");
        assert!(file_list(&state, "root".into(), "/var/www".into()).await.is_ok());
        assert!(file_list(&state, "root".into(), "/root".into()).await.is_err(), "SFTP 以 www-data 运行：/root 看不了");
        let procs = crate::server_info::processes(&state, &Machine::Remote("root".into())).await.unwrap();
        assert!(procs.iter().any(|p| p.user == "www-data"), "系统页的命令也以 www-data 跑通了");
        let sftp = open_sftp_as(root.channel_open_session().await.unwrap(), "root", "www-data", Via::Su, None).await.unwrap();
        assert_eq!(sftp.canonicalize(".").await.unwrap(), "/var/www", "主目录是 www-data 的");
        let mut f = sftp.create("/var/www/by-www.txt").await.unwrap();
        f.write_all(b"www").await.unwrap();
        f.shutdown().await.unwrap();
        assert_eq!(exec(&root, "stat -c %U /var/www/by-www.txt && rm -f /var/www/by-www.txt").await.1.trim(), "www-data", "上传的文件归 www-data");

        // /etc/shells 里没有的 shell 也绕开；登录 shell 正常的 bob 照旧（su bob -c）
        file_switch_user(&state, "root".into(), Some("sync".into()), Some("su".into()), None, None).await.unwrap();
        assert_eq!(file_shell(&state, "root".into(), "id -un".into()).await.unwrap().trim(), "sync");
        file_switch_user(&state, "root".into(), Some("bob".into()), Some("su".into()), None, None).await.unwrap();
        assert_eq!(file_shell(&state, "root".into(), "id -un; echo $HOME".into()).await.unwrap().trim(), "bob\n/home/bob");
        let sftp = open_sftp_as(root.channel_open_session().await.unwrap(), "root", "bob", Via::Su, None).await.unwrap();
        assert_eq!(sftp.canonicalize(".").await.unwrap(), "/home/bob");

        // 普通用户：su 绕不过 nologin。没密码时不找用户要（www-data 本来就没密码），给了密码也不去跑 su
        let alice = login("alice", "alicepw").await;
        for pw in [None, Some("whatever")] {
            let err = open_sftp_as(alice.channel_open_session().await.unwrap(), "alice", "www-data", Via::Su, pw).await.err().expect("应当失败").to_string();
            assert!(err.contains("SUDO_FAILED") && err.contains("/usr/sbin/nologin"), "{pw:?}: {err}");
        }
    }

    /// 真的 GNU chmod：权限对话框把 2775 的目录改成 775，setgid 真的去掉了；再改回 2775 也行。
    /// 容器同 sudo_upload_against_real_linux：`SSHL_SFTP_IT=127.0.0.1:2223 cargo test --lib setgid_can_be_cleared -- --ignored`
    #[tokio::test]
    #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
    async fn setgid_can_be_cleared_against_real_linux() {
        use super::{file_change_permissions, file_list, file_shell};
        use crate::ssh::SshSession;
        use crate::state::AppState;
        let Ok(target) = std::env::var("SSHL_SFTP_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let alice = crate::ssh::do_handshake(host, port.parse().unwrap(), "alice", crate::ssh::Credentials::Password("alicepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let state = AppState::new();
        state.insert("it".into(), std::sync::Arc::new(SshSession::for_test(alice, "alice"))).await;
        let base = file_shell(&state, "it".into(), "mktemp -d /home/alice/sshl-mode.XXXXXX".into()).await.unwrap().trim().to_string();
        let dir = format!("{base}/shared");
        file_shell(&state, "it".into(), format!("mkdir {} && chmod 2775 {}", shell_quote(&dir), shell_quote(&dir))).await.unwrap();
        let mode = || async { file_list(&state, "it".into(), base.clone()).await.unwrap().into_iter().find(|e| e.name == "shared").unwrap().permissions & 0o7777 };
        assert_eq!(mode().await, 0o2775);
        file_change_permissions(&state, "it".into(), dir.clone(), 0o775).await.unwrap();
        let cleared = mode().await;
        file_change_permissions(&state, "it".into(), dir.clone(), 0o2775).await.unwrap();
        let set = mode().await;
        file_shell(&state, "it".into(), format!("rm -rf -- {}", shell_quote(&base))).await.unwrap();
        assert_eq!((cleared, set), (0o775, 0o2775));
    }

    /// 文件管理正以 root 的身份重开 SFTP（缓存的会话断了；sudo 要等一会儿）时用户切回了 alice：打开好的 root 会话不进缓存，
    /// 之后列目录还是以 alice 的身份（读不了 /root）。
    /// 容器同 sudo_upload_against_real_linux：`SSHL_SUDO_IT=127.0.0.1:2223 cargo test --lib switching_back_while_root_opens -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "需要 SSHL_SUDO_IT=host:port 指向 sudo 测试容器"]
    async fn switching_back_while_root_opens_against_real_linux() {
        use super::{file_list, file_switch_user};
        use crate::ssh::SshSession;
        use crate::state::AppState;
        use std::sync::Arc;
        let Ok(target) = std::env::var("SSHL_SUDO_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let alice = crate::ssh::do_handshake(host, port.parse().unwrap(), "alice", crate::ssh::Credentials::Password("alicepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let state = Arc::new(AppState::new());
        let session = Arc::new(SshSession::for_test(alice, "alice"));
        state.insert("it".into(), session.clone()).await;
        // 容器里以 root 重开约 30–40ms：在这之间的几个时刻切回去
        for delay in [2, 5, 10, 15, 20] {
            file_switch_user(&state, "it".into(), Some("root".into()), Some("sudo".into()), Some("alicepw".into()), None).await.unwrap();
            assert!(file_list(&state, "it".into(), "/root".into()).await.is_ok(), "以 root 运行");
            // 缓存的 root 会话断了：下一次列目录按当前身份（root）重开，开到一半时切回 alice
            *session.sftp.lock().await = None;
            let listing = tokio::spawn({
                let state = state.clone();
                async move { file_list(&state, "it".into(), "/tmp".into()).await }
            });
            tokio::time::sleep(Duration::from_millis(delay)).await;
            file_switch_user(&state, "it".into(), None, None, None, None).await.unwrap();
            listing.await.unwrap().unwrap();
            assert!(file_list(&state, "it".into(), "/root".into()).await.is_err(), "{delay}ms 时切回：切回 alice 之后不能还以 root 列目录");
        }
    }

    #[test]
    fn splits_remote_path_into_parent_and_name() {
        assert_eq!(split_remote("/home/bob/a.txt"), Some(("/home/bob".into(), "a.txt".into())));
        assert_eq!(split_remote("/home/bob/dir/"), Some(("/home/bob".into(), "dir".into())));
        assert_eq!(split_remote("/x"), Some(("/".into(), "x".into())));
        assert_eq!(split_remote("/"), None);
        assert_eq!(split_remote("relative"), None);
    }

    #[test]
    fn uses_only_the_needed_users_own_saved_password() {
        let saved = |entries: &'static [&'static str]| move |_cid: &str, kind: &str| entries.contains(&kind);
        // 登录用户 alice 自己的：连接密码，没有时找以 alice 保存的账号密码；别人的（root）不拿来试
        assert_eq!(saved_password_for(Some("c1"), "alice", "alice", saved(&["password", "acct:alice", "acct:root"])).as_deref(), Some("password"));
        assert_eq!(saved_password_for(Some("c1"), "alice", "alice", saved(&["acct:alice", "acct:root"])).as_deref(), Some("acct:alice"));
        assert_eq!(saved_password_for(Some("c1"), "alice", "alice", saved(&["acct:root", "acct:bob"])), None);
        // 终端 su 成了 root：要的是 root 的密码，连接密码（alice 的）不算
        assert_eq!(saved_password_for(Some("c1"), "alice", "root", saved(&["password", "acct:root"])).as_deref(), Some("acct:root"));
        assert_eq!(saved_password_for(Some("c1"), "alice", "root", saved(&["password", "acct:alice"])), None);
        assert_eq!(saved_password_for(None, "alice", "alice", saved(&["password"])), None);
    }

    #[test]
    fn picks_sudo_password_by_precedence() {
        let saved = |cid: &str, kind: &str| match (cid, kind) {
            ("c1", "password") => Some("login-pw".to_string()),
            ("c1", "acct:root") => Some("root-pw".to_string()),
            _ => None,
        };
        // 点选的已保存密码优先于输入框（选了就以它为准）
        assert_eq!(pick_sudo_password(Some("c1"), Some("acct:root"), Some("typed".into()), saved).unwrap().as_deref(), Some("root-pw"));
        assert_eq!(pick_sudo_password(Some("c1"), None, Some("typed".into()), saved).unwrap().as_deref(), Some("typed"));
        // 什么都没给（或空串）→ None（走 sudo -n），不自己去翻已保存的密码
        assert_eq!(pick_sudo_password(Some("c1"), None, Some(String::new()), saved).unwrap(), None);
        assert_eq!(pick_sudo_password(Some("c1"), None, None, saved).unwrap(), None);
        // 点选的密码已被删 / 连接没保存：报错而不是悄悄换成别的密码
        assert!(pick_sudo_password(Some("c1"), Some("acct:gone"), None, saved).is_err());
        assert!(pick_sudo_password(None, Some("acct:root"), None, saved).is_err());
    }

    #[test]
    fn classifies_sudo_failures() {
        assert_eq!(sudo_failure("sudo: a password is required"), "SUDO_PASSWORD_REQUIRED");
        assert_eq!(sudo_failure("sudo: no password was provided"), "SUDO_PASSWORD_REQUIRED");
        assert_eq!(sudo_failure("Sorry, try again.\nsudo: 1 incorrect password attempt"), "SUDO_PASSWORD_INCORRECT");
        assert_eq!(sudo_failure("alice is not in the sudoers file."), "SUDO_NOT_ALLOWED");
        assert_eq!(sudo_failure("sudo: sorry, you must have a tty to run sudo"), "SUDO_TTY_REQUIRED");
        assert_eq!(sudo_failure("tar: x: Cannot open: Permission denied"), "SUDO_FAILED");
    }
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;
    use crate::error::{AppError, AppResult};
    use russh_sftp::client::fs::Metadata;
    use std::io::{self, SeekFrom};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

    /// OpenSSH sftp-server 的 max-read-length / max-write-length（256KiB − 1KiB）。
    const OPENSSH_MAX_RW_LEN: usize = 261_120;

    /// 模拟远端文件句柄：每个 READ 先挂起一轮（像真实往返一样让出执行权，借此统计在途峰值），
    /// 再返回 [pos, pos + len) 的数据。
    struct MockRemote {
        data: Arc<Vec<u8>>,
        pos: u64,
        waiting: bool,
        in_flight: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        /// 在这个偏移上的 READ 报错。
        fail_at: Option<u64>,
    }

    impl AsyncRead for MockRemote {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            if !this.waiting {
                this.waiting = true;
                let now = this.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                this.peak.fetch_max(now, Ordering::SeqCst);
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            this.waiting = false;
            this.in_flight.fetch_sub(1, Ordering::SeqCst);
            if this.fail_at == Some(this.pos) {
                return Poll::Ready(Err(io::Error::other("read failed")));
            }
            let start = (this.pos as usize).min(this.data.len());
            let n = buf.remaining().min(this.data.len() - start);
            buf.put_slice(&this.data[start..start + n]);
            this.pos += n as u64;
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncSeek for MockRemote {
        fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
            let SeekFrom::Start(pos) = position else { return Err(io::Error::other("unsupported seek")) };
            self.get_mut().pos = pos;
            Ok(())
        }
        fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<u64>> {
            Poll::Ready(Ok(self.pos))
        }
    }

    /// 模拟本地文件：多个句柄共享同一块缓冲，各自按 seek 到的偏移写入。
    struct MockLocal {
        buf: Arc<Mutex<Vec<u8>>>,
        pos: u64,
    }

    impl AsyncWrite for MockLocal {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            let start = this.pos as usize;
            let mut buf = this.buf.lock().unwrap();
            if buf.len() < start + data.len() {
                buf.resize(start + data.len(), 0);
            }
            buf[start..start + data.len()].copy_from_slice(data);
            this.pos += data.len() as u64;
            Poll::Ready(Ok(data.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncSeek for MockLocal {
        fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
            let SeekFrom::Start(pos) = position else { return Err(io::Error::other("unsupported seek")) };
            self.get_mut().pos = pos;
            Ok(())
        }
        fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<u64>> {
            Poll::Ready(Ok(self.pos))
        }
    }

    struct SegmentedRun {
        result: AppResult<u64>,
        bytes: Vec<u8>,
        /// READ 在途峰值。
        peak: usize,
        last_progress: u64,
        /// 远端句柄总数（调用方预先开好的段 0 句柄 + open_remote 新开的）。
        opened: usize,
        /// 其中经 open_remote 新开的。
        reopened: usize,
        released: usize,
    }

    /// 用 DOWNLOAD_SEGMENTS 跑一次分段下载：远端内容是 `remote`，按 `total` 切段。
    async fn run_segmented(remote: Vec<u8>, total: u64) -> SegmentedRun {
        run_segmented_failing_at(remote, total, None).await
    }

    /// 同 run_segmented，远端在偏移 `fail_at` 上的 READ 报错。
    async fn run_segmented_failing_at(remote: Vec<u8>, total: u64, fail_at: Option<u64>) -> SegmentedRun {
        let data = Arc::new(remote);
        let local = Arc::new(Mutex::new(Vec::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let last_progress = AtomicU64::new(0);
        let (reopened, released) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let new_remote = || MockRemote {
            data: data.clone(),
            pos: 0,
            waiting: false,
            in_flight: in_flight.clone(),
            peak: peak.clone(),
            fail_at,
        };
        let result = download_segmented(
            total,
            DOWNLOAD_SEGMENTS,
            new_remote(),
            || {
                reopened.fetch_add(1, Ordering::SeqCst);
                let remote = new_remote();
                async move { Ok(remote) }
            },
            || {
                let file = MockLocal { buf: local.clone(), pos: 0 };
                async move { Ok(file) }
            },
            |_: MockRemote| { released.fetch_add(1, Ordering::SeqCst); },
            "/r",
            |t| last_progress.store(t, Ordering::SeqCst),
        ).await;
        let bytes = local.lock().unwrap().clone();
        SegmentedRun {
            result,
            bytes,
            peak: peak.load(Ordering::SeqCst),
            last_progress: last_progress.load(Ordering::SeqCst),
            opened: 1 + reopened.load(Ordering::SeqCst),
            reopened: reopened.into_inner(),
            released: released.into_inner(),
        }
    }

    /// 非常量的字节模式：周期 251 与块大小互质，段错位或重叠时一定比对不上。
    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn segment_ranges_are_chunk_aligned_and_cover_the_file() {
        let chunk = TRANSFER_CHUNK as u64;
        let total = 10 * chunk + 123;
        let ranges = segment_ranges(total, 4);
        assert_eq!(ranges.len(), 4);
        assert_eq!(ranges[0].0, 0);
        assert_eq!(ranges.last().unwrap().1, total);
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "segments must be contiguous");
        }
        for (start, _) in &ranges {
            assert_eq!(start % chunk, 0, "segment starts must be chunk aligned");
        }
        // 文件太小时段数自动收缩，不产生空段。
        assert_eq!(segment_ranges(chunk + 1, 4), vec![(0, chunk), (chunk, chunk + 1)]);
    }

    #[tokio::test]
    async fn segmented_download_runs_segments_concurrently_and_reassembles_bytes() {
        let source = pattern(3 * TRANSFER_CHUNK + 4321);
        let total = source.len() as u64;
        let run = run_segmented(source.clone(), total).await;
        assert_eq!(run.result.unwrap(), total);
        // 各段 READ 必须同时在途，串行时吞吐仍是单句柄的块大小 / RTT。
        assert!(run.peak > 1, "segments were read serially (peak in-flight = {})", run.peak);
        assert!(run.bytes == source, "reassembled bytes differ from the remote file");
        assert_eq!(run.last_progress, total);
    }

    #[tokio::test]
    async fn segmented_download_releases_every_remote_handle() {
        let source = pattern(5 * TRANSFER_CHUNK);
        let run = run_segmented(source.clone(), source.len() as u64).await;
        run.result.unwrap();
        // 只 drop 不关，russh-sftp 的已开句柄计数不会减，累计到服务端上限（1019）后 open 全部失败。
        assert!(run.opened > 1);
        assert_eq!(run.released, run.opened, "every segment handle must be closed");
    }

    #[tokio::test]
    async fn segmented_download_reuses_the_probe_handle_for_segment_zero() {
        let source = pattern(5 * TRANSFER_CHUNK);
        let segments = segment_ranges(source.len() as u64, DOWNLOAD_SEGMENTS).len();
        let run = run_segmented(source.clone(), source.len() as u64).await;
        run.result.unwrap();
        assert!(run.bytes == source);
        // 探测可读用的句柄就是段 0：不再先 open 一次、关掉、再给每段各 open 一次
        assert_eq!(run.reopened, segments - 1);
        assert_eq!(run.released, segments);
    }

    #[tokio::test]
    async fn segmented_download_keeps_a_window_of_reads_in_flight() {
        let source = pattern(2 * DOWNLOAD_SEGMENTS * TRANSFER_CHUNK);
        let run = run_segmented(source.clone(), source.len() as u64).await;
        run.result.unwrap();
        // 下载一问一答，靠分段把在途 READ 撑到下载在途上限（吞吐 ≈ 在途量 / RTT）。
        assert_eq!(run.peak, DOWNLOAD_SEGMENTS);
        assert_eq!(run.peak as u64 * TRANSFER_CHUNK as u64, DOWNLOAD_IN_FLIGHT_BYTES);
    }

    #[tokio::test]
    async fn segmented_download_errors_when_file_shrinks_mid_transfer() {
        // stat 时 4 块多，读的时候只剩 1 块：中间段会提前 EOF。
        let total = 4 * TRANSFER_CHUNK as u64 + 10;
        let run = run_segmented(pattern(TRANSFER_CHUNK), total).await;
        assert!(matches!(run.result, Err(AppError::Sftp(_))), "shrunk file must not download silently");
        assert_eq!(run.released, run.opened, "a failed segment must not leave the other segments' handles open");
    }

    #[tokio::test]
    async fn segmented_download_stops_other_segments_and_closes_every_handle_after_a_failure() {
        let source = pattern(DOWNLOAD_SEGMENTS * 4 * TRANSFER_CHUNK);
        let total = source.len() as u64;
        // 段 0 的第一个 READ 就失败
        let run = run_segmented_failing_at(source, total, Some(0)).await;
        assert!(matches!(run.result, Err(AppError::Sftp(_))));
        // 直接丢弃其余段会漏关它们的远端句柄（russh-sftp 的已开句柄计数不减，攒到上限后整个 SFTP 会话不能用）
        assert_eq!(run.released, run.opened, "every segment handle must be closed");
        // 其余段读完手上那一块就停，不是把各自的区间读完才报错
        assert!(run.last_progress < total / 2, "other segments kept reading: {} of {total}", run.last_progress);
    }

    #[tokio::test]
    async fn directory_download_small_files_share_the_in_flight_budget() {
        // 小文件整个一轮读回来，在途的就是它的大小：很小的只受同时传的个数限，接近 SEGMENTED_DOWNLOAD_MIN 的按预算只放得下几个。
        let peak_for = |size: u64, concurrency: usize| async move {
            let probe = Concurrency::default();
            let files: Vec<(usize, u64)> = (0..300).map(|i| (i, size)).collect();
            download_dir_files(files, concurrency, |_| async { probe.hold().await; Ok(()) }, |_, _| async { Ok(()) }).await.unwrap();
            probe.peak()
        };
        assert_eq!(peak_for(1000, DOWNLOAD_CONCURRENCY).await, DOWNLOAD_CONCURRENCY);
        assert_eq!(peak_for(1000, 7).await, 7, "服务器句柄少的时候照给的个数");
        assert_eq!(peak_for(SEGMENTED_DOWNLOAD_MIN - 1, DOWNLOAD_CONCURRENCY).await as u64, DOWNLOAD_IN_FLIGHT_BYTES / SEGMENTED_DOWNLOAD_MIN);
        assert_eq!(peak_for(TRANSFER_CHUNK as u64, DOWNLOAD_CONCURRENCY).await as u64, DOWNLOAD_IN_FLIGHT_BYTES / TRANSFER_CHUNK as u64);
    }

    /// 假的远端文件：`data` 是此刻的内容，一次 READ 最多给 `cap` 字节；记下每次读的偏移。`fail_at` 起的读报错。
    struct FakeRemote {
        data: Vec<u8>,
        cap: usize,
        fail_at: Option<u64>,
        asked: Mutex<Vec<u64>>,
        in_flight: Concurrency,
    }

    impl FakeRemote {
        fn new(len: usize, cap: usize) -> Self {
            Self { data: pattern(len), cap, fail_at: None, asked: Mutex::new(Vec::new()), in_flight: Concurrency::default() }
        }

        async fn read_at(&self, offset: u64, len: u32) -> Result<Option<Vec<u8>>, String> {
            self.asked.lock().unwrap().push(offset);
            self.in_flight.hold().await;
            if self.fail_at.is_some_and(|at| offset >= at) {
                return Err(format!("failure at {offset}"));
            }
            let start = (offset as usize).min(self.data.len());
            let end = (start + (len as usize).min(self.cap)).min(self.data.len());
            Ok((start < end).then(|| self.data[start..end].to_vec()))
        }

        /// 第一轮读完以后，照调用方的做法从 `len` 接着一块块读到头，拼出整个文件；返回（内容, 第一轮是不是就读到头了）。
        async fn whole(&self, step: u64, expected: u64) -> (Vec<u8>, bool) {
            let flight = first_flight(step, expected, |offset, len| self.read_at(offset, len)).await.unwrap();
            let mut got: Vec<u8> = flight.chunks.concat();
            assert_eq!(got.len() as u64, flight.len);
            assert!(self.data.starts_with(&got), "第一轮读到的不是文件开头的那一段");
            if !flight.eof {
                while let Some(more) = self.read_at(got.len() as u64, step as u32).await.unwrap() {
                    got.extend(more);
                }
            }
            (got, flight.eof)
        }
    }

    /// 小文件的第一轮读：大小和列目录时一样，各块和末尾那一问一起发出去，一个往返就读到头，不管文件多大（空的、不到一块、
    /// 正好几块、几块多一点）。
    #[tokio::test]
    async fn the_first_flight_reads_an_unchanged_file_in_one_round_trip() {
        let step = 1000u64;
        for len in [0usize, 1, 999, 1000, 1001, 2000, 3005] {
            let remote = FakeRemote::new(len, usize::MAX);
            let (got, eof) = remote.whole(step, len as u64).await;
            assert!(got == remote.data, "{len} 字节的文件读错了");
            assert!(eof, "{len} 字节的文件第一轮没读到头");
            let asked = remote.asked.lock().unwrap().clone();
            let mut want: Vec<u64> = (0..(len as u64).div_ceil(step)).map(|i| i * step).collect();
            want.push(len as u64);
            assert_eq!(asked, want, "{len} 字节的文件");
            assert_eq!(remote.in_flight.peak(), want.len(), "{len} 字节：这些读要同时在途，不是一个等一个");
        }
    }

    /// 列目录之后文件变了（变长、变短、清空、换成更大的）、服务器一次给不满、大小不知道：第一轮读到的只是开头那一段，
    /// 说没读到头，接着一块块读下去，拼出来的还是此刻完整的文件——不照列目录时的大小截断，也不把「给得比要的少」当成到头。
    #[tokio::test]
    async fn the_first_flight_never_trusts_the_listed_size() {
        let step = 1000u64;
        // (此刻的大小, 列目录时的大小, 服务器一次最多给多少)
        let cases = [
            (1200usize, 1000u64, usize::MAX), // 日志又写了几行
            (1010, 1000, usize::MAX),         // 正好一块的文件多了一点：末尾那一问读到了多出来的
            (5000, 100, usize::MAX),          // 换成了大得多的
            (5000, 0, usize::MAX),            // 大小不知道
            (400, 3000, usize::MAX),          // 变短了
            (1000, 3000, usize::MAX),         // 短到正好一块
            (0, 3000, usize::MAX),            // 清空了
            (3005, 3005, 300),                // 服务器一次只给 300 字节
            (900, 900, 300),
            (300, 300, 300),                  // 一次给得完的照样一轮读完
        ];
        for (len, expected, cap) in cases {
            let remote = FakeRemote::new(len, cap);
            let (got, _) = remote.whole(step, expected).await;
            assert!(got == remote.data, "此刻 {len} 字节、列目录时 {expected} 字节、一次最多给 {cap} 字节：读出来 {} 字节", got.len());
        }
        // 只有服务器明说到头了才算读完
        for (len, expected, cap, eof) in [(1200, 1000, usize::MAX, false), (0, 3000, usize::MAX, true), (1000, 3000, usize::MAX, true), (3005, 3005, 300, false), (300, 300, 300, true)] {
            let remote = FakeRemote::new(len, cap);
            assert_eq!(remote.whole(step, expected).await.1, eof, "此刻 {len} 字节、列目录时 {expected} 字节、一次最多给 {cap} 字节");
        }
    }

    /// 读出错：接得上的那一块出错就是出错；前面已经接不上了（文件变短），后面那几问的错不算——接着读的时候真有错会再碰到。
    #[tokio::test]
    async fn the_first_flight_reports_a_read_error_in_the_part_it_uses() {
        let mut remote = FakeRemote::new(3000, usize::MAX);
        remote.fail_at = Some(2000);
        let failed = first_flight(1000, 3000, |offset, len| remote.read_at(offset, len)).await;
        assert_eq!(failed.err().as_deref(), Some("failure at 2000"));

        let mut remote = FakeRemote::new(400, usize::MAX);
        remote.fail_at = Some(1000);
        let flight = first_flight(1000, 3000, |offset, len| remote.read_at(offset, len)).await.unwrap();
        assert_eq!((flight.len, flight.eof), (400, false));
    }

    /// 第一轮并着要的块数有上限：服务器通告的读长度小得离谱时不照它一次发几十万个请求，开头这些之后一块块读。
    /// 没通告上限的服务器按协议保证的 32KB 一块要，不到分段下载门槛的文件都在这个数以内。
    #[tokio::test]
    async fn the_first_flight_sends_a_bounded_number_of_reads() {
        let remote = FakeRemote::new(5_000, usize::MAX);
        let (got, eof) = remote.whole(1, 5_000).await;
        assert!(got == remote.data);
        assert!(!eof);
        assert_eq!(remote.in_flight.peak() as u64, FLIGHT_BLOCKS);

        assert_eq!(step_within(None), UNADVERTISED_READ_LEN);
        assert_eq!(step_within(Some(261_120)), TRANSFER_CHUNK as u64, "OpenSSH 8.5 起通告的");
        assert_eq!(step_within(Some(1 << 30)), TRANSFER_CHUNK as u64);
        assert_eq!(step_within(Some(4096)), 4096);
        let largest_small = SEGMENTED_DOWNLOAD_MIN - 1;
        assert!(largest_small.div_ceil(UNADVERTISED_READ_LEN) <= FLIGHT_BLOCKS);
        let remote = FakeRemote::new(largest_small as usize, 64 * 1024);
        assert!(remote.whole(step_within(None), largest_small).await.1, "老的 OpenSSH（一次最多 64KB）上最大的小文件也一轮读完");
    }

    /// 假的远端目录：每个 READDIR 给下一批（`Err` 是这一问出错），给完了答「没有了」。记下 READDIR 是几个一起发的。
    struct FakeDir {
        batches: Mutex<std::collections::VecDeque<Result<Vec<u32>, String>>>,
        in_flight: AtomicUsize,
        waves: Mutex<Vec<usize>>,
    }

    impl FakeDir {
        fn new(batches: Vec<Result<Vec<u32>, String>>) -> Self {
            Self { batches: Mutex::new(batches.into()), in_flight: AtomicUsize::new(0), waves: Mutex::new(Vec::new()) }
        }

        /// `count` 项，一批 `per_batch` 项。
        fn of(count: u32, per_batch: usize) -> Self {
            let all: Vec<u32> = (0..count).collect();
            Self::new(all.chunks(per_batch).map(|batch| Ok(batch.to_vec())).collect())
        }

        async fn readdir(&self) -> Result<Option<Vec<u32>>, String> {
            // 请求在第一次轮询时就发出去了：服务器按收到的先后，这一问拿到的就是下一批
            let batch = self.batches.lock().unwrap().pop_front();
            if self.in_flight.fetch_add(1, Ordering::SeqCst) == 0 {
                self.waves.lock().unwrap().push(0);
            }
            *self.waves.lock().unwrap().last_mut().unwrap() += 1;
            tokio::task::yield_now().await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            batch.transpose()
        }

        fn waves(&self) -> Vec<usize> {
            self.waves.lock().unwrap().clone()
        }
    }

    /// 列目录：一般的目录（一批就给完）两个 READDIR 一起发，一个往返列完；大目录成倍地多发，一万个文件 7 个往返（一问一答要 101 个）。
    /// 目录项一个不多、一个不少，先后照服务器给的。
    #[tokio::test]
    async fn a_directory_is_listed_in_a_few_round_trips() {
        let empty = FakeDir::of(0, 100);
        assert_eq!(read_dir_batches(|| empty.readdir()).await.unwrap(), Vec::<u32>::new());
        assert_eq!(empty.waves(), [2]);

        let usual = FakeDir::of(12, 100);
        assert_eq!(read_dir_batches(|| usual.readdir()).await.unwrap(), (0..12).collect::<Vec<_>>());
        assert_eq!(usual.waves(), [2], "一个拿到全部、一个拿到「没有了」");

        let large = FakeDir::of(10_000, 100);
        assert_eq!(read_dir_batches(|| large.readdir()).await.unwrap(), (0..10_000).collect::<Vec<_>>());
        assert_eq!(large.waves(), [2, 4, 8, 16, 32, 32, 32]);
        assert!(large.waves().iter().all(|wave| *wave <= READDIR_AHEAD));
    }

    /// 列到一半出错就是出错；服务器答了「没有了」目录就列完了，同一轮里排在它后面多要的那几问答什么都不算。
    #[tokio::test]
    async fn a_listing_fails_on_an_error_before_the_end_only() {
        let failing = FakeDir::new(vec![Ok(vec![1]), Ok(vec![2]), Err("Permission denied".into()), Ok(vec![3])]);
        assert_eq!(read_dir_batches(|| failing.readdir()).await, Err("Permission denied".to_string()));

        // 第二轮的四问：第一问拿到最后一批，第二问是「没有了」，后两问出错
        let done = FakeDir::new(vec![Ok(vec![1]), Ok(vec![2]), Ok(vec![3])]);
        let ended = std::sync::atomic::AtomicBool::new(false);
        let after = || async {
            match done.readdir().await {
                Ok(None) if ended.swap(true, Ordering::SeqCst) => Err("Failure".to_string()),
                other => other,
            }
        };
        assert_eq!(read_dir_batches(after).await.unwrap(), [1, 2, 3]);
        assert_eq!(done.waves(), [2, 4]);
    }

    /// 同时下几个：服务器通告了句柄上限就不超过它的一半（CLOSE 的回复没到时上一个的句柄还算着），再留几个给别的操作；
    /// 没通告的用保守的个数。
    #[test]
    fn download_concurrency_stays_within_the_servers_handles() {
        assert_eq!(concurrency_within(Some(1019)), DOWNLOAD_CONCURRENCY, "OpenSSH 8.5 起通告 1019");
        assert_eq!(concurrency_within(Some(64)), 28);
        assert_eq!(concurrency_within(Some(9)), 1);
        assert_eq!(concurrency_within(Some(1)), 1, "再少也得能传");
        assert_eq!(concurrency_within(None), DOWNLOAD_CONCURRENCY_UNKNOWN_SERVER);
        for handles in 1..2000 {
            let files = concurrency_within(Some(handles)) as u64;
            assert!(files == 1 || 2 * files + HANDLES_KEPT_FREE <= handles, "{handles} 个句柄时同时传 {files} 个");
        }
    }

    #[tokio::test]
    async fn directory_download_segments_large_files_one_at_a_time() {
        let min = SEGMENTED_DOWNLOAD_MIN;
        let in_flight = Arc::new(AtomicUsize::new(0));
        let small_seen = Arc::new(Mutex::new(Vec::new()));
        let large_seen = Arc::new(Mutex::new(Vec::new()));
        let files = vec![("a", 10), ("big1", min), ("b", min - 1), ("big2", 3 * min), ("c", 0)];

        download_dir_files(
            files,
            DOWNLOAD_CONCURRENCY,
            |name| {
                let (in_flight, seen) = (in_flight.clone(), small_seen.clone());
                async move {
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    seen.lock().unwrap().push(name);
                    Ok(())
                }
            },
            |name, size| {
                let (in_flight, seen) = (in_flight.clone(), large_seen.clone());
                async move {
                    // 大文件自带 DOWNLOAD_SEGMENTS 路在途 READ，开始时不能还有别的文件在传，
                    // 否则在途总量翻倍，超出下载的在途预算。
                    assert_eq!(in_flight.fetch_add(1, Ordering::SeqCst), 0, "{name} overlapped another transfer");
                    tokio::task::yield_now().await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    seen.lock().unwrap().push((name, size));
                    Ok(())
                }
            },
        ).await.unwrap();

        let mut small = small_seen.lock().unwrap().clone();
        small.sort();
        assert_eq!(small, ["a", "b", "c"]);
        // 大文件必须走分段：单句柄一问一答的吞吐只有块大小 / RTT。
        assert_eq!(*large_seen.lock().unwrap(), [("big1", min), ("big2", 3 * min)]);

        let failed = download_dir_files(
            vec![("big", min)],
            DOWNLOAD_CONCURRENCY,
            |_| async { Ok(()) },
            |name, _| async move { Err(AppError::Sftp(format!("{name} failed"))) },
        ).await;
        assert!(matches!(failed, Err(AppError::Sftp(_))));
    }

    #[derive(Default)]
    struct RecordingWriter {
        writes: Vec<usize>,
    }

    impl AsyncWrite for RecordingWriter {
        fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            self.writes.push(buf.len());
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// 模拟远端文件：记录每次 poll_read 请求的长度（russh-sftp 据此决定 READ 请求大小）。
    struct RecordingReader {
        remaining: usize,
        requested: Vec<usize>,
    }

    impl AsyncRead for RecordingReader {
        fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            self.requested.push(buf.remaining());
            let n = buf.remaining().min(self.remaining);
            buf.put_slice(&vec![7u8; n]);
            self.remaining -= n;
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn upload_writes_one_max_size_sftp_request_per_chunk() {
        let path = std::env::temp_dir().join(format!("sshl-upload-{}", uuid::Uuid::new_v4()));
        let size = OPENSSH_MAX_RW_LEN * 2 + 10;
        std::fs::write(&path, vec![1u8; size]).unwrap();
        let mut writer = RecordingWriter::default();
        let mut last = 0;
        let result = stream_to_remote(path.to_str().unwrap(), &mut writer, "/r", |t| last = t).await;
        std::fs::remove_file(&path).ok();
        result.unwrap();
        // 每块恰好占满一个 SFTP WRITE（上传有 8 路 pipeline，块越大在途数据越多），
        // 且不超过服务端上限，不会被拆成「一大一小」两个请求浪费 pipeline 槽位。
        assert_eq!(writer.writes, vec![OPENSSH_MAX_RW_LEN, OPENSSH_MAX_RW_LEN, 10]);
        assert_eq!(last, size as u64);
    }

    #[tokio::test]
    async fn download_requests_max_size_sftp_reads() {
        let size = OPENSSH_MAX_RW_LEN * 2 + 10;
        let mut reader = RecordingReader { remaining: size, requested: Vec::new() };
        let mut local: Vec<u8> = Vec::new();
        let mut last = 0;
        let transferred = stream_to_local(&mut reader, &mut local, "/r", |t| last = t).await.unwrap();
        // 下载是一问一答，吞吐 ≈ 单次 READ 大小 / RTT：每次都要按服务端上限请求。
        assert_eq!(reader.requested[0], OPENSSH_MAX_RW_LEN);
        assert_eq!(transferred, size as u64);
        assert_eq!(last, size as u64);
        assert_eq!(local.len(), size);
    }

    fn meta(permissions: u32) -> Metadata {
        let mut m = Metadata::empty();
        m.permissions = Some(permissions);
        m
    }

    #[tokio::test]
    async fn follow_symlinks_stats_links_concurrently_in_order() {
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let stated = Arc::new(Mutex::new(Vec::new()));
        let link = |name: &str| (name.to_string(), format!("/d/{name}"), meta(0o120777));
        let entries = vec![
            link("a"),
            ("f".to_string(), "/d/f".to_string(), meta(0o100644)),
            link("b"),
            link("dangling"),
            link("c"),
        ];

        let out = follow_symlinks(entries, |full| {
            let (in_flight, peak, stated) = (in_flight.clone(), peak.clone(), stated.clone());
            async move {
                stated.lock().unwrap().push(full.clone());
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                in_flight.fetch_sub(1, Ordering::SeqCst);
                if full.ends_with("dangling") { None } else { Some(meta(0o040755)) }
            }
        }).await;

        // 每个 STAT 一个 RTT：必须并发发出，串行时几百个链接的目录要几百个 RTT。
        assert!(peak.load(Ordering::SeqCst) > 1, "symlink STATs ran serially");
        let names: Vec<&str> = out.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ["a", "f", "b", "dangling", "c"]);
        assert!(out[0].2.is_dir() && out[2].2.is_dir() && out[4].2.is_dir());
        // 普通文件不发 STAT；悬空链接保留自身元数据。
        assert_eq!(out[1].2.permissions, Some(0o100644));
        assert_eq!(out[3].2.permissions, Some(0o120777));
        assert_eq!(stated.lock().unwrap().len(), 4);
    }

    #[test]
    fn join_remote_handles_root_and_trailing_slash() {
        assert_eq!(join_remote("/", "etc"), "/etc");
        assert_eq!(join_remote("/var", "log"), "/var/log");
        assert_eq!(join_remote("/var/", "log"), "/var/log");
    }

    #[test]
    fn shell_quote_escapes_embedded_single_quotes() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("a b"), "'a b'");
        // 单引号需要闭合-转义-重开，防止 chmod/chown 命令注入。
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("a; rm -rf /"), "'a; rm -rf /'");
    }

    #[test]
    fn parse_id_map_extracts_id_to_name() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n";
        let map = parse_id_map(passwd);
        assert_eq!(map.get(&0).map(String::as_str), Some("root"));
        assert_eq!(map.get(&1).map(String::as_str), Some("daemon"));
    }

    #[test]
    fn parse_id_map_skips_comments_and_malformed_lines() {
        let text = "# comment\n\nbad-line-no-colons\nnouid:x:notanumber:5\nok:x:42:42\n";
        let map = parse_id_map(text);
        // 坏行被跳过，但合法行仍被收录（旧实现遇坏行会丢掉整张表）。
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&42).map(String::as_str), Some("ok"));
    }

    #[test]
    fn dir_progress_sums_per_file_cumulative_reports() {
        let emitted = Mutex::new(Vec::new());
        let progress = DirProgress::new(Duration::ZERO, |transferred, files_done| {
            emitted.lock().unwrap().push((transferred, files_done));
        });
        let (a, b) = (progress.file(), progress.file());
        // 各文件回报的是自己的累计字节：a 先 10 后 30，只能再计入 20。
        a(10);
        b(5);
        a(30);
        progress.file_done();
        b(20);
        progress.file_done();
        progress.finish();
        assert_eq!(
            *emitted.lock().unwrap(),
            [(10, 0), (15, 0), (35, 0), (35, 1), (50, 1), (50, 2), (50, 2)]
        );
    }

    #[test]
    fn dir_progress_throttles_but_always_emits_on_finish() {
        let emitted = Mutex::new(Vec::new());
        let progress = DirProgress::new(Duration::from_secs(3600), |transferred, files_done| {
            emitted.lock().unwrap().push((transferred, files_done));
        });
        let file = progress.file();
        file(10);
        file(30);
        progress.file_done();
        assert!(emitted.lock().unwrap().is_empty(), "节流期内不应发事件");
        progress.finish();
        assert_eq!(*emitted.lock().unwrap(), [(30, 1)]);
    }

    #[tokio::test]
    async fn scan_local_lists_dirs_parent_first_with_file_sizes() {
        let root = std::env::temp_dir().join(format!("sshl-scan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sub/deeper")).unwrap();
        std::fs::write(root.join("a.txt"), b"abc").unwrap();
        std::fs::write(root.join("sub/b.bin"), b"12345").unwrap();

        let plan = scan_local(root.clone(), "/r".to_string()).await;
        std::fs::remove_dir_all(&root).unwrap();
        let plan = plan.unwrap();

        // 先建父目录再建子目录，否则远端 mkdir 子目录会失败。
        assert_eq!(plan.dirs, [vec!["/r"], vec!["/r/sub"], vec!["/r/sub/deeper"]]);
        let mut files = plan.files.clone();
        files.sort();
        assert_eq!(
            files,
            [
                (root.join("a.txt"), "/r/a.txt".to_string(), 3),
                (root.join("sub/b.bin"), "/r/sub/b.bin".to_string(), 5),
            ]
        );
        assert_eq!(plan.total_bytes(), 8);
    }

    #[tokio::test]
    async fn scan_local_does_not_descend_into_symlinked_dirs_but_sizes_link_targets() {
        let root = std::env::temp_dir().join(format!("sshl-scan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("real/inner")).unwrap();
        std::fs::write(root.join("real/data.bin"), b"123456").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link-dir")).unwrap();
        std::os::unix::fs::symlink(root.join("real/data.bin"), root.join("link-file")).unwrap();

        let plan = scan_local(root.clone(), "/r".to_string()).await;
        std::fs::remove_dir_all(&root).unwrap();
        let plan = plan.unwrap();

        // 目录判断不跟随符号链接：指向目录的链接不展开、也不当文件传（读它只会报 EISDIR）；文件大小跟随链接取目标的。
        assert_eq!(plan.dirs, [vec!["/r"], vec!["/r/real"], vec!["/r/real/inner"]]);
        let mut files: Vec<(&str, u64)> = plan.files.iter().map(|(_, r, s)| (r.as_str(), *s)).collect();
        files.sort();
        assert_eq!(files, [("/r/link-file", 6), ("/r/real/data.bin", 6)]);
    }

    #[tokio::test]
    async fn scan_remote_walks_listing_and_skips_dot_entries() {
        let tree: HashMap<&str, Vec<(&str, bool, u64)>> = HashMap::from([
            ("/r", vec![(".", true, 0), ("..", true, 0), ("a.txt", false, 3), ("sub", true, 0)]),
            ("/r/sub", vec![(".", true, 0), ("b.bin", false, 5), ("deeper", true, 0)]),
            ("/r/sub/deeper", vec![]),
        ]);
        let list = |dir: String| {
            let entries = tree.get(dir.as_str()).cloned();
            async move {
                let entries = entries.ok_or_else(|| AppError::Sftp(format!("read_dir {dir}: no such file")))?;
                Ok(entries.into_iter().map(|(n, d, s)| (n.to_string(), d, s)).collect())
            }
        };

        let plan = scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list).await.unwrap();
        assert_eq!(plan.dirs, [vec![PathBuf::from("/l")], vec![PathBuf::from("/l/sub")], vec![PathBuf::from("/l/sub/deeper")]]);
        assert_eq!(
            plan.files,
            [
                ("/r/a.txt".to_string(), PathBuf::from("/l/a.txt"), 3),
                ("/r/sub/b.bin".to_string(), PathBuf::from("/l/sub/b.bin"), 5),
            ]
        );
        assert_eq!(plan.total_bytes(), 8);

        let missing = scan_remote("/nope".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list).await;
        assert!(matches!(missing, Err(AppError::Sftp(msg)) if msg.contains("/nope")));
    }

    /// 目录项的名字是服务器给的：带 `/` 的（`../../.zshrc`、`/etc/x`）拼到本地路径上会写到目标目录外面，整次下载不做。
    #[tokio::test]
    async fn scan_remote_refuses_names_that_would_leave_the_local_directory() {
        for bad in ["../../.zshrc", "sub/../../x", "/Users/me/.ssh/authorized_keys", "a/b", "nul\0byte", ""] {
            for is_dir in [false, true] {
                let list = |dir: String| async move {
                    Ok(if dir == "/r" { vec![("ok.txt".to_string(), false, 1), (bad.to_string(), is_dir, 1)] } else { Vec::new() })
                };
                let result = scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list).await;
                assert!(matches!(result, Err(AppError::Sftp(_))), "{bad:?} 应该被拒绝");
            }
        }
        // 正常名字里的点、反斜杠、空格都是合法的文件名
        let list = |dir: String| async move {
            Ok(if dir == "/r" { vec![("..hidden".to_string(), false, 1), ("a\\b c".to_string(), false, 1), ("...".to_string(), true, 0)] } else { Vec::new() })
        };
        let plan = scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list).await.unwrap();
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.dirs[1], [PathBuf::from("/l/...")]);
    }

    /// 并发度探针：进入时计数、让出一轮、退出时减计数，记录峰值。
    #[derive(Default)]
    struct Concurrency {
        now: AtomicUsize,
        peak: AtomicUsize,
    }

    impl Concurrency {
        async fn hold(&self) {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            self.now.fetch_sub(1, Ordering::SeqCst);
        }
        fn peak(&self) -> usize {
            self.peak.load(Ordering::SeqCst)
        }
    }

    fn parent_of(path: &str) -> &str {
        &path[..path.rfind('/').unwrap()]
    }

    #[tokio::test]
    async fn scan_remote_lists_each_level_concurrently() {
        // /r 下 40 个子目录，每个子目录下 1 个文件和 1 个孙目录。
        let mut tree: HashMap<String, Vec<(String, bool, u64)>> = HashMap::new();
        tree.insert("/r".into(), (0..40).map(|i| (format!("d{i:02}"), true, 0)).collect());
        for i in 0..40 {
            tree.insert(format!("/r/d{i:02}"), vec![(format!("f{i}"), false, i), ("g".into(), true, 0)]);
            tree.insert(format!("/r/d{i:02}/g"), vec![]);
        }
        let probe = Concurrency::default();
        let listed = Mutex::new(Vec::<String>::new());
        let (tree, probe_ref, listed_ref) = (&tree, &probe, &listed);
        let plan = scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, |dir: String| async move {
            // 列子目录时父目录一定已经列完（子目录名就是从父目录的列表里来的）。
            if dir != "/r" {
                assert!(listed_ref.lock().unwrap().iter().any(|d| d == parent_of(&dir)), "{dir} listed before its parent");
            }
            probe_ref.hold().await;
            listed_ref.lock().unwrap().push(dir.clone());
            Ok(tree[&dir].clone())
        }).await.unwrap();

        // 每次列目录至少 opendir / readdir / close 三个 RTT：同层必须并发，但不超过上限。
        assert!(probe.peak() > 1, "directories were listed serially");
        assert!(probe.peak() <= DIR_OP_CONCURRENCY, "peak {} > {DIR_OP_CONCURRENCY}", probe.peak());
        // 结果与逐个 BFS 的顺序一致：按层分组，层内保持列表顺序。
        let level = |f: &dyn Fn(usize) -> String| (0..40).map(|i| PathBuf::from(f(i))).collect::<Vec<_>>();
        assert_eq!(plan.dirs, [
            vec![PathBuf::from("/l")],
            level(&|i| format!("/l/d{i:02}")),
            level(&|i| format!("/l/d{i:02}/g")),
        ]);
        let files: Vec<(String, u64)> = plan.files.iter().map(|(r, _, s)| (r.clone(), *s)).collect();
        assert_eq!(files, (0..40).map(|i| (format!("/r/d{i:02}/f{i}"), i)).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn create_dir_levels_runs_each_level_concurrently_after_its_parents() {
        let levels: Vec<Vec<String>> = vec![
            vec!["/r".into()],
            (0..40).map(|i| format!("/r/d{i}")).collect(),
            (0..40).map(|i| format!("/r/d{i}/sub")).collect(),
        ];
        let probe = Concurrency::default();
        let created = Mutex::new(Vec::<String>::new());
        let (probe_ref, created_ref) = (&probe, &created);
        create_dir_levels(&levels, |dir: &String| async move {
            if dir != "/r" {
                assert!(created_ref.lock().unwrap().iter().any(|d| d == parent_of(dir)), "{dir} created before its parent");
            }
            probe_ref.hold().await;
            created_ref.lock().unwrap().push(dir.clone());
            Ok(())
        }).await.unwrap();
        assert_eq!(created.lock().unwrap().len(), 81);
        // 每个 MKDIR 一个 RTT：同层必须并发。
        assert!(probe.peak() > 1, "directories were created serially");
        assert!(probe.peak() <= DIR_OP_CONCURRENCY);
    }

    #[tokio::test]
    async fn create_dir_levels_stops_at_first_failing_level() {
        let levels: Vec<Vec<String>> = vec![vec!["/r".into()], vec!["/r/a".into(), "/r/denied".into()], vec!["/r/a/sub".into()]];
        let tried = Mutex::new(Vec::<String>::new());
        let tried_ref = &tried;
        let result = create_dir_levels(&levels, |dir: &String| async move {
            tried_ref.lock().unwrap().push(dir.clone());
            if dir.ends_with("denied") { Err(AppError::Sftp("mkdir: Permission denied".into())) } else { Ok(()) }
        }).await;
        assert!(result.unwrap_err().to_string().contains("Permission denied"));
        assert!(!tried.lock().unwrap().iter().any(|d| d == "/r/a/sub"), "失败后不应再建下一层");
    }

    /// 跑一批 (编号, 在途字节) 的传输，返回 (同时在传的文件数峰值, 在途字节峰值, 开始顺序)。
    async fn run_budgeted(items: Vec<(usize, u64)>, fail_on: Option<usize>) -> (AppResult<()>, usize, u64, Vec<usize>) {
        let costs: HashMap<usize, u64> = items.iter().copied().collect();
        let probe = Concurrency::default();
        let (bytes_now, bytes_peak) = (AtomicU64::new(0), AtomicU64::new(0));
        let started = Mutex::new(Vec::new());
        let (costs, probe_ref, bytes_now_ref, bytes_peak_ref, started_ref) = (&costs, &probe, &bytes_now, &bytes_peak, &started);
        let result = transfer_with_budget(items, DIR_FILE_CONCURRENCY, UPLOAD_IN_FLIGHT_BYTES, |i: usize| async move {
            started_ref.lock().unwrap().push(i);
            let cost = costs[&i].min(UPLOAD_IN_FLIGHT_BYTES);
            let now = bytes_now_ref.fetch_add(cost, Ordering::SeqCst) + cost;
            bytes_peak_ref.fetch_max(now, Ordering::SeqCst);
            probe_ref.hold().await;
            bytes_now_ref.fetch_sub(cost, Ordering::SeqCst);
            if Some(i) == fail_on {
                return Err(AppError::Sftp(format!("file {i} failed")));
            }
            Ok(())
        }).await;
        let started = started.into_inner().unwrap();
        (result, probe.peak(), bytes_peak.into_inner(), started)
    }

    #[tokio::test]
    async fn budgeted_transfer_runs_many_tiny_files_at_once() {
        let (result, peak, _, started) = run_budgeted((0..60).map(|i| (i, 100)).collect(), None).await;
        result.unwrap();
        assert_eq!(started.len(), 60);
        // 小文件的耗时几乎全是 open / 读写 / close 的往返（约 3 RTT），并发数直接决定速度：
        // 50ms RTT 下 4 路只有 ~27 个文件 / 秒。
        assert_eq!(peak, DIR_FILE_CONCURRENCY);
        assert!(peak >= 16, "tiny files ran only {peak} at a time");
    }

    #[tokio::test]
    async fn budgeted_transfer_caps_bytes_in_flight() {
        let chunk = TRANSFER_CHUNK as u64;
        let (result, peak, bytes_peak, _) = run_budgeted((0..30).map(|i| (i, chunk)).collect(), None).await;
        result.unwrap();
        assert_eq!(peak as u64, UPLOAD_IN_FLIGHT_BYTES / chunk);
        assert!(bytes_peak <= UPLOAD_IN_FLIGHT_BYTES);

        // 超过预算的文件独占：不和别的文件同时传，也不会因为超预算卡死。
        let items = vec![(0, 10), (1, 10), (2, 3 * UPLOAD_IN_FLIGHT_BYTES), (3, 10), (4, UPLOAD_IN_FLIGHT_BYTES), (5, 10)];
        let (result, _, bytes_peak, started) = run_budgeted(items, None).await;
        result.unwrap();
        assert_eq!(bytes_peak, UPLOAD_IN_FLIGHT_BYTES);
        // 按原顺序放行，队首放不下就等。
        assert_eq!(started, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn in_flight_budget_fits_ssh_window_and_stall_detection() {
        // 在途再多也只是在通道窗口外排队：下载方向是我们给的连接窗口；上传方向是服务端给的
        // （OpenSSH session 通道 2MB），正好是 russh-sftp 8 路写 pipeline × 块
        const { assert!(DOWNLOAD_IN_FLIGHT_BYTES <= crate::ssh::CONNECTION_WINDOW as u64) };
        let write_pipeline = russh_sftp::client::Config::default().max_concurrent_writes as u64;
        assert_eq!(UPLOAD_IN_FLIGHT_BYTES, write_pipeline * TRANSFER_CHUNK as u64);
        const { assert!(UPLOAD_IN_FLIGHT_BYTES <= 2 * 1024 * 1024) };
        // 卡死判定只看通道多久没收到数据，与在途多少无关；上传时两个写确认之间隔一个块的发送时间，
        // 不慢于 ~5KB/s 的链路不能误判
        let slowest_ok = TRANSFER_CHUNK as u64 / SFTP_STALL.as_secs();
        assert!(slowest_ok <= 5 * 1024, "{slowest_ok}B/s");
        // russh-sftp 的单请求超时只兜底：排在满额在途数据后面的请求，要在比卡死判定能容忍的还慢的链路上才会撞上它
        let most = DOWNLOAD_IN_FLIGHT_BYTES.max(UPLOAD_IN_FLIGHT_BYTES);
        assert!(most / SFTP_REQUEST_TIMEOUT_SECS < slowest_ok, "{}B/s", most / SFTP_REQUEST_TIMEOUT_SECS);
    }

    #[tokio::test]
    async fn budgeted_transfer_propagates_errors() {
        let (result, _, _, _) = run_budgeted((0..20).map(|i| (i, 1)).collect(), Some(7)).await;
        assert!(matches!(result, Err(AppError::Sftp(msg)) if msg.contains("file 7")));
    }

    #[tokio::test]
    async fn budgeted_transfer_finishes_in_flight_transfers_before_returning_an_error() {
        // 在传的文件各开着一个远端句柄：出错时直接丢弃它们会漏关句柄（russh-sftp 的已开句柄计数不减）
        let (started, finished) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        let (started_ref, finished_ref) = (&started, &finished);
        let items = (0..3 * DIR_FILE_CONCURRENCY).map(|i| (i, 1)).collect();
        let result = transfer_with_budget(items, DIR_FILE_CONCURRENCY, UPLOAD_IN_FLIGHT_BYTES, |i: usize| async move {
            started_ref.lock().unwrap().push(i);
            tokio::task::yield_now().await;
            if i == 0 {
                return Err(AppError::Sftp("file 0 failed".into()));
            }
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            finished_ref.lock().unwrap().push(i);
            Ok(())
        }).await;
        assert!(matches!(result, Err(AppError::Sftp(msg)) if msg.contains("file 0")));
        let (started, finished) = (started.into_inner().unwrap(), finished.into_inner().unwrap());
        assert!(started.len() > 1);
        assert_eq!(finished.len(), started.len() - 1, "every started transfer must run to completion");
        assert!(started.len() <= DIR_FILE_CONCURRENCY, "no new transfers may start after the failure");
    }

    #[tokio::test]
    async fn scan_remote_finishes_in_flight_listings_before_returning_an_error() {
        // 在列的目录各开着一个远端目录句柄（opendir → readdir → close）：出错时直接丢弃会漏关
        let (started, finished) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        let (started_ref, finished_ref) = (&started, &finished);
        let list = |dir: String| async move {
            started_ref.lock().unwrap().push(dir.clone());
            if dir == "/r" {
                return Ok((0..2 * DIR_OP_CONCURRENCY).map(|i| (format!("d{i:02}"), true, 0)).collect());
            }
            tokio::task::yield_now().await;
            if dir == "/r/d00" {
                return Err(AppError::Sftp(format!("read_dir {dir}: Permission denied")));
            }
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            finished_ref.lock().unwrap().push(dir);
            Ok(Vec::new())
        };
        let result = scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list).await;
        assert!(matches!(result, Err(AppError::Sftp(msg)) if msg.contains("/r/d00")));
        let (started, finished) = (started.into_inner().unwrap(), finished.into_inner().unwrap());
        // 减去立即返回的 /r 和 /r/d00
        assert!(started.len() > 2);
        assert_eq!(finished.len(), started.len() - 2, "every started listing must run to completion");
        assert!(started.len() - 1 <= DIR_OP_CONCURRENCY, "no new listings may start after the failure");
    }

    /// 文件夹下载还在遍历目录时点了停止：从下一个目录起不再列，以「已停止」结束，不等整棵树列完。
    #[tokio::test]
    async fn scan_remote_stops_listing_when_the_transfer_is_stopped() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let listed = AtomicUsize::new(0);
        let (stop_ref, listed_ref) = (&stop, &listed);
        // 一层一个目录、一千层深的树；列到第十个目录时点了停止
        let list = |_: String| async move {
            let nth = listed_ref.fetch_add(1, Ordering::SeqCst) + 1;
            if nth == 10 {
                stop_ref.store(true, Ordering::Relaxed);
            }
            Ok(if nth < 1000 { vec![("deeper".to_string(), true, 0)] } else { Vec::new() })
        };
        let result = super::cancellable(stop.clone(), scan_remote("/r".to_string(), PathBuf::from("/l"), DIR_OP_CONCURRENCY, list)).await;
        assert!(matches!(result, Err(AppError::Cancelled)), "{:?}", result.map(|plan| plan.files.len()));
        assert_eq!(listed.load(Ordering::SeqCst), 10, "停止以后一个目录都没再列");
    }

    /// 目录里的全部条目名（含隐藏的临时文件），排好序。
    fn dir_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// 下载中途失败 / 被取消时不留残片：用进程内的 SFTP 服务端跑真实的下载函数（download_small / download_large / download_tree）。
    /// 往磁盘上写几百个文件的测试拿着卷锁跑（`disk_scan::volume_lock`）：同时在跑的、看系统改动记录的那几个测试
    /// 在卷上有大批改动时会丢记录（实测：不拿锁时全量测试六遍里失败两遍）。锁在异步块外面拿，不跨 await。
    fn writing_many_files<T>(test: impl std::future::Future<Output = T>) -> T {
        let _volume = crate::disk_scan::volume_lock::writing();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(test)
    }

    mod atomic_download {
        use super::super::{
            cancellable, download_dir_files, download_files, download_large, download_small, download_tree, list_remote_dir, AppError, DirCounts, FailedDownload,
            PartFile, DOWNLOAD_SEGMENTS, SEGMENTED_DOWNLOAD_MIN, TRANSFER_CHUNK, UNADVERTISED_READ_LEN,
        };
        use super::{dir_names, pattern};
        use russh_sftp::client::SftpSession;
        use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode};
        use std::collections::{HashMap, HashSet};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use tokio::sync::Notify;

        #[derive(Clone, Copy)]
        enum ReadFault {
            /// 从这个偏移起的 READ 回 FAILURE（读出错；通道卡死后 sftp_stall 替在等的请求合成的也是错误回复）。
            Fail(u64),
            /// 从这个偏移起的 READ 永远不回（卡住）。服务端逐个处理请求，之后整个会话都不再回复。
            Hang(u64),
        }

        /// 进程内的 SFTP 服务端（russh-sftp 的 server 端，经内存管道接到客户端）。文件放在内存里，只有一层目录。
        /// 不通告上限（limits 扩展），同 OpenSSH 8.5 以前的服务器。
        struct MemSftp {
            files: HashMap<String, (Vec<u8>, Option<ReadFault>)>,
            listed: HashSet<String>,
            /// 一次 READ 最多给这么多字节，要得再多也一样。
            read_cap: usize,
            open: Arc<OpenFiles>,
        }

        /// 服务器上此刻开着几个文件，最多的时候几个；目录句柄另数。
        #[derive(Default)]
        struct OpenFiles {
            now: AtomicUsize,
            peak: AtomicUsize,
            dirs_now: AtomicUsize,
            dirs_peak: AtomicUsize,
        }

        impl russh_sftp::server::Handler for MemSftp {
            type Error = StatusCode;

            fn unimplemented(&self) -> StatusCode {
                StatusCode::OpUnsupported
            }

            async fn open(&mut self, id: u32, filename: String, _: OpenFlags, _: FileAttributes) -> Result<Handle, StatusCode> {
                if !self.files.contains_key(&filename) {
                    return Err(StatusCode::NoSuchFile);
                }
                let now = self.open.now.fetch_add(1, Ordering::SeqCst) + 1;
                self.open.peak.fetch_max(now, Ordering::SeqCst);
                Ok(Handle { id, handle: filename })
            }

            async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
                if self.files.contains_key(&handle) {
                    self.open.now.fetch_sub(1, Ordering::SeqCst);
                } else {
                    self.open.dirs_now.fetch_sub(1, Ordering::SeqCst);
                }
                self.listed.remove(&handle);
                Ok(Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() })
            }

            async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, StatusCode> {
                let (data, fault) = &self.files[&handle];
                match *fault {
                    Some(ReadFault::Fail(at)) if offset >= at => return Err(StatusCode::Failure),
                    Some(ReadFault::Hang(at)) if offset >= at => std::future::pending::<()>().await,
                    _ => {}
                }
                let start = (offset as usize).min(data.len());
                if start == data.len() {
                    return Err(StatusCode::Eof);
                }
                let end = (start + (len as usize).min(self.read_cap)).min(data.len());
                Ok(Data { id, data: data[start..end].to_vec() })
            }

            async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
                let (data, _) = self.files.get(&path).ok_or(StatusCode::NoSuchFile)?;
                let mut attrs = FileAttributes::empty();
                attrs.size = Some(data.len() as u64);
                attrs.permissions = Some(0o100644);
                Ok(Attrs { id, attrs })
            }

            async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
                let now = self.open.dirs_now.fetch_add(1, Ordering::SeqCst) + 1;
                self.open.dirs_peak.fetch_max(now, Ordering::SeqCst);
                Ok(Handle { id, handle: path })
            }

            async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, StatusCode> {
                if !self.listed.insert(handle.clone()) {
                    return Err(StatusCode::Eof);
                }
                let prefix = format!("{handle}/");
                let files = self.files.iter().filter_map(|(path, (data, _))| {
                    let name = path.strip_prefix(&prefix)?;
                    let mut attrs = FileAttributes::empty();
                    attrs.size = Some(data.len() as u64);
                    attrs.permissions = Some(0o100644);
                    Some(File::new(name, attrs))
                }).collect();
                Ok(Name { id, files })
            }
        }

        async fn serve(files: Vec<(&str, Vec<u8>, Option<ReadFault>)>) -> SftpSession {
            serve_with(files, usize::MAX).await.0
        }

        async fn serve_with(files: Vec<(&str, Vec<u8>, Option<ReadFault>)>, read_cap: usize) -> (SftpSession, Arc<OpenFiles>) {
            let (client, server) = tokio::io::duplex(1 << 20);
            let files = files.into_iter().map(|(path, data, fault)| (path.to_string(), (data, fault))).collect();
            let open = Arc::new(OpenFiles::default());
            russh_sftp::server::run(server, MemSftp { files, listed: HashSet::new(), read_cap, open: open.clone() }).await;
            (SftpSession::new(client).await.unwrap(), open)
        }

        fn local_dir() -> PathBuf {
            let dir = std::env::temp_dir().join(format!("sshl-atomic-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// 临时文件是目标同目录下的隐藏文件，每次名字都不同；没 commit 就丢弃会删掉，commit 换成最终名。
        #[tokio::test]
        async fn part_file_is_a_unique_hidden_sibling_removed_unless_committed() {
            let dir = local_dir();
            let target = dir.join("big300.bin");
            let (a, _) = PartFile::create(&target, None).await.unwrap();
            let (b, _) = PartFile::create(&target, None).await.unwrap();
            assert_ne!(a.path, b.path);
            for part in [&a.path, &b.path] {
                assert_eq!(part.parent(), Some(dir.as_path()));
                let name = part.file_name().unwrap().to_string_lossy();
                assert!(name.starts_with(".big300.bin.") && name.ends_with(".sshl-part"), "{name}");
            }
            assert_eq!(dir_names(&dir).len(), 2);
            drop(b);
            assert_eq!(dir_names(&dir), [a.path.file_name().unwrap().to_string_lossy()]);
            a.commit(&target).await.unwrap();
            assert_eq!(dir_names(&dir), ["big300.bin"]);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 名字很长（240 字节，上限是 255）：临时文件名里原名那段截短，照样建得出来，下完换成完整的原名。
        #[tokio::test]
        async fn part_file_for_a_long_name_fits_the_name_limit() {
            let dir = local_dir();
            for name in ["a".repeat(240), "文".repeat(80), format!("{}.tar.gz", "长".repeat(78))] {
                let target = dir.join(&name);
                let (part, _) = PartFile::create(&target, None).await.unwrap();
                let part_name = part.path.file_name().unwrap().to_string_lossy().into_owned();
                assert!(part_name.len() <= 255 && part_name.ends_with(".sshl-part"), "{} 字节", part_name.len());
                part.commit(&target).await.unwrap();
                assert_eq!(dir_names(&dir), std::slice::from_ref(&name));
                std::fs::remove_file(&target).unwrap();
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 恶意服务器在目录列表里给出 `../escaped.txt`、绝对路径这样的名字：下载报错，目标目录外面一个文件都不写。
        #[tokio::test]
        async fn directory_download_never_writes_outside_the_destination() {
            let base = local_dir();
            let outside = base.join("absolute.txt");
            let sftp = serve(vec![
                ("/r/ok.txt", b"fine".to_vec(), None),
                ("/r/../escaped.txt", b"evil".to_vec(), None),
            ]).await;
            let err = download_tree(&sftp, "/r", &base.join("dest").to_string_lossy(), |_| {}).await.unwrap_err();
            assert!(err.to_string().contains("../escaped.txt"), "{err}");
            let absolute = format!("/r/{}", outside.to_string_lossy());
            let sftp = serve(vec![(absolute.as_str(), b"evil".to_vec(), None)]).await;
            download_tree(&sftp, "/r", &base.join("dest").to_string_lossy(), |_| {}).await.unwrap_err();
            assert!(dir_names(&base).iter().all(|name| name == "dest"), "{:?}", dir_names(&base));
            std::fs::remove_dir_all(&base).unwrap();
        }

        /// 读到一半出错：最终路径上不出现残缺的同名文件（真机上卡死报错后留下了 282MB 的 big300.bin），
        /// 原有的同名文件原样保留，同目录下也不留临时文件。
        #[tokio::test]
        async fn failed_download_leaves_no_partial_file_and_keeps_the_existing_one() {
            let chunk = TRANSFER_CHUNK as u64;
            let large_len = 2 * DOWNLOAD_SEGMENTS as u64 * chunk;
            let sftp = serve(vec![
                ("/small", pattern(3 * TRANSFER_CHUNK), Some(ReadFault::Fail(2 * chunk))),
                // 最后一段读完第一块后出错：出错前一定已经写了数据
                ("/large", pattern(large_len as usize), Some(ReadFault::Fail(large_len - chunk))),
            ]).await;
            let dir = local_dir();
            std::fs::write(dir.join("existing"), b"keep me").unwrap();
            for target in ["fresh", "existing"] {
                // 第一轮读里就出错：本地什么都还没建
                let err = download_small(&sftp, "/small", &dir.join(target), None, 3 * chunk, |_| {}).await.unwrap_err();
                assert!(err.to_string().contains("read /small"), "{err}");
                assert_eq!(dir_names(&dir), ["existing"], "小文件第一轮读失败后：{target}");
                // 列目录时还只有 100 字节的文件：第一轮没读到头，接着一块块读、边读边写，读到后面出错
                let written = AtomicU64::new(0);
                let err = download_small(&sftp, "/small", &dir.join(target), None, 100, |t| written.store(t, Ordering::SeqCst)).await.unwrap_err();
                assert!(err.to_string().contains("read /small"), "{err}");
                assert!(written.into_inner() >= chunk, "前提：出错前已经写了一部分");
                assert_eq!(dir_names(&dir), ["existing"], "小文件下载失败后：{target}");
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me", "原有的同名文件被改了");

                let written = AtomicU64::new(0);
                let err = download_large(&sftp, "/large", &dir.join(target), None, large_len, |t| { written.store(t, Ordering::SeqCst); }).await.unwrap_err();
                assert!(err.to_string().contains("read /large"), "{err}");
                assert!(written.into_inner() >= chunk, "前提：出错前已经写了一部分");
                assert_eq!(dir_names(&dir), ["existing"], "分段下载失败后：{target}");
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me", "原有的同名文件被改了");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 下载卡住时 future 被丢弃（取消）：临时文件随之删掉，原有的同名文件不变。
        #[tokio::test]
        async fn dropped_download_leaves_no_partial_file_and_keeps_the_existing_one() {
            let chunk = TRANSFER_CHUNK as u64;
            let large_len = 2 * DOWNLOAD_SEGMENTS as u64 * chunk;
            let dir = local_dir();
            std::fs::write(dir.join("existing"), b"keep me").unwrap();
            for target in ["fresh", "existing"] {
                let target_path = dir.join(target);
                // 卡住后整个会话不再回复，每次都要新的服务端。列目录时还只有 100 字节：第一轮没读到头，接着一块块读、边读边写，卡在后面
                let sftp = serve(vec![("/small", pattern(3 * TRANSFER_CHUNK), Some(ReadFault::Hang(chunk)))]).await;
                let reached = Notify::new();
                tokio::select! {
                    r = download_small(&sftp, "/small", &target_path, None, 100, |t| if t >= chunk { reached.notify_one() }) => panic!("应当卡住：{r:?}"),
                    () = reached.notified() => {}
                }
                assert_eq!(dir_names(&dir), ["existing"], "小文件下载取消后：{target}");
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me", "原有的同名文件被改了");

                // 卡在第一轮读里
                let sftp = serve(vec![("/small", pattern(3 * TRANSFER_CHUNK), Some(ReadFault::Hang(chunk)))]).await;
                let stuck = tokio::time::timeout(std::time::Duration::from_millis(200), download_small(&sftp, "/small", &target_path, None, 3 * chunk, |_| {})).await;
                assert!(stuck.is_err(), "应当卡住：{stuck:?}");
                assert_eq!(dir_names(&dir), ["existing"], "小文件第一轮读取消后：{target}");
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me", "原有的同名文件被改了");

                // 最后一段读完第一块后卡住：卡住前一定已经写了数据
                let sftp = serve(vec![("/large", pattern(large_len as usize), Some(ReadFault::Hang(large_len - chunk)))]).await;
                let reached = Notify::new();
                tokio::select! {
                    r = download_large(&sftp, "/large", &target_path, None, large_len, |t| if t >= chunk { reached.notify_one() }) => panic!("应当卡住：{r:?}"),
                    () = reached.notified() => {}
                }
                assert_eq!(dir_names(&dir), ["existing"], "分段下载取消后：{target}");
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me", "原有的同名文件被改了");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 下载成功：覆盖原有的同名文件（原文件更长也不留尾巴），不留临时文件。
        #[tokio::test]
        async fn successful_download_replaces_the_existing_file() {
            let small = pattern(3 * TRANSFER_CHUNK + 5);
            let large = pattern(3 * SEGMENTED_DOWNLOAD_MIN as usize + 7);
            let sftp = serve(vec![("/small", small.clone(), None), ("/large", large.clone(), None)]).await;
            let dir = local_dir();
            let longer = vec![b'x'; large.len() + 1000];
            std::fs::write(dir.join("small"), &longer).unwrap();
            std::fs::write(dir.join("large"), &longer).unwrap();
            // 两条路：一轮读完的（大小和列目录时一样），和没读到头接着一块块读的（大小不知道）
            for expected in [small.len() as u64, 0] {
                std::fs::write(dir.join("small"), &longer).unwrap();
                assert_eq!(download_small(&sftp, "/small", &dir.join("small"), None, expected, |_| {}).await.unwrap(), small.len() as u64);
                assert!(std::fs::read(dir.join("small")).unwrap() == small, "照 {expected} 字节读的");
            }
            assert_eq!(download_large(&sftp, "/large", &dir.join("large"), None, large.len() as u64, |_| {}).await.unwrap(), large.len() as u64);
            assert_eq!(dir_names(&dir), ["large", "small"]);
            assert!(std::fs::read(dir.join("large")).unwrap() == large);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 小文件照列目录时的大小一轮读回来；列目录之后它变了（变长、变短、清空）、大小不知道、服务器一次给不满（老 OpenSSH 最多 64KB，
        /// 有的只给 32KB 甚至更少）时，下下来的还是此刻完整的文件：不照旧大小截断，原来更长的本地文件也不留尾巴。
        #[tokio::test]
        async fn a_small_file_downloads_whole_whatever_size_it_was_listed_with() {
            let block = UNADVERTISED_READ_LEN as usize;
            for read_cap in [usize::MAX, 2 * block, block, 1000] {
                for len in [0, 1, 100, block - 1, block, block + 1, 3 * block + 5, TRANSFER_CHUNK + 7] {
                    let data = pattern(len);
                    let (sftp, _) = serve_with(vec![("/f", data.clone(), None)], read_cap).await;
                    let dir = local_dir();
                    let (len, block) = (len as u64, block as u64);
                    for expected in [len, 0, 1, 99, len + 1, len / 2, len.saturating_sub(1), 2 * len + block, 10 * block] {
                        std::fs::write(dir.join("f"), vec![b'x'; data.len() + 1000]).unwrap();
                        let progress = AtomicU64::new(0);
                        let got = download_small(&sftp, "/f", &dir.join("f"), None, expected, |t| progress.store(t, Ordering::SeqCst)).await.unwrap();
                        let case = format!("此刻 {len} 字节、列目录时 {expected} 字节、一次最多给 {read_cap} 字节");
                        assert_eq!(got, len, "{case}");
                        assert_eq!(progress.into_inner(), len, "进度没走到头：{case}");
                        assert!(std::fs::read(dir.join("f")).unwrap() == data, "{case}");
                    }
                    assert_eq!(dir_names(&dir), ["f"], "不留临时文件");
                    std::fs::remove_dir_all(&dir).unwrap();
                }
            }
        }

        /// 第一轮读回来时已经点了停止：不落盘，原有的同名文件不动。
        #[tokio::test]
        async fn a_small_download_stopped_during_its_first_flight_writes_nothing() {
            let sftp = serve(vec![("/f", pattern(1000), None)]).await;
            let dir = local_dir();
            std::fs::write(dir.join("existing"), b"keep me").unwrap();
            for target in ["fresh", "existing"] {
                let stopped = Arc::new(AtomicBool::new(true));
                let result = cancellable(stopped, download_small(&sftp, "/f", &dir.join(target), None, 1000, |_| {})).await;
                assert!(matches!(result, Err(AppError::Cancelled)), "{result:?}");
                assert_eq!(dir_names(&dir), ["existing"]);
                assert!(std::fs::read(dir.join("existing")).unwrap() == b"keep me");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 一批小文件并着下：关文件的请求排在下一个文件的打开请求前面，服务器上同时开着的文件不超过同时在传的个数。
        /// 关文件整个交给后台任务的话下一个文件先打开，服务器上同时开着的多出来（最多两倍）：OpenSSH 同时开到第 129 个、
        /// 别家开到它自己的上限时就出错。
        #[test]
        fn the_server_never_has_more_files_open_than_are_being_downloaded() {
            super::writing_many_files(async {
                const AT_ONCE: usize = 4;
                let files: Vec<(String, Vec<u8>)> = (0..60).map(|i| (format!("/r/f{i:02}"), pattern(100 + i))).collect();
                let (sftp, open) = serve_with(files.iter().map(|(path, data)| (path.as_str(), data.clone(), None)).collect(), usize::MAX).await;
                let dir = local_dir();
                let (sftp_ref, dir_ref) = (&sftp, &dir);
                let items = files.iter().map(|(path, data)| ((path.clone(), data.len() as u64), data.len() as u64)).collect();
                download_dir_files(
                    items,
                    AT_ONCE,
                    |(path, size): (String, u64)| async move {
                        download_small(sftp_ref, &path, &dir_ref.join(&path["/r/".len()..]), None, size, |_| {}).await.map(|_| ())
                    },
                    |_, _| async { Ok(()) },
                ).await.unwrap();
                for (path, data) in &files {
                    assert!(std::fs::read(dir.join(&path["/r/".len()..])).unwrap() == *data, "{path}");
                }
                let peak = open.peak.load(Ordering::SeqCst);
                assert_eq!(peak, AT_ONCE, "服务器上同时开着的文件");
                std::fs::remove_dir_all(&dir).unwrap();
            })
        }

        /// 多选的一批文件（小的、几块的、要分段下的）并着下，各落在各自的地方（目录没有就建）；进度走到头。
        /// 读出错的那个记下来、不留残片，别的照下完——不像文件夹下载那样一个出错就整个停。
        #[test]
        fn a_batch_of_files_downloads_the_rest_when_one_fails() {
            super::writing_many_files(async {
                let chunk = TRANSFER_CHUNK as u64;
                let large = pattern(SEGMENTED_DOWNLOAD_MIN as usize + 7);
                let mut remote: Vec<(String, Vec<u8>, Option<ReadFault>)> = (0..40).map(|i| (format!("/r/f{i:02}"), pattern(i * 3000), None)).collect();
                remote.push(("/r/large".into(), large.clone(), None));
                remote.push(("/elsewhere/other".into(), pattern(10), None));
                remote.push(("/r/bad".into(), pattern(3 * TRANSFER_CHUNK), Some(ReadFault::Fail(chunk))));
                remote.push(("/r/bad-large".into(), large.clone(), Some(ReadFault::Fail(SEGMENTED_DOWNLOAD_MIN - chunk))));
                let sftp = serve(remote.iter().map(|(path, data, fault)| (path.as_str(), data.clone(), *fault)).collect()).await;
                let dir = local_dir();
                let local = |path: &str| match path.strip_prefix("/r/") {
                    Some(name) => dir.join("here").join(name),
                    None => dir.join("there/deeper/other"),
                };
                let mut files: Vec<(String, PathBuf)> = remote.iter().map(|(path, ..)| (path.clone(), local(path))).collect();
                files.insert(5, ("/r/gone".into(), dir.join("here/gone")));
                // 本地那头写不进去的一个：目标是个装着东西的文件夹
                let taken = local("/r/f07");
                std::fs::create_dir_all(taken.join("kept")).unwrap();
                let last = Mutex::new(None);
                let failed = download_files(&sftp, || false, files, |counts: DirCounts| *last.lock().unwrap() = Some(counts)).await.unwrap();

                let mut names: Vec<&str> = failed.iter().map(|file| file.remote_path.as_str()).collect();
                names.sort();
                assert_eq!(names, ["/r/bad", "/r/bad-large", "/r/f07", "/r/gone"]);
                for FailedDownload { remote_path, reason } in &failed {
                    // 原因里说得出是哪个文件：服务器那头的带远程路径，本地写不进去的带本地路径
                    let named = match remote_path.as_str() {
                        "/r/gone" => "stat /r/gone".to_string(),
                        "/r/f07" => taken.display().to_string(),
                        other => format!("read {other}"),
                    };
                    assert!(reason.contains(&named), "{remote_path}: {reason}");
                }
                for (path, data, fault) in &remote {
                    if fault.is_none() && path != "/r/f07" {
                        assert!(std::fs::read(local(path)).unwrap() == *data, "{path}");
                    }
                }
                assert_eq!(dir_names(&taken), ["kept"], "原来的文件夹没动");
                assert_eq!(dir_names(&dir.join("here")).len(), 41, "下不了的不留残片、不留临时文件：{:?}", dir_names(&dir.join("here")));
                let counts = last.into_inner().unwrap().expect("没报进度");
                assert_eq!((counts.files_done, counts.files_total), (44, 44), "没了的那个不算在内");
                assert_eq!(counts.total, remote.iter().map(|(_, data, _)| data.len() as u64).sum::<u64>());
                std::fs::remove_dir_all(&dir).unwrap();
            })
        }

        /// 一批文件下到一半连接没了（之后每个请求都立刻报错）或者点了停止：整批结束，不把剩下的几百个一个个记成「下不了」。
        #[tokio::test]
        async fn a_batch_of_files_ends_when_the_session_is_gone_or_it_is_stopped() {
            let remote: Vec<(String, Vec<u8>, Option<ReadFault>)> =
                (0..20).map(|i| (format!("/r/f{i:02}"), pattern(1000), (i == 3).then_some(ReadFault::Fail(0)))).collect();
            let files = |dir: &std::path::Path| remote.iter().map(|(path, ..)| (path.clone(), dir.join(&path[3..]))).collect::<Vec<_>>();
            let serve_all = || serve(remote.iter().map(|(path, data, fault)| (path.as_str(), data.clone(), *fault)).collect());

            let dir = local_dir();
            let gone = download_files(&serve_all().await, || true, files(&dir), |_| {}).await;
            assert!(matches!(&gone, Err(AppError::Sftp(reason)) if reason.contains("read /r/f03")), "{gone:?}");
            std::fs::remove_dir_all(&dir).unwrap();

            let dir = local_dir();
            let stopped = cancellable(Arc::new(AtomicBool::new(true)), download_files(&serve_all().await, || false, files(&dir), |_| {})).await;
            assert!(matches!(stopped, Err(AppError::Cancelled)), "{stopped:?}");
            assert!(dir_names(&dir).is_empty(), "停止以后什么都没写：{:?}", dir_names(&dir));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 一批目录并着列：关目录的请求也排在下一个目录的打开请求前面，服务器上同时开着的目录句柄不超过同时在列的个数。
        #[tokio::test]
        async fn the_server_never_has_more_directories_open_than_are_being_listed() {
            use futures::StreamExt;
            const AT_ONCE: usize = 4;
            let files: Vec<String> = (0..40).map(|i| format!("/r/d{i:02}/f")).collect();
            let (sftp, open) = serve_with(files.iter().map(|path| (path.as_str(), pattern(10), None)).collect(), usize::MAX).await;
            let sftp_ref = &sftp;
            let listings: Vec<_> = futures::stream::iter(0..40)
                .map(|i| async move { list_remote_dir(sftp_ref, format!("/r/d{i:02}")).await.unwrap() })
                .buffered(AT_ONCE)
                .collect()
                .await;
            assert!(listings.iter().all(|entries| entries.len() == 1 && entries[0].0 == "f"), "{listings:?}");
            assert_eq!(open.dirs_peak.load(Ordering::SeqCst), AT_ONCE, "服务器上同时开着的目录句柄");
        }

        /// 覆盖已有文件时沿用它的权限位（如可执行脚本的 +x）；目标是符号链接时写进链接指向的文件，链接本身保持不变。
        #[tokio::test]
        async fn overwrite_keeps_permissions_and_writes_through_symlinks() {
            use std::os::unix::fs::PermissionsExt;
            let small = pattern(3 * TRANSFER_CHUNK + 5);
            let large = pattern(3 * SEGMENTED_DOWNLOAD_MIN as usize + 7);
            let sftp = serve(vec![("/small", small.clone(), None), ("/large", large.clone(), None)]).await;
            let dir = local_dir();
            // small：一轮读完、读进内存再落盘的；streamed：没读到头、边读边写的（大小不知道）
            let small_ways = [("small", small.len() as u64), ("streamed", 0)];
            for name in ["small", "streamed", "large"] {
                std::fs::write(dir.join(name), b"old").unwrap();
                std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o751)).unwrap();
            }
            for (name, expected) in small_ways {
                download_small(&sftp, "/small", &dir.join(name), None, expected, |_| {}).await.unwrap();
            }
            download_large(&sftp, "/large", &dir.join("large"), None, large.len() as u64, |_| {}).await.unwrap();
            for name in ["small", "streamed", "large"] {
                assert_eq!(std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777, 0o751, "{name} 的权限被换掉了");
            }

            let real = dir.join("real");
            std::fs::create_dir(&real).unwrap();
            for name in ["small", "streamed", "large"] {
                std::fs::write(real.join(name), b"old").unwrap();
                std::fs::remove_file(dir.join(name)).unwrap();
                std::os::unix::fs::symlink(real.join(name), dir.join(name)).unwrap();
            }
            for (name, expected) in small_ways {
                download_small(&sftp, "/small", &dir.join(name), None, expected, |_| {}).await.unwrap();
            }
            download_large(&sftp, "/large", &dir.join("large"), None, large.len() as u64, |_| {}).await.unwrap();
            for (name, want) in [("small", &small), ("streamed", &small), ("large", &large)] {
                assert!(std::fs::symlink_metadata(dir.join(name)).unwrap().file_type().is_symlink(), "{name} 的链接被换成了普通文件");
                assert!(std::fs::read(real.join(name)).unwrap() == *want, "{name} 没写进链接指向的文件");
            }
            assert_eq!(dir_names(&dir), ["large", "real", "small", "streamed"], "不留临时文件");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 新文件按服务器上的权限建（同 OpenSSH 的 sftp get）：0600 的私钥、.env 下下来也只有自己能读，可执行的还能执行，
        /// 只读的自己也能写；不知道权限时照默认。
        #[tokio::test]
        async fn new_files_get_the_remote_permissions() {
            use std::os::unix::fs::PermissionsExt;
            let large = pattern(3 * SEGMENTED_DOWNLOAD_MIN as usize + 7);
            let sftp = serve(vec![("/small", pattern(100), None), ("/large", large.clone(), None)]).await;
            let dir = local_dir();
            let mode = |name: &str| std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
            for (remote, name) in [(Some(0o100600), "600"), (Some(0o100400), "400"), (Some(0o100755), "755"), (None, "unknown")] {
                download_small(&sftp, "/small", &dir.join(format!("small-{name}")), remote, 100, |_| {}).await.unwrap();
                download_small(&sftp, "/small", &dir.join(format!("streamed-{name}")), remote, 0, |_| {}).await.unwrap();
                download_large(&sftp, "/large", &dir.join(format!("large-{name}")), remote, large.len() as u64, |_| {}).await.unwrap();
            }
            for kind in ["small", "streamed", "large"] {
                assert_eq!(mode(&format!("{kind}-600")), 0o600, "{kind}");
                assert_eq!(mode(&format!("{kind}-400")), 0o600, "{kind}：自己要能写");
                // 受 umask 管，但不会比服务器上的宽，也还能执行
                let script = mode(&format!("{kind}-755"));
                assert!(script & !0o755 == 0 && script & 0o100 != 0, "{kind}: {script:o}");
                assert_eq!(mode(&format!("{kind}-unknown")) & !0o666, 0, "{kind}");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 目录下载中途有一个文件（小文件 / 分段下载的大文件）读出错：已下完的保留且完整，失败的那个不留残片、不留临时文件。
        #[tokio::test]
        async fn failed_directory_download_keeps_finished_files_only() {
            let chunk = TRANSFER_CHUNK as u64;
            let large_len = 2 * DOWNLOAD_SEGMENTS as u64 * chunk;
            for (bad, fault) in [
                (pattern(3 * TRANSFER_CHUNK), ReadFault::Fail(chunk)),
                (pattern(large_len as usize), ReadFault::Fail(large_len - chunk)),
            ] {
                let good: Vec<(String, Vec<u8>)> = (0..20).map(|i| (format!("f{i:02}"), pattern(1000 + i * 7000))).collect();
                let mut files: Vec<(String, Vec<u8>, Option<ReadFault>)> =
                    good.iter().map(|(name, data)| (format!("/d/{name}"), data.clone(), None)).collect();
                files.push(("/d/zz-bad".into(), bad, Some(fault)));
                let sftp = serve(files.iter().map(|(p, d, f)| (p.as_str(), d.clone(), *f)).collect()).await;
                let root = local_dir();
                let dst = root.join("d");
                let err = download_tree(&sftp, "/d", &dst.to_string_lossy(), |_| {}).await.unwrap_err();
                assert!(err.to_string().contains("/d/zz-bad"), "{err}");
                assert_eq!(dir_names(&root), ["d"]);
                // 这几个小文件都和失败的那个同批开始（或在它之前下完），都应下完
                let names = dir_names(&dst);
                assert_eq!(names, good.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>(), "失败的那个不留残片、不留临时文件");
                for (name, data) in &good {
                    assert!(std::fs::read(dst.join(name)).unwrap() == *data, "{name} 不完整");
                }
                std::fs::remove_dir_all(&root).unwrap();
            }
        }
    }

    /// 真实 sshd 上的目录 / 大文件传输。容器同 sudo_upload_against_real_linux（以 alice 登录）：
    /// `SSHL_SFTP_IT=127.0.0.1:2231 cargo test --lib real_sftp -- --ignored --nocapture`
    mod real_sftp {
        use super::super::{
            download_concurrency, download_files, download_large, download_small, download_tree, exec_capture, list_remote_dir, load_id_map, new_sftp, remote_exists,
            remote_stamp,
            rename_remote, scan_remote, stream_to_remote, upload_file, upload_tree, DirCounts, DIR_FILE_CONCURRENCY, DIR_OP_CONCURRENCY,
            DOWNLOAD_SEGMENTS, SEGMENTED_DOWNLOAD_MIN, TRANSFER_CHUNK,
        };
        use super::dir_names;
        use crate::sftp_stall::Sftp;
        use russh_sftp::client::SftpSession;
        use std::collections::BTreeMap;
        use std::path::{Path, PathBuf};
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        use tokio::io::AsyncWriteExt;

        type H = std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>>;

        async fn channel(h: &H) -> russh::Channel<russh::client::Msg> {
            h.channel_open_session().await.unwrap()
        }

        async fn login() -> Option<H> {
            let target = std::env::var("SSHL_SFTP_IT").ok()?;
            let (host, port) = target.split_once(':').unwrap();
            Some(crate::ssh::do_handshake(host, port.parse().unwrap(), "alice", crate::ssh::Credentials::Password("alicepw"), crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap())
        }

        async fn connect() -> Option<(H, Sftp)> {
            let h = login().await?;
            let ch = channel(&h).await;
            ch.request_subsystem(true, "sftp").await.unwrap();
            let sftp = new_sftp(ch).await.unwrap();
            Some((h, sftp))
        }

        /// 下面几个泄漏测试的句柄上限：要高于目录传输 / 遍历 / 分段下载各自的并发句柄数，否则正常传输也会撞上限。
        const HANDLE_LIMIT: u64 = 64;

        /// 起一个句柄上限为 `limit` 的 sftp-server：OpenSSH 的 limits 扩展通告 RLIMIT_NOFILE − 5（stdio、syslog、余量），
        /// russh-sftp 按它在客户端计数。上限压低后漏一个句柄就能测出来（见 assert_all_handles_released），不用真开一千多个文件。
        async fn connect_with_handle_limit(limit: u64) -> Option<(H, Sftp)> {
            assert!(limit as usize > DIR_FILE_CONCURRENCY.max(DIR_OP_CONCURRENCY).max(DOWNLOAD_SEGMENTS));
            let h = login().await?;
            let ch = channel(&h).await;
            ch.exec(true, format!("ulimit -n {}; exec /usr/lib/openssh/sftp-server", limit + 5)).await.unwrap();
            let sftp = new_sftp(ch).await.unwrap();
            // 上限确实生效：正好能同时开 limit 个，再多一个就失败
            let mut files = Vec::new();
            for _ in 0..limit {
                files.push(sftp.open("/etc/passwd").await.expect("上限以内应能打开"));
            }
            let over = sftp.open("/etc/passwd").await.err().expect("超过上限应失败");
            assert!(over.to_string().contains("handle limit"), "{over}");
            for mut f in files {
                f.shutdown().await.unwrap();
            }
            Some((h, sftp))
        }

        /// 句柄都关干净了：还能同时开满 `limit` 个。客户端计数漏了报 handle limit reached，
        /// 服务端漏了（fd 没关）报 open 失败。后台关闭要等到 CLOSE 的回复才减计数，所以给一点时间。
        async fn assert_all_handles_released(sftp: &SftpSession, limit: u64) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let (mut files, mut error) = (Vec::new(), None);
                while (files.len() as u64) < limit {
                    match sftp.open("/etc/passwd").await {
                        Ok(f) => files.push(f),
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    }
                }
                let opened = files.len() as u64;
                for mut f in files {
                    f.shutdown().await.unwrap();
                }
                let Some(e) = error else { return };
                assert!(Instant::now() < deadline, "只能同时开 {opened} / {limit} 个句柄，漏了 {} 个: {e}", limit - opened);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        async fn exec(h: &H, cmd: &str) -> String {
            let (status, out, err) = exec_capture(channel(h).await, cmd, None).await.unwrap();
            assert_eq!(status, 0, "`{cmd}`: {err}");
            out
        }

        fn temp_dir(tag: &str) -> PathBuf {
            std::env::temp_dir().join(format!("sshl-{tag}-{}", uuid::Uuid::new_v4()))
        }

        fn bytes(len: usize, seed: usize) -> Vec<u8> {
            (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
        }

        fn write(path: &Path, data: &[u8]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }

        /// 目录树快照：相对路径 → None（目录）/ Some(内容)。
        fn snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
            fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                    if path.is_dir() {
                        out.insert(rel, None);
                        walk(root, &path, out);
                    } else {
                        out.insert(rel, Some(std::fs::read(&path).unwrap()));
                    }
                }
            }
            let mut out = BTreeMap::new();
            walk(root, root, &mut out);
            out
        }

        fn files_equal(a: &Path, b: &Path) -> bool {
            use std::io::Read;
            let (mut fa, mut fb) = (std::fs::File::open(a).unwrap(), std::fs::File::open(b).unwrap());
            let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
            loop {
                let na = fa.read(&mut ba).unwrap();
                let mut nb = 0;
                while nb < na {
                    let n = fb.read(&mut bb[nb..na]).unwrap();
                    if n == 0 { return false; }
                    nb += n;
                }
                if na == 0 { return fb.read(&mut bb).unwrap() == 0; }
                if ba[..na] != bb[..na] { return false; }
            }
        }

        /// 最后一次进度回报必须走到终点（字节和文件数都满）。
        fn assert_finished(last: &Mutex<Option<DirCounts>>) {
            let c = last.lock().unwrap().expect("没有进度回报");
            assert_eq!((c.transferred, c.files_done), (c.total, c.files_total), "{c:?}");
        }

        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn directory_round_trip_keeps_tree_and_bytes() {
            let Some((h, sftp)) = connect().await else { return };
            let chunk = TRANSFER_CHUNK;
            let src = temp_dir("rt-src");
            let files: Vec<(&str, usize)> = vec![
                ("zero.txt", 0),
                ("it's ü name.bin", 1000),
                ("l1/chunk-1.bin", chunk - 1),
                ("l1/chunk.bin", chunk),
                ("l1/l2/chunk+1.bin", chunk + 1),
                ("l1/l2/three.bin", 3 * chunk),
                ("l1/l2/l3/seg-min.bin", SEGMENTED_DOWNLOAD_MIN as usize),
                ("l1/l2/l3/big.bin", 9 * chunk + 7),
            ];
            for (i, (name, len)) in files.iter().enumerate() {
                write(&src.join(name), &bytes(*len, i));
            }
            for i in 0..60 {
                write(&src.join(format!("many/f{i:02}.txt")), &bytes(1 + i * 67, i));
            }
            for dir in ["empty", "l1/l2/l3/empty-deep", "many/empty"] {
                std::fs::create_dir_all(src.join(dir)).unwrap();
            }

            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/tree");
            let last = Mutex::new(None);
            upload_tree(&sftp, &src.to_string_lossy(), &remote, |c| *last.lock().unwrap() = Some(c)).await.unwrap();
            assert_finished(&last);

            let dst = temp_dir("rt-dst");
            let last = Mutex::new(None);
            download_tree(&sftp, &remote, &dst.to_string_lossy(), |c| *last.lock().unwrap() = Some(c)).await.unwrap();
            assert_finished(&last);
            let (before, after) = (snapshot(&src), snapshot(&dst));
            assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>(), "目录结构（含空目录）要一致");
            for (path, content) in &before {
                assert!(after[path] == *content, "{path} 内容不一致");
            }

            // 单文件分段下载
            let single = dst.join("single.bin");
            let n = download_large(&sftp, &format!("{remote}/l1/l2/l3/big.bin"), &single, None, 9 * chunk as u64 + 7, |_| {}).await.unwrap();
            assert_eq!(n, 9 * chunk as u64 + 7);
            assert!(files_equal(&single, &src.join("l1/l2/l3/big.bin")));

            // 同样这些文件多选着下（一批并着下，各落在各自的地方）：一个不少，内容一样，不留临时文件
            let picked = temp_dir("rt-picked");
            let wanted: Vec<(&String, &Vec<u8>)> = before.iter().filter_map(|(path, content)| Some((path, content.as_ref()?))).collect();
            let batch = wanted.iter().map(|(path, _)| (format!("{remote}/{path}"), picked.join(path))).collect();
            let last = Mutex::new(None);
            let failed = download_files(&sftp, || false, batch, |c| *last.lock().unwrap() = Some(c)).await.unwrap();
            assert!(failed.is_empty(), "{failed:?}");
            assert_finished(&last);
            let got = snapshot(&picked);
            for (path, content) in &wanted {
                assert!(got.get(*path).and_then(Option::as_ref) == Some(*content), "多选着下的 {path} 内容不一致");
            }
            assert_eq!(got.values().flatten().count(), wanted.len(), "不留临时文件");

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&src).unwrap();
            std::fs::remove_dir_all(&dst).unwrap();
            std::fs::remove_dir_all(&picked).unwrap();
        }

        /// 文件的「戳」：内容或修改时间一变就不一样（打开编辑的文件据此判断服务器上有没有被别人改过），不在了是 None。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn a_files_stamp_changes_when_it_is_edited() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let file = format!("{base}/nginx.conf");
            exec(&h, &format!("printf 'listen 80;' > '{file}' && touch -d '2026-01-01 00:00:00' '{file}'")).await;
            let first = remote_stamp(&sftp, &file).await.expect("文件在");
            assert_eq!(first.size, 10);
            assert_eq!(remote_stamp(&sftp, &file).await, Some(first), "没动过就一样");

            // 同样大小、只改了内容：修改时间变了
            exec(&h, &format!("printf 'listen 81;' > '{file}'")).await;
            let edited = remote_stamp(&sftp, &file).await.unwrap();
            assert_eq!(edited.size, first.size);
            assert_ne!(edited, first);
            // 修改时间被改回去了、内容变长：大小不一样
            exec(&h, &format!("printf 'listen 8080;' > '{file}' && touch -d '2026-01-01 00:00:00' '{file}'")).await;
            assert_ne!(remote_stamp(&sftp, &file).await.unwrap(), first);

            exec(&h, &format!("rm -f '{file}'")).await;
            assert_eq!(remote_stamp(&sftp, &file).await, None, "删了是 None");
            exec(&h, &format!("rm -rf -- '{base}'")).await;
        }

        /// 改名：文件、文件夹都不覆盖已有的；只差大小写的跳过预先检查，交给服务器（也不覆盖）；没有写权限报 Permission denied。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn rename_never_overwrites_and_reports_permission_denied() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!("cd '{base}' && printf a > a.txt && printf keep > taken.txt && mkdir dir && printf x > dir/in.txt && printf c > c.txt && printf C > C.txt")).await;
            let at = |name: &str| format!("{base}/{name}");
            let cat = |names: &str| format!("cd '{base}' && cat {names}");

            rename_remote(&sftp, &at("a.txt"), &at("b.txt")).await.unwrap();
            assert_eq!(exec(&h, &format!("cd '{base}' && cat b.txt && (test -e a.txt || echo -n ' gone')")).await, "a gone");

            let error = rename_remote(&sftp, &at("b.txt"), &at("taken.txt")).await.unwrap_err().to_string();
            assert!(error.contains("taken.txt"), "报错要说是哪个名字被占了：{error}");
            assert_eq!(exec(&h, &cat("taken.txt b.txt")).await, "keepa", "两个都原样留着");
            assert!(rename_remote(&sftp, &at("b.txt"), &at("dir")).await.is_err(), "文件不能改成已有文件夹的名字");

            rename_remote(&sftp, &at("dir"), &at("folder")).await.unwrap();
            assert_eq!(exec(&h, &cat("folder/in.txt")).await, "x", "文件夹连里面的东西一起改名");

            // Linux 分大小写：c.txt 和 C.txt 是两个文件。跳过了预先检查，服务器也不覆盖
            assert!(rename_remote(&sftp, &at("c.txt"), &at("C.txt")).await.is_err());
            assert_eq!(exec(&h, &cat("C.txt c.txt")).await, "Cc");
            rename_remote(&sftp, &at("b.txt"), &at("B.txt")).await.unwrap();
            assert_eq!(exec(&h, &cat("B.txt")).await, "a", "目标不存在时只改大小写照常");

            // alice 不能写 bob 的目录
            let error = rename_remote(&sftp, "/home/bob/uploads/existing", "/home/bob/uploads/moved").await.unwrap_err().to_string();
            assert!(error.contains("Permission denied"), "{error}");
            exec(&h, &format!("rm -rf -- '{base}'")).await;
        }

        /// 目标目录没有写权限：要报出 Permission denied（前端据此提示改用 sudo），不能被吞成后面开文件的 No such file。
        /// 目录已存在（重复上传合并）不算错。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn upload_tree_reports_permission_denied_but_merges_into_existing_dirs() {
            let Some((h, sftp)) = connect().await else { return };
            let src = temp_dir("perm-src");
            write(&src.join("a/b/f.txt"), b"hello");
            write(&src.join("top.txt"), b"top");

            // 容器里 /home/bob/uploads 属 bob、755，alice 不可写
            let err = upload_tree(&sftp, &src.to_string_lossy(), "/home/bob/uploads/perm-tree", |_| {}).await.unwrap_err();
            assert!(err.to_string().to_lowercase().contains("permission denied"), "应报权限错误，实际: {err}");

            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/tree");
            upload_tree(&sftp, &src.to_string_lossy(), &remote, |_| {}).await.unwrap();
            upload_tree(&sftp, &src.to_string_lossy(), &remote, |_| {}).await.expect("目录已存在时再次上传应合并成功");
            assert_eq!(exec(&h, &format!("cat {remote}/a/b/f.txt")).await, "hello");

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&src).unwrap();
        }

        /// 能 stat 但没有读权限的大文件：报错，且不截断本地同名文件（段 0 的句柄兼作探测，开成功才建本地文件）。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn unreadable_large_file_leaves_local_file_untouched() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/secret.bin");
            exec(&h, &format!("truncate -s {SEGMENTED_DOWNLOAD_MIN} {remote} && chmod 000 {remote}")).await;
            let local = temp_dir("unreadable");
            write(&local, b"keep me");
            let result = download_large(&sftp, &remote, &local, None, SEGMENTED_DOWNLOAD_MIN, |_| {}).await;
            assert!(result.is_err(), "没有读权限应当报错");
            assert_eq!(std::fs::read(&local).unwrap(), b"keep me", "本地已有文件不能被截断");
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_file(&local).unwrap();
        }

        /// 远端稀疏大文件的大小（读起来快、不占容器磁盘）：中途截短前下不完。
        const CUT_FILE_SIZE: u64 = 1 << 30;

        /// 下载过程中（`started` 被通知后）在服务器上把 `remote` 截到 1MB：分段下载里位置已过 1MB 的中间段读到 EOF，报 shrank。
        /// 返回截短任务，下载结束后 await 它，确认截短确实发生了。
        fn cut_when(h: &H, remote: &str, started: std::sync::Arc<tokio::sync::Notify>) -> tokio::task::JoinHandle<()> {
            let (h, cmd) = (h.clone(), format!("truncate -s 1M {remote}"));
            tokio::spawn(async move {
                started.notified().await;
                exec(&h, &cmd).await;
            })
        }

        async fn cut_done(cutter: tokio::task::JoinHandle<()>) {
            tokio::time::timeout(Duration::from_secs(30), cutter).await.expect("下载结束了还没截短：没下到触发点就失败了？").unwrap();
        }

        /// 下载中途失败（服务器上把远端文件截短 / 读的是目录）：不留下和完整文件同名的残片（真机上卡死报错后留下了
        /// 282MB 的 big300.bin），不留临时文件，原有的同名文件原样保留；成功时覆盖原有文件。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn interrupted_download_leaves_no_partial_file_and_keeps_existing_one() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let dir = temp_dir("atomic");
            write(&dir.join("existing.bin"), b"keep me");

            // 大文件（分段）：下了 8MB 后在服务器上截短
            let big = format!("{base}/big.bin");
            for target in ["existing.bin", "fresh.bin"] {
                exec(&h, &format!("rm -f {big} && truncate -s {CUT_FILE_SIZE} {big}")).await;
                let started = std::sync::Arc::new(tokio::sync::Notify::new());
                let cutter = cut_when(&h, &big, started.clone());
                let result = download_large(&sftp, &big, &dir.join(target), None, CUT_FILE_SIZE, |t| if t >= 8 << 20 { started.notify_one() }).await;
                cut_done(cutter).await;
                let err = result.expect_err("截短后还下完了：链路太快").to_string();
                assert!(err.contains("shrank"), "{err}");
                assert_eq!(dir_names(&dir), ["existing.bin"], "分段下载失败后：{target}");
                assert!(std::fs::read(dir.join("existing.bin")).unwrap() == b"keep me", "原有的同名文件被改了");
            }

            // 小文件（单句柄）：读的是目录，open 成功、READ 报错
            for target in ["existing.bin", "fresh.bin"] {
                let err = download_small(&sftp, &base, &dir.join(target), None, 4096, |_| {}).await.unwrap_err();
                assert!(err.to_string().contains(&format!("read {base}")), "{err}");
                assert_eq!(dir_names(&dir), ["existing.bin"], "小文件下载失败后：{target}");
                assert!(std::fs::read(dir.join("existing.bin")).unwrap() == b"keep me", "原有的同名文件被改了");
            }

            // 成功：覆盖原有文件（原文件更长也不留尾巴）
            let small = bytes(3 * TRANSFER_CHUNK + 5, 1);
            let large = bytes(3 * SEGMENTED_DOWNLOAD_MIN as usize + 7, 2);
            for (name, data) in [("small.bin", &small), ("large.bin", &large)] {
                let src = dir.join("src").join(name);
                write(&src, data);
                upload_file(&sftp, &src.to_string_lossy(), &format!("{base}/{name}"), |_| {}).await.unwrap();
                write(&dir.join(name), &vec![b'x'; large.len() + 1000]);
            }
            std::fs::remove_dir_all(dir.join("src")).unwrap();
            download_small(&sftp, &format!("{base}/small.bin"), &dir.join("small.bin"), None, small.len() as u64, |_| {}).await.unwrap();
            download_large(&sftp, &format!("{base}/large.bin"), &dir.join("large.bin"), None, large.len() as u64, |_| {}).await.unwrap();
            assert_eq!(dir_names(&dir), ["existing.bin", "large.bin", "small.bin"]);
            assert!(std::fs::read(dir.join("small.bin")).unwrap() == small);
            assert!(std::fs::read(dir.join("large.bin")).unwrap() == large);

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 目录下载中途有文件失败：已下完的文件保留且完整，失败的那个不留残片，不留临时文件；目录照常建好。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_directory_download_keeps_finished_files_without_partial_ones() {
            let Some((h, sftp)) = connect().await else { return };
            let src = temp_dir("dl-partial-src");
            for i in 0..30 {
                write(&src.join(format!("f{i:02}.bin")), &bytes(1000 + i * 5000, i));
            }
            std::fs::create_dir_all(src.join("sub")).unwrap();
            let small_total: u64 = (0..30).map(|i| 1000 + i * 5000).sum();
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/t");
            upload_tree(&sftp, &src.to_string_lossy(), &remote, |_| {}).await.unwrap();

            // 小文件失败：读不了的文件（alice 自己的，权限 000），列得出来、打不开
            exec(&h, &format!("echo locked > {remote}/zz-locked.bin && chmod 000 {remote}/zz-locked.bin")).await;
            let dst = temp_dir("dl-partial");
            let err = download_tree(&sftp, &remote, &dst.to_string_lossy(), |_| {}).await.unwrap_err();
            assert!(err.to_string().contains("zz-locked"), "{err}");
            let (want, got) = (snapshot(&src), snapshot(&dst));
            assert!(got.contains_key("sub"), "目录照常建好");
            for (path, content) in &got {
                assert!(want.get(path) == Some(content), "{path}：不是完整下完的文件（残片 / 临时文件）");
            }

            // 大文件失败：小文件都下完后才下大文件，下了 8MB 后在服务器上截短
            exec(&h, &format!("rm -f {remote}/zz-locked.bin && truncate -s {CUT_FILE_SIZE} {remote}/zz-big.bin")).await;
            let dst_big = temp_dir("dl-partial-big");
            let started = std::sync::Arc::new(tokio::sync::Notify::new());
            let cutter = cut_when(&h, &format!("{remote}/zz-big.bin"), started.clone());
            let result = download_tree(&sftp, &remote, &dst_big.to_string_lossy(), |c| {
                if c.transferred >= small_total + (8 << 20) {
                    started.notify_one();
                }
            }).await;
            cut_done(cutter).await;
            let err = result.expect_err("截短后还下完了：链路太快").to_string();
            assert!(err.contains("shrank"), "{err}");
            assert!(snapshot(&dst_big) == snapshot(&src), "小文件都完整保留，大文件不留残片、不留临时文件");

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&src).unwrap();
            std::fs::remove_dir_all(&dst).unwrap();
            std::fs::remove_dir_all(&dst_big).unwrap();
        }

        /// OpenSSH 的 limits 扩展声明句柄上限 1019，russh-sftp 按它在客户端计数、只有等到 CLOSE 回复才减一：
        /// 下载完只 drop 不关的只读句柄会一直占着计数，同一会话下载约一千个文件后 open / 列目录全部失败。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn downloading_many_files_does_not_exhaust_handle_limit() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!(
                "mkdir {base}/many && cd {base}/many && seq -f f%04g 1 1100 | xargs touch && for i in 1 2 3; do truncate -s {SEGMENTED_DOWNLOAD_MIN} big$i; done"
            )).await;
            let dst = temp_dir("many");
            download_tree(&sftp, &format!("{base}/many"), &dst.to_string_lossy(), |_| {}).await.unwrap();
            assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 1103);
            sftp.read_dir(base.as_str()).await.expect("下载之后还能列目录");
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&dst).unwrap();
        }

        /// 读 /etc/passwd、/etc/group 的句柄也要关：每个 SFTP 会话首次列目录都会各读一次。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn loading_id_maps_releases_its_handles() {
            let Some((_h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let users = load_id_map(&sftp, "/etc/passwd").await.unwrap();
            assert!(users.values().any(|name| name == "alice"));
            assert!(load_id_map(&sftp, "/etc/group").await.is_some());
            assert!(load_id_map(&sftp, "/nonexistent").await.is_none());
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
        }

        /// 覆盖一个只有自己能读的文件（0600 的 .env）：传的过程中临时文件也只有自己能读，别的用户读不到新内容；
        /// 传完权限和原来一模一样（原来是 0664，服务器的 umask 把建文件时给的权限削成 0644，传完要补回来）。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn overwriting_keeps_the_part_file_as_private_as_the_original() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let dir = temp_dir("private");
            let big = dir.join("big.bin");
            write(&big, &bytes(256 * TRANSFER_CHUNK, 5));
            for mode in ["600", "664"] {
                let target = format!("{base}/secret-{mode}.env");
                exec(&h, &format!("printf old > {target} && chmod {mode} {target}")).await;
                let stat = format!("stat -c %a {base}/.secret-{mode}.env.*.sshl-part 2>/dev/null || true");
                let local = big.to_string_lossy();
                let upload = upload_file(&sftp, &local, &target, |_| {});
                tokio::pin!(upload);
                let mut seen = Vec::new();
                loop {
                    tokio::select! {
                        done = &mut upload => break done.unwrap(),
                        part = exec(&h, &stat) => seen.extend(part.split_whitespace().map(str::to_string)),
                    }
                }
                assert!(!seen.is_empty(), "前提：上传途中看到过临时文件");
                // 0664 的在传的途中可以更严（umask），不能更宽
                let allowed: &[&str] = if mode == "600" { &["600"] } else { &["644", "664"] };
                assert!(seen.iter().all(|m| allowed.contains(&m.as_str())), "临时文件的权限：{seen:?}");
                assert_eq!(exec(&h, &format!("stat -c %a {target}")).await.trim(), mode);
                assert_eq!(exec(&h, &format!("ls -A {base} | grep -c sshl-part || true")).await.trim(), "0");
            }
            exec(&h, &format!("rm -rf {base}")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 覆盖属组不是自己主组的文件（/var/www/app/.env 是 deploy:www-data 0640）：属组、权限、属主都不变。
        /// 自己在那个组里：照样先写临时文件再换过去；不在那个组里（临时文件改不过去）：直接写进目标。都不留临时文件。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn overwriting_keeps_the_files_group() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let dir = temp_dir("group");
            let new = dir.join("new.env");
            write(&new, b"NEW=1\n");
            // alice 在 sudo 组里，不在 bob 组里
            for (group, setup) in [("sudo", "chgrp sudo"), ("bob", "echo alicepw | sudo -S chgrp bob")] {
                let target = format!("{base}/{group}.env");
                exec(&h, &format!("printf old > {target} && {setup} {target} && chmod 640 {target}")).await;
                upload_file(&sftp, &new.to_string_lossy(), &target, |_| {}).await.unwrap();
                assert_eq!(exec(&h, &format!("stat -c '%U:%G %a' {target}")).await.trim(), format!("alice:{group} 640"));
                assert_eq!(exec(&h, &format!("cat {target}")).await, "NEW=1\n");
            }
            assert_eq!(exec(&h, &format!("ls -A {base} | grep -c sshl-part || true")).await.trim(), "0");
            exec(&h, &format!("rm -rf {base}")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 名字很长（240 字节，上限是 255）的文件能下载；覆盖上传照样先写临时文件再换过去（换过去的是新文件，inode 变了），
        /// 不是因为临时文件建不出来而直接写进目标。两边都不留临时文件。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn long_names_download_and_upload() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let name = format!("{}.txt", "a".repeat(236));
            let remote = format!("{base}/{name}");
            exec(&h, &format!("printf old > '{remote}'")).await;
            let dir = temp_dir("long");
            std::fs::create_dir_all(&dir).unwrap();
            download_small(&sftp, &remote, &dir.join(&name), None, 3, |_| {}).await.unwrap();
            assert_eq!(std::fs::read(dir.join(&name)).unwrap(), b"old");
            std::fs::write(dir.join(&name), b"new").unwrap();
            let inode = exec(&h, &format!("stat -c %i '{remote}'")).await;
            upload_file(&sftp, &dir.join(&name).to_string_lossy(), &remote, |_| {}).await.unwrap();
            assert_eq!(exec(&h, &format!("cat '{remote}'")).await, "new");
            assert_ne!(exec(&h, &format!("stat -c %i '{remote}'")).await, inode, "直接写进了目标");
            assert_eq!(exec(&h, &format!("ls -A {base} | grep -c sshl-part || true")).await.trim(), "0");
            assert!(!dir_names(&dir).iter().any(|n| n.ends_with(".sshl-part")));
            exec(&h, &format!("rm -rf {base}")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 目录下载的文件照服务器上的权限建（同 OpenSSH 的 sftp get）：0600 的 .env、分段下载的大文件还是只有自己能读，脚本还能执行。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn downloads_keep_the_remote_permissions() {
            use std::os::unix::fs::PermissionsExt;
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!(
                "cd {base} && printf A=1 > secret.env && chmod 600 secret.env && printf 'echo hi' > run.sh && chmod 755 run.sh \
                 && head -c {} /dev/urandom > big.bin && chmod 600 big.bin",
                2 * SEGMENTED_DOWNLOAD_MIN
            )).await;
            let dir = temp_dir("modes");
            download_tree(&sftp, &base, &dir.to_string_lossy(), |_| {}).await.unwrap();
            let mode = |name: &str| std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode("secret.env"), mode("big.bin")), (0o600, 0o600));
            assert!(mode("run.sh") & 0o100 != 0, "{:o}", mode("run.sh"));
            exec(&h, &format!("rm -rf {base}")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 单文件上传写失败（/dev/full 的写入报 ENOSPC）：出错文件自己的句柄也要关。写错误攒在 russh-sftp 的写确认里，
        /// 上传先写临时文件、传完才换上去：中途停止时服务器上还是原来的内容、不留临时文件；传完权限照旧。
        /// 符号链接写进它指向的文件；别人的文件（可写）照旧直接写，属主不变。下载停止同样不动本地原有文件。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn stopped_transfers_leave_the_original_files_alone() {
            use super::super::{cancellable, AppError};
            use std::sync::atomic::{AtomicBool, Ordering};
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let dir = temp_dir("stop");
            let target = format!("{base}/run.sh");
            exec(&h, &format!("printf old > {target} && chmod 754 {target}")).await;
            let list_cmd = format!("ls -A {base}");
            let listing = || exec(&h, &list_cmd);

            // 传了一部分就停
            let big = dir.join("big.bin");
            write(&big, &bytes(64 * TRANSFER_CHUNK, 3));
            let flag = std::sync::Arc::new(AtomicBool::new(false));
            let stop = flag.clone();
            let err = cancellable(flag, upload_file(&sftp, &big.to_string_lossy(), &target, move |t| {
                if t >= 8 * TRANSFER_CHUNK as u64 {
                    stop.store(true, Ordering::Relaxed);
                }
            }))
            .await
            .unwrap_err();
            assert!(matches!(err, AppError::Cancelled), "{err}");
            assert_eq!(exec(&h, &format!("cat {target}")).await, "old", "停止后原来的内容还在");
            assert_eq!(listing().await.trim(), "run.sh", "没留下临时文件");

            // 传完：换上新内容，权限不变，没有临时文件
            let script = b"#!/bin/sh\necho new\n";
            let new = dir.join("new.sh");
            write(&new, script);
            upload_file(&sftp, &new.to_string_lossy(), &target, |_| {}).await.unwrap();
            assert_eq!(exec(&h, &format!("cat {target}")).await.as_bytes(), script);
            assert_eq!(exec(&h, &format!("stat -c %a {target}")).await.trim(), "754");
            assert_eq!(listing().await.trim(), "run.sh");

            // 符号链接：写进指向的文件，链接还是链接
            exec(&h, &format!("printf old > {base}/real.txt && ln -s real.txt {base}/link.txt")).await;
            upload_file(&sftp, &new.to_string_lossy(), &format!("{base}/link.txt"), |_| {}).await.unwrap();
            assert_eq!(exec(&h, &format!("readlink {base}/link.txt")).await.trim(), "real.txt");
            assert_eq!(exec(&h, &format!("cat {base}/real.txt")).await.as_bytes(), script);

            // 别人的文件、自己可写：直接写进去，属主不变
            let bobs = format!("{base}/bobs.txt");
            exec(&h, &format!("echo alicepw | sudo -S sh -c 'printf old > {bobs} && chown bob:bob {bobs} && chmod 666 {bobs}'")).await;
            upload_file(&sftp, &new.to_string_lossy(), &bobs, |_| {}).await.unwrap();
            assert_eq!(exec(&h, &format!("stat -c %U {bobs}")).await.trim(), "bob");
            assert_eq!(exec(&h, &format!("cat {bobs}")).await.as_bytes(), script);

            // 下载停止：本地原有的同名文件不动，没有临时文件
            write(&dir.join("big.bin.local"), b"keep me");
            exec(&h, &format!("head -c {} /dev/urandom > {base}/big.bin", 3 * SEGMENTED_DOWNLOAD_MIN)).await;
            for large in [true, false] {
                let flag = std::sync::Arc::new(AtomicBool::new(false));
                let stop = flag.clone();
                let local = dir.join("big.bin.local");
                let remote = format!("{base}/big.bin");
                let on_progress = move |t: u64| {
                    if t >= 4 * TRANSFER_CHUNK as u64 {
                        stop.store(true, Ordering::Relaxed);
                    }
                };
                let result = if large {
                    cancellable(flag, download_large(&sftp, &remote, &local, None, 3 * SEGMENTED_DOWNLOAD_MIN, on_progress)).await
                } else {
                    // 照「大小不知道」读：一块块读、边读边写，停在两块之间
                    cancellable(flag, download_small(&sftp, &remote, &local, None, 0, on_progress)).await
                };
                assert!(matches!(result, Err(AppError::Cancelled)), "large={large}: {result:?}");
                assert_eq!(std::fs::read(&local).unwrap(), b"keep me");
                assert!(!dir_names(&dir).iter().any(|n| n.ends_with(".sshl-part")), "{:?}", dir_names(&dir));
            }
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// 上传前看目标在不在：跟随链接，坏链接算已存在的文件。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn remote_existence_follows_links() {
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!("cd {base} && mkdir dir && touch f.txt && ln -s dir to-dir && ln -s gone broken")).await;
            let mut found = Vec::new();
            for name in ["dir", "f.txt", "to-dir", "broken", "missing"] {
                found.push(remote_exists(&sftp, &format!("{base}/{name}")).await);
            }
            assert_eq!(found, [Some(true), Some(false), Some(true), Some(false), None]);
            exec(&h, &format!("rm -rf -- '{base}'")).await;
        }

        /// 有时在写的时候报、有时在 shutdown 时报（那时 shutdown 不发 CLOSE）。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_upload_releases_its_handle() {
            let Some((_h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let src = temp_dir("full");
            let max_writes = russh_sftp::client::Config::default().max_concurrent_writes;
            // 1 块：错误在 shutdown 时报；超过写 pipeline 的块数：错误在写的时候报，后面还排着失败的写确认
            for (i, chunks) in [1, 3, max_writes + 4].into_iter().enumerate() {
                let local = src.join(format!("{i}.bin"));
                write(&local, &bytes(chunks * TRANSFER_CHUNK, i));
                let err = upload_file(&sftp, &local.to_string_lossy(), "/dev/full", |_| {}).await.unwrap_err();
                assert!(err.to_string().contains("/dev/full"), "{err}");
            }
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
            std::fs::remove_dir_all(&src).unwrap();
        }

        /// 目录上传中途有文件失败（目标子目录不可写）：其余在传的文件也要关好句柄再报错。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_directory_upload_releases_in_flight_handles() {
            let Some((h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let src = temp_dir("up-fail");
            for i in 0..200 {
                write(&src.join(format!("f{i:03}.bin")), &bytes(20_000, i));
            }
            for i in 0..10 {
                write(&src.join(format!("ro/x{i}.bin")), &bytes(20_000, i));
            }
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!("mkdir -p {base}/t/ro && chmod 555 {base}/t/ro")).await;
            for _ in 0..3 {
                let err = upload_tree(&sftp, &src.to_string_lossy(), &format!("{base}/t"), |_| {}).await.unwrap_err();
                assert!(err.to_string().to_lowercase().contains("permission denied"), "{err}");
            }
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
            exec(&h, &format!("chmod 755 {base}/t/ro && rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&src).unwrap();
        }

        /// 目录下载中途有文件失败（没有读权限）：其余在传的文件也要关好句柄再报错。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_directory_download_releases_in_flight_handles() {
            let Some((h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!("mkdir {base}/t && cd {base}/t && seq -f f%03g 1 200 | xargs truncate -s 20000 && chmod 000 f100")).await;
            let dst = temp_dir("dl-fail");
            for _ in 0..3 {
                let err = download_tree(&sftp, &format!("{base}/t"), &dst.to_string_lossy(), |_| {}).await.unwrap_err();
                assert!(err.to_string().to_lowercase().contains("permission denied"), "{err}");
            }
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            let _ = std::fs::remove_dir_all(&dst);
        }

        /// 分段下载有一段失败（文件在 stat 之后变短，中间段提前 EOF）：其余段也要关好句柄再报错。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_segmented_download_releases_every_segment_handle() {
            let Some((h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/shrunk.bin");
            let chunk = TRANSFER_CHUNK as u64;
            exec(&h, &format!("truncate -s {} {remote}", 2 * chunk)).await;
            let local = temp_dir("shrunk");
            let claimed = (2 * DOWNLOAD_SEGMENTS as u64 * chunk).max(SEGMENTED_DOWNLOAD_MIN);
            for _ in 0..3 {
                let err = download_large(&sftp, &remote, &local, None, claimed, |_| {}).await.unwrap_err();
                assert!(err.to_string().contains("shrank"), "{err}");
            }
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            assert!(!local.exists(), "下载失败不留下文件");
        }

        /// 遍历远端目录时有子目录列不了（没有读权限）：其余在列的目录也要关好句柄再报错。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
        async fn failed_directory_scan_releases_in_flight_listings() {
            let Some((h, sftp)) = connect_with_handle_limit(HANDLE_LIMIT).await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!(
                "mkdir {base}/t && cd {base}/t && for i in $(seq -w 1 100); do mkdir d$i && touch d$i/a d$i/b; done && chmod 000 d050"
            )).await;
            let dst = temp_dir("scan-fail");
            for _ in 0..3 {
                let err = download_tree(&sftp, &format!("{base}/t"), &dst.to_string_lossy(), |_| {}).await.unwrap_err();
                assert!(err.to_string().to_lowercase().contains("permission denied"), "{err}");
            }
            assert_all_handles_released(&sftp, HANDLE_LIMIT).await;
            exec(&h, &format!("chmod 755 {base}/t/d050 && rm -rf -- '{base}'")).await;
            let _ = std::fs::remove_dir_all(&dst);
        }

        /// 容器 eth0 上的 netem：读出现有参数（delay / rate 等），可以临时追加（如 loss 100%），drop 时还原。
        struct Netem {
            container: String,
            params: Vec<String>,
        }

        impl Netem {
            fn current(container: &str) -> Self {
                let out = std::process::Command::new("docker").args(["exec", container, "tc", "qdisc", "show", "dev", "eth0"]).output().unwrap();
                let line = String::from_utf8_lossy(&out.stdout).into_owned();
                let tokens: Vec<&str> = line.split_whitespace().collect();
                assert!(tokens.contains(&"netem"), "{container} 的 eth0 上要先有 netem：{line}");
                let limit = tokens.iter().position(|t| *t == "limit").unwrap();
                Netem { container: container.into(), params: tokens[limit + 2..].iter().map(|t| t.to_string()).collect() }
            }

            fn set(&self, extra: &[&str]) {
                let status = std::process::Command::new("docker")
                    .args(["exec", &self.container, "tc", "qdisc", "change", "dev", "eth0", "root", "netem"])
                    .args(&self.params)
                    .args(extra)
                    .status()
                    .unwrap();
                assert!(status.success());
            }
        }

        impl Drop for Netem {
            fn drop(&mut self) {
                self.set(&[]);
            }
        }

        /// 卡死判定只看通道多久没收到数据：压到 5s，先在慢链路上下一个在途 ~1.5MB 的分段下载（排在后面的 READ
        /// 要等几十秒，远超 5s，但一直在收数据）——必须下完；再下一个大文件，中途让链路完全不通（容器出方向丢包 100%）：
        /// 在等的请求（16 段里读了一半的 READ 等）都要在判定之后不久报错返回、不能挂住，会话标记失效、之后的请求立刻失败；
        /// 链路恢复后 sftp_for 重开一个能用的会话。5s 早于 keepalive（10s 一次、约 30s 断开）发现断线，测的是判定本身。
        /// 需要 SSHL_STALL_CONTAINER=<容器名>：带 NET_ADMIN、装了 iproute2、eth0 上已有 netem（如 delay 100ms rate 400kbit）。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 和 SSHL_STALL_CONTAINER=<容器名>"]
        async fn stalled_channel_fails_waiting_requests_and_reopens() {
            use super::super::{sftp_for, SFTP_REQUEST_TIMEOUT_SECS};
            use std::sync::Arc;
            let Ok(container) = std::env::var("SSHL_STALL_CONTAINER") else { return };
            let Some(h) = login().await else { return };
            let netem = Netem::current(&container);
            let stall = Duration::from_secs(5);
            let session = Arc::new(crate::ssh::SshSession::for_test(h.clone(), "alice"));
            let ch = channel(&h).await;
            ch.request_subsystem(true, "sftp").await.unwrap();
            let short = Arc::new(crate::sftp_stall::open(ch.into_stream(), stall, SFTP_REQUEST_TIMEOUT_SECS).await.unwrap());
            *session.sftp.lock().await = Some(short.clone());

            let chunk = TRANSFER_CHUNK as u64;
            let (steady, big) = (6 * chunk, 40 * chunk);
            let base = exec(&h, "mktemp -d /home/alice/sshl-it.XXXXXXXX").await.trim().to_string();
            exec(&h, &format!("head -c {steady} /dev/urandom > {base}/steady.bin && head -c {big} /dev/urandom > {base}/big.bin")).await;
            let local = temp_dir("stall");

            let t = Instant::now();
            let n = download_large(&short, &format!("{base}/steady.bin"), &local, None, steady, |_| {}).await
                .expect("一直在收数据，排队再久也不算卡死");
            assert_eq!(n, steady);
            eprintln!("STALL-IT {steady}B 分段下载 {:?}", t.elapsed());
            assert!(t.elapsed() > 2 * stall, "链路太快（{:?}），排队时间没超过卡死判定，测不出问题", t.elapsed());
            assert!(!short.is_dead());

            let cut_after = Duration::from_secs(3);
            let cutter = {
                let (container, params) = (netem.container.clone(), netem.params.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(cut_after);
                    // 还原交给外面的 netem，这份不能在 drop 时还原
                    let cut = std::mem::ManuallyDrop::new(Netem { container, params });
                    cut.set(&["loss", "100%"]);
                })
            };
            let t = Instant::now();
            let result = tokio::time::timeout(Duration::from_secs(90), download_large(&short, &format!("{base}/big.bin"), &local, None, big, |_| {})).await
                .expect("卡死后在等的请求必须出错返回，不能挂住");
            let elapsed = t.elapsed();
            cutter.join().unwrap();
            let err = result.expect_err("链路断了还下完了：文件太小或链路太快").to_string();
            eprintln!("STALL-IT {cut_after:?} 时断开，{elapsed:?} 时报错：{err}");
            assert!(err.contains("5 秒没有收到任何数据"), "{err}");
            assert!(elapsed >= cut_after + stall, "断开 {cut_after:?} 后至少 {stall:?} 没数据才算卡死，实际 {elapsed:?} 就报错了");
            assert!(short.is_dead());
            let t = Instant::now();
            assert!(short.metadata(base.as_str()).await.is_err());
            assert!(t.elapsed() < Duration::from_secs(1), "失效后的请求要立刻失败");

            // 恢复后，旧通道在途 READ 的回复（至多 DOWNLOAD_IN_FLIGHT_BYTES）还要先从同一条 TCP 过完，新通道才开得出来
            drop(netem);
            let t = Instant::now();
            let fresh = tokio::time::timeout(Duration::from_secs(240), sftp_for(&session)).await
                .expect("链路恢复后重开不能挂住")
                .expect("链路恢复后 sftp_for 应重开");
            eprintln!("STALL-IT 恢复后重开 {:?}", t.elapsed());
            assert!(!Arc::ptr_eq(&fresh, &short), "失效的会话不能再复用");
            assert!(fresh.metadata(base.as_str()).await.unwrap().is_dir());
            assert!(Arc::ptr_eq(&sftp_for(&session).await.unwrap(), &fresh), "活着的会话照常复用");

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            let _ = std::fs::remove_file(&local);
        }

        /// 分段数对大文件下载吞吐的影响（另需 SSHL_SFTP_BENCH=1）：同一连接上 8 / 16 / 24 / 32 段交替跑几轮，
        /// 排除机器负载、网络抖动对单次结果的干扰。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 和 SSHL_SFTP_BENCH=1"]
        async fn bench_segment_count() {
            use super::super::{close_in_background, download_segmented};
            if std::env::var("SSHL_SFTP_BENCH").is_err() { return; }
            let Some((h, sftp)) = connect().await else { return };
            let base = exec(&h, "mktemp -d /home/alice/sshl-bench.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/big.bin");
            exec(&h, &format!("head -c 100M /dev/urandom > {remote}")).await;
            let size = 100 * 1024 * 1024u64;
            let local = temp_dir("segments");
            let mut results: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
            for _ in 0..3 {
                for segments in [8, 16, 24, 32] {
                    let t = Instant::now();
                    let first = sftp.open(remote.as_str()).await.unwrap();
                    tokio::fs::File::create(&local).await.unwrap();
                    let (sftp, remote, local) = (&sftp, remote.as_str(), local.as_path());
                    let n = download_segmented(
                        size,
                        segments,
                        first,
                        || async move { Ok(sftp.open(remote).await.unwrap()) },
                        || async move { Ok(tokio::fs::OpenOptions::new().write(true).open(local).await?) },
                        close_in_background,
                        remote,
                        |_| {},
                    ).await.unwrap();
                    assert_eq!(n, size);
                    results.entry(segments).or_default().push(t.elapsed().as_secs_f64());
                }
            }
            for (segments, secs) in &results {
                let list: Vec<String> = secs.iter().map(|s| format!("{s:.2}s")).collect();
                let best = secs.iter().cloned().fold(f64::MAX, f64::min);
                eprintln!("BENCH 100MB download, {segments:>2} segments: {} (best {:.1} MB/s)", list.join(" "), 100.0 / best);
            }
            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_file(&local).unwrap();
        }

        /// 耗时基准（另需 SSHL_SFTP_BENCH=1）：300 个目录 / 3000 个小文件的上传、遍历、下载，100MB 单文件上传、下载。
        /// 模拟 WAN：容器里 `apt-get install -y iproute2 && tc qdisc add dev eth0 root netem delay 50ms`。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_IT=host:port 和 SSHL_SFTP_BENCH=1"]
        async fn bench_directory_and_large_file() {
            if std::env::var("SSHL_SFTP_BENCH").is_err() { return; }
            let Some((h, sftp)) = connect().await else { return };
            let src = temp_dir("bench-src");
            let mut n = 0usize;
            for top in 0..10 {
                for sub in 0..29 {
                    for f in 0..10 {
                        write(&src.join(format!("d{top}/s{sub}/f{f}.txt")), &bytes((n * 7919) % 16384, n));
                        n += 1;
                    }
                }
                for f in 0..10 {
                    write(&src.join(format!("d{top}/f{f}.txt")), &bytes((n * 7919) % 16384, n));
                    n += 1;
                }
            }
            assert_eq!(n, 3000);
            let base = exec(&h, "mktemp -d /home/alice/sshl-bench.XXXXXXXX").await.trim().to_string();
            let remote = format!("{base}/tree");

            let t = Instant::now();
            upload_tree(&sftp, &src.to_string_lossy(), &remote, |_| {}).await.unwrap();
            eprintln!("BENCH upload tree (300 dirs / 3000 files): {:.2}s", t.elapsed().as_secs_f64());

            let t = Instant::now();
            let plan = scan_remote(remote.clone(), PathBuf::from("/unused"), download_concurrency(&sftp), |d| async {
                Ok(list_remote_dir(&sftp, d).await?.into_iter().map(|(name, is_dir, size, _)| (name, is_dir, size)).collect())
            }).await.unwrap();
            eprintln!("BENCH scan remote tree ({} files): {:.2}s", plan.files.len(), t.elapsed().as_secs_f64());

            let dst = temp_dir("bench-dst");
            let t = Instant::now();
            download_tree(&sftp, &remote, &dst.to_string_lossy(), |_| {}).await.unwrap();
            eprintln!("BENCH download tree: {:.2}s", t.elapsed().as_secs_f64());
            assert!(snapshot(&src) == snapshot(&dst), "目录往返后内容不一致");

            let big = src.join("big.bin");
            let size = 100 * 1024 * 1024;
            std::fs::write(&big, bytes(size, 1)).unwrap();
            let remote_big = format!("{base}/big.bin");
            let t = Instant::now();
            let mut f = sftp.create(remote_big.as_str()).await.unwrap();
            stream_to_remote(&big.to_string_lossy(), &mut f, &remote_big, |_| {}).await.unwrap();
            f.shutdown().await.unwrap();
            let secs = t.elapsed().as_secs_f64();
            eprintln!("BENCH upload 100MB: {secs:.2}s ({:.1} MB/s)", 100.0 / secs);

            let got = dst.join("big.bin");
            let t = Instant::now();
            download_large(&sftp, &remote_big, &got, None, size as u64, |_| {}).await.unwrap();
            let secs = t.elapsed().as_secs_f64();
            eprintln!("BENCH download 100MB: {secs:.2}s ({:.1} MB/s)", 100.0 / secs);
            assert!(files_equal(&big, &got));

            exec(&h, &format!("rm -rf -- '{base}'")).await;
            std::fs::remove_dir_all(&src).unwrap();
            std::fs::remove_dir_all(&dst).unwrap();
        }
    }

    /// 本机自带的 OpenSSH sftp-server（macOS 的 /usr/libexec/sftp-server）经管道接上：真实的服务端、真实的文件系统，
    /// 不要 Docker。测符号链接、权限这类要看服务端真实行为的。找不到 sftp-server 的机器上这些测试直接跳过。
    mod local_server {
        use super::super::{create_remote_dir_all, download_file_to, download_files, download_tree, list_file_sizes, list_remote_dir, upload_file_to, upload_tree};
        use crate::events::Events;
        use russh_sftp::client::SftpSession;
        use std::os::unix::fs::PermissionsExt;
        use std::path::{Path, PathBuf};

        const SERVERS: [&str; 3] = ["/usr/libexec/sftp-server", "/usr/lib/openssh/sftp-server", "/usr/lib/sftp-server"];

        /// 会话和服务端进程（drop 时结束它）。
        async fn serve() -> Option<(SftpSession, tokio::process::Child)> {
            serve_with_files(None).await
        }

        /// `open_files`：服务端进程最多开这么多文件描述符（ulimit -n）。它通告的句柄上限跟着这个数走（少 5 个），
        /// 不设的话是跑测试的这个 shell 的上限，从 256 到一百多万都有。
        async fn serve_with_files(open_files: Option<u32>) -> Option<(SftpSession, tokio::process::Child)> {
            let server = SERVERS.iter().find(|path| Path::new(path).exists())?;
            let mut command = match open_files {
                Some(limit) => {
                    let mut shell = tokio::process::Command::new("/bin/sh");
                    shell.args(["-c", &format!("ulimit -n {limit} && exec {server}")]);
                    shell
                }
                None => tokio::process::Command::new(server),
            };
            let mut child = command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .ok()?;
            let stream = tokio::io::join(child.stdout.take()?, child.stdin.take()?);
            Some((SftpSession::new(stream).await.ok()?, child))
        }

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("sshl-local-sftp-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::canonicalize(&dir).unwrap()
        }

        fn text(path: &Path) -> String {
            path.to_string_lossy().into_owned()
        }

        /// 新建文件夹：建不出来（没写权限、同名的是文件）要报错，界面才会弹「新建文件夹失败」；
        /// 以前错误一律吞掉，返回成功，对话框关了、文件夹却没有。已有的目录照 mkdir -p 不算错。
        #[tokio::test]
        async fn creating_a_remote_folder_reports_why_it_failed() {
            let Some((sftp, _server)) = serve().await else { return };
            let root = temp_dir("mkdir");
            create_remote_dir_all(&sftp, &text(&root.join("a/b"))).await.expect("一级级建出来");
            assert!(root.join("a/b").is_dir());
            create_remote_dir_all(&sftp, &text(&root.join("a/b"))).await.expect("已有的目录不算错");

            std::fs::write(root.join("file"), b"x").unwrap();
            let err = create_remote_dir_all(&sftp, &text(&root.join("file"))).await.expect_err("同名的是文件");
            assert!(err.to_string().contains("file"), "{err}");

            let locked = root.join("locked");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            let denied = create_remote_dir_all(&sftp, &text(&locked.join("new"))).await;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            if unsafe { libc::geteuid() } != 0 {
                let err = denied.expect_err("没有写权限");
                assert!(err.to_string().to_lowercase().contains("permission"), "{err}");
                assert!(!locked.join("new").exists());
            }
            std::fs::remove_dir_all(&root).unwrap();
        }

        /// 磁盘页的「这一层的文件」：指向大文件的链接只算链接自己（同 du），不按目标的大小排进最大的文件里；
        /// 指向目录的链接也是这一层的一项（不是子目录），子目录不列。
        #[tokio::test]
        async fn folder_file_sizes_count_a_symlink_as_itself() {
            let Some((sftp, _server)) = serve().await else { return };
            let root = temp_dir("sizes");
            std::fs::create_dir(root.join("sub")).unwrap();
            std::fs::write(root.join("big.bin"), vec![0u8; 300_000]).unwrap();
            std::os::unix::fs::symlink("big.bin", root.join("link")).unwrap();
            std::os::unix::fs::symlink("sub", root.join("to-sub")).unwrap();
            let mut files = list_file_sizes(&sftp, &text(&root)).await.unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            files.sort();
            assert_eq!(files, [("big.bin".to_string(), 300_000), ("link".to_string(), 7), ("to-sub".to_string(), 3)]);
        }

        /// 一个目录里放上各种不是普通文件的东西：指向文件的链接（传它指向的内容）、指向目录的链接、坏链接、命名管道。
        fn odd_tree(root: &Path) {
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("a.txt"), b"alpha").unwrap();
            std::fs::write(root.join("sub/b.txt"), b"beta").unwrap();
            std::os::unix::fs::symlink("a.txt", root.join("link-file")).unwrap();
            std::os::unix::fs::symlink("sub", root.join("link-dir")).unwrap();
            // 指回自己上一层：跟进去的话没完没了
            std::os::unix::fs::symlink("..", root.join("sub/up")).unwrap();
            std::os::unix::fs::symlink("missing", root.join("broken")).unwrap();
            let fifo = std::ffi::CString::new(text(&root.join("fifo"))).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        }

        /// 传完的目录里有什么：(相对路径, 内容)，只有普通文件和目录（目录内容为空）。
        fn contents(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
            let mut out = Vec::new();
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    if meta.is_dir() {
                        out.push((name, None));
                        stack.push(path);
                    } else {
                        assert!(meta.is_file(), "{name} 不是普通文件");
                        out.push((name, Some(std::fs::read(&path).unwrap())));
                    }
                }
            }
            out.sort();
            out
        }

        /// 最多等 5 秒。卡在打开命名管道上（读的一方一直等写的人）时，自己当一回写的人放开它再报超时：
        /// 不然卡住的阻塞线程让测试的运行时一直退不出去。
        async fn bounded<T>(fifo: &Path, transfer: impl std::future::Future<Output = T>) -> Result<T, tokio::time::error::Elapsed> {
            let done = tokio::time::timeout(std::time::Duration::from_secs(5), transfer).await;
            if done.is_err() {
                let writer = std::fs::OpenOptions::new().read(true).write(true).open(fifo).unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(writer);
            }
            done
        }

        fn expected() -> Vec<(String, Option<Vec<u8>>)> {
            vec![
                ("a.txt".into(), Some(b"alpha".to_vec())),
                ("link-file".into(), Some(b"alpha".to_vec())),
                ("sub".into(), None),
                ("sub/b.txt".into(), Some(b"beta".to_vec())),
            ]
        }

        /// 下载的文件夹里有指向目录的链接、坏链接、命名管道：普通文件（含链接指向的文件）照下，别的跳过，
        /// 不是整个下载失败（读目录报 EISDIR、打不开坏链接）或卡住（服务端打开管道一直等写的人）。
        #[tokio::test]
        async fn downloading_a_folder_skips_what_is_not_a_regular_file() {
            let Some((sftp, _server)) = serve().await else { return };
            let root = temp_dir("download-odd");
            odd_tree(&root.join("src"));
            let done = bounded(&root.join("src/fifo"), download_tree(&sftp, &text(&root.join("src")), &text(&root.join("dst")), |_| {})).await;
            done.expect("下载卡住了").expect("下载失败");
            assert_eq!(contents(&root.join("dst")), expected());
            std::fs::remove_dir_all(&root).unwrap();
        }

        /// 同时开着的文件超过 128 个：OpenSSH 的句柄是 4 字节的序号，第 129 个是 `00 00 00 80`，不是合法的 UTF-8。
        /// russh-sftp 原来把句柄当文字存，这几个字节被换成了别的，再发回去服务器不认，读、关都答 Failure
        /// （vendor/README.md 的 russh-sftp 补丁一）。
        #[test]
        fn more_than_128_files_can_be_open_at_once() {
            super::writing_many_files(async {
                use tokio::io::AsyncWriteExt;
                let Some((sftp, _server)) = serve_with_files(Some(256)).await else { return };
                let root = temp_dir("handles");
                let mut open = Vec::new();
                for i in 0..200 {
                    let path = root.join(format!("f{i}"));
                    std::fs::write(&path, format!("file {i}")).unwrap();
                    open.push(sftp.open(text(&path)).await.unwrap());
                }
                for (i, file) in open.iter().enumerate() {
                    let got = file.read_at(0, 100).await.unwrap_or_else(|e| panic!("同时开着的第 {} 个文件读不了：{e}", i + 1));
                    assert_eq!(got, Some(format!("file {i}").into_bytes()));
                }
                for (i, mut file) in open.into_iter().enumerate() {
                    file.shutdown().await.unwrap_or_else(|e| panic!("同时开着的第 {} 个文件关不掉：{e}", i + 1));
                }
                std::fs::remove_dir_all(&root).unwrap();
            })
        }

        /// 几百个文件的目录（OpenSSH 一批给 100 项，要好几批）：READDIR 几个一起发，列出来的一项不多、一项不少。
        /// 列完的目录句柄真的关了：连着列的次数比服务器给的句柄上限还多，照样列得出来。
        #[test]
        fn a_large_folder_is_listed_completely_and_its_handle_is_closed() {
            super::writing_many_files(async {
                let Some((sftp, _server)) = serve_with_files(Some(64)).await else { return };
                let root = temp_dir("large-dir");
                for i in 0..450 {
                    std::fs::write(root.join(format!("f{i:03}")), b"x").unwrap();
                }
                std::fs::create_dir(root.join("sub")).unwrap();
                let mut names: Vec<(String, bool)> = list_remote_dir(&sftp, text(&root)).await.unwrap().into_iter().map(|(name, is_dir, ..)| (name, is_dir)).collect();
                names.sort();
                let mut want: Vec<(String, bool)> = (0..450).map(|i| (format!("f{i:03}"), false)).collect();
                want.push(("sub".into(), true));
                assert_eq!(names, want);

                let handles = sftp.limits().and_then(|limits| limits.open_handles).expect("OpenSSH 通告句柄上限");
                assert!(handles < 64, "前提：服务端的句柄上限是照 ulimit 来的（{handles}）");
                for round in 0..2 * handles + 20 {
                    let listed = list_remote_dir(&sftp, text(&root.join("sub"))).await.unwrap_or_else(|e| panic!("第 {} 次列目录：{e}", round + 1));
                    assert!(listed.is_empty());
                }
                std::fs::remove_dir_all(&root).unwrap();
            })
        }

        /// 一个文件夹里几百个小文件（空的、几个字节的、几十 KB 的、正好一块的、几块的）从真的 sftp-server 下下来：
        /// 同时传的个数跟着它通告的句柄上限走，每个文件一轮读回来，下完逐个字节一样、不留临时文件。
        #[test]
        fn a_folder_of_small_files_downloads_intact() {
            super::writing_many_files(async {
                let Some((sftp, _server)) = serve().await else { return };
                let root = temp_dir("small-files");
                let chunk = super::super::TRANSFER_CHUNK;
                let odd = [0, 1, chunk - 1, chunk, chunk + 1, 64 * 1024, 64 * 1024 + 1, 2 * chunk + 3, 600 * 1024];
                for i in 0..300usize {
                    let dir = root.join(format!("src/d{}/s{}", i % 3, i % 7));
                    std::fs::create_dir_all(&dir).unwrap();
                    let len = if i % 30 == 0 { odd[i / 30 % odd.len()] } else { (i * 7919) % 16384 };
                    std::fs::write(dir.join(format!("f{i}.bin")), (0..len).map(|b| ((b * 31 + i) % 251) as u8).collect::<Vec<u8>>()).unwrap();
                }
                download_tree(&sftp, &text(&root.join("src")), &text(&root.join("dst")), |_| {}).await.expect("下载失败");
                let (src, dst) = (contents(&root.join("src")), contents(&root.join("dst")));
                assert_eq!(src.len(), dst.len());
                assert!(src == dst, "下下来的和服务器上的不一样");
                std::fs::remove_dir_all(&root).unwrap();
            })
        }

        /// 多选的一批里混着下不了的东西（没了的、没权限读的、命名管道、指向目录的链接、坏链接）：下得了的都下下来
        /// （含指向文件的链接），下不了的各说各的原因，不卡在命名管道上，也不为它们丢下别的。
        #[test]
        fn a_batch_of_files_reports_what_the_server_would_not_give() {
            super::writing_many_files(async {
                let Some((sftp, _server)) = serve().await else { return };
                let root = temp_dir("batch");
                let (src, dst) = (root.join("src"), root.join("dst"));
                odd_tree(&src);
                std::fs::write(src.join("secret"), b"x").unwrap();
                std::fs::set_permissions(src.join("secret"), std::fs::Permissions::from_mode(0o000)).unwrap();
                let mut names: Vec<String> = ["a.txt", "link-file", "fifo", "broken", "link-dir", "sub", "missing", "secret"].map(String::from).to_vec();
                for i in 0..150usize {
                    std::fs::write(src.join(format!("f{i}")), vec![b'a' + (i % 26) as u8; (i * 7919) % 16384]).unwrap();
                    names.push(format!("f{i}"));
                }
                let files = names.iter().map(|name| (text(&src.join(name)), dst.join(name))).collect();
                let done = bounded(&src.join("fifo"), download_files(&sftp, || false, files, |_| {})).await;
                let mut failed = done.expect("卡住了").expect("整批失败了");
                failed.sort_by(|a, b| a.remote_path.cmp(&b.remote_path));
                let reason = |name: &str| failed.iter().find(|file| file.remote_path == text(&src.join(name))).map(|file| file.reason.as_str());
                for name in ["fifo", "link-dir", "sub"] {
                    assert!(reason(name).is_some_and(|reason| reason.contains("不是普通文件")), "{name}: {:?}", reason(name));
                }
                for name in ["broken", "missing"] {
                    assert!(reason(name).is_some_and(|reason| reason.contains("No such file")), "{name}: {:?}", reason(name));
                }
                let root_user = unsafe { libc::geteuid() } == 0;
                if !root_user {
                    assert!(reason("secret").is_some_and(|reason| reason.to_lowercase().contains("permission")), "{:?}", reason("secret"));
                }
                assert_eq!(failed.len(), if root_user { 5 } else { 6 }, "{failed:?}");

                let got = contents(&dst);
                assert_eq!(got.len(), if root_user { 153 } else { 152 }, "不留临时文件、不多不少");
                for (name, data) in &got {
                    assert!(data.as_deref() == Some(std::fs::read(src.join(name)).unwrap().as_slice()), "{name}");
                }
                std::fs::set_permissions(src.join("secret"), std::fs::Permissions::from_mode(0o600)).unwrap();
                std::fs::remove_dir_all(&root).unwrap();
            })
        }

        /// 一批文件下到一半点了停止，一次又一次：在途的那些等回复回来、各自关了句柄才算停下，服务器上不留开着的文件，
        /// 这边记的已开句柄数也都减回去。停的次数乘上同时在传的个数是服务器句柄上限的四倍：漏关的话（在途的直接丢掉，
        /// 或者只 drop、不等 CLOSE 的回复）之后一个文件都打不开，只能重连。
        #[test]
        fn stopping_a_batch_again_and_again_leaves_no_file_open() {
            super::writing_many_files(async {
                use super::super::{cancellable, download_concurrency, AppError};
                use std::sync::atomic::{AtomicBool, Ordering};
                use std::sync::Arc;
                let Some((sftp, _server)) = serve_with_files(Some(64)).await else { return };
                let handles = sftp.limits().and_then(|limits| limits.open_handles).expect("OpenSSH 通告句柄上限") as usize;
                let at_once = download_concurrency(&sftp);
                assert!(handles < 64 && at_once >= 8, "前提：句柄上限是照 ulimit 来的（{handles}），同时传好几个（{at_once}）");
                let root = temp_dir("stops");
                let src = root.join("src");
                std::fs::create_dir(&src).unwrap();
                let names: Vec<String> = (0..400).map(|i| format!("f{i:03}")).collect();
                for (i, name) in names.iter().enumerate() {
                    std::fs::write(src.join(name), vec![b'a' + (i % 26) as u8; 100 + i]).unwrap();
                }
                let files = |dst: &Path| names.iter().map(|name| (text(&src.join(name)), dst.join(name))).collect::<Vec<_>>();

                let rounds = 4 * handles / at_once + 1;
                for round in 1..=rounds {
                    let dst = root.join(format!("stopped-{round}"));
                    std::fs::create_dir(&dst).unwrap();
                    let (stop, over) = (Arc::new(AtomicBool::new(false)), AtomicBool::new(false));
                    let (result, ()) = tokio::join!(
                        async {
                            let result = cancellable(stop.clone(), download_files(&sftp, || false, files(&dst), |_| {})).await;
                            over.store(true, Ordering::Relaxed);
                            result
                        },
                        // 第一个文件一落盘就叫停：这时候正有 at_once 个在途
                        async {
                            while !over.load(Ordering::Relaxed) && std::fs::read_dir(&dst).unwrap().next().is_none() {
                                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                            }
                            stop.store(true, Ordering::Relaxed);
                        },
                    );
                    assert!(matches!(result, Err(AppError::Cancelled)), "第 {round} 次没停在半路：{result:?}");
                    let landed = contents(&dst);
                    assert!(!landed.is_empty() && landed.len() < names.len(), "第 {round} 次停下时落了 {} 个", landed.len());
                    for (name, data) in &landed {
                        assert!(names.contains(name), "第 {round} 次留下了 {name}");
                        assert!(data.as_deref() == Some(std::fs::read(src.join(name)).unwrap().as_slice()), "第 {round} 次的 {name} 不完整");
                    }
                }

                let dst = root.join("after");
                let failed = download_files(&sftp, || false, files(&dst), |_| {}).await.expect("整批失败了");
                assert!(failed.is_empty(), "停了 {rounds} 次以后有 {} 个文件下不了：{:?}", failed.len(), failed.first());
                assert!(contents(&dst) == contents(&src), "下下来的和服务器上的不一样");
                std::fs::remove_dir_all(&root).unwrap();
            })
        }

        /// 单独传一个命名管道（或指向它的链接）：先看类型，直接报「不是普通文件」，不去打开。以前上传时本机打开管道一直等写的人，
        /// 停止开关只在两块数据之间看、打断不了，点「停止」、关标签都没用，后面排着的全卡住，服务器上还留着 `.sshl-part`；
        /// 下载时 sftp-server 卡在打开上，整个 SFTP 会话等到 60 秒停滞超时。指向普通文件的链接照传它指向的内容。
        #[tokio::test]
        async fn a_single_transfer_refuses_what_is_not_a_regular_file() {
            let Some((sftp, _server)) = serve().await else { return };
            let root = temp_dir("single-odd");
            let (src, up, down) = (root.join("src"), root.join("up"), root.join("down"));
            odd_tree(&src);
            std::os::unix::fs::symlink("fifo", src.join("link-fifo")).unwrap();
            std::fs::create_dir(&up).unwrap();
            let fifo = src.join("fifo");
            let events = Events::none();
            for name in ["fifo", "link-fifo"] {
                let (from, to) = (text(&src.join(name)), text(&up.join(name)));
                let uploaded = bounded(&fifo, upload_file_to(&events, &sftp, "s", &from, &to, &to)).await.expect("上传卡住了");
                let error = uploaded.expect_err("命名管道不能传").to_string();
                assert!(error.contains("不是普通文件"), "{name}: {error}");
                let downloaded = bounded(&fifo, download_file_to(&events, &sftp, "s", from, text(&down.join(name)))).await.expect("下载卡住了");
                let error = downloaded.expect_err("命名管道不能传").to_string();
                assert!(error.contains("不是普通文件"), "{name}: {error}");
            }
            assert_eq!(std::fs::read_dir(&up).unwrap().count(), 0, "服务器上没留下 .sshl-part");
            assert!(!down.exists() || std::fs::read_dir(&down).unwrap().count() == 0, "本机没留下东西");

            let (from, to) = (text(&src.join("link-file")), text(&up.join("link-file")));
            upload_file_to(&events, &sftp, "s", &from, &to, &to).await.expect("指向普通文件的链接照传");
            download_file_to(&events, &sftp, "s", from, text(&down.join("link-file"))).await.expect("指向普通文件的链接照下");
            assert_eq!(std::fs::read(up.join("link-file")).unwrap(), b"alpha");
            assert_eq!(std::fs::read(down.join("link-file")).unwrap(), b"alpha");
            std::fs::remove_dir_all(&root).unwrap();
        }

        /// 上传的文件夹里有同样的东西：同下载，普通文件（含链接指向的文件）照传，别的跳过。
        #[tokio::test]
        async fn uploading_a_folder_skips_what_is_not_a_regular_file() {
            let Some((sftp, _server)) = serve().await else { return };
            let root = temp_dir("upload-odd");
            odd_tree(&root.join("src"));
            let done = bounded(&root.join("src/fifo"), upload_tree(&sftp, &text(&root.join("src")), &text(&root.join("dst")), |_| {})).await;
            done.expect("上传卡住了").expect("上传失败");
            assert_eq!(contents(&root.join("dst")), expected());
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// 小文件多的下载要多久。本机的 sshd 前面加一条只加延迟的链路（见 `test_sshd`），不用 Docker：
    /// `SSHL_SFTP_BENCH=1 cargo test -p sshl-core --release --lib bench_small_files -- --ignored --nocapture`
    /// 往返延迟默认量 0 / 50 / 200 毫秒，`SSHL_BENCH_RTT=50,200` 可以改。
    mod small_files {
        use super::super::{download_file_to, download_files, download_tree, new_sftp};
        use crate::events::Events;
        use crate::sftp_stall::Sftp;
        use crate::test_sshd::{local_sshd, slow_link, LocalSshd};
        use std::path::Path;
        use std::time::{Duration, Instant};

        fn text(path: &Path) -> String {
            path.to_string_lossy().into_owned()
        }

        fn bytes(len: usize, seed: usize) -> Vec<u8> {
            (0..len).map(|i| ((i * 31 + seed) % 251) as u8).collect()
        }

        async fn sftp_over(sshd: &LocalSshd, port: u16) -> Sftp {
            let channel = sshd.login(port).await.channel_open_session().await.unwrap();
            channel.request_subsystem(true, "sftp").await.unwrap();
            new_sftp(channel).await.unwrap()
        }

        /// 文件夹：300 个目录、3000 个 0–16KB 的文件；一批文件：同一个目录里的 100 个，一个一个下（单个文件走的路）和并着下（多选走的路）。
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "需要 SSHL_SFTP_BENCH=1"]
        async fn bench_small_files() {
            if std::env::var("SSHL_SFTP_BENCH").is_err() {
                return;
            }
            let sshd = local_sshd("Subsystem sftp internal-sftp");
            let (tree, flat) = (sshd.dir.join("tree"), sshd.dir.join("flat"));
            let mut n = 0usize;
            for top in 0..10 {
                for sub in 0..30 {
                    let dir = tree.join(format!("d{top}/s{sub}"));
                    std::fs::create_dir_all(&dir).unwrap();
                    for f in 0..10 {
                        std::fs::write(dir.join(format!("f{f}.txt")), bytes((n * 7919) % 16384, n)).unwrap();
                        n += 1;
                    }
                }
            }
            std::fs::create_dir_all(&flat).unwrap();
            for f in 0..100 {
                std::fs::write(flat.join(format!("f{f}.txt")), bytes((f * 7919) % 16384, f)).unwrap();
            }
            let rtts = std::env::var("SSHL_BENCH_RTT").unwrap_or_else(|_| "0,50,200".into());
            let events = Events::none();
            for rtt in rtts.split(',').map(|ms| ms.trim().parse::<u64>().unwrap()) {
                let link = slow_link(sshd.port, Duration::from_millis(rtt)).await;
                let sftp = sftp_over(&sshd, if rtt == 0 { sshd.port } else { link.port }).await;

                let to = sshd.dir.join(format!("tree-{rtt}"));
                let started = Instant::now();
                download_tree(&sftp, &text(&tree), &text(&to), |_| {}).await.unwrap();
                let secs = started.elapsed().as_secs_f64();
                eprintln!("BENCH rtt {rtt:>3}ms  folder, {n} files: {secs:>6.2}s  ({:.0} files/s)", n as f64 / secs);

                let to = sshd.dir.join(format!("flat-{rtt}"));
                let started = Instant::now();
                for f in 0..100 {
                    let name = format!("f{f}.txt");
                    download_file_to(&events, &sftp, "s", text(&flat.join(&name)), text(&to.join(&name))).await.unwrap();
                }
                let secs = started.elapsed().as_secs_f64();
                eprintln!("BENCH rtt {rtt:>3}ms  100 files one by one: {secs:>6.2}s  ({:.0} files/s)", 100.0 / secs);

                let to = sshd.dir.join(format!("batch-{rtt}"));
                let files = (0..100).map(|f| format!("f{f}.txt")).map(|name| (text(&flat.join(&name)), to.join(&name))).collect();
                let started = Instant::now();
                let failed = download_files(&sftp, || false, files, |_| {}).await.unwrap();
                let secs = started.elapsed().as_secs_f64();
                assert!(failed.is_empty(), "{failed:?}");
                eprintln!("BENCH rtt {rtt:>3}ms  100 files as one batch: {secs:>6.2}s  ({:.0} files/s)", 100.0 / secs);
            }
        }
    }
}
