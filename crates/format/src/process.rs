//! 格式化子程序 `sshl-format`：SSHL 起它，把字从标准输入写进去，它格式化好了从标准输出写回来。
//! 格式化器碰到嵌套很深的输入会出事（release 实测，256 MB 的栈）：一万层的 JS 数组（20 KB）dprint 跑十分钟没完；
//! 十万层的 CSS、一百万层的括号把栈撑爆；十万层的 HTML、YAML 每层多缩进一截，输出 20 GB。
//! 在 SSHL 里跑的话卡住的线程停不下来，栈溢出带走整个程序和所有会话。所以放在别的进程里：跑太久杀掉，
//! 内存用超了它自己退出（`CappedAllocator`），出了别的事也只是这一次格式化没成（上限见 `LIMITS`）。起一个子程序只多几毫秒。
//!
//! 约定：`sshl-format <种类> <缩进宽度> tabs|spaces <内存上限（字节）> <路径>`，字从标准输入进。退出码 0：标准输出是格式化好的字；
//! 1：标准输出是报错（`Error::encode`）；`OUT_OF_MEMORY`：内存超了上限；别的（栈撑爆了、panic、参数不对）：出错退出。

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::{Error, Indent, Kind, format};

/// 格式化子程序最多跑多久、最多用多少内存（堆）。
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub time: Duration,
    pub memory: usize,
}

/// 编辑器用的上限。编辑器最大开 10 MB 的文件，release 实测 10 MB 的各种文件最慢 1.2 秒（YAML），
/// 内存最多的是 CSS（1–1.5 GiB，计入分配器的；JSON 0.1、JS 0.4、HTML 1 GiB 上下）。出事的输入（嵌套很深、每层多缩进一截）不设上限的话能吃掉几十 GB。
pub const LIMITS: Limits = Limits { time: Duration::from_secs(10), memory: 2 << 30 };
/// 子程序里的内存上限（`child_main` 按参数设）。
static MEMORY_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
/// 内存超了上限时的退出码。
const OUT_OF_MEMORY: i32 = 3;
/// 格式化在这么大栈的线程上跑：格式化器都是递归的，嵌套深一些的正常文件也够用。栈只有用到的那些页才真占内存。
const STACK: usize = 256 << 20;

/// 格式化没成。
#[derive(Debug)]
pub enum Failure {
    /// 格式化器报的错（多半是文件里有语法错误）。
    Error(Error),
    /// 跑太久，杀掉了。
    TimedOut,
    /// 内存用得太多，停下了。
    OutOfMemory,
    /// 格式化子程序出错退出了（栈撑爆了、panic）。
    Crashed,
    /// 格式化子程序起不来（没找到）。
    Spawn(std::io::Error),
}

/// 用格式化子程序 `program` 格式化（参数同 `format`），超过 `limits` 就停下。会一直等到它结束：别在界面线程上调。
pub fn run(program: &Path, kind: Kind, path: &str, text: String, indent: Indent, limits: Limits) -> Result<String, Failure> {
    let (width, memory) = (indent.width.to_string(), limits.memory.to_string());
    let mut child = Command::new(program)
        .args([kind.name(), &width, if indent.tabs { "tabs" } else { "spaces" }, &memory, path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(Failure::Spawn)?;
    // 读、写各一个线程：子程序卡住不读、不写时，这边照样按时杀掉它（杀掉后管道断了，两个线程跟着结束）。
    // 写不进去（子程序已经没了）不要紧，看退出码
    let mut input = child.stdin.take().expect("标准输入是管道");
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(text.as_bytes());
    });
    let mut output = child.stdout.take().expect("标准输出是管道");
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        output.read_to_end(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + limits.time;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Ok(None) => break None,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Crashed);
            }
        }
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = (writer.join(), reader.join());
        return Err(Failure::TimedOut);
    };
    let _ = writer.join();
    let out = reader.join().ok().and_then(Result::ok).unwrap_or_default();
    match status.code() {
        Some(0) => String::from_utf8(out).map_err(|_| Failure::Crashed),
        Some(1) => Err(String::from_utf8(out).ok().as_deref().and_then(Error::decode).map_or(Failure::Crashed, Failure::Error)),
        Some(OUT_OF_MEMORY) => Err(Failure::OutOfMemory),
        _ => Err(Failure::Crashed),
    }
}

/// 格式化子程序的 main（见开头的约定），返回退出码。
pub fn child_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [kind, width, tabs, memory, path] = args.as_slice() else { return 2 };
    let (Some(kind), Ok(width), Ok(memory)) = (Kind::from_name(kind), width.parse(), memory.parse()) else { return 2 };
    let indent = Indent { width, tabs: tabs == "tabs" };
    MEMORY_LIMIT.store(memory, Ordering::Relaxed);
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        return 2;
    }
    let path = path.clone();
    let worker = std::thread::Builder::new().stack_size(STACK).spawn(move || format(kind, &path, &text, indent));
    // panic 了算出错退出（说明写在标准错误上，SSHL 不看）
    let Ok(Ok(result)) = worker.map(|worker| worker.join()) else { return 101 };
    let (code, out) = match result {
        Ok(text) => (0, text),
        Err(error) => (1, error.encode()),
    };
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(out.as_bytes()).and_then(|()| stdout.flush()).is_err() {
        return 2;
    }
    code
}

/// 格式化子程序的内存分配器（`#[global_allocator]`，SSHL 里不用）：记着用了多少，超过上限就直接退出（`OUT_OF_MEMORY`）。
#[derive(Default)]
pub struct CappedAllocator {
    used: AtomicUsize,
}

impl CappedAllocator {
    pub const fn new() -> Self {
        Self { used: AtomicUsize::new(0) }
    }

    fn take(&self, size: usize) {
        if self.used.fetch_add(size, Ordering::Relaxed).saturating_add(size) > MEMORY_LIMIT.load(Ordering::Relaxed) {
            // 在分配器里：不能再分配，也不能跑退出时的清理
            unsafe { libc::_exit(OUT_OF_MEMORY) }
        }
    }

    fn give(&self, size: usize) {
        self.used.fetch_sub(size, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CappedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.take(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        self.take(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        self.give(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            self.take(new_size - layout.size());
        } else {
            self.give(layout.size() - new_size);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
