//! 把 go/ 下面的 Go 代码编成静态库（c-archive），链接进 sshl-format-go。要装 Go（brew install go）。
//! Go 1.24 起要 macOS 12，所以单独一个子程序：SSHL 本身和 sshl-format 照样支持 macOS 11，只有 Go、shell 的格式化用不了。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    // 目录：里面哪个文件改了都重编
    println!("cargo:rerun-if-changed=go");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo 给的 OUT_DIR"));
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "amd64",
        other => panic!("sshl-format-go 不支持这种 CPU：{other:?}"),
    };
    let status = Command::new("go")
        .args(["build", "-buildmode=c-archive", "-trimpath", "-buildvcs=false", "-o"])
        .arg(out.join("libsshlgo.a"))
        .current_dir("go")
        .env("CGO_ENABLED", "1")
        .env("GOOS", "darwin")
        .env("GOARCH", arch)
        // cgo 那部分 C 代码按 Go 支持的最老系统编，不按这台机器的
        .env("MACOSX_DEPLOYMENT_TARGET", "12.0")
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => panic!("go build 失败（{status}）"),
        Err(error) => panic!("没找到 go（brew install go）：{error}"),
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=sshlgo");
}
