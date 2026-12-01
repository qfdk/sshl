//! 终端此刻是谁。用户常在终端里 `su -` / `sudo -i` 切成别的用户（多半是 root），
//! 文件管理上传应以这个用户的身份进行，而不是 SSH 登录用户。
//!
//! 终端和文件管理共用一条 SSH 连接，连接上所有通道的进程都挂在同一个 sshd 会话进程下：
//! exec 命令里的 `$PPID` 就是它，它下面带 tty 的子进程就是终端的登录 shell。
//! 从登录 shell 顺着通往前台进程的那条链往下走，最深的那个 shell 的有效 uid 就是终端当前用户；
//! 链上第一个 su / sudo 说明是怎么切过去的（决定要谁的密码）。

use crate::shell_command::{self, quote};

/// 在 exec 通道里跑：第一行是 sshd 会话进程 pid，后面是进程表。
pub const PROBE_COMMAND: &str = "echo \"$PPID\"; LC_ALL=C ps -eo pid=,ppid=,uid=,tty=,stat=,comm=";

#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub has_tty: bool,
    /// ps stat 带 `+`：在其终端的前台进程组里。
    pub foreground: bool,
    pub comm: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Su,
    Sudo,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Su => "su",
            Via::Sudo => "sudo",
        }
    }
}

/// 解析 PROBE_COMMAND 的输出：(sshd 会话 pid, 进程表)。comm 可能带空格，放在最后整段取。
pub fn parse_probe(out: &str) -> Option<(u32, Vec<Proc>)> {
    let mut lines = out.lines();
    let sshd = lines.next()?.trim().parse().ok()?;
    let procs = lines
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let uid = it.next()?.parse().ok()?;
            let tty = it.next()?;
            let stat = it.next()?;
            let comm = it.collect::<Vec<_>>().join(" ");
            Some(Proc {
                pid,
                ppid,
                uid,
                has_tty: !matches!(tty, "?" | "??" | "-"),
                foreground: stat.contains('+'),
                comm,
            })
        })
        .collect();
    Some((sshd, procs))
}

/// 进程名去掉登录 shell 的 `-` 前缀和路径。
fn base_name(comm: &str) -> &str {
    let name = comm.trim_start_matches('-');
    name.rsplit('/').next().unwrap_or(name)
}

fn is_shell(comm: &str) -> bool {
    matches!(base_name(comm), "sh" | "bash" | "dash" | "zsh" | "ksh" | "mksh" | "ash" | "fish" | "tcsh" | "csh" | "yash")
}

fn children(procs: &[Proc], pid: u32) -> impl Iterator<Item = &Proc> {
    procs.iter().filter(move |p| p.ppid == pid)
}

/// 子树里有没有前台进程：分叉时（后台任务 + su）沿着通往前台的那支走。
fn leads_to_foreground(procs: &[Proc], start: &Proc) -> bool {
    let mut stack = vec![start];
    for _ in 0..=procs.len() {
        let Some(p) = stack.pop() else { return false };
        if p.foreground {
            return true;
        }
        stack.extend(children(procs, p.pid));
    }
    false
}

/// 终端此刻最深的那个 shell：用户、目录都跟它走。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalShell {
    pub pid: u32,
    /// 终端当前用户的有效 uid。
    pub uid: u32,
    /// 怎么切过去的；没切换为 None。
    pub via: Option<Via>,
}

/// 终端当前用户：(有效 uid, 怎么切过去的)。没切换时 via 为 None。
/// 找不到终端 shell（比如服务器开了 hidepid、进程不可见）返回 None，调用方按登录用户处理。
pub fn terminal_user(sshd: u32, procs: &[Proc]) -> Option<(u32, Option<Via>)> {
    terminal_shell(sshd, procs).map(|shell| (shell.uid, shell.via))
}

/// 从登录 shell 顺着通往前台的那条链往下走，找最深的 shell（见模块说明）。
pub fn terminal_shell(sshd: u32, procs: &[Proc]) -> Option<TerminalShell> {
    let login = procs.iter().find(|p| p.ppid == sshd && p.has_tty && is_shell(&p.comm))?;
    let (mut cur, mut shell, mut via) = (login, login, None);
    for _ in 0..64 {
        let kids: Vec<&Proc> = children(procs, cur.pid).collect();
        let next = match kids.as_slice() {
            [] => break,
            [only] => *only,
            many => match many.iter().find(|p| leads_to_foreground(procs, p)) {
                Some(p) => *p,
                None => break,
            },
        };
        if via.is_none() {
            via = match base_name(&next.comm) {
                "su" => Some(Via::Su),
                "sudo" => Some(Via::Sudo),
                _ => None,
            };
        }
        if is_shell(&next.comm) {
            shell = next;
        }
        cur = next;
    }
    let via = if shell.uid == login.uid {
        None
    } else {
        // 链上没有 su/sudo（runuser、machinectl 等）：按 su 处理，要的是目标用户自己的密码
        Some(via.unwrap_or(Via::Su))
    };
    Some(TerminalShell { pid: shell.pid, uid: shell.uid, via })
}

/// 读进程 `pid` 的当前目录。Linux 读 /proc（只能读自己的进程，root 的 shell 要以 root 身份读），
/// 没有 /proc 的（macOS / BSD）退到 lsof。包一层 sh：登录 shell 不一定是 POSIX sh。
pub fn cwd_command(pid: u32) -> String {
    let script = format!(
        "if [ -d /proc/self ]; then readlink /proc/{pid}/cwd; else lsof -a -p {pid} -d cwd -Fn 2>/dev/null | sed -n 's/^n//p'; fi"
    );
    format!("sh -c {}", quote(&script))
}

/// cwd_command 的输出 → 绝对路径；读不到（没权限、进程没了）为 None。
pub fn parse_cwd(out: &str) -> Option<String> {
    let line = out.lines().next()?;
    line.starts_with('/').then(|| line.to_string())
}

/// 文件管理当前以谁的身份运行（终端切换了用户之后）。密码只留在后端内存里，会话结束即丢弃。
pub struct Elevation {
    pub user: String,
    pub via: Via,
    pub password: Option<String>,
}

const SFTP_SERVERS: &str = "/usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server \
                            /usr/libexec/sftp-server /usr/lib/sftp-server /usr/local/libexec/sftp-server /usr/sbin/sftp-server";
/// 切换成功、即将 exec sftp-server 的标记（走 stderr，不污染 SFTP 用的 stdout）。
pub const SFTP_READY: &str = "SSHL_SFTP_READY";
pub const NO_SFTP_SERVER: &str = "SSHL_NO_SFTP_SERVER";
/// sudo 的密码提示，用固定串便于识别「要密码了」和「密码错了又问」。
pub const SUDO_PROMPT: &str = "SSHL_PW:";
/// LC_ALL=C 下 su 的密码提示。
pub const SU_PROMPT: &str = "Password:";

/// 以 `user` 身份跑 `cmd`（POSIX sh 脚本），密码从 stdin 给：sudo 要登录用户的密码，su 要目标用户的密码
/// （util-linux su 没有 tty 也从 stdin 读）。LC_ALL=C 让提示和报错保持英文，便于识别。
/// 结果本身也是 sh 脚本，经 exec 发出去时同样要包 [`shell_command::remote`]。su 的 `-c` 由目标用户自己的 shell 解析
/// （可能是 fish，FreeBSD 的 root 是 csh），所以那一层也是 remote；那个 shell 不能执行命令时见 [`su_command`]。
pub fn run_as_command(user: &str, via: Via, with_password: bool, cmd: &str) -> String {
    match via {
        Via::Sudo => {
            let auth = if with_password { format!("-S -p {}", quote(SUDO_PROMPT)) } else { "-n".into() };
            format!("LC_ALL=C sudo {auth} -u {} sh -c {}", quote(user), quote(cmd))
        }
        Via::Su => su_command(user, &shell_command::remote(cmd)),
    }
}

/// 目标用户的登录 shell 不能执行命令（nologin、false）、跑 su 的又不是 root 时，su 脚本不去跑 su，
/// 在 stderr 打这个标记（`标记:那个 shell`）就退出：普通用户的 su 绕不过这种 shell，跑了也只会看到
/// 「This account is currently not available.」或者什么都没有（false）。界面上的说明见 [`su_refusal`]。
pub const NO_LOGIN_SHELL: &str = "SSHL_NO_LOGIN_SHELL";

/// 在服务器上查 `$u` 的家目录和登录 shell（getent；没有 getent 的读 /etc/passwd；macOS 的用户在 dscl 里），
/// 设好 h（家目录）、s（登录 shell）和 x：`no` = nologin / false，不能执行命令；`odd` = /etc/shells 里没有
/// （su 自己也把这种当受限 shell：git-shell、sync 的 /bin/sync…）；空 = 正常的 shell，或者查不到。都不读 stdin（su 的密码在那儿）。
const LOGIN_SHELL_LOOKUP: &str = "p=$( { getent passwd \"$u\" || awk -F: -v u=\"$u\" '$1 == u' /etc/passwd; } 2>/dev/null </dev/null | head -n 1 | cut -d: -f6-7); \
     if [ -z \"$p\" ] && command -v dscl >/dev/null 2>&1; then \
     p=$(dscl . -read \"/Users/$u\" NFSHomeDirectory 2>/dev/null </dev/null | sed -n 's/^NFSHomeDirectory: //p'):$(dscl . -read \"/Users/$u\" UserShell 2>/dev/null </dev/null | sed -n 's/^UserShell: //p'); fi; \
     h=${p%:*}; s=${p##*:}; x=; \
     case \"$s\" in */nologin|*/false) x=no ;; '') ;; *) if [ -r /etc/shells ] && ! grep -qxF -- \"$s\" /etc/shells; then x=odd; fi ;; esac";

/// `su 用户 -c 命令`，`-c` 由目标用户的登录 shell 解析。它不能执行命令时（www-data 的 nologin，见 [`LOGIN_SHELL_LOOKUP`]），
/// root 跑 su 就绕开它：Linux 的 su（util-linux、shadow、BusyBox）用 `-s /bin/sh`；macOS / BSD 的 su 没有 -s，
/// 用 `-m`（man su 的例子 `su -m operator -c poweroff` 就是这个用法）——它跑调用者自己的登录 shell（FreeBSD 老版本的 root 是 csh，
/// `命令` 已经是 remote 包好的一行）、环境原样不动，所以先把 HOME / USER / LOGNAME / SHELL 换成目标用户的（同 su 平常设的，
/// sftp-server 从 $HOME 开始，也不去读 root 的 shell 配置）。这两个只有 root 能对受限账户用（util-linux 对普通用户忽略 -s，BSD 拒绝 -m），
/// 所以不是 root、登录 shell 又是 nologin / false 时不跑 su，打 [`NO_LOGIN_SHELL`] 退出。
/// 其余情况（正常账户）照旧是 `su 用户 -c 命令`，一个字不变。在服务器上现查现定，不在本机猜。
fn su_command(user: &str, cmd: &str) -> String {
    format!(
        "LC_ALL=C; export LC_ALL; u={}; c={}; {LOGIN_SHELL_LOOKUP}; \
         if [ -n \"$x\" ] && [ \"$(id -u)\" = 0 ]; then \
         if [ \"$(uname -s)\" = Linux ]; then exec su -s /bin/sh \"$u\" -c \"$c\"; fi; \
         HOME=${{h:-/}}; USER=$u; LOGNAME=$u; SHELL=/bin/sh; export HOME USER LOGNAME SHELL; exec su -m \"$u\" -c \"$c\"; fi; \
         if [ \"$x\" = no ]; then echo \"{NO_LOGIN_SHELL}:$s\" >&2; exit 126; fi; \
         exec su \"$u\" -c \"$c\"",
        quote(user),
        quote(cmd)
    )
}

/// 不跑 su，只看要不要跟过去也是白搭：`user` 的登录 shell 不能执行命令、我们又不是 root 时在 stdout 打 [`NO_LOGIN_SHELL`]。
/// 没有密码、正要找用户要的时候先跑它——这种账户多半根本没设密码，要了也跟不过去。
pub fn login_shell_check(user: &str) -> String {
    format!(
        "u={}; {LOGIN_SHELL_LOOKUP}; if [ \"$x\" = no ] && [ \"$(id -u)\" != 0 ]; then echo \"{NO_LOGIN_SHELL}:$s\"; fi",
        quote(user)
    )
}

/// 输出里有 [`NO_LOGIN_SHELL`]（su 脚本 / [`login_shell_check`] 打的）：给用户看的说明。
pub fn su_refusal(user: &str, output: &str) -> Option<String> {
    let (_, rest) = output.split_once(NO_LOGIN_SHELL)?;
    let shell = rest.strip_prefix(':')?.lines().next().unwrap_or("").trim();
    Some(crate::tr!(
        "{0} 的登录 shell 是 {1}，不能执行命令，只有 root 才能用 su 绕过它。以 root 登录 SSH，或者在登录 shell 里直接用 sudo -u {0} -s 切过去，文件管理就能跟上。",
        user,
        shell
    ))
}

/// 切到目标用户后起 sftp-server：先进他的家目录（文件管理的「主目录」随之变成 /root 等），
/// 找到 sftp-server 就在 stderr 打就绪标记再 exec，之后 stdout/stdin 就是 SFTP 协议流。
pub fn sftp_server_script() -> String {
    format!(
        "h=$(getent passwd \"$(id -un)\" 2>/dev/null | cut -d: -f6); cd \"${{h:-$HOME}}\" 2>/dev/null || cd /; \
         for p in {SFTP_SERVERS}; do if [ -x \"$p\" ]; then printf {SFTP_READY} >&2; exec \"$p\"; fi; done; \
         echo {NO_SFTP_SERVER} >&2; exit 127"
    )
}

/// 去掉输出里的密码提示，免得出现在报错信息里。
pub fn clean_auth_noise(s: &str) -> String {
    s.replace(SUDO_PROMPT, "").replace(SU_PROMPT, "").trim().to_string()
}

/// su 失败归类（标记与 sudo 一致，前端按同一套逻辑决定是否再要密码）。
pub fn su_failure(output: &str) -> &'static str {
    let s = output.to_ascii_lowercase();
    if s.contains("authentication failure") || s.contains("incorrect password") || s.contains("sorry") {
        "SUDO_PASSWORD_INCORRECT"
    } else if s.contains("permission denied") {
        "SUDO_NOT_ALLOWED"
    } else {
        "SUDO_FAILED"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with_fakes(cmd: &str, stdin: &[u8]) -> std::process::Output {
        run_with_fakes_in("sh", "sh", cmd, stdin)
    }

    /// 同服务器上：登录 shell 是 `login`（`login -c 发出去的命令`），su 过去的用户的 shell 是 `target`（`target -c su 的 -c 参数`）。
    fn run_with_fakes_in(login: &str, target: &str, cmd: &str, stdin: &[u8]) -> std::process::Output {
        Fake { login, target, ..Fake::default() }.run(cmd, stdin).out
    }

    /// 一台假服务器：su / sudo / getent / dscl / id / uname 都是假的，放在 PATH 最前面。
    struct Fake<'a> {
        /// 登录 shell：解析 exec 发出去的那一层。
        login: &'a str,
        /// su 过去的用户在 passwd 里记的登录 shell，也是假 su 拿来解析 `-c` 的那个；
        /// `nologin` / `false` 指这台假服务器 sbin 里的（不能执行命令）。
        target: &'a str,
        /// 跑 su 的是 root：su 不要密码，`-s` / `-m` 才管用。
        root: bool,
        /// `uname -s`。
        os: &'a str,
        /// passwd 从哪查得到：`getent`（Linux / BSD）、`dscl`（macOS），都不是就哪儿都查不到。
        db: &'a str,
        /// `su -m` 跑的调用者自己的登录 shell（FreeBSD 老版本的 root 是 csh）。
        caller_shell: &'a str,
    }

    impl Default for Fake<'_> {
        fn default() -> Self {
            Fake { login: "sh", target: "sh", root: false, os: "Linux", db: "", caller_shell: "sh" }
        }
    }

    struct Ran {
        out: std::process::Output,
        /// 假 su 收到的参数；没跑 su 为 None。
        su_args: Option<Vec<String>>,
    }

    impl Fake<'_> {
        fn run(&self, cmd: &str, stdin: &[u8]) -> Ran {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;
            let bin = std::env::temp_dir().join(format!("sshl-fake-su-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(bin.join("sbin")).unwrap();
            // 假 su（同 util-linux / BSD）：-s 只对 root 管用（普通用户的被忽略）；-m 跑调用者的登录 shell、环境不动，
            // 普通用户对受限账户用会被拒绝。不是 root 要密码 rootpw，然后把 -c 后的命令交给选定的 shell。
            // 假 sudo：只认密码 alicepw。getent / dscl 按 db 答 passwd，id -u / uname -s 按设定答。
            let fakes = [
                ("su", "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$SSHL_FAKE_BIN/su.args\"\nshell=$SSHL_FAKE_TARGET_SHELL\n\
                        while :; do case \"$1\" in -s) [ \"$(id -u)\" = 0 ] && shell=$2; shift 2;; \
                        -m) [ \"$(id -u)\" = 0 ] || { echo 'su: permission denied (shell)' >&2; exit 1; }; shell=$SSHL_FAKE_CALLER_SHELL; shift;; *) break;; esac; done\n\
                        [ \"$(id -u)\" = 0 ] || { read -r pw; [ \"$pw\" = rootpw ] || { echo 'su: Authentication failure' >&2; exit 1; }; }\n\
                        shift; [ \"$1\" = -c ] && exec \"$shell\" -c \"$2\"\n"),
                ("sudo", "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -S) read -r pw; [ \"$pw\" = alicepw ] || exit 1; shift;; -p|-u) shift 2;; -n) shift;; *) break;; esac; done\nexec \"$@\"\n"),
                ("getent", "#!/bin/sh\n[ \"$SSHL_FAKE_DB\" = getent ] && [ \"$1\" = passwd ] || exit 2\necho \"$2:x:33:33:svc:/home/$2:$SSHL_FAKE_TARGET_SHELL\"\n"),
                ("dscl", "#!/bin/sh\n[ \"$SSHL_FAKE_DB\" = dscl ] || exit 1\ncase \"$4\" in NFSHomeDirectory) echo 'NFSHomeDirectory: /Library/WebServer';; UserShell) echo \"UserShell: $SSHL_FAKE_TARGET_SHELL\";; esac\n"),
                ("id", "#!/bin/sh\n[ \"$1\" = -u ] && [ -n \"$SSHL_FAKE_UID\" ] && { echo \"$SSHL_FAKE_UID\"; exit 0; }\nexec /usr/bin/id \"$@\"\n"),
                ("uname", "#!/bin/sh\n[ \"$1\" = -s ] && { echo \"$SSHL_FAKE_OS\"; exit 0; }\nexec /usr/bin/uname \"$@\"\n"),
                ("sbin/nologin", "#!/bin/sh\necho 'This account is currently not available.'\nexit 1\n"),
                ("sbin/false", "#!/bin/sh\nexit 1\n"),
            ];
            for (name, body) in fakes {
                std::fs::write(bin.join(name), body).unwrap();
                std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let target = match self.target {
                "nologin" | "false" => bin.join("sbin").join(self.target).display().to_string(),
                other => other.to_string(),
            };
            let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
            // HOME 指到空目录：不读这台机器上 zsh / fish / csh 的个人配置
            let mut command = std::process::Command::new(self.login);
            command.arg("-c").arg(crate::shell_command::remote(cmd))
                .env("PATH", path).env("SSHL_FAKE_BIN", &bin).env("SSHL_FAKE_TARGET_SHELL", &target).env("SSHL_FAKE_DB", self.db)
                .env("SSHL_FAKE_OS", self.os).env("SSHL_FAKE_CALLER_SHELL", self.caller_shell)
                .env("HOME", &bin).env("XDG_CONFIG_HOME", &bin).env_remove("SSHL_FAKE_UID").current_dir(&bin)
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
            if self.root {
                command.env("SSHL_FAKE_UID", "0");
            }
            let mut child = command.spawn().unwrap();
            child.stdin.take().unwrap().write_all(stdin).unwrap();
            let out = child.wait_with_output().unwrap();
            let su_args = std::fs::read_to_string(bin.join("su.args")).ok().map(|s| s.lines().map(String::from).collect());
            let injected = bin.join("pwned").exists();
            let _ = std::fs::remove_dir_all(&bin);
            assert!(!injected, "{} → {target}：注入的命令跑了", self.login);
            Ran { out, su_args }
        }
    }

    /// 登录 shell、su 过去的用户的 shell（FreeBSD 的 root 是 csh）都可能不是 POSIX 的：两层都原样，文件名里的东西不会被当成命令。
    #[test]
    fn run_as_reads_the_same_whatever_the_shells_are() {
        use crate::shell_command::{quote, tests::{fish, login_shells, HOSTILE}};
        let cmd: Vec<String> = HOSTILE.iter().map(|name| format!("printf '%s|' {}", quote(name))).collect();
        let cmd = cmd.join("; ");
        let expected: String = HOSTILE.iter().map(|name| format!("{name}|")).collect();
        let login = fish().unwrap_or("sh");
        let csh = ["/bin/csh", "/bin/tcsh"].into_iter().filter(|s| std::path::Path::new(s).exists());
        for target in login_shells().into_iter().chain(csh) {
            let out = run_with_fakes_in(login, target, &run_as_command("root", Via::Su, true, &cmd), b"rootpw\n");
            assert!(out.status.success(), "su → {target}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "su → {target}");
        }
        for login in login_shells() {
            let out = run_with_fakes_in(login, "sh", &run_as_command("root", Via::Sudo, true, &cmd), b"alicepw\n");
            assert!(out.status.success(), "{login} sudo: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{login} sudo");
        }
        // 绕开 nologin 的两条路也一样：Linux 的 su -s /bin/sh；BSD 的 su -m 跑 root 自己的登录 shell（可能是 csh、fish）
        let csh = ["/bin/csh", "/bin/tcsh"].into_iter().filter(|s| std::path::Path::new(s).exists());
        for (os, caller_shell) in std::iter::once(("Linux", "sh")).chain(login_shells().into_iter().chain(csh).map(|s| ("FreeBSD", s))) {
            let fake = Fake { login, target: "nologin", root: true, os, db: "getent", caller_shell };
            let out = fake.run(&run_as_command("www-data", Via::Su, false, &cmd), b"").out;
            assert!(out.status.success(), "{os} su → {caller_shell}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{os} su → {caller_shell}");
        }
    }

    /// SSH 以 root 登录、终端里 `su -s /bin/bash www-data`：www-data 的登录 shell 是 nologin，`su www-data -c 命令` 只会得到
    /// 「This account is currently not available」。root 跑 su 时绕开它：Linux 用 -s /bin/sh，macOS / BSD 用 -m（换上他的 HOME 等）。
    #[test]
    fn root_follows_into_accounts_whose_login_shell_refuses_commands() {
        use crate::shell_command::remote;
        let cmd = "printf '%s|' \"it's\" \"$LC_ALL\"";
        let expected_args = |opts: &[&str]| -> Vec<String> {
            opts.iter().map(|s| s.to_string()).chain(["www-data".into(), "-c".into(), remote(cmd)]).collect()
        };
        for target in ["nologin", "false"] {
            let ran = Fake { target, root: true, os: "Linux", db: "getent", ..Fake::default() }.run(&run_as_command("www-data", Via::Su, false, cmd), b"");
            assert!(ran.out.status.success(), "{target}: {}", String::from_utf8_lossy(&ran.out.stderr));
            assert_eq!(String::from_utf8_lossy(&ran.out.stdout), "it's|C|", "{target}");
            assert_eq!(ran.su_args, Some(expected_args(&["-s", "/bin/sh"])), "{target}");
        }
        // macOS / BSD 的 su 没有 -s：-m 跑调用者的登录 shell、环境不动，所以 HOME / USER / LOGNAME / SHELL 先换成他的
        let cmd_env = "printf '%s|' \"$HOME\" \"$USER\" \"$LOGNAME\" \"$SHELL\" \"$LC_ALL\"";
        for (os, db, home) in [("FreeBSD", "getent", "/home/www-data"), ("Darwin", "dscl", "/Library/WebServer")] {
            let ran = Fake { target: "false", root: true, os, db, ..Fake::default() }.run(&run_as_command("www-data", Via::Su, false, cmd_env), b"");
            assert!(ran.out.status.success(), "{os}: {}", String::from_utf8_lossy(&ran.out.stderr));
            assert_eq!(String::from_utf8_lossy(&ran.out.stdout), format!("{home}|www-data|www-data|/bin/sh|C|"), "{os}");
            assert_eq!(ran.su_args.as_deref().map(|a| &a[..2]), Some(&["-m".to_string(), "www-data".to_string()][..]), "{os}");
        }
        // 不在 /etc/shells 里的（sync 的 /bin/sync、git-shell）su 也当受限 shell：root 一样绕开
        let odd = std::env::temp_dir().join(format!("sshl-odd-shell-{}", uuid::Uuid::new_v4()));
        std::fs::write(&odd, "#!/bin/sh\necho refused\nexit 1\n").unwrap();
        std::fs::set_permissions(&odd, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755)).unwrap();
        let ran = Fake { target: odd.to_str().unwrap(), root: true, db: "getent", ..Fake::default() }.run(&run_as_command("www-data", Via::Su, false, cmd), b"");
        let _ = std::fs::remove_file(&odd);
        assert_eq!(String::from_utf8_lossy(&ran.out.stdout), "it's|C|", "{}", String::from_utf8_lossy(&ran.out.stderr));
        assert_eq!(ran.su_args, Some(expected_args(&["-s", "/bin/sh"])));
    }

    /// 登录 shell 正常的账户（在 /etc/shells 里）、查不到 passwd 的，su 照旧是 `su 用户 -c 命令`，root 和普通用户一样；
    /// 普通用户碰上 /etc/shells 里没有、但能执行命令的 shell（自己装的 fish）也照旧跑。
    #[test]
    fn ordinary_accounts_still_get_plain_su() {
        let cmd = "printf ok";
        let plain = Some(vec!["bob".to_string(), "-c".into(), crate::shell_command::remote(cmd)]);
        let fish = crate::shell_command::tests::fish().filter(|f| !std::fs::read_to_string("/etc/shells").unwrap_or_default().lines().any(|l| l == *f));
        for (target, db) in [("/bin/sh", "getent"), ("/bin/zsh", "getent"), ("/bin/sh", ""), ("/bin/sh", "dscl")].into_iter().chain(fish.map(|f| (f, "getent"))) {
            for root in [true, false] {
                if root && db == "getent" && target.contains("fish") {
                    continue; // root 会绕开 /etc/shells 里没有的 shell，见上一个测试
                }
                let ran = Fake { target, root, db, os: "FreeBSD", ..Fake::default() }.run(&run_as_command("bob", Via::Su, true, cmd), b"rootpw\n");
                assert!(ran.out.status.success(), "{target} {db} root={root}: {}", String::from_utf8_lossy(&ran.out.stderr));
                assert_eq!(String::from_utf8_lossy(&ran.out.stdout), "ok", "{target} {db} root={root}");
                assert_eq!(ran.su_args, plain, "{target} {db} root={root}");
            }
        }
    }

    /// 不是 root：su 绕不过 nologin（util-linux 忽略普通用户的 -s，BSD 拒绝 -m），不跑 su、说清楚为什么；
    /// 没密码时的预检（login_shell_check）同样认得出，不必先找用户要一个他多半没有的密码。
    #[test]
    fn non_root_cannot_follow_into_nologin_accounts_and_says_why() {
        for target in ["nologin", "false"] {
            for (os, db) in [("Linux", "getent"), ("Darwin", "dscl")] {
                let fake = Fake { target, os, db, ..Fake::default() };
                let ran = fake.run(&run_as_command("www-data", Via::Su, true, "touch pwned"), b"rootpw\n");
                assert!(!ran.out.status.success(), "{target} {os}");
                assert_eq!(ran.su_args, None, "{target} {os}: 没跑 su（不会进服务器认证日志）");
                let err = String::from_utf8_lossy(&ran.out.stderr);
                let why = su_refusal("www-data", &err).unwrap_or_else(|| panic!("{target} {os}: {err}"));
                assert!(why.contains(&format!("sbin/{target}，")) && why.contains("www-data"), "{why}");
                let check = fake.run(&login_shell_check("www-data"), b"").out;
                let why = su_refusal("www-data", &String::from_utf8_lossy(&check.stdout)).unwrap_or_default();
                assert!(why.contains(&format!("sbin/{target}，")), "{target} {os}: {why}");
            }
        }
        // 正常账户、root 自己：预检什么都不说，照常要密码 / 不要密码
        for fake in [Fake { target: "/bin/sh", db: "getent", ..Fake::default() }, Fake { target: "nologin", db: "getent", root: true, ..Fake::default() }] {
            let check = fake.run(&login_shell_check("www-data"), b"").out;
            assert!(check.status.success() && check.stdout.is_empty(), "{}", String::from_utf8_lossy(&check.stderr));
        }
        assert_eq!(su_refusal("bob", "Password: su: Authentication failure"), None);
        assert_eq!(
            su_refusal("www-data", "Password: SSHL_NO_LOGIN_SHELL:/usr/sbin/nologin\n"),
            Some(crate::tr!(
                "{0} 的登录 shell 是 {1}，不能执行命令，只有 root 才能用 su 绕过它。以 root 登录 SSH，或者在登录 shell 里直接用 sudo -u {0} -s 切过去，文件管理就能跟上。",
                "www-data",
                "/usr/sbin/nologin"
            ))
        );
    }

    #[test]
    fn run_as_keeps_awkward_arguments_intact_through_su_and_sudo() {
        // 文件名带单引号、空格、$：经过两层 sh -c 引号仍原样到达
        let cmd = "printf '%s|' \"it's a \\$file\" done";
        for (via, pw) in [(Via::Su, "rootpw\n"), (Via::Sudo, "alicepw\n")] {
            let out = run_with_fakes(&run_as_command("root", via, true, cmd), pw.as_bytes());
            assert!(out.status.success(), "{via:?}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), "it's a $file|done|", "{via:?}");
        }
        let out = run_with_fakes(&run_as_command("root", Via::Su, true, "true"), b"wrong\n");
        assert!(!out.status.success());
        assert_eq!(su_failure(&String::from_utf8_lossy(&out.stderr)), "SUDO_PASSWORD_INCORRECT");
        // 免密 sudo 用 -n，不读 stdin
        assert!(run_as_command("root", Via::Sudo, false, "true").contains("sudo -n -u 'root'"));
    }

    #[test]
    fn classifies_su_failures_and_strips_prompts() {
        assert_eq!(su_failure("Password: su: Authentication failure"), "SUDO_PASSWORD_INCORRECT");
        assert_eq!(su_failure("su: Sorry"), "SUDO_PASSWORD_INCORRECT");
        assert_eq!(su_failure("su: Permission denied"), "SUDO_NOT_ALLOWED");
        assert_eq!(su_failure("su: user nobody2 does not exist"), "SUDO_FAILED");
        assert_eq!(clean_auth_noise("Password: rm: cannot remove 'x'\n"), "rm: cannot remove 'x'");
        assert_eq!(clean_auth_noise("SSHL_PW:Sorry, try again.\nSSHL_PW:"), "Sorry, try again.");
    }

    // 进程表片段：sshd 会话 100，alice=1001，root=0，bob=1002。最后一行是 exec 通道本身（无 tty）。
    fn probe(rows: &str) -> (u32, Vec<Proc>) {
        parse_probe(&format!("100\n{rows}  300   100  1001 ?        Ss   sh\n  301   300  1001 ?        R    ps\n")).unwrap()
    }

    #[test]
    fn plain_login_shell_is_the_login_user() {
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss+  bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((1001, None)));
    }

    #[test]
    fn su_to_root_is_root_via_su() {
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S    su\n  103   102     0 pts/0    S+   bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((0, Some(Via::Su))));
    }

    /// SSH 以 root 登录，切到登录 shell 是 nologin 的 www-data（uid 33）：要自己给 shell 才进得去，认出来的还是 www-data。
    #[test]
    fn switching_into_a_nologin_account_with_an_explicit_shell_is_that_account() {
        let user = |rows| { let (sshd, procs) = probe(rows); terminal_user(sshd, &procs) };
        // su -s /bin/bash www-data
        assert_eq!(user("  101   100     0 pts/0    Ss   bash\n  102   101     0 pts/0    S    su\n  103   102    33 pts/0    S+   bash\n"), Some((33, Some(Via::Su))));
        // su -s /bin/sh -l www-data：登录 shell 的进程名带 -
        assert_eq!(user("  101   100     0 pts/0    Ss   -bash\n  102   101     0 pts/0    S    su\n  103   102    33 pts/0    S+   -sh\n"), Some((33, Some(Via::Su))));
        // sudo -u www-data bash；sudo 1.9.14+ 的 use_pty 多一层 sudo、换一个 pty
        assert_eq!(user("  101   100     0 pts/0    Ss   bash\n  102   101     0 pts/0    S+   sudo\n  103   102    33 pts/0    S+   bash\n"), Some((33, Some(Via::Sudo))));
        assert_eq!(user("  101   100     0 pts/0    Ss   bash\n  102   101     0 pts/0    S+   sudo\n  103   102     0 pts/1    Ss   sudo\n  104   103    33 pts/1    Ss+  bash\n"), Some((33, Some(Via::Sudo))));
    }

    #[test]
    fn sudo_i_with_use_pty_is_root_via_sudo() {
        // sudo 1.9.14+ 默认 use_pty：命令跑在新的 pty 上，链里有两层 sudo
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S+   sudo\n  103   102     0 pts/1    Ss   sudo\n  104   103     0 pts/1    Ss+  bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((0, Some(Via::Sudo))));
    }

    #[test]
    fn sudo_su_counts_as_sudo() {
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   -bash\n  102   101     0 pts/0    S+   sudo\n  103   102     0 pts/0    S    su\n  104   103     0 pts/0    S+   -bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((0, Some(Via::Sudo))));
    }

    #[test]
    fn program_running_in_root_shell_still_means_root() {
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S    su\n  103   102     0 pts/0    S    bash\n  104   103     0 pts/0    S+   vim\n");
        assert_eq!(terminal_user(sshd, &procs), Some((0, Some(Via::Su))));
    }

    #[test]
    fn sudo_vim_from_login_shell_is_still_the_login_user() {
        // 前台是 root 的 vim，但没有 root 的 shell：终端用户仍是 alice
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S+   sudo\n  103   102     0 pts/0    S+   vim\n");
        assert_eq!(terminal_user(sshd, &procs), Some((1001, None)));
    }

    #[test]
    fn background_job_does_not_hide_the_su_shell() {
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n  105   101  1001 pts/0    S    sleep\n  102   101     0 pts/0    S    su\n  103   102  1002 pts/0    S+   bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((1002, Some(Via::Su))));
    }

    #[test]
    fn invisible_processes_fall_back_to_login_user() {
        // hidepid：看不到 root 的进程，链在 alice 的 shell 处断掉
        let (sshd, procs) = probe("  101   100  1001 pts/0    Ss   bash\n");
        assert_eq!(terminal_user(sshd, &procs), Some((1001, None)));
        // 进程表里找不到终端 shell
        let (sshd, procs) = probe("");
        assert_eq!(terminal_user(sshd, &procs), None);
    }

    #[test]
    fn deepest_shell_is_where_the_terminal_is() {
        let shell = |rows| { let (sshd, procs) = probe(rows); terminal_shell(sshd, &procs).map(|s| s.pid) };
        assert_eq!(shell("  101   100  1001 pts/0    Ss+  bash\n"), Some(101));
        // su 之后是 root 的 shell；它里面开着的 vim 不算
        assert_eq!(shell("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S    su\n  103   102     0 pts/0    S    bash\n  104   103     0 pts/0    S+   vim\n"), Some(103));
        // 同一用户再开一层 shell：跟最里面那层
        assert_eq!(shell("  101   100  1001 pts/0    Ss   bash\n  102   101  1001 pts/0    S+   zsh\n"), Some(102));
        // sudo vim：没有更深的 shell，还是登录 shell
        assert_eq!(shell("  101   100  1001 pts/0    Ss   bash\n  102   101     0 pts/0    S+   sudo\n  103   102     0 pts/0    S+   vim\n"), Some(101));
    }

    #[test]
    fn reads_the_working_directory_of_another_process() {
        let dir = std::env::temp_dir().join(format!("sshl-cwd {}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&dir).spawn().unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(cwd_command(child.id())).output().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let expected = std::fs::canonicalize(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(parse_cwd(&String::from_utf8_lossy(&out.stdout)).as_deref(), expected.to_str());
    }

    #[test]
    fn unreadable_working_directory_is_none() {
        assert_eq!(parse_cwd(""), None);
        assert_eq!(parse_cwd("readlink: /proc/103/cwd: Permission denied\n"), None);
        assert_eq!(parse_cwd("/home/alice/my dir\n"), Some("/home/alice/my dir".into()));
        // 进程不存在：命令本身不报错也不输出
        let out = std::process::Command::new("sh").arg("-c").arg(cwd_command(u32::MAX - 1)).output().unwrap();
        assert_eq!(parse_cwd(&String::from_utf8_lossy(&out.stdout)), None);
    }

    #[test]
    fn parses_bsd_ps_and_comm_with_spaces() {
        let (sshd, procs) = parse_probe("7\n  8 7 501 s000 Ss /bin/zsh\n  9 8 0 s000 S+ Web Content\n 10 7 501 ?? Ss sh\n").unwrap();
        assert_eq!(sshd, 7);
        assert_eq!(procs[1].comm, "Web Content");
        assert!(procs[0].has_tty && !procs[2].has_tty);
        assert_eq!(terminal_user(sshd, &procs), Some((501, None)));
    }
}
