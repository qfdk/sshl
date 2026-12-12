//! 编辑器的「格式化文档」：认出文件该按哪种格式化、格式化没成时怎么说。格式化本身在 `sshl-format` crate 里，
//! 由单独的进程跑（`src/bin/sshl-format.rs`，Go 和 shell 脚本是 `crates/format-go` 的 sshl-format-go）：
//! 格式化器碰到嵌套很深的输入会卡死、把栈撑爆、吃掉几十 GB 内存，不能在 SSHL 里跑。

use sshl_format::{Error, Failure, Kind};

use super::syntax::Lang;

/// 这个文件能不能格式化、按哪种：先看扩展名（CSS、网页、Go 这些高亮不认的也能格式化），再看高亮认出的语言
/// （nginx 目录下没扩展名的站点配置、`#!/bin/bash` 的脚本、.bashrc、Dockerfile、package-lock.json）。
/// INI 这一类再按是哪一家的分（`ini_kind`）；纯文字不格式化。
pub fn kind(path: &str, lang: Lang) -> Option<Kind> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, ext)| ext.to_ascii_lowercase());
    let kind = match extension.as_deref() {
        Some("css") => Kind::Css,
        Some("scss") => Kind::Scss,
        Some("sass") => Kind::Sass,
        Some("less") => Kind::Less,
        Some("html" | "htm") => Kind::Html,
        Some("vue") => Kind::Vue,
        Some("svelte") => Kind::Svelte,
        Some("go") => Kind::Go,
        _ => match lang {
            Lang::Json => Kind::Json,
            Lang::JavaScript => Kind::Script,
            Lang::Yaml => Kind::Yaml,
            Lang::Toml => Kind::Toml,
            Lang::Markdown => Kind::Markdown,
            Lang::Nginx => Kind::Nginx,
            Lang::Xml => Kind::Xml,
            Lang::Shell => Kind::Shell,
            Lang::Python => Kind::Python,
            Lang::Php => Kind::Php,
            Lang::Lua => Kind::Lua,
            Lang::Sql => Kind::Sql,
            Lang::Dockerfile => Kind::Dockerfile,
            Lang::Ini => return ini_kind(path, name, extension.as_deref()),
            Lang::Plain => return None,
        },
    };
    Some(kind)
}

/// systemd 单元的扩展名（Podman 的 .container、.volume 也是这个写法）。
const SYSTEMD_UNITS: [&str; 14] =
    ["service", "socket", "timer", "target", "mount", "automount", "path", "slice", "scope", "network", "netdev", "link", "container", "volume"];

/// 「键 = 值」这一类按是哪一家的配置定：git、systemd、OpenSSH 各有各的写法，别的按 INI（见 sshl-formatters 的 ini.rs）。
/// 值里的空白算数的不格式化：.env（Docker 的 env 文件连值后面的空格都留着，`键 = 值` 在 shell 里是一条命令）、Java 的 .properties。
fn ini_kind(path: &str, name: &str, extension: Option<&str>) -> Option<Kind> {
    if name == ".env" || name.starts_with(".env.") || matches!(extension, Some("env" | "properties")) {
        return None;
    }
    let parent = path.rsplit('/').nth(1).unwrap_or("");
    let kind = match name {
        ".gitconfig" | "gitconfig" | ".gitmodules" => Kind::GitConfig,
        // .git/config、~/.config/git/config、裸仓库的 x.git/config
        "config" if matches!(parent, ".git" | "git") || parent.ends_with(".git") => Kind::GitConfig,
        "sshd_config" | "ssh_config" => Kind::SshConfig,
        "config" if parent == ".ssh" => Kind::SshConfig,
        _ if matches!(parent, "sshd_config.d" | "ssh_config.d") => Kind::SshConfig,
        _ if extension.is_some_and(|ext| SYSTEMD_UNITS.contains(&ext)) || path.contains("/systemd/") => Kind::Systemd,
        _ => Kind::Ini,
    };
    Some(kind)
}

/// 格式化没成，跟用户怎么说。格式化器自己的报错（哪一行哪一列）是英文，原样给。
pub fn explain(failure: Failure) -> String {
    match failure {
        Failure::Error(Error::Syntax(message)) => message,
        Failure::Error(Error::ExtraBrace(line)) => tr!("第 {} 行多了一个右大括号", line),
        Failure::Error(Error::MissingBraces(count)) => tr!("少了 {} 个右大括号", count),
        Failure::Error(Error::UnclosedQuote(line)) => tr!("第 {} 行的引号没有配对", line),
        Failure::TimedOut => tr!("格式化花的时间太长，停下了。文件可能太大，或者嵌套得太深。").to_string(),
        Failure::OutOfMemory => tr!("格式化要用的内存太多，停下了。文件可能太大，或者嵌套得太深。").to_string(),
        Failure::TooLarge => tr!("格式化出来的字太多，没有换上。文件可能嵌套得太深，每层多缩进一截。").to_string(),
        Failure::Crashed => tr!("格式化程序出错退出了。文件可能嵌套得太深。").to_string(),
        Failure::Spawn(error) => tr!("没能启动格式化程序：{}", error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(path: &str) -> Option<Kind> {
        kind(path, Lang::detect(path, ""))
    }

    #[test]
    fn file_types_that_can_be_formatted() {
        assert_eq!(kind_of("/srv/app/package.json"), Some(Kind::Json));
        assert_eq!(kind_of("/srv/app/composer.lock"), Some(Kind::Json));
        assert_eq!(kind_of("/srv/app/server.js"), Some(Kind::Script));
        assert_eq!(kind_of("/srv/app/src/app.tsx"), Some(Kind::Script));
        assert_eq!(kind("/usr/local/bin/tool", Lang::detect("/usr/local/bin/tool", "#!/usr/bin/env node")), Some(Kind::Script));
        assert_eq!(kind_of("/srv/docker-compose.yml"), Some(Kind::Yaml));
        assert_eq!(kind_of("/etc/nginx/nginx.conf"), Some(Kind::Nginx));
        assert_eq!(kind_of("/etc/nginx/sites-available/example.com"), Some(Kind::Nginx));
        assert_eq!(kind_of("/usr/share/nginx/html/index.html"), Some(Kind::Html));
        assert_eq!(kind_of("/srv/app/style.scss"), Some(Kind::Scss));
        assert_eq!(kind_of("/srv/app/Cargo.toml"), Some(Kind::Toml));
        assert_eq!(kind_of("/srv/app/README.md"), Some(Kind::Markdown));
        assert_eq!(kind_of("/srv/app/App.vue"), Some(Kind::Vue));
        assert_eq!(kind_of("/srv/deploy.sh"), Some(Kind::Shell));
        assert_eq!(kind_of("/root/.bashrc"), Some(Kind::Shell));
        assert_eq!(kind("/usr/local/bin/backup", Lang::detect("/usr/local/bin/backup", "#!/bin/bash")), Some(Kind::Shell));
        assert_eq!(kind_of("/srv/app/main.go"), Some(Kind::Go));
        assert_eq!(kind_of("/srv/app/main.py"), Some(Kind::Python));
        assert_eq!(kind_of("/var/www/index.php"), Some(Kind::Php));
        assert_eq!(kind_of("/usr/local/openresty/lualib/a.lua"), Some(Kind::Lua));
        assert_eq!(kind_of("/srv/db/schema.sql"), Some(Kind::Sql));
        assert_eq!(kind_of("/srv/Dockerfile"), Some(Kind::Dockerfile));
        assert_eq!(kind_of("/srv/pom.xml"), Some(Kind::Xml));
        assert_eq!(kind_of("/Library/LaunchDaemons/a.plist"), Some(Kind::Xml));
        assert_eq!(kind_of("/usr/share/nginx/html/page.xhtml"), Some(Kind::Xml));
        // INI 这一类按是哪一家的（用户拿 .gitconfig 试过）
        for (path, expected) in [
            ("/root/.gitconfig", Kind::GitConfig),
            ("/srv/repo/.git/config", Kind::GitConfig),
            ("/srv/repo/.gitmodules", Kind::GitConfig),
            ("/srv/git/project.git/config", Kind::GitConfig),
            ("/etc/gitconfig", Kind::GitConfig),
            ("/home/u/.config/git/config", Kind::GitConfig),
            ("/etc/systemd/system/app.service", Kind::Systemd),
            ("/etc/systemd/system/app.service.d/override.conf", Kind::Systemd),
            ("/etc/systemd/journald.conf", Kind::Systemd),
            ("/home/u/.config/containers/systemd/web.container", Kind::Systemd),
            ("/etc/ssh/sshd_config", Kind::SshConfig),
            ("/etc/ssh/sshd_config.d/50-cloud-init.conf", Kind::SshConfig),
            ("/home/u/.ssh/config", Kind::SshConfig),
            ("/etc/php/8.2/fpm/php.ini", Kind::Ini),
            ("/etc/php/8.2/fpm/pool.d/www.conf", Kind::Ini),
            ("/etc/mysql/my.cnf", Kind::Ini),
            ("/etc/supervisor/conf.d/app.conf", Kind::Ini),
            ("/srv/app/.editorconfig", Kind::Ini),
            ("/etc/haproxy/haproxy.cfg", Kind::Ini),
        ] {
            assert_eq!(kind_of(path), Some(expected), "{path}");
        }
        // 值里的空白算数的（.env、.properties）和纯文字不格式化
        for path in ["/etc/hosts", "/srv/app/.env", "/srv/app/.env.production", "/srv/app/prod.env", "/srv/app/application.properties", "/srv/notes.txt"] {
            assert_eq!(kind_of(path), None, "{path}");
        }
    }

    #[test]
    fn failures_are_explained() {
        assert_eq!(explain(Failure::Error(Error::Syntax("Line 1, column 9: Expected ...".into()))), "Line 1, column 9: Expected ...");
        assert_eq!(explain(Failure::Error(Error::ExtraBrace(3))), "第 3 行多了一个右大括号");
        assert_eq!(explain(Failure::Error(Error::MissingBraces(2))), "少了 2 个右大括号");
        assert_eq!(explain(Failure::Error(Error::UnclosedQuote(1))), "第 1 行的引号没有配对");
        assert!(explain(Failure::TimedOut).contains("时间太长"));
    }
}
