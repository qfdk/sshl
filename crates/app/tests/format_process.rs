//! 格式化子程序 sshl-format（编辑器的「格式化文档」）：在单独的进程里跑，卡住、栈撑爆、内存用超都只是这一次格式化没成。
//! 输入是 release 实测出事的那几种（见 sshl-format 的 process.rs）。

use std::path::Path;
use std::time::{Duration, Instant};

use sshl_format::{Error, Failure, Indent, Kind, LIMITS, Limits, run};

const TWO: Indent = Indent { width: 2, tabs: false };

fn program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_sshl-format"))
}

#[test]
fn formats_in_another_process() {
    let out = run(program(), Kind::Json, "/srv/app/package.json", r#"{"a":1,"b":[1,2]}"#.into(), TWO, LIMITS).unwrap();
    assert_eq!(out, "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ]\n}\n");
    let tabs = Indent { width: 4, tabs: true };
    let out = run(program(), Kind::Nginx, "/etc/nginx/nginx.conf", "a {\nb;\n}\n".into(), tabs, LIMITS).unwrap();
    assert_eq!(out, "a {\n\tb;\n}\n");
}

/// 文件里的错误原样带回来：哪一行哪一列（nginx 的是 SSHL 自己的话，带回来的是哪种错和行号）。
#[test]
fn errors_in_the_file_come_back() {
    match run(program(), Kind::Json, "/srv/a.json", "{\"a\": 1,, }".into(), TWO, LIMITS) {
        Err(Failure::Error(Error::Syntax(message))) => assert!(message.starts_with("Line 1, column 9"), "{message}"),
        other => panic!("{other:?}"),
    }
    match run(program(), Kind::Nginx, "/etc/nginx/nginx.conf", "a {\n}\n}\n".into(), TWO, LIMITS) {
        Err(Failure::Error(Error::ExtraBrace(3))) => {}
        other => panic!("{other:?}"),
    }
}

/// 一万层的数组（20 KB）dprint 跑十分钟都没完：到时候杀掉。
#[test]
fn a_formatter_that_never_finishes_is_stopped() {
    let text = format!("x={}{};", "[".repeat(10_000), "]".repeat(10_000));
    let start = Instant::now();
    let limits = Limits { time: Duration::from_secs(1), ..LIMITS };
    assert!(matches!(run(program(), Kind::Script, "/srv/a.js", text, TWO, limits), Err(Failure::TimedOut)));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

/// 十万层的 CSS 把格式化子程序的栈撑爆：它没了，这边（测试进程，在 SSHL 里就是 SSHL）照常。
#[test]
fn a_stack_overflow_takes_only_the_formatter_down() {
    let text = format!("{}{}", "a{".repeat(100_000), "}".repeat(100_000));
    assert!(matches!(run(program(), Kind::Scss, "/srv/a.scss", text, TWO, LIMITS), Err(Failure::Crashed)));
}

#[test]
fn too_much_memory_stops_the_formatter() {
    let text = format!("[{}]", vec![r#"{"id":1,"tags":["a","b"],"nested":{"x":[1,2,3]}}"#; 20_000].join(","));
    let limits = Limits { memory: 4 << 20, ..LIMITS };
    assert!(matches!(run(program(), Kind::Json, "/srv/a.json", text, TWO, limits), Err(Failure::OutOfMemory)));
}

#[test]
fn a_missing_formatter_is_reported() {
    let missing = Path::new("/nonexistent/sshl-format");
    assert!(matches!(run(missing, Kind::Json, "/srv/a.json", "{}".into(), TWO, LIMITS), Err(Failure::Spawn(_))));
}
