//! 发到服务器上的命令怎么写。exec 请求由服务器上登录用户自己的 shell 解析（sshd 跑的是 `$SHELL -c 命令`），
//! 它不一定是 POSIX 的：fish 在单引号里也认 `\'` 和 `\\`，按 POSIX 写的 `'…'\''…'` 到了 fish 那里引号会提前结束——
//! 别人建一个叫 `x\';id;#` 的文件，删它时 fish 先删 `x''`、再以自己的身份跑 `id`。
//! 所以命令一律写成 POSIX sh 脚本，exec 时再包一层 [`remote`]：登录 shell 只需要读懂 `exec sh -c <引号>` 这一层。

/// 把一个参数写成 shell 里的一个词：sh / dash / bash / zsh / ksh 和 fish 读出来都是它本身，csh / tcsh 也是——只要不带换行。
/// 普通字符放在单引号里（单引号里 POSIX 全部原样，fish 只认 `\'` `\\`）；`'` `\` `!` 放在引号外面、前面加反斜杠，
/// 上面这几种 shell 都读成那个字符本身（`!`：csh 在单引号里也做历史替换）。
/// 不含这三个字符时和 POSIX 的 `'…'` 写法一样，含单引号时也还是 `'it'\''s'`。
/// 带换行的词不能直接交给 csh：它把换行当一行结束，报「引号没配上」之后接着把下一行当命令跑。要经 [`remote`]。
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    let mut quoted = false;
    for c in s.chars() {
        if matches!(c, '\'' | '\\' | '!') {
            if quoted {
                out.push('\'');
                quoted = false;
            }
            out.push('\\');
        } else if !quoted {
            out.push('\'');
            quoted = true;
        }
        out.push(c);
    }
    if quoted {
        out.push('\'');
    }
    if out.is_empty() {
        out.push_str("''");
    }
    out
}

/// exec 通道上真正发出去的命令：登录 shell 先换成 sh，`script` 由 sh 解析，登录 shell 是什么都一样跑。
/// 用 exec 换掉、不在登录 shell 下面再起一个：脚本里的 `$PPID` 还是这条连接的 sshd 会话进程
/// （terminal_user 的探测靠它；fish、csh 不会自己把最后一条命令 exec 掉）。
/// 脚本带换行（文件名里的）时整条命令也不带换行：换行写成 `\n`、反斜杠写成 `\\`，由 sh 的 `printf %b` 还原再 eval——
/// csh 读到换行会接着跑下一行（见 [`quote`]），文件名里换行后面的字就成了命令。
pub fn remote(script: &str) -> String {
    if !script.contains('\n') {
        return format!("exec sh -c {}", quote(script));
    }
    let encoded = script.replace('\\', r"\\").replace('\n', r"\n");
    format!("exec sh -c {} sh {}", quote(r#"eval "$(printf '%b' "$1")""#), quote(&encoded))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// 读法和 POSIX 一样的 shell，加上 fish（装了才测）。
    pub(crate) fn login_shells() -> Vec<&'static str> {
        ["/bin/sh", "/bin/bash", "/bin/zsh", "/bin/dash", "/bin/ksh", "/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"]
            .into_iter()
            .filter(|shell| Path::new(shell).exists())
            .collect()
    }

    pub(crate) fn fish() -> Option<&'static str> {
        login_shells().into_iter().find(|shell| shell.ends_with("/fish"))
    }

    /// 文件名能有的怪字符：引号、反斜杠（fish 的单引号里是转义）、命令替换、换行、通配、波浪线、花括号、
    /// `!`（csh 的历史替换）、减号开头、中文。带 `touch pwned` 的跑出来就是被注入了。
    pub(crate) const HOSTILE: &[&str] = &[
        "x\\';id;#",
        "x\\';touch pwned;#",
        "a'b",
        "a\\b",
        "a\\\\b",
        "x\\",
        "\\'",
        "'",
        "''",
        "'\\''",
        "$(id)",
        "$(touch pwned)",
        "`touch pwned`",
        "\"q\"",
        "\";touch pwned;\"",
        "';touch pwned;'",
        "-n",
        "-rf",
        "--",
        "line1\nline2",
        "a\nb;touch pwned",
        "; & |",
        "* ?",
        "~",
        "~root",
        "{a,b}",
        "%self",
        "#hash",
        "!id",
        "a!!b",
        "$HOME",
        "中文 unicode",
        "tab\there",
        "",
        " ",
        "x' 'y",
        "%s",
    ];

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sshl-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `shell -c command`，在 `cwd` 里跑；HOME / 配置目录指到空目录，不读这台机器上的个人配置。
    pub(crate) fn run(shell: &str, command: &str, cwd: &Path) -> std::process::Output {
        Command::new(shell)
            .arg("-c")
            .arg(command)
            .current_dir(cwd)
            .env("HOME", cwd)
            .env("XDG_CONFIG_HOME", cwd)
            .output()
            .unwrap()
    }

    #[test]
    fn quoted_words_read_the_same_in_posix_shells_and_fish() {
        let shells = login_shells();
        assert!(shells.iter().any(|s| s.ends_with("/sh")) && shells.iter().any(|s| s.ends_with("/zsh")), "{shells:?}");
        let cwd = temp_dir("quote");
        for shell in &shells {
            for name in HOSTILE {
                let out = run(shell, &format!("printf '%s' {}", quote(name)), &cwd);
                assert!(out.status.success(), "{shell} {name:?}: {}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(String::from_utf8_lossy(&out.stdout), *name, "{shell} {name:?} → {}", quote(name));
            }
        }
        assert!(!cwd.join("pwned").exists(), "注入的命令跑了");
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    /// 登录 shell 是什么，发出去的命令到了 sh 手里都是原样的脚本；`$PPID` 是登录 shell 的父进程（这里是测试进程，服务器上是 sshd）。
    #[test]
    fn remote_scripts_reach_sh_intact_under_any_login_shell() {
        let cwd = temp_dir("remote");
        for shell in login_shells() {
            for name in HOSTILE {
                let out = run(shell, &remote(&format!("printf '%s' {}", quote(name))), &cwd);
                assert!(out.status.success(), "{shell} {name:?}: {}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(String::from_utf8_lossy(&out.stdout), *name, "{shell} {name:?}");
            }
            // 只有 POSIX 能读的脚本（if / fi、$(…)、${…:-…}）
            let script = "if [ -n \"${HOME:-}\" ]; then x=$(printf ok); echo \"$x\"; fi";
            let out = run(shell, &remote(script), &cwd);
            assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n", "{shell}: {}", String::from_utf8_lossy(&out.stderr));
            let out = run(shell, &remote("echo $PPID"), &cwd);
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), std::process::id().to_string(), "{shell}: sh 的父进程还是登录 shell 的父进程");
        }
        assert!(!cwd.join("pwned").exists(), "注入的命令跑了");
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    /// csh / tcsh（FreeBSD 14 以前 root 的 shell）也原样：不带换行的词直接读得懂，带换行的经 remote 写成一行。
    #[test]
    fn csh_reads_remote_commands_intact() {
        let cwd = temp_dir("csh");
        for shell in ["/bin/csh", "/bin/tcsh"].into_iter().filter(|s| Path::new(s).exists()) {
            for name in HOSTILE {
                let mut commands = vec![remote(&format!("printf '%s' {}", quote(name)))];
                if !name.contains('\n') {
                    commands.push(format!("printf '%s' {}", quote(name)));
                }
                for command in commands {
                    let out = run(shell, &command, &cwd);
                    assert!(out.status.success(), "{shell} {name:?}: {}", String::from_utf8_lossy(&out.stderr));
                    assert_eq!(String::from_utf8_lossy(&out.stdout), *name, "{shell} {name:?}");
                }
            }
            let out = run(shell, &remote("echo $PPID"), &cwd);
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), std::process::id().to_string(), "{shell}");
        }
        assert!(!cwd.join("pwned").exists(), "注入的命令跑了");
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    /// 带换行的脚本整条命令里没有换行（csh 不会接着跑下一行），到了 sh 手里还是原样，结尾的换行、`\c` 这类 printf 转义也不变。
    #[test]
    fn scripts_with_newlines_are_sent_on_one_line() {
        let script = "printf '%s' 'a\nb\\c\\n\\\\'\nprintf '%s' x\n\n";
        let command = remote(script);
        assert!(!command.contains('\n'), "{command}");
        let cwd = temp_dir("newline");
        for shell in login_shells() {
            let out = run(shell, &command, &cwd);
            assert_eq!(String::from_utf8_lossy(&out.stdout), "a\nb\\c\\n\\\\x", "{shell}: {}", String::from_utf8_lossy(&out.stderr));
        }
        std::fs::remove_dir_all(&cwd).unwrap();
    }

    #[test]
    fn plain_words_look_like_posix_quoting() {
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        assert_eq!(quote(r"a\b"), r"'a'\\'b'");
        assert_eq!(quote("'"), r"\'");
        assert_eq!(remote("echo hi"), "exec sh -c 'echo hi'");
    }
}
