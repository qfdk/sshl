//! 格式化子程序 sshl-format-go（约定见 sshl-format 的 process.rs，同 sshl-format）：Go 和 shell 脚本的格式化，
//! 格式化器是 Go 写的（gofmt 的 go/format、shfmt 的 mvdan.cc/sh），在 go/ 下面，编成静态库链接进来（build.rs）。
//! 和 sshl 放在同一个目录（SSHL.app/Contents/MacOS/、target/debug/）。

use std::ffi::{c_char, c_int, c_uint};

use sshl_format::{Error, Formatter, Indent, Kind};

unsafe extern "C" {
    fn sshl_format_go(src: *const c_char, len: usize, out: *mut *mut c_char, out_len: *mut usize) -> c_int;
    fn sshl_format_shell(
        path: *const c_char,
        path_len: usize,
        src: *const c_char,
        len: usize,
        indent: c_uint,
        out: *mut *mut c_char,
        out_len: *mut usize,
    ) -> c_int;
    fn sshl_limit_memory(limit: usize);
}

fn format(kind: Kind, path: &str, text: &str, indent: Indent) -> Result<String, Error> {
    let mut out = std::ptr::null_mut();
    let mut len = 0;
    let status = match kind {
        Kind::Go => unsafe { sshl_format_go(text.as_ptr().cast(), text.len(), &mut out, &mut len) },
        Kind::Shell => {
            let indent = if indent.tabs { 0 } else { indent.width as c_uint };
            unsafe { sshl_format_shell(path.as_ptr().cast(), path.len(), text.as_ptr().cast(), text.len(), indent, &mut out, &mut len) }
        }
        _ => unreachable!("{kind:?} 由 sshl-format 格式化"),
    };
    // Go 那边 malloc 的，拷出来就还回去
    let bytes = unsafe { std::slice::from_raw_parts(out as *const u8, len) }.to_vec();
    unsafe { libc::free(out.cast()) };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    match status {
        0 => Ok(text),
        _ => Err(Error::Syntax(text)),
    }
}

fn limit_memory(bytes: usize) {
    unsafe { sshl_limit_memory(bytes) }
}

fn main() {
    std::process::exit(sshl_format::child_main(&Formatter { format, limit_memory }));
}
