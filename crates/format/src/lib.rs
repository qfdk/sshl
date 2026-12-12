//! SSHL 编辑器「格式化文档」的约定：能格式化哪几类文件（`Kind`）、缩进、报错，和起格式化子程序、等它的那一套（`process.rs`）。
//! 格式化器本身不在这里：Rust 写的在 `sshl-formatters`（子程序 sshl-format），Go 写的在 `crates/format-go`（子程序 sshl-format-go）。
//! SSHL 主程序只链接这个包：格式化器（Ruff 依赖的 salsa 带静态构造函数，链接器删不掉）一个都不进主程序，启动时也不跑它们的初始化。

mod process;

pub use process::{CappedAllocator, Failure, Formatter, LIMITS, Limits, child_main, run};

/// 能格式化的几类文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Json,
    /// JavaScript / TypeScript（含 JSX）。
    Script,
    Yaml,
    Toml,
    Markdown,
    Css,
    Scss,
    Sass,
    Less,
    Html,
    Vue,
    Svelte,
    Nginx,
    Xml,
    Python,
    Php,
    Lua,
    Sql,
    Dockerfile,
    /// sshl-format-go 里格式化（gofmt）。
    Go,
    /// shell 脚本（sh、bash、zsh、mksh），sshl-format-go 里格式化（shfmt）。
    Shell,
    /// git 的配置（.gitconfig、.git/config、.gitmodules）。
    GitConfig,
    /// systemd 的单元（.service 这些）和配置。
    Systemd,
    /// OpenSSH 的 ssh_config、sshd_config、~/.ssh/config。
    SshConfig,
    /// 别的 INI 一类「键 = 值」配置（php.ini、my.cnf、supervisor……）。
    Ini,
}

impl Kind {
    const ALL: [Kind; 25] = [
        Kind::Json,
        Kind::Script,
        Kind::Yaml,
        Kind::Toml,
        Kind::Markdown,
        Kind::Css,
        Kind::Scss,
        Kind::Sass,
        Kind::Less,
        Kind::Html,
        Kind::Vue,
        Kind::Svelte,
        Kind::Nginx,
        Kind::Xml,
        Kind::Python,
        Kind::Php,
        Kind::Lua,
        Kind::Sql,
        Kind::Dockerfile,
        Kind::Go,
        Kind::Shell,
        Kind::GitConfig,
        Kind::Systemd,
        Kind::SshConfig,
        Kind::Ini,
    ];

    /// 哪个格式化子程序格式化它（和 SSHL 在同一个目录里）。Go 写的格式化器单独一个：Go 的运行时不进 sshl-format，
    /// 它要的 macOS 12 也只限制这两种文件。
    pub fn program(self) -> &'static str {
        match self {
            Kind::Go | Kind::Shell => "sshl-format-go",
            _ => "sshl-format",
        }
    }

    /// 传给格式化子程序的名字。
    fn name(self) -> &'static str {
        match self {
            Kind::Json => "json",
            Kind::Script => "script",
            Kind::Yaml => "yaml",
            Kind::Toml => "toml",
            Kind::Markdown => "markdown",
            Kind::Css => "css",
            Kind::Scss => "scss",
            Kind::Sass => "sass",
            Kind::Less => "less",
            Kind::Html => "html",
            Kind::Vue => "vue",
            Kind::Svelte => "svelte",
            Kind::Nginx => "nginx",
            Kind::Xml => "xml",
            Kind::Python => "python",
            Kind::Php => "php",
            Kind::Lua => "lua",
            Kind::Sql => "sql",
            Kind::Dockerfile => "dockerfile",
            Kind::Go => "go",
            Kind::Shell => "shell",
            Kind::GitConfig => "gitconfig",
            Kind::Systemd => "systemd",
            Kind::SshConfig => "sshconfig",
            Kind::Ini => "ini",
        }
    }

    fn from_name(name: &str) -> Option<Kind> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// 按 Tab 时插什么、制表符显示多宽（编辑器照文件自己的认出来），格式化也按它缩进。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub width: usize,
    pub tabs: bool,
}

/// 格式化不了：多半是文件里有语法错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// 格式化器的报错（英文）：哪一行哪一列、什么错。
    Syntax(String),
    /// nginx：第几行多了一个右大括号。
    ExtraBrace(usize),
    /// nginx：少了几个右大括号。
    MissingBraces(usize),
    /// nginx：第几行的引号没有配对。
    UnclosedQuote(usize),
}

impl Error {
    /// 格式化子程序写给 SSHL 的样子：第一个词是哪种错。
    fn encode(&self) -> String {
        match self {
            Error::Syntax(message) => format!("syntax {message}"),
            Error::ExtraBrace(line) => format!("extra-brace {line}"),
            Error::MissingBraces(count) => format!("missing-braces {count}"),
            Error::UnclosedQuote(line) => format!("unclosed-quote {line}"),
        }
    }

    fn decode(text: &str) -> Option<Error> {
        let (code, rest) = text.split_once(' ').unwrap_or((text, ""));
        let number = || rest.parse().ok();
        Some(match code {
            "syntax" => Error::Syntax(rest.to_string()),
            "extra-brace" => Error::ExtraBrace(number()?),
            "missing-braces" => Error::MissingBraces(number()?),
            "unclosed-quote" => Error::UnclosedQuote(number()?),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_errors_survive_the_trip_to_the_formatting_process() {
        for kind in Kind::ALL {
            assert_eq!(Kind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(Kind::from_name("env"), None);
        assert_eq!(Kind::Go.program(), "sshl-format-go");
        assert_eq!(Kind::Shell.program(), "sshl-format-go");
        assert_eq!(Kind::Python.program(), "sshl-format");
        for error in [Error::Syntax("Line 1, column 9: Expected ...".into()), Error::ExtraBrace(3), Error::MissingBraces(2), Error::UnclosedQuote(1)] {
            assert_eq!(Error::decode(&error.encode()), Some(error));
        }
        assert_eq!(Error::decode("syntax "), Some(Error::Syntax(String::new())));
        assert_eq!(Error::decode("extra-brace x"), None);
        assert_eq!(Error::decode("something"), None);
    }
}
