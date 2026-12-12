//! sshl-format-go：Go（gofmt）和 shell 脚本（shfmt）的格式化，经真的子程序跑（同 SSHL 里）。

use std::path::Path;
use std::time::{Duration, Instant};

use sshl_format::{Error, Failure, Indent, Kind, LIMITS, Limits, run};

const TWO: Indent = Indent { width: 2, tabs: false };
const TABS: Indent = Indent { width: 4, tabs: true };

fn program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_sshl-format-go"))
}

fn format(kind: Kind, path: &str, text: &str, indent: Indent) -> Result<String, Failure> {
    run(program(), kind, path, text.into(), indent, LIMITS)
}

fn shell(path: &str, text: &str, indent: Indent) -> String {
    format(Kind::Shell, path, text, indent).unwrap()
}

fn syntax_error(result: Result<String, Failure>) -> String {
    match result {
        Err(Failure::Error(Error::Syntax(message))) => message,
        other => panic!("not a syntax error: {other:?}"),
    }
}

/// gofmt 的缩进一律是制表符，不管文件自己的。
#[test]
fn go_like_gofmt() {
    let text = "package main\nimport \"fmt\"\nfunc main(){\nx:=1 // keep\nfmt.Println( x )\n}\n";
    let out = format(Kind::Go, "/srv/app/main.go", text, TWO).unwrap();
    assert_eq!(out, "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tx := 1 // keep\n\tfmt.Println(x)\n}\n");
    assert_eq!(syntax_error(format(Kind::Go, "/srv/a.go", "package main\nfunc main() {\n", TWO)), "Line 2, column 15: expected '}', found 'EOF'");
}

#[test]
fn shell_like_shfmt() {
    let text = "#!/bin/bash\n# 注释\nif [ -f x ];then\necho  \"a  b\"\nfi\ncat <<EOF\n  keep   this\nEOF\nfor i in 1 2;do echo $i;done\n";
    assert_eq!(
        shell("/srv/deploy.sh", text, TWO),
        "#!/bin/bash\n# 注释\nif [ -f x ]; then\n  echo \"a  b\"\nfi\ncat <<EOF\n  keep   this\nEOF\nfor i in 1 2; do echo $i; done\n"
    );
    assert_eq!(shell("/srv/a.sh", "f() {\necho a\n}\n", TABS), "f() {\n\techo a\n}\n");
    assert_eq!(syntax_error(format(Kind::Shell, "/srv/a.sh", "if then fi\n", TWO)), "Line 1, column 1: `if` must be followed by a statement list");
}

/// shfmt 那几个写法选项照文件里多的那种：case 的分支缩不缩、`> file` 带不带空格、折行时 && 放哪头、函数的 { 另不另起一行。
#[test]
fn shell_keeps_the_files_own_style() {
    let indented = "case $1 in\n  a) echo a ;;\n  b) echo b ;;\nesac\n";
    assert_eq!(shell("/srv/a.sh", indented, TWO), indented);
    let flush = "case $1 in\na) echo a ;;\nesac\n";
    assert_eq!(shell("/srv/a.sh", flush, TWO), flush);
    assert_eq!(shell("/srv/a.sh", "echo a > out\necho b >>  log\necho c 2>&1\n", TWO), "echo a > out\necho b >> log\necho c 2>&1\n");
    assert_eq!(shell("/srv/a.sh", "echo a >out\necho b >log\n", TWO), "echo a >out\necho b >log\n");
    let next_line = "make \\\n  && make install\n";
    assert_eq!(shell("/srv/a.sh", next_line, TWO), next_line);
    let end_of_line = "make &&\n  make install\n";
    assert_eq!(shell("/srv/a.sh", end_of_line, TWO), end_of_line);
    let allman = "f()\n{\n  echo a\n}\n";
    assert_eq!(shell("/srv/a.sh", allman, TWO), allman);
}

/// 照 shfmt 认是哪种 shell：#!/bin/sh 的脚本里有 bash 的写法也照样格式化（CentOS 上 sh 就是 bash），.zshrc 按 zsh 读。
#[test]
fn shell_dialects() {
    let sh = "#!/bin/sh\nif [[ -n $x ]];then echo y;fi\n";
    assert_eq!(shell("/srv/a.sh", sh, TWO), "#!/bin/sh\nif [[ -n $x ]]; then echo y; fi\n");
    let zsh = "print -l ${(s:,:)x}\n";
    assert_eq!(shell("/root/.zshrc", zsh, TWO), zsh);
    assert!(syntax_error(format(Kind::Shell, "/srv/a.bash", zsh, TWO)).starts_with("Line 1, column "));
}

/// Go 的堆超了上限：子程序自己退出（Go 的内存不经过 Rust 的分配器，是 Go 那边看着的）。
#[test]
fn too_much_memory_stops_the_go_formatter() {
    let text = "echo a b c d e f g h\n".repeat(400_000);
    let limits = Limits { memory: 16 << 20, ..LIMITS };
    assert!(matches!(run(program(), Kind::Shell, "/srv/a.sh", text, TWO, limits), Err(Failure::OutOfMemory)));
}

/// 嵌套很深的输入：出错、停下或者报错，都只是这一次没成，不会一直卡着。
#[test]
fn deep_nesting_does_not_hang() {
    let limits = Limits { time: Duration::from_secs(5), ..LIMITS };
    for (kind, text) in [
        (Kind::Shell, format!("echo {}{}\n", "$(".repeat(100_000), ")".repeat(100_000))),
        (Kind::Go, format!("package a\nvar x = {}1{}\n", "(".repeat(100_000), ")".repeat(100_000))),
    ] {
        let start = Instant::now();
        let result = run(program(), kind, "/srv/a", text, TWO, limits);
        assert!(result.is_err(), "{kind:?}");
        assert!(start.elapsed() < Duration::from_secs(8), "{kind:?}: {:?}", start.elapsed());
    }
}

/// 格式化出来的字超过上限：SSHL 读到上限就关掉管道，链接了 Go 运行时的子程序照样马上退出（不用等到超时）。
#[test]
fn a_huge_result_is_not_taken() {
    let text = format!("{}true\n{}", "{\n".repeat(3_000), "}\n".repeat(3_000));
    let limits = Limits { output: 1 << 20, ..LIMITS };
    let start = Instant::now();
    assert!(matches!(run(program(), Kind::Shell, "/srv/a.sh", text, TWO, limits), Err(Failure::TooLarge)));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}
