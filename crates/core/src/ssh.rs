// SSH backend — russh client.
// SshSession owns: Handle (shared with SFTP), the shell's outbound sender.
// The shell pump task owns only the Channel; shell 输出的原始字节直接交给 TerminalSink
// （界面的终端线程，由 libghostty-vt 解析），这里不解码、不缓冲。

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::future::{AbortHandle, Abortable};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Mutex};

use crate::auto_auth;
use crate::config_store::{load_secret, AuthKind};
use crate::error::{AppError, AppResult};
use crate::known_hosts::{self, HostKeyCheck, Verdict};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct ConnectionDetails {
    /// 保存的连接 id；临时连接为 None。用来取已保存的密码，也是「填充密码」的依据。
    pub id: Option<String>,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub passphrase: Option<String>,
    pub auth: AuthKind,
    /// PTY 按终端区的真实网格开：不带尺寸时 shell 先按 80 列画提示符 / MOTD，终端出来后再重排，一连上就跳一下。
    pub cols: u32,
    pub rows: u32,
}

/// 登录凭据。
#[derive(Debug, Clone, Copy)]
pub enum Credentials<'a> {
    Password(&'a str),
    /// 私钥：路径或 PEM 内容。
    Key { key: &'a str, passphrase: Option<&'a str> },
    /// 免密：见 [`auto_auth`]。
    Auto,
}

/// 终端通道的输出去处。
pub trait TerminalSink: Send + Sync + 'static {
    /// shell 输出的原始字节（stdout、stderr 按到达顺序都在这里）。解析完要用 [`ShellHandle::ack`] 确认。
    fn data(&self, bytes: &[u8]);
    /// 通道结束：远端退出 / 断开、本地关闭。只调一次。
    fn closed(&self, code: Option<u32>, reason: String);
}

pub(crate) enum Outbound {
    Data(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    /// 终端线程确认已解析的原始字节数。
    Ack(u32),
    Close,
}

/// 往终端通道写的一端：键盘输入、终端应答、改尺寸、流控确认。全是同步的（无界队列），
/// 终端线程直接持有它，按键不经过任何异步查找。会话结束后发送静默丢弃。
#[derive(Clone)]
pub struct ShellHandle(mpsc::UnboundedSender<Outbound>);

/// 对应 [`ShellHandle`] 的接收端，交给 [`connect`]。连接前写入的会排队，连上后按序发出。
pub struct ShellReceiver(mpsc::UnboundedReceiver<Outbound>);

impl ShellReceiver {
    /// 本机终端（[`crate::local_shell`]）在自己的线程上同步收；写端全没了返回 None。
    pub(crate) fn blocking_recv(&mut self) -> Option<Outbound> {
        self.0.blocking_recv()
    }

    /// 测试用：终端线程到现在为止一共确认了多少字节（别的消息顺带丢掉）。
    #[cfg(feature = "test-support")]
    pub fn acked_for_tests(&mut self) -> u64 {
        let mut acked = 0;
        while let Ok(message) = self.0.try_recv() {
            if let Outbound::Ack(bytes) = message {
                acked += u64::from(bytes);
            }
        }
        acked
    }
}

pub fn shell_channel() -> (ShellHandle, ShellReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    (ShellHandle(tx), ShellReceiver(rx))
}

impl ShellHandle {
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.0.send(Outbound::Data(bytes.into()));
    }

    pub fn resize(&self, cols: u32, rows: u32) {
        let _ = self.0.send(Outbound::Resize { cols, rows });
    }

    /// 终端线程解析完的原始字节数，用来补终端通道的 SSH 窗口（见 TerminalWindow）。
    pub fn ack(&self, bytes: u32) {
        let _ = self.0.send(Outbound::Ack(bytes));
    }

    pub fn close(&self) {
        let _ = self.0.send(Outbound::Close);
    }
}

pub struct SshSession {
    // Identity fields retained for diagnostics/logging; not all are read yet.
    #[allow(dead_code)]
    pub id: String,
    #[allow(dead_code)]
    pub host: String,
    #[allow(dead_code)]
    pub username: String,
    /// 所属保存连接的 id。fill_password 用它从加密库解密密码并直接写入通道 —— 密码全程不经过界面。
    pub connection_id: Option<String>,
    /// host:port:user —— 预热池据此跳过已有会话的主机（见 AppState::active_warm_keys）。
    pub warm_key: String,
    /// Shared SSH handle（shell / SFTP / exec 共用）。认证之后用到的 is_closed、channel_open_session、
    /// disconnect 都是 &self、各等各的通道确认，不加锁：加锁会把同一会话上的开通道串行化。
    pub handle: Arc<russh::client::Handle<ClientHandler>>,
    /// Cached SFTP session — reused across file ops to avoid sshd MaxSessions exhaustion.
    /// 通道卡死 / 关闭后不再复用（见 sftp_for）。
    pub sftp: Mutex<Option<Arc<crate::sftp_stall::Sftp>>>,
    /// Lazily loaded uid→username map (from /etc/passwd).
    pub passwd_cache: Mutex<Option<Arc<HashMap<u32, String>>>>,
    /// Lazily loaded gid→groupname map (from /etc/group).
    pub group_cache: Mutex<Option<Arc<HashMap<u32, String>>>>,
    /// 终端切换了用户（su / sudo -i）后，文件管理以该用户身份运行：SFTP 换成以他身份起的
    /// sftp-server，删除 / chmod / chown 也以他身份执行。None = SSH 登录用户。
    pub elevation: Mutex<Option<Arc<crate::terminal_user::Elevation>>>,
    /// 文件管理的身份换了几次（file_switch_user 拿着 sftp、elevation 两把锁时加一）：sftp_for 打开会话要好几秒，
    /// 放进缓存前看它变没变，换之前的身份的会话不放进去。
    pub identity_generation: AtomicU64,
    /// 服务器最后一次发来东西的时刻：探活开不出通道时看连接是不是还在收数据（见 [`alive_or_busy`]）。
    heard: Heard,
    /// 量往返延迟（见 [`latency`]）：同一时刻只量一次。
    round_trip: RoundTrip,
    shell: ShellHandle,
}

impl SshSession {
    /// 测试用：只有 SSH 连接、没有终端的会话（文件管理的命令只用到 handle、缓存和身份）。
    #[cfg(test)]
    pub(crate) fn for_test(handle: Arc<russh::client::Handle<ClientHandler>>, username: &str) -> Self {
        Self {
            id: "test".into(),
            host: String::new(),
            username: username.into(),
            connection_id: None,
            warm_key: String::new(),
            handle,
            sftp: Mutex::new(None),
            passwd_cache: Mutex::new(None),
            group_cache: Mutex::new(None),
            elevation: Mutex::new(None),
            identity_generation: AtomicU64::new(0),
            heard: Heard::default(),
            round_trip: RoundTrip::default(),
            shell: shell_channel().0,
        }
    }
}

/// 服务器最后一次发来东西（这条连接上读到任何字节：终端输出、传输的数据和确认、keepalive 的回复）的时刻。
#[derive(Clone, Default)]
pub struct Heard(Arc<std::sync::Mutex<Option<tokio::time::Instant>>>);

impl Heard {
    fn mark(&self) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tokio::time::Instant::now());
    }

    /// `at` 之后收到过东西。
    fn since(&self, at: tokio::time::Instant) -> bool {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some_and(|last| last >= at)
    }
}

/// 包在 SSH 连接的 TCP 外面，读到字节就记一下（[`Heard`]）。
struct HeardStream<S> {
    inner: S,
    heard: Heard,
}

impl<S: AsyncRead + Unpin> AsyncRead for HeardStream<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.heard.mark();
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for HeardStream<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[std::io::IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) fn warm_key(host: &str, port: u16, username: &str) -> String {
    format!("{}:{}:{}", host, port, username)
}

/// 连接上各通道（SFTP / exec）默认的 SSH 接收窗口。SFTP 下载吞吐上限 ≈ 窗口 / RTT：russh 默认 2MB
/// 在 50ms RTT 下约 40MB/s，8MB 约 160MB/s。终端通道不用它（单独开 TERMINAL_WINDOW 的手动窗口），
/// 刷屏时的积压不跟着变大。
pub(crate) const CONNECTION_WINDOW: u32 = 8 * 1024 * 1024;

/// 加密算法的先后：AES-256-GCM 排第一（russh 默认 ChaCha20-Poly1305 第一，其余照它）。Apple 芯片有 AES 指令，
/// `.cargo/config.toml` 打开了 aes / polyval 的硬件实现：本机 1 GiB 实测读通道、SFTP 下载 / 上传都是 ChaCha20-Poly1305 的
/// 2.5–3.5 倍，CPU 不到一半（poly1305 没有硬件实现，ChaCha20-Poly1305 卡在 ~290 MB/s）。服务器不支持 GCM 时照旧往后挑。
const CIPHERS: &[russh::cipher::Name] = &[
    russh::cipher::AES_256_GCM,
    russh::cipher::CHACHA20_POLY1305,
    russh::cipher::AES_256_CTR,
    russh::cipher::AES_192_CTR,
    russh::cipher::AES_128_CTR,
];

/// `recorded`：known_hosts 里这台主机记过的密钥类型，握手时排在前面（见 [`host_key_algorithms`]）。
fn russh_config(recorded: &[String]) -> Arc<russh::client::Config> {
    Arc::new(russh::client::Config {
        window_size: CONNECTION_WINDOW,
        inactivity_timeout: Some(Duration::from_secs(600)),
        keepalive_interval: Some(Duration::from_secs(10)),
        keepalive_max: 1,
        preferred: russh::Preferred { key: host_key_algorithms(recorded).into(), cipher: CIPHERS.into(), ..Default::default() },
        ..Default::default()
    })
}

/// 握手时主机密钥算法的先后：这台主机记过的类型在前（同 OpenSSH），其余照 russh 默认的顺序。服务器按我们的顺序挑它有的第一种，
/// 所以记录里只有 ecdsa / rsa 的老主机拿到的还是记过的那把，不会因为默认先要 ed25519 而被当成密钥变了。
fn host_key_algorithms(recorded: &[String]) -> Vec<russh_keys::key::Name> {
    let mut algorithms = russh::Preferred::DEFAULT.key.to_vec();
    algorithms.sort_by_key(|name| !known_hosts::records_algorithm(recorded, name.0));
    algorithms
}

fn is_transient_connect_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::WouldBlock
    ) || matches!(error.raw_os_error(), Some(51 | 60 | 61 | 64 | 65))
}

async fn connect_tcp(addr: &str) -> AppResult<TcpStream> {
    const ATTEMPTS: u64 = 4;
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

    for attempt in 1..=ATTEMPTS {
        let connect_result =
            match tokio::time::timeout(ATTEMPT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(result) => result,
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    // 报给用户的是最后一次的错误：写明一共试了几次，不然看着像只等了 5 秒（实际约 22 秒）
                    format!("connect timed out ({ATTEMPTS} attempts, {}s each)", ATTEMPT_TIMEOUT.as_secs()),
                )),
            };

        match connect_result {
            Ok(tcp) => return Ok(tcp),
            Err(error) if is_transient_connect_error(&error) && attempt < ATTEMPTS => {
                let delay = Duration::from_millis(400 * attempt);
                tracing::warn!(
                    "tcp connect {addr} transient {error}; retry {attempt}/{ATTEMPTS} in {}ms",
                    delay.as_millis()
                );
                tokio::time::sleep(delay).await;
            }
            Err(error) => {
                return Err(AppError::Ssh(format!("tcp connect {addr}: {error}")));
            }
        }
    }

    unreachable!("TCP retry loop always returns")
}

/// 开终端（shell）通道：russh 补丁的手动窗口模式，初始窗口 TERMINAL_WINDOW，之后只按
/// TerminalWindow 的记账补。只有终端通道这样开；SFTP / exec / 探活仍走连接默认窗口、自动补。
async fn open_terminal_channel(
    handle: &russh::client::Handle<ClientHandler>,
    timeout: Duration,
) -> AppResult<russh::Channel<russh::client::Msg>> {
    if handle.is_closed() {
        return Err(AppError::Ssh("ssh transport is closed".into()));
    }

    match tokio::time::timeout(timeout, handle.channel_open_session_manual_window(TERMINAL_WINDOW)).await {
        Ok(Ok(channel)) => Ok(channel),
        Ok(Err(error)) => Err(AppError::Ssh(format!("open channel: {error}"))),
        Err(_) => Err(AppError::Ssh(format!(
            "open channel timed out after {}s",
            timeout.as_secs()
        ))),
    }
}

/// 握手、认证好的一条连接。
pub(crate) struct Connected {
    pub handle: Arc<russh::client::Handle<ClientHandler>>,
    pub heard: Heard,
}

/// TCP + SSH handshake + auth. Returns the russh Handle wrapped in Arc so it can be shared
/// between the shell pump, SFTP channel, and warm pool. 只有认证要 &mut，在这里就做完了。
pub(crate) async fn handshake(
    host: &str,
    port: u16,
    username: &str,
    credentials: Credentials<'_>,
    host_key: HostKeyCheck,
) -> AppResult<Connected> {
    let (mut handle, heard) = connect_heard(host, port, host_key).await?;
    authenticate(&mut handle, host, port, username, credentials).await?;
    Ok(Connected { handle: Arc::new(handle), heard })
}

/// 测试用：只要连接。
#[cfg(test)]
pub(crate) async fn do_handshake(
    host: &str,
    port: u16,
    username: &str,
    credentials: Credentials<'_>,
    host_key: HostKeyCheck,
) -> AppResult<Arc<russh::client::Handle<ClientHandler>>> {
    handshake(host, port, username, credentials, host_key).await.map(|connected| connected.handle)
}

/// 私钥路径可以写成 `~/.ssh/id_ed25519`（界面里这样存，短，换台机器也能用）。
pub(crate) fn expand_home(path: &str) -> std::path::PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => std::path::PathBuf::from(path),
    }
}

/// TCP + SSH 握手（含主机密钥核对），还没认证。
#[cfg(test)]
pub(crate) async fn connect_unauthenticated(
    host: &str,
    port: u16,
    host_key: HostKeyCheck,
) -> AppResult<russh::client::Handle<ClientHandler>> {
    connect_heard(host, port, host_key).await.map(|(handle, _)| handle)
}

/// TCP + SSH 握手（含主机密钥核对），还没认证；带上记着服务器什么时候发来过东西的 [`Heard`]。
async fn connect_heard(
    host: &str,
    port: u16,
    host_key: HostKeyCheck,
) -> AppResult<(russh::client::Handle<ClientHandler>, Heard)> {
    let addr = format!("{}:{}", host, port);
    let tcp = connect_tcp(&addr).await?;
    tcp.set_nodelay(true).ok();
    let heard = Heard::default();
    let tcp = HeardStream { inner: tcp, heard: heard.clone() };

    let rejected = Arc::new(std::sync::Mutex::new(None));
    let recorded = known_hosts::recorded_types(host, port, &host_key.ours, host_key.openssh.as_deref());
    let handler = ClientHandler { host: host.to_string(), port, host_key, rejected: rejected.clone() };
    let handle = russh::client::connect_stream(russh_config(&recorded), tcp, handler)
        .await
        .map_err(|e| match rejected.lock().unwrap().take() {
            Some(HostKeyRejection::Declined) => AppError::HostKeyDeclined,
            Some(HostKeyRejection::Revoked(revoked)) => AppError::HostKeyRevoked(revoked),
            Some(HostKeyRejection::Untrusted { changed: true }) => AppError::Ssh(format!("host key for {addr} changed")),
            Some(HostKeyRejection::Untrusted { changed: false }) => AppError::Ssh(format!("host key for {addr} not trusted yet")),
            None => AppError::Ssh(format!("ssh handshake: {e}")),
        })?;
    Ok((handle, heard))
}

async fn authenticate(
    handle: &mut russh::client::Handle<ClientHandler>,
    host: &str,
    port: u16,
    username: &str,
    credentials: Credentials<'_>,
) -> AppResult<()> {
    let authed = match credentials {
        Credentials::Key { key: pk, passphrase } => {
            // 用户可能传路径或 PEM 内容。PEM 以 "-----BEGIN" 开头，否则按路径读文件。
            let pem = if pk.trim_start().starts_with("-----BEGIN") {
                pk.to_string()
            } else {
                tokio::fs::read_to_string(expand_home(pk))
                    .await
                    .map_err(|e| AppError::Ssh(format!("read key file {pk}: {e}")))?
            };
            let key = russh_keys::decode_secret_key(&pem, passphrase)
                .map_err(|e| AppError::Ssh(format!("decode key: {e}")))?;
            handle
                .authenticate_publickey(username, Arc::new(key))
                .await
                .map_err(|e| AppError::Ssh(format!("pubkey auth: {e}")))?
        }
        Credentials::Password(pw) => handle
            .authenticate_password(username, pw)
            .await
            .map_err(|e| AppError::Ssh(format!("password auth: {e}")))?,
        Credentials::Auto => {
            auto_auth::authenticate(handle, host, port, username).await?;
            true
        }
    };
    if !authed {
        return Err(AppError::Ssh("authentication rejected".into()));
    }
    Ok(())
}

pub struct ClientHandler {
    host: String,
    port: u16,
    host_key: HostKeyCheck,
    /// 主机密钥没过的原因，握手失败后 do_handshake 据此报错。
    rejected: Arc<std::sync::Mutex<Option<HostKeyRejection>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostKeyRejection {
    /// 用户在确认框里拒绝了。
    Declined,
    /// known_hosts 里吊销了这把密钥：没问、没记。
    Revoked(known_hosts::RevokedHostKey),
    /// 没人可问（后台预热）。
    Untrusted { changed: bool },
}

#[async_trait::async_trait]
impl russh::client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh_keys::key::PublicKey,
    ) -> Result<bool, Self::Error> {
        let verdict = known_hosts::verdict(&self.host, self.port, server_public_key, &self.host_key.ours, self.host_key.openssh.as_deref());
        let changed = match verdict {
            Verdict::Known => return Ok(true),
            // 吊销了的密钥不问用户（问了他也可能点「信任」，记下来就成了认识的），也不记；后台预热一样
            Verdict::Revoked(file) => {
                tracing::warn!("host key for {}:{} is revoked in {}", self.host, self.port, file.display());
                let revoked = known_hosts::revoked(&self.host, self.port, server_public_key, file);
                *self.rejected.lock().unwrap() = Some(HostKeyRejection::Revoked(revoked));
                return Ok(false);
            }
            Verdict::Changed => true,
            Verdict::Unknown => false,
        };
        if changed {
            tracing::warn!("host key for {}:{} differs from the recorded one", self.host, self.port);
        }
        let Some(prompt) = self.host_key.prompt.clone() else {
            *self.rejected.lock().unwrap() = Some(HostKeyRejection::Untrusted { changed });
            return Ok(false);
        };
        if !prompt(known_hosts::question(&self.host, self.port, server_public_key, changed)).await {
            *self.rejected.lock().unwrap() = Some(HostKeyRejection::Declined);
            return Ok(false);
        }
        if let Err(error) = known_hosts::trust(&self.host, self.port, server_public_key, &self.host_key.ours) {
            tracing::warn!("remember host key for {}:{}: {error}", self.host, self.port);
        }
        Ok(true)
    }
}

/// 连接并打开终端：先为界面开好 shell 写端（[`shell_channel`]）和输出去处，连上后终端线程直接收发。
/// 返回会话 id。`attempt_id` 用于 [`cancel_connect`]。
pub async fn connect(
    state: &AppState,
    details: ConnectionDetails,
    attempt_id: &str,
    shell: ShellHandle,
    shell_rx: ShellReceiver,
    sink: Arc<dyn TerminalSink>,
    host_key: HostKeyCheck,
) -> AppResult<String> {
    let session_id = uuid::Uuid::new_v4().to_string();
    let (abort_handle, abort_registration) = AbortHandle::new_pair();
    let target = format!("{}:{}", details.host, details.port);

    tracing::info!("ssh connect start attempt={attempt_id} target={target}");
    state.pending_insert(attempt_id.to_string(), abort_handle).await;
    let result = Abortable::new(
        connect_session(state, details, session_id.clone(), shell, shell_rx, sink, host_key),
        abort_registration,
    )
    .await;
    state.pending_remove(attempt_id).await;

    match result {
        Ok(result) => {
            match &result {
                Ok(_) => tracing::info!("ssh connect success attempt={attempt_id} target={target}"),
                Err(error) => {
                    tracing::warn!("ssh connect failed attempt={attempt_id} target={target}: {error}")
                }
            }
            result.map(|()| session_id)
        }
        Err(_) => {
            tracing::info!("ssh connect cancelled attempt={attempt_id} target={target}");
            if let Some(session) = state.remove(&session_id).await {
                session.shell.close();
            }
            Err(AppError::Other("connection cancelled".into()))
        }
    }
}

async fn connect_session(
    state: &AppState,
    details: ConnectionDetails,
    session_id: String,
    shell: ShellHandle,
    shell_rx: ShellReceiver,
    sink: Arc<dyn TerminalSink>,
    host_key: HostKeyCheck,
) -> AppResult<()> {
    let password = details.password.clone().or_else(|| {
        details.id.as_deref().and_then(|cid| load_secret(cid, "password"))
    });
    let passphrase = details.passphrase.clone().or_else(|| {
        details.id.as_deref().and_then(|cid| load_secret(cid, "passphrase"))
    });
    let credentials = match details.auth {
        AuthKind::Password => Credentials::Password(
            password.as_deref().ok_or_else(|| AppError::Ssh("no password provided".into()))?,
        ),
        AuthKind::Key => Credentials::Key {
            key: details.private_key.as_deref().ok_or_else(|| AppError::Ssh("no private key provided".into()))?,
            passphrase: passphrase.as_deref(),
        },
        AuthKind::Auto => Credentials::Auto,
    };

    let key = warm_key(&details.host, details.port, &details.username);
    let (mut connected, used_warm_connection) = if let Some(warm) = state.warm_take(&key).await {
        (Connected { handle: warm.handle, heard: warm.heard }, true)
    } else {
        (
            handshake(
                &details.host,
                details.port,
                &details.username,
                credentials,
                host_key.clone(),
            )
            .await?,
            false,
        )
    };

    let channel = match open_terminal_channel(&connected.handle, Duration::from_secs(2)).await {
        Ok(channel) => channel,
        Err(error) if used_warm_connection => {
            tracing::warn!("prewarmed connection {key} is stale ({error}); reconnecting");
            connected = handshake(
                &details.host,
                details.port,
                &details.username,
                credentials,
                host_key,
            )
            .await?;
            open_terminal_channel(&connected.handle, Duration::from_secs(5)).await?
        }
        Err(error) => return Err(error),
    };
    channel.request_pty(false, "xterm-256color", details.cols, details.rows, 0, 0, &[]).await
        .map_err(|e| AppError::Ssh(format!("request pty: {e}")))?;
    channel.request_shell(false).await
        .map_err(|e| AppError::Ssh(format!("request shell: {e}")))?;

    let session = Arc::new(SshSession {
        id: session_id.clone(),
        host: details.host.clone(),
        username: details.username.clone(),
        connection_id: details.id.clone(),
        warm_key: key,
        handle: connected.handle,
        sftp: Mutex::new(None),
        passwd_cache: Mutex::new(None),
        elevation: Mutex::new(None),
        identity_generation: AtomicU64::new(0),
        group_cache: Mutex::new(None),
        heard: connected.heard,
        round_trip: RoundTrip::default(),
        shell,
    });

    state.insert(session_id.clone(), session.clone()).await;

    let sessions = state.sessions.clone();
    tokio::spawn(async move {
        run_channel(sessions, session_id, session, channel, shell_rx.0, sink).await;
    });
    Ok(())
}

pub async fn cancel_connect(state: &AppState, attempt_id: &str) -> bool {
    let cancelled = state.pending_abort(attempt_id).await;
    tracing::info!("ssh cancel attempt={attempt_id} matched={cancelled}");
    cancelled
}

async fn validate_session(session: &SshSession) -> bool {
    if session.handle.is_closed() {
        return false;
    }
    let handle = session.handle.clone();
    // 单独跑：等不到就先下结论，通道晚些开出来时照样关掉（不然在服务器上一直占着一个会话名额）
    let open = tokio::spawn(async move {
        match handle.channel_open_session().await {
            Ok(channel) => {
                let _ = channel.close().await;
                true
            }
            Err(error) => {
                let transport_open = !handle.is_closed();
                if transport_open {
                    tracing::warn!("session probe rejected by live server: {error}");
                }
                transport_open
            }
        }
    });
    alive_or_busy(async { open.await.unwrap_or(false) }, &session.heard).await && !session.handle.is_closed()
}

/// 探活等多久开出通道。
const PROBE_WAIT: Duration = Duration::from_secs(2);

/// 探活的结论。`open`：开一个通道再关掉，开出来就是活的。[`PROBE_WAIT`] 内没开出来时，看这段时间里服务器发没发来过东西：
/// 大文件上传 / 下载、终端刷屏时，开通道的请求和回复排在几 MB 数据后面，慢的链路上要好几秒——连接是好的，
/// 以前照样当成断了：会话被移除、整条连接断开，终端里跑着的程序跟着被挂断，传输失败。
/// 服务器一声不出（睡眠醒来后连接早就没了）才算断了。
async fn alive_or_busy(open: impl std::future::Future<Output = bool>, heard: &Heard) -> bool {
    let started = tokio::time::Instant::now();
    match tokio::time::timeout(PROBE_WAIT, open).await {
        Ok(alive) => alive,
        Err(_) => heard.since(started),
    }
}

/// 会话还活着吗（2s 内能在连接上开出通道）。死了就从会话表移除并关掉终端通道。
/// 往返延迟（标签栏显示）：开一个会话通道再关掉，正好一个来回。5 秒没回来算超时（None）。
pub async fn latency(state: &AppState, session_id: &str) -> Option<Duration> {
    let session = state.get(session_id).await?;
    session.round_trip.measure(&session.handle, ROUND_TRIP_WAIT).await
}

/// 往返延迟最多等多久，没回来算超时。
const ROUND_TRIP_WAIT: Duration = Duration::from_secs(5);

/// 一个会话的往返延迟测量：同一时刻只量一次。开通道在单独的任务里一直等到有结果，等的人超时走了也一样，
/// 晚开出来的通道照样关掉（同探活）；上一次还没回来时再量，不另开通道，等它那次的结果。
/// 不这样的话慢链路上（大文件传输时开通道排在几 MB 数据后面）每 5 秒丢下一个开了没人关的通道——russh 送不出确认就不管了，
/// `Channel` 也没有 Drop——很快用满服务器的会话名额（OpenSSH 默认 MaxSessions 10），之后重开 SFTP、跑命令全报 open failed。
#[derive(Default)]
pub(crate) struct RoundTrip(std::sync::Mutex<Option<Measuring>>);

/// 正在量（或量完了）的那一次。
struct Measuring {
    task: tokio::task::JoinHandle<()>,
    /// 开出来了是往返时间；开不出来时任务不发就退出（等的人拿到 None）。
    result: tokio::sync::watch::Receiver<Option<Duration>>,
}

impl RoundTrip {
    /// 最多等 `wait`，没回来算超时（None）。
    async fn measure<H>(&self, handle: &Arc<russh::client::Handle<H>>, wait: Duration) -> Option<Duration>
    where
        H: russh::client::Handler + Send + 'static,
    {
        if handle.is_closed() {
            return None;
        }
        let mut result = {
            let mut measuring = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match measuring.as_ref().filter(|measuring| !measuring.task.is_finished()) {
                Some(measuring) => measuring.result.clone(),
                None => {
                    let (sender, result) = tokio::sync::watch::channel(None);
                    let handle = handle.clone();
                    let task = tokio::spawn(async move {
                        let started = std::time::Instant::now();
                        let Ok(channel) = handle.channel_open_session().await else { return };
                        let elapsed = started.elapsed();
                        let _ = channel.close().await;
                        let _ = sender.send(Some(elapsed));
                    });
                    *measuring = Some(Measuring { task, result: result.clone() });
                    result
                }
            }
        };
        tokio::time::timeout(wait, result.changed()).await.ok()?.ok()?;
        let rtt = *result.borrow();
        rtt
    }
}

pub async fn validate(state: &AppState, session_id: &str) -> bool {
    let Some(session) = state.get(session_id).await else {
        return false;
    };

    if validate_session(&session).await {
        return true;
    }

    tracing::warn!("discarding stale ssh session {session_id}");
    if let Some(stale) = state.remove(session_id).await {
        stale.shell.close();
    }
    false
}

async fn run_channel(
    sessions: Arc<Mutex<HashMap<String, Arc<SshSession>>>>,
    session_id: String,
    session: Arc<SshSession>,
    mut channel: russh::Channel<russh::client::Msg>,
    mut out_rx: mpsc::UnboundedReceiver<Outbound>,
    sink: Arc<dyn TerminalSink>,
) {
    let mut exit_code: Option<u32> = None;
    let exit_reason: String;
    let mut window = TerminalWindow::default();
    loop {
        tokio::select! {
            // 先处理写端：刷屏时按键（^C）不能排在一长串输出后面。
            biased;
            cmd = out_rx.recv() => {
                match cmd {
                    Some(Outbound::Data(bytes)) => {
                        if let Err(e) = channel.data(&bytes[..]).await {
                            tracing::warn!("ssh write failed: {e}");
                            exit_reason = format!("write_error: {e}");
                            break;
                        }
                    }
                    Some(Outbound::Resize { cols, rows }) => {
                        if let Err(e) = channel.window_change(cols, rows, 0, 0).await {
                            tracing::warn!("ssh resize failed: {e}");
                        }
                    }
                    Some(Outbound::Ack(bytes)) => {
                        if let Some(grant) = window.acked(bytes) {
                            let _ = channel.grant_window(grant).await;
                        }
                    }
                    Some(Outbound::Close) => {
                        exit_reason = "client_close".into();
                        break;
                    }
                    None => {
                        exit_reason = "outbound_closed".into();
                        break;
                    }
                }
            }
            msg = channel.wait() => {
                match msg {
                    Some(russh::ChannelMsg::Data { data })
                    | Some(russh::ChannelMsg::ExtendedData { data, ext: _ }) => {
                        window.emitted(data.len() as u32);
                        sink.data(&data);
                    }
                    Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                        // do NOT break on exit_status alone — server may keep channel open for cleanup
                        exit_code = Some(exit_status);
                    }
                    Some(russh::ChannelMsg::Eof) => {
                        exit_reason = "server_eof".into();
                        break;
                    }
                    Some(russh::ChannelMsg::Close) => {
                        exit_reason = "server_close".into();
                        break;
                    }
                    None => {
                        exit_reason = "channel_stream_end".into();
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = session.handle.disconnect(russh::Disconnect::ByApplication, "client closed", "en").await;
    // 退出路径（含 server EOF / exit 命令）也要从会话表移除，否则死 session
    // 连同 Arc handle、缓存的 SFTP / passwd / group map 永久泄漏。主动 disconnect 已先 remove 过，这里是幂等的。
    sessions.lock().await.remove(&session_id);
    sink.closed(exit_code, exit_reason);
}

pub async fn disconnect(state: &AppState, session_id: &str) {
    if let Some(session) = state.remove(session_id).await {
        session.shell.close();
    }
}

/// 把该会话所属连接保存的密码解密后写入 SSH 通道并自动回车提交（用于 sudo / su 等提示）。
/// `kind` 选择填哪一份：None/"password" = 连接主密码；"acct:<账号>" = 该连接下保存的账号密码
/// （同一台服务器常有多个账号）。界面仅在终端出现密码提示时才显示按钮，不会误填。
/// 密码全程留在后端，不经过界面。无对应密码时返回错误。
pub async fn fill_password(state: &AppState, session_id: &str, kind: Option<String>) -> AppResult<()> {
    let session = state.get(session_id).await
        .ok_or_else(|| AppError::SessionNotFound(session_id.to_string()))?;
    let cid = session.connection_id.clone()
        .ok_or_else(|| AppError::Ssh(crate::tr!("当前连接未保存，无密码可填充").into()))?;
    let kind = kind.unwrap_or_else(|| "password".into());
    let password = load_secret(&cid, &kind)
        .ok_or_else(|| AppError::Ssh(crate::tr!("未找到对应的已保存密码").into()))?;
    let mut bytes = password.into_bytes();
    bytes.push(b'\r');
    session.shell.write(bytes);
    Ok(())
}

/// 终端通道的 SSH 接收窗口上限：服务端最多比终端线程已解析完的多发这么多。
/// 刷屏时积压在 russh 队列和终端线程里的、^C 之后还要滚完的尾巴都以它为界。
/// 交互输出远小于它，打字 / vim 不会因为没确认而停下。
pub(crate) const TERMINAL_WINDOW: u32 = 2 * 1024 * 1024;
/// 攒够这么多再补窗口，免得每个小包都发一次 WINDOW_ADJUST。
const GRANT_BATCH: u32 = 64 * 1024;

/// 终端通道的窗口记账（russh 补丁的手动窗口模式，见 vendor/README.md）。服务端还能发的量 =
/// TERMINAL_WINDOW − 已收到但还没补回的字节：交给 TerminalSink 的字节，等终端线程解析完 ack 才算消费。
/// 确认量按「已交出未确认」封顶：重复确认不会把窗口撑大。
#[derive(Default)]
struct TerminalWindow {
    unacked: u64,
    ungranted: u32,
}

impl TerminalWindow {
    /// 交给终端线程、等确认的字节。
    fn emitted(&mut self, raw: u32) {
        self.unacked += u64::from(raw);
    }

    /// 终端线程确认。返回此刻该补的窗口。
    fn acked(&mut self, bytes: u32) -> Option<u32> {
        let bytes = u64::from(bytes).min(self.unacked);
        self.unacked -= bytes;
        self.consumed(bytes as u32)
    }

    fn consumed(&mut self, bytes: u32) -> Option<u32> {
        self.ungranted = self.ungranted.saturating_add(bytes);
        (self.ungranted >= GRANT_BATCH).then(|| std::mem::take(&mut self.ungranted))
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_home, host_key_algorithms, is_transient_connect_error, TerminalWindow, GRANT_BATCH, TERMINAL_WINDOW};

    /// AES-256-GCM 排第一（Apple 芯片上它快三倍，见 `CIPHERS`），其余照 russh 的默认，一个不少。
    #[test]
    fn prefers_aes_gcm() {
        use std::collections::HashSet;
        let config = super::russh_config(&[]);
        let ours = &config.preferred.cipher;
        assert_eq!(ours[0], russh::cipher::AES_256_GCM);
        let default = &russh::Preferred::DEFAULT.cipher;
        assert_eq!(ours.len(), default.len());
        assert_eq!(ours.iter().collect::<HashSet<_>>(), default.iter().collect::<HashSet<_>>());
    }

    /// `.cargo/config.toml` 给 aarch64 打开了 aes、polyval、chacha20 的硬件实现。设了 RUSTFLAGS 环境变量（整个盖掉那里的设置）、
    /// 或者 target 名对不上时这里失败：AES-GCM 会悄悄退回慢七倍的纯软件实现。
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn crypto_uses_the_cpu_instructions() {
        let cfgs = [("aes_armv8", cfg!(aes_armv8)), ("polyval_armv8", cfg!(polyval_armv8)), ("chacha20_force_neon", cfg!(chacha20_force_neon))];
        let missing: Vec<_> = cfgs.iter().filter(|(_, on)| !on).map(|(name, _)| *name).collect();
        assert!(missing.is_empty(), "没打开：{missing:?}");
    }

    /// 切到已开的标签时探活（开一个通道）。大文件传输时开通道的请求 / 回复排在几 MB 数据后面，慢的链路上 2 秒开不出来：
    /// 这期间服务器一直在发东西，连接是好的，不能当成断了——以前当成断了，整条连接被断开，终端里跑着的程序跟着被挂断、传输失败。
    /// 2 秒里服务器什么都没发（睡眠醒来后连接早就没了）才算断了。
    #[tokio::test(start_paused = true)]
    async fn a_busy_connection_is_not_mistaken_for_a_dead_one() {
        use super::{alive_or_busy, Heard, PROBE_WAIT};
        // 开出来了：活的
        assert!(alive_or_busy(async { true }, &Heard::default()).await);
        // 一直开不出来，但服务器在发数据（传输中）：活的
        let heard = Heard::default();
        let feeding = heard.clone();
        let feeder = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                feeding.mark();
            }
        });
        assert!(alive_or_busy(std::future::pending(), &heard).await, "传输中的连接被当成断了");
        feeder.abort();
        // 一直开不出来、服务器也不出声：断了。之前收到过东西不算（探活开始之前的）
        let quiet = Heard::default();
        quiet.mark();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let started = tokio::time::Instant::now();
        assert!(!alive_or_busy(std::future::pending(), &quiet).await);
        assert!(started.elapsed() >= PROBE_WAIT, "等满再下结论");
    }

    /// 进程内的 SSH 服务端（不要 Docker）：谁都能登录；开通道要等 `delay` 才答应，数着开了几个、关了几个。
    struct SlowServer {
        delay: Duration,
        opened: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        closed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl russh::server::Handler for SlowServer {
        type Error = russh::Error;

        async fn auth_none(&mut self, _user: &str) -> Result<russh::server::Auth, Self::Error> {
            Ok(russh::server::Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            _channel: russh::Channel<russh::server::Msg>,
            _session: &mut russh::server::Session,
        ) -> Result<bool, Self::Error> {
            self.opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(true)
        }

        async fn channel_close(&mut self, _channel: russh::ChannelId, _session: &mut russh::server::Session) -> Result<(), Self::Error> {
            self.closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    struct AnyHost;

    #[async_trait::async_trait]
    impl russh::client::Handler for AnyHost {
        type Error = russh::Error;

        async fn check_server_key(&mut self, _key: &russh_keys::key::PublicKey) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    /// 标签栏的往返延迟每 5 秒量一次（开一个通道再关掉）。慢链路上（大文件传输时开通道排在几 MB 数据后面）5 秒开不出来：
    /// 以前等的人一走，晚开出来的通道没人关，服务器上一直占着一个会话名额，每 5 秒漏一个，很快用满 MaxSessions（OpenSSH 默认 10），
    /// 之后 SFTP、跑命令全报 open failed。晚开出来的照样要关掉；上一次还没回来时也不另开一个，等它那次的结果。
    #[tokio::test]
    async fn a_slow_round_trip_never_leaves_channels_open() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        const DELAY: Duration = Duration::from_millis(600);
        let (opened, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let server = SlowServer { delay: DELAY, opened: opened.clone(), closed: closed.clone() };
        let config = Arc::new(russh::server::Config {
            keys: vec![russh_keys::key::KeyPair::generate_ed25519().unwrap()],
            auth_rejection_time: Duration::ZERO,
            ..Default::default()
        });
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let _server = tokio::spawn(russh::server::run_stream(config, theirs, server));
        let mut handle = russh::client::connect_stream(Arc::new(russh::client::Config::default()), ours, AnyHost).await.unwrap();
        assert!(handle.authenticate_none("me").await.unwrap());
        let handle = Arc::new(handle);
        let settle = |count: &Arc<AtomicUsize>, want: usize| {
            let count = count.clone();
            async move {
                let deadline = tokio::time::Instant::now() + 3 * DELAY;
                while count.load(Ordering::SeqCst) < want && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                count.load(Ordering::SeqCst)
            }
        };

        let round_trip = super::RoundTrip::default();
        assert_eq!(round_trip.measure(&handle, Duration::from_millis(100)).await, None, "等不到就算超时");
        assert_eq!(settle(&closed, 1).await, 1, "等的人走了以后才开出来的通道也关掉了");

        // 上一次还没回来时再量：不另开通道，等它那次的结果
        assert_eq!(round_trip.measure(&handle, Duration::from_millis(100)).await, None);
        let rtt = round_trip.measure(&handle, Duration::from_secs(5)).await.expect("等上一次的结果");
        assert!(rtt >= DELAY, "{rtt:?}");
        // 要是另开过一个，服务器答应完前一个就会接着处理它
        tokio::time::sleep(2 * DELAY).await;
        assert_eq!(opened.load(Ordering::SeqCst), 2, "上一次还没回来时没有另开通道");
        assert_eq!(closed.load(Ordering::SeqCst), 2);

        // 上一次量完了：下一次照常开一个新的
        assert!(round_trip.measure(&handle, Duration::from_secs(5)).await.is_some());
        assert_eq!(settle(&closed, 3).await, 3);
        assert_eq!(opened.load(Ordering::SeqCst), 3);
    }

    /// 连接上读到字节就记下（写出去的不算）：探活靠它知道服务器还在发东西。
    #[tokio::test]
    async fn the_connection_notes_when_the_server_last_sent_something() {
        use super::{Heard, HeardStream};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (ours, mut server) = tokio::io::duplex(64);
        let heard = Heard::default();
        let mut stream = HeardStream { inner: ours, heard: heard.clone() };
        let before = tokio::time::Instant::now();
        stream.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).await.unwrap();
        assert!(!heard.since(before), "自己发出去的不算");
        server.write_all(b"pong").await.unwrap();
        stream.read_exact(&mut buf).await.unwrap();
        assert!(heard.since(before));
    }

    #[test]
    fn recorded_host_key_types_are_asked_for_first() {
        let names = |recorded: &[&str]| -> Vec<&str> {
            let recorded: Vec<String> = recorded.iter().map(|s| s.to_string()).collect();
            host_key_algorithms(&recorded).iter().map(|name| name.0).collect()
        };
        let default = names(&[]);
        assert_eq!(default[0], "ssh-ed25519", "没记录时照 russh 默认的顺序");
        assert_eq!(names(&["ssh-ed25519"]), default);
        assert_eq!(names(&["ssh-rsa"])[..3], ["rsa-sha2-256", "rsa-sha2-512", "ssh-ed25519"]);
        assert_eq!(names(&["ecdsa-sha2-nistp521", "ssh-rsa"])[..3], ["ecdsa-sha2-nistp521", "rsa-sha2-256", "rsa-sha2-512"]);
        assert_eq!(names(&["ssh-rsa"]).len(), default.len(), "只调顺序，不增不减");
    }

    #[test]
    fn key_paths_may_start_from_home() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_home("~/.ssh/id_ed25519"), home.join(".ssh/id_ed25519"));
        assert_eq!(expand_home("/opt/keys/deploy"), std::path::PathBuf::from("/opt/keys/deploy"));
        assert_eq!(expand_home("~user/key"), std::path::PathBuf::from("~user/key"), "别人的家目录不展开");
    }
    use std::time::Duration;

    /// 服务端此刻还能在终端通道上发多少：初始窗口 + 已补 − 已收。
    struct Peer {
        window: TerminalWindow,
        received: u64,
        granted: u64,
    }

    impl Peer {
        fn new() -> Self {
            Peer { window: TerminalWindow::default(), received: 0, granted: 0 }
        }
        fn credit(&self) -> u64 {
            u64::from(TERMINAL_WINDOW) + self.granted - self.received
        }
        fn grant(&mut self, grant: Option<u32>) {
            self.granted += u64::from(grant.unwrap_or(0));
        }
    }

    #[test]
    fn emitted_output_waits_for_the_renderer_ack() {
        let mut peer = Peer::new();
        // 刷屏：终端线程不确认，服务端最多再发满一个窗口就停
        while peer.credit() > 0 {
            let n = peer.credit().min(32 * 1024);
            peer.received += n;
            peer.window.emitted(n as u32);
        }
        assert_eq!(peer.received, u64::from(TERMINAL_WINDOW));
        // 解析完 128KB → 补回 128KB
        let grant = peer.window.acked(128 * 1024);
        assert_eq!(grant, Some(128 * 1024));
        peer.grant(grant);
        assert_eq!(peer.credit(), 128 * 1024);
    }

    #[test]
    fn small_acks_are_batched_into_one_window_adjust() {
        let mut window = TerminalWindow::default();
        window.emitted(GRANT_BATCH);
        assert_eq!(window.acked(GRANT_BATCH / 2), None);
        assert_eq!(window.acked(GRANT_BATCH / 2), Some(GRANT_BATCH));
    }

    #[test]
    fn over_acks_cannot_grow_the_window() {
        // 多确认（重复、超量）时，补回去的总量不能超过真正交出去的。
        let mut peer = Peer::new();
        peer.received += 300 * 1024;
        peer.window.emitted(300 * 1024);
        let grant = peer.window.acked(u32::MAX);
        peer.grant(grant);
        let grant = peer.window.acked(200 * 1024);
        peer.grant(grant);
        assert_eq!(peer.granted, 300 * 1024);
        assert_eq!(peer.credit(), u64::from(TERMINAL_WINDOW));
    }

    #[test]
    fn terminal_window_stays_bounded_under_any_ack_pattern() {
        // 伪随机地交错：收数据、终端线程解析完确认、偶尔超量确认（u32::MAX）。
        // 超量确认之前交出的字节视作作废，之后不再确认。
        // 任何时刻：服务端余量 + 还会确认的字节 ≤ 终端窗口；算上作废的也不超过两个窗口。
        let mut peer = Peer::new();
        let (mut fresh, mut stale): (u64, u64) = (0, 0);
        let mut seed: u64 = 0x9e3779b97f4a7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for step in 0..20_000 {
            let r = next();
            match r % 4 {
                0 | 1 if peer.credit() > 0 => {
                    let n = ((r >> 8) % 40_000 + 1).min(peer.credit());
                    peer.received += n;
                    peer.window.emitted(n as u32);
                    fresh += n;
                }
                2 => {
                    let mut n = (r >> 8) % 200_000;
                    let old = n.min(stale);
                    stale -= old;
                    n = (n - old).min(fresh);
                    fresh -= n;
                    let grant = peer.window.acked(n as u32);
                    peer.grant(grant);
                }
                3 if r % 97 == 0 => {
                    stale += std::mem::take(&mut fresh);
                    let grant = peer.window.acked(u32::MAX);
                    peer.grant(grant);
                }
                _ => {}
            }
            assert!(peer.credit() + fresh <= u64::from(TERMINAL_WINDOW), "step {step}");
            assert!(peer.credit() + fresh + stale <= 2 * u64::from(TERMINAL_WINDOW), "step {step}");
        }
    }

    /// 真实 sshd 上的主机身份确认：第一次问、拒绝就不连；确认后记下，再连不问；密钥变了再问并标明「变了」。
    /// 任意 sshd 即可（认证在核对之后，这里不需要能登录；OpenSSH 9.8+ 要配 `PerSourcePenalties no`）：
    /// `SSHL_HOSTKEY_IT=127.0.0.1:2222 SSHL_HOSTKEY_IT_FP=SHA256:… cargo test --lib host_key_confirmation_against_real_sshd -- --ignored`
    #[tokio::test]
    #[ignore = "需要 SSHL_HOSTKEY_IT=host:port 指向任一 sshd"]
    async fn host_key_confirmation_against_real_sshd() {
        use crate::error::AppError;
        use crate::known_hosts::{HostKeyCheck, HostKeyQuestion};
        use std::sync::Arc;
        let Ok(target) = std::env::var("SSHL_HOSTKEY_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        let dir = std::env::temp_dir().join(format!("sshl-hostkey-it-{}", uuid::Uuid::new_v4()));
        let ours = dir.join("known_hosts");
        let asked: Arc<std::sync::Mutex<Vec<HostKeyQuestion>>> = Arc::default();
        let check = |answer: bool| {
            let asked = asked.clone();
            HostKeyCheck {
                ours: ours.clone(),
                openssh: None,
                prompt: Some(Arc::new(move |q| {
                    asked.lock().unwrap().push(q);
                    Box::pin(async move { answer })
                })),
            }
        };
        let handshake = |check| super::do_handshake(host, port, "nobody", super::Credentials::Password("x"), check);

        let declined = handshake(check(false)).await.err().unwrap();
        assert!(matches!(declined, AppError::HostKeyDeclined), "{declined}");
        assert!(!ours.exists(), "拒绝了不记");
        let first = asked.lock().unwrap().pop().unwrap();
        assert!(!first.changed);
        if let Ok(expected) = std::env::var("SSHL_HOSTKEY_IT_FP") {
            assert_eq!(first.fingerprint, expected, "指纹同 ssh-keygen -lf");
        }

        // 确认：握手继续（停在认证：nobody / 错密码），密钥记下
        let err = handshake(check(true)).await.err().unwrap();
        assert!(!matches!(err, AppError::HostKeyDeclined) && err.to_string().contains("auth"), "{err}");
        assert_eq!(asked.lock().unwrap().len(), 1);
        asked.lock().unwrap().clear();
        if let Err(e) = handshake(check(false)).await {
            assert!(!matches!(e, AppError::HostKeyDeclined), "已信任不该再问：{e}");
        }
        assert!(asked.lock().unwrap().is_empty());

        // 没人可问（后台预热）：未知主机直接不连
        let warm = HostKeyCheck { ours: dir.join("empty"), openssh: None, prompt: None };
        assert!(handshake(warm).await.err().unwrap().to_string().contains("not trusted yet"));

        // 记录里换成另一把同类型的密钥：问，且标明变了
        let recorded = std::fs::read_to_string(&ours).unwrap();
        let kind = recorded.split_whitespace().nth(1).unwrap().to_string();
        let other = match kind.as_str() {
            "ssh-ed25519" => russh_keys::key::KeyPair::generate_ed25519().unwrap(),
            other => panic!("测试服务器的主机密钥类型 {other}：本测试只造 ed25519"),
        };
        std::fs::remove_file(&ours).unwrap();
        crate::known_hosts::trust(host, port, &other.clone_public_key().unwrap(), &ours).unwrap();
        assert!(matches!(handshake(check(false)).await.err().unwrap(), AppError::HostKeyDeclined));
        assert!(asked.lock().unwrap().pop().unwrap().changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 进程内的 SSH 服务端，只握手（主机密钥核对在认证之前，这里不需要能登录）。
    struct HandshakeOnly;

    #[async_trait::async_trait]
    impl russh::server::Handler for HandshakeOnly {
        type Error = russh::Error;
    }

    /// 在本机随便一个端口上听，每个连接都拿 `key` 当主机密钥握手。返回端口。
    async fn serve_with_host_key(key: russh_keys::key::KeyPair) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = std::sync::Arc::new(russh::server::Config { keys: vec![key], auth_rejection_time: Duration::ZERO, ..Default::default() });
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(russh::server::run_stream(config.clone(), socket, HandshakeOnly));
            }
        });
        port
    }

    /// 整个握手走一遍（真的 TCP，进程内的服务端）：known_hosts 里 `@revoked` 了这把密钥就不连，用户在场也不问、什么都不记，
    /// 报 `HostKeyRevoked`（后台预热没人可问时也一样，不是「还没信任」）；用通配记着另一把是「变了」；通配记着这把直接连。
    #[tokio::test]
    async fn revoked_and_wildcard_host_keys_in_a_real_handshake() {
        use crate::error::AppError;
        use crate::known_hosts::{HostKeyCheck, HostKeyPrompt, HostKeyQuestion};
        use russh_keys::PublicKeyBase64;
        use std::sync::{Arc, Mutex};
        let server_key = russh_keys::key::KeyPair::generate_ed25519().unwrap();
        let public = server_key.clone_public_key().unwrap();
        let port = serve_with_host_key(server_key).await;
        let dir = std::env::temp_dir().join(format!("sshl-hostkey-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ours, openssh) = (dir.join("ours"), dir.join("openssh"));
        let asked: Arc<Mutex<Vec<HostKeyQuestion>>> = Arc::default();
        // 在场的用户什么都点「信任」：吊销的密钥根本不该问到他
        let check = |present: bool| {
            let asked = asked.clone();
            let prompt = present.then(|| -> HostKeyPrompt {
                Arc::new(move |question| {
                    asked.lock().unwrap().push(question);
                    Box::pin(async { true })
                })
            });
            HostKeyCheck { ours: ours.clone(), openssh: Some(openssh.clone()), prompt }
        };
        let connect = |check| super::connect_unauthenticated("127.0.0.1", port, check);
        let line = |hosts: &str, key: &russh_keys::key::PublicKey| format!("{hosts} ssh-ed25519 {}\n", key.public_key_base64());

        std::fs::write(&openssh, format!("@revoked {}", line("[127.0.0.*]:*", &public))).unwrap();
        for present in [true, false] {
            match connect(check(present)).await {
                Err(AppError::HostKeyRevoked(revoked)) => {
                    assert_eq!(revoked.file, openssh);
                    assert_eq!(revoked.fingerprint, format!("SHA256:{}", public.fingerprint()));
                }
                Err(other) => panic!("用户在场 = {present}：{other}"),
                Ok(_) => panic!("用户在场 = {present}：吊销的密钥连上了"),
            }
        }
        assert!(asked.lock().unwrap().is_empty(), "吊销的密钥不问");
        assert!(!ours.exists(), "吊销的密钥不记");

        // SSHL 自己那份里吊销的也一样，那份原样不动
        std::fs::write(&openssh, "").unwrap();
        let mine = format!("@revoked {}", line(&format!("[127.0.0.1]:{port}"), &public));
        std::fs::write(&ours, &mine).unwrap();
        assert!(matches!(connect(check(true)).await, Err(AppError::HostKeyRevoked(_))));
        assert!(asked.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&ours).unwrap(), mine);

        // 通配记着另一把：问，且标明「变了」
        std::fs::remove_file(&ours).unwrap();
        let other = russh_keys::key::KeyPair::generate_ed25519().unwrap().clone_public_key().unwrap();
        std::fs::write(&openssh, line("[127.0.0.*]:*", &other)).unwrap();
        assert!(connect(check(true)).await.is_ok());
        assert!(asked.lock().unwrap().pop().expect("问了").changed);
        // 通配记着的就是这把：不问，后台预热也能连
        std::fs::remove_file(&ours).unwrap();
        std::fs::write(&openssh, line("[127.0.0.*]:*", &public)).unwrap();
        assert!(connect(check(false)).await.is_ok());
        assert!(asked.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 真实 sshd 上量往返延迟：本机连接应在几毫秒内；连接断了是 None。
    /// `SSHL_AUTO_AUTH_IT=127.0.0.1:2222 SSHL_AUTO_AUTH_IT_USER=me SSHL_AUTO_AUTH_IT_KEY=/path/key cargo test --lib round_trip_against_real_sshd -- --ignored`
    #[tokio::test]
    #[ignore = "需要 SSHL_AUTO_AUTH_IT / _USER / _KEY 指向认可该私钥的 sshd"]
    async fn round_trip_against_real_sshd() {
        let (Ok(target), Ok(user), Ok(key)) =
            (std::env::var("SSHL_AUTO_AUTH_IT"), std::env::var("SSHL_AUTO_AUTH_IT_USER"), std::env::var("SSHL_AUTO_AUTH_IT_KEY"))
        else {
            return;
        };
        let (host, port) = target.split_once(':').unwrap();
        let handle = super::do_handshake(host, port.parse().unwrap(), &user, super::Credentials::Key { key: &key, passphrase: None }, super::HostKeyCheck::trust_any_for_tests())
            .await
            .unwrap();
        let round_trip = super::RoundTrip::default();
        let rtt = round_trip.measure(&handle, super::ROUND_TRIP_WAIT).await.expect("连着就量得到");
        assert!(rtt < Duration::from_secs(1), "{rtt:?}");
        handle.disconnect(russh::Disconnect::ByApplication, "", "").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(round_trip.measure(&handle, super::ROUND_TRIP_WAIT).await, None, "断了就没有");
    }

    /// 真实 sshd：终端通道不确认就停在一个窗口内，同连接的其他通道照常跑；确认后继续流动。
    /// 容器见 tests/fixtures-sudo.Dockerfile（以 alice 登录）：
    /// `SSHL_SFTP_IT=127.0.0.1:2233 cargo test --lib terminal_window_against_real_sshd -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "需要 SSHL_SFTP_IT=host:port 指向 sshd 测试容器"]
    async fn terminal_window_against_real_sshd() {
        use russh::ChannelMsg;
        let Ok(target) = std::env::var("SSHL_SFTP_IT") else { return };
        let (host, port) = target.split_once(':').unwrap();
        let h = super::do_handshake(host, port.parse().unwrap(), "alice", super::Credentials::Password("alicepw"), super::HostKeyCheck::trust_any_for_tests()).await.unwrap();
        let mut term = super::open_terminal_channel(&h, Duration::from_secs(5)).await.unwrap();
        term.request_pty(false, "xterm-256color", 120, 40, 0, 0, &[]).await.unwrap();
        term.request_shell(false).await.unwrap();
        term.data(&b"head -c 64M /dev/zero | tr '\\0' x\r"[..]).await.unwrap();

        // 读到不再有数据（服务端窗口耗尽）为止，一个字节都不确认
        async fn drain(term: &mut russh::Channel<russh::client::Msg>) -> u64 {
            let mut got = 0u64;
            while let Ok(msg) = tokio::time::timeout(Duration::from_millis(800), term.wait()).await {
                match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => got += data.len() as u64,
                    Some(_) => {}
                    None => panic!("终端通道被关闭"),
                }
            }
            got
        }
        let got = drain(&mut term).await;
        eprintln!("terminal received {got} bytes without acks (window {TERMINAL_WINDOW})");
        assert!(got > u64::from(TERMINAL_WINDOW) / 2, "刷屏应当先填满窗口，只收到 {got}");
        assert!(got <= u64::from(TERMINAL_WINDOW), "没确认却收到 {got} 字节，超出终端窗口");

        // 终端停着，同一连接上开通道、读 16MB 照常（russh 读循环没被挡住）
        let side = async {
            let mut ch = h.channel_open_session().await.unwrap();
            ch.exec(true, "head -c 16M /dev/zero").await.unwrap();
            let mut n = 0u64;
            while let Some(msg) = ch.wait().await {
                match msg {
                    ChannelMsg::Data { data } => n += data.len() as u64,
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            n
        };
        let side = tokio::time::timeout(Duration::from_secs(10), side).await.expect("同连接的其他通道被终端拖住了");
        assert_eq!(side, 16 * 1024 * 1024);

        // 按确认补窗口后继续流动，且仍不超过补回的量
        let mut window = TerminalWindow::default();
        window.emitted(got as u32);
        let grant = window.acked(got as u32).unwrap();
        term.grant_window(grant).await.unwrap();
        let more = drain(&mut term).await;
        assert!(more > 0 && more <= u64::from(grant), "补了 {grant}，又收到 {more}");

        term.data(&b"\x03exit\r"[..]).await.unwrap();
        let _ = term.grant_window(TERMINAL_WINDOW).await;
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    /// 只给一个测试用的本机 OpenSSH：macOS 自带的 /usr/sbin/sshd，以当前用户跑在 127.0.0.1 的空闲端口上，只认这次生成的私钥。
    /// `extra` 追加到 sshd_config。drop 时停掉 sshd、删掉临时目录。
    struct LocalSshd {
        port: u16,
        key: std::path::PathBuf,
        dir: std::path::PathBuf,
        child: std::process::Child,
    }

    impl Drop for LocalSshd {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn local_sshd(extra: &str) -> LocalSshd {
        use std::process::{Command, Stdio};
        let dir = std::env::temp_dir().join(format!("sshl-sshd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["host", "client"] {
            let ok = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(dir.join(name)).status().unwrap().success();
            assert!(ok, "ssh-keygen");
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let config = dir.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host}\nAuthorizedKeysFile {authorized}\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nUsePAM no\nStrictModes no\nPidFile none\nLogLevel ERROR\n{extra}\n",
                host = dir.join("host").display(),
                authorized = dir.join("client.pub").display(),
            ),
        )
        .unwrap();
        let child = Command::new("/usr/sbin/sshd").arg("-D").arg("-e").arg("-f").arg(&config).stdin(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let sshd = LocalSshd { port, key: dir.join("client"), dir, child };
        let started = std::time::Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed() < Duration::from_secs(5), "sshd 没起来");
            std::thread::sleep(Duration::from_millis(20));
        }
        sshd
    }

    /// 服务器发起的换密钥不能断开连接。OpenSSH 9.6 起握手时谈好 strict kex（防 Terrapin），之后换密钥的 KEXINIT 里不再带
    /// 那个标记（OpenSSH 的 PROTOCOL 1.10：标记只在第一次的 KEXINIT 里算数）。russh 0.45 把这当成违反 strict kex、断开连接：
    /// OpenSSH 用 chacha20-poly1305 时每 1 GiB 换一次，一条连接（终端、文件管理、系统页共用）累计收或发过 1 GiB 就掉线。
    /// 这里让服务器每 1MB 就换一次（`RekeyLimit 1M`），两种 AEAD 各收、发 4MB，内容逐字节比对。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rekey_started_by_openssh_keeps_the_connection() {
        for cipher in ["aes256-gcm@openssh.com", "chacha20-poly1305@openssh.com"] {
            transfer_across_rekeys(cipher).await;
        }
    }

    async fn transfer_across_rekeys(cipher: &str) {
        use russh::ChannelMsg;
        let sshd = local_sshd(&format!("RekeyLimit 1M\nCiphers {cipher}"));
        // 伪随机的内容：全是零的话，缓冲区串了、没拷全都看不出来
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let data: Vec<u8> = (0..4 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let sent = sshd.dir.join("sent");
        let back = sshd.dir.join("back");
        std::fs::write(&sent, &data).unwrap();
        let user = std::env::var("USER").unwrap();
        let key = sshd.key.to_string_lossy().into_owned();
        let h = super::do_handshake("127.0.0.1", sshd.port, &user, super::Credentials::Key { key: &key, passphrase: None }, crate::known_hosts::HostKeyCheck::trust_any_for_tests())
            .await
            .unwrap();

        // 收：服务器发出 4MB（换四次密钥）
        let mut ch = h.channel_open_session().await.unwrap();
        ch.exec(true, format!("cat {}", crate::shell_command::quote(&sent.to_string_lossy()))).await.unwrap();
        let mut got = Vec::new();
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => got.extend_from_slice(&data),
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        assert!(got == data, "{cipher}：收到 {} / {} 字节，内容不对或不全（不全就是换密钥时连接断了）", got.len(), data.len());

        // 发：往服务器写 4MB
        let mut ch = h.channel_open_session().await.unwrap();
        ch.exec(true, format!("cat > {}", crate::shell_command::quote(&back.to_string_lossy()))).await.unwrap();
        for block in data.chunks(32 * 1024) {
            ch.data(block).await.unwrap();
        }
        ch.eof().await.unwrap();
        while let Some(msg) = ch.wait().await {
            if let ChannelMsg::Close = msg {
                break;
            }
        }
        let written = std::fs::read(&back).unwrap();
        assert!(written == data, "{cipher}：服务器收到 {} / {} 字节，内容不对或不全", written.len(), data.len());
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    #[test]
    fn treats_macos_host_down_as_transient() {
        let error = std::io::Error::from_raw_os_error(64);
        assert!(is_transient_connect_error(&error));
    }
}
