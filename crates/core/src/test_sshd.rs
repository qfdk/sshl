//! 测试用的本机 OpenSSH，和一条带延迟的链路（只在测试里编）。不要 Docker：真实的 sshd、真实的 sftp-server。

use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

/// 只给一个测试用的本机 OpenSSH：macOS 自带的 /usr/sbin/sshd，以当前用户跑在 127.0.0.1 的空闲端口上，只认这次生成的私钥。
/// drop 时停掉 sshd、删掉临时目录。
pub(crate) struct LocalSshd {
    pub(crate) port: u16,
    pub(crate) key: PathBuf,
    pub(crate) dir: PathBuf,
    child: std::process::Child,
}

impl Drop for LocalSshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `extra` 追加到 sshd_config。
pub(crate) fn local_sshd(extra: &str) -> LocalSshd {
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

impl LocalSshd {
    /// 以当前用户登录，经 `port`（sshd 自己的，或它前面那条慢链路的）。
    pub(crate) async fn login(&self, port: u16) -> std::sync::Arc<russh::client::Handle<crate::ssh::ClientHandler>> {
        let user = std::env::var("USER").unwrap();
        let key = self.key.to_string_lossy().into_owned();
        let credentials = crate::ssh::Credentials::Key { key: &key, passphrase: None };
        crate::ssh::do_handshake("127.0.0.1", port, &user, credentials, crate::known_hosts::HostKeyCheck::trust_any_for_tests()).await.unwrap()
    }
}

/// 127.0.0.1 上的一条慢链路：连它的 `port` 就是连 `target`，两个方向的字节各晚半个 `rtt` 才到，一来一回正好一个 `rtt`。
/// 只加延迟、不限带宽（要等的字节先记在内存里）：量的是「等了几轮往返」。drop 时不再接新连接。
pub(crate) struct SlowLink {
    pub(crate) port: u16,
    accept: tokio::task::JoinHandle<()>,
}

impl Drop for SlowLink {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

pub(crate) async fn slow_link(target: u16, rtt: Duration) -> SlowLink {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accept = tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let Ok(far) = TcpStream::connect(("127.0.0.1", target)).await else { continue };
            let _ = (near.set_nodelay(true), far.set_nodelay(true));
            let ((near_read, near_write), (far_read, far_write)) = (near.into_split(), far.into_split());
            tokio::spawn(late(near_read, far_write, rtt / 2));
            tokio::spawn(late(far_read, near_write, rtt / 2));
        }
    });
    SlowLink { port, accept }
}

/// 一个方向：读到的每一段记下该交出去的时刻，到点了按原来的顺序写出去。
async fn late(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, delay: Duration) {
    let (queue, mut due) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
    let read = async move {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = from.read(&mut buf).await {
            if n == 0 || queue.send((tokio::time::Instant::now() + delay, buf[..n].to_vec())).is_err() {
                break;
            }
        }
    };
    let write = async move {
        while let Some((at, data)) = due.recv().await {
            tokio::time::sleep_until(at).await;
            if to.write_all(&data).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    };
    tokio::join!(read, write);
}
