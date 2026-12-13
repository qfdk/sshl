//! macOS 的文件系统改动记录（FSEvents）：从某一条记录起，哪些目录里的东西变过。本机磁盘重扫只重新列这些目录（`disk_index`）。
//!
//! 记录是 fseventsd 记的，比改动晚：刚改完马上回放会漏掉。所以回放时先在临时目录里建一个独一无二的小目录再删掉，
//! 等它出现在记录里——记录按先后排，它到了，在它之前的改动就都到了。流要带 NoDefer：不带的话 fseventsd 闲着时
//! 攒着一起送，探测目录要等到 1.5 秒（实测十几毫秒到 1.5 秒不等，`FSEventStreamFlushSync` 也催不动），带了次次十几毫秒。
//! 卷上正有大批改动时可能更晚：回放完再等 [`PROBE_GRACE`] 还没到，就收下已经到了的，没到的下次重扫时会回放到。
//! 系统顾不上的时候会丢记录（报「从头重看」）：马上返回，调用的人整个重扫。
//! 一直开着在写的文件关掉之前不进记录（实测：开着写了 20 MB，记录里一条都没有），这个由 `disk_index` 另外补。

use std::ffi::{c_char, c_void, CStr, CString};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[allow(non_upper_case_globals, non_snake_case)]
mod ffi {
    use std::ffi::{c_char, c_void};

    pub type Callback = extern "C" fn(*const c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);

    #[repr(C)]
    pub struct StreamContext {
        pub version: isize,
        pub info: *mut c_void,
        pub retain: *const c_void,
        pub release: *const c_void,
        pub copy_description: *const c_void,
    }

    /// CFArrayCallBacks：只用它的地址。
    #[repr(C)]
    pub struct ArrayCallBacks {
        _opaque: [u8; 0],
    }

    pub const UTF8: u32 = 0x0800_0100;
    pub const MUST_SCAN_SUBDIRS: u32 = 0x01;
    pub const USER_DROPPED: u32 = 0x02;
    pub const KERNEL_DROPPED: u32 = 0x04;
    pub const IDS_WRAPPED: u32 = 0x08;
    pub const HISTORY_DONE: u32 = 0x10;
    /// 建流的标记：有改动马上送，不攒（kFSEventStreamCreateFlagNoDefer）。
    pub const NO_DEFER: u32 = 0x02;

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        pub fn FSEventsGetCurrentEventId() -> u64;
        pub fn FSEventsCopyUUIDForDevice(device: libc::dev_t) -> *const c_void;
        pub fn FSEventStreamCreateRelativeToDevice(
            allocator: *const c_void,
            callback: Callback,
            context: *mut StreamContext,
            device: libc::dev_t,
            paths: *const c_void,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> *mut c_void;
        pub fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
        pub fn FSEventStreamStart(stream: *mut c_void) -> u8;
        pub fn FSEventStreamStop(stream: *mut c_void);
        pub fn FSEventStreamInvalidate(stream: *mut c_void);
        pub fn FSEventStreamRelease(stream: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub static kCFTypeArrayCallBacks: ArrayCallBacks;
        pub fn CFArrayCreate(allocator: *const c_void, values: *const *const c_void, count: isize, callbacks: *const ArrayCallBacks) -> *const c_void;
        pub fn CFStringCreateWithCString(allocator: *const c_void, string: *const c_char, encoding: u32) -> *const c_void;
        pub fn CFUUIDCreateString(allocator: *const c_void, uuid: *const c_void) -> *const c_void;
        pub fn CFStringGetCString(string: *const c_void, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
        pub fn CFRelease(object: *const c_void);
    }

    extern "C" {
        pub fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut c_void;
        pub fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
        pub fn dispatch_release(object: *mut c_void);
    }
}

/// 回放出来的改动。路径都相对卷的根：没有开头和结尾的 /，卷的根自己是空的。
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// 里面的东西变过的目录（加了、删了、改了名、写完关掉了一个文件……）。
    pub dirs: Vec<Vec<u8>>,
    /// 系统来不及记细、只说「这下面都要重看」的目录。
    pub subtrees: Vec<Vec<u8>>,
    /// 记录断了（丢了事件、编号绕回）：只能整个重扫。
    pub everything: bool,
    /// 记到哪一条为止：下次从这里接着回放。
    pub until: u64,
}

/// 现在记到第几条了。
pub(crate) fn current_id() -> u64 {
    // SAFETY: 没有参数，只读系统的计数
    unsafe { ffi::FSEventsGetCurrentEventId() }
}

/// 这个卷的改动记录的编号：记录被清掉重来过就变了（之前的编号对不上了）。卷上没有记录时是 None。
pub(crate) fn volume_id(device: u64) -> Option<String> {
    // SAFETY: Copy / Create 出来的对象各自 CFRelease 一次；缓冲区大小如实给出
    unsafe {
        let uuid = ffi::FSEventsCopyUUIDForDevice(device as libc::dev_t);
        if uuid.is_null() {
            return None;
        }
        let text = ffi::CFUUIDCreateString(null(), uuid);
        ffi::CFRelease(uuid);
        if text.is_null() {
            return None;
        }
        let mut buffer = [0 as c_char; 64];
        let ok = ffi::CFStringGetCString(text, buffer.as_mut_ptr(), buffer.len() as isize, ffi::UTF8) != 0;
        ffi::CFRelease(text);
        ok.then(|| CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned())
    }
}

/// 探测目录建好之后最多等它这么久（回放完了才算）：一般十几毫秒就到。
const PROBE_GRACE: Duration = Duration::from_secs(1);

/// 一个进程同一时刻只开一个流：几个流同时开着、卷上又在大量改动时，系统会丢事件、报「从头重看」
/// （实测每秒上千条改动：一个流五次都没丢，两个流丢 8 条，四个流丢 26 条）。
static ONE_STREAM: Mutex<()> = Mutex::new(());

/// 从第 `since` 条之后到现在，卷（`device`）上哪些目录变过。临时目录要和它在同一个卷上（见模块说明里的探测）。
/// `timeout` 之内连回放都没完就报错（调用的人整个重扫）。
pub(crate) fn changes_since(device: u64, since: u64, timeout: Duration) -> io::Result<Changes> {
    let _one = ONE_STREAM.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("sshl-scan-sync-{}", uuid::Uuid::new_v4().simple());
    let collector = Box::new(Collector { marker: name.clone().into_bytes(), state: Mutex::default(), arrived: Condvar::new() });
    collector.state.lock().unwrap_or_else(|e| e.into_inner()).changes.until = since;
    let info: *const Collector = &*collector;
    let mut context = ffi::StreamContext { version: 0, info: info.cast_mut().cast(), retain: null(), release: null(), copy_description: null() };
    // SAFETY: CF 对象建出来就交给流（它自己留一份）再放掉；collector 活到流停下、队列里的回调跑完之后
    let stream = unsafe {
        let root = ffi::CFStringCreateWithCString(null(), c"".as_ptr(), ffi::UTF8);
        let paths = ffi::CFArrayCreate(null(), &root, 1, &raw const ffi::kCFTypeArrayCallBacks);
        ffi::CFRelease(root);
        let stream = ffi::FSEventStreamCreateRelativeToDevice(null(), on_events, &mut context, device as libc::dev_t, paths, since, 0.0, ffi::NO_DEFER);
        ffi::CFRelease(paths);
        stream
    };
    if stream.is_null() {
        return Err(io::Error::other("FSEventStreamCreate failed"));
    }
    // SAFETY: 队列建出来只给这个流用，最后放掉
    let queue = unsafe { ffi::dispatch_queue_create(c"sshl.fsevents".as_ptr(), null()) };
    // SAFETY: stream、queue 都是刚建的
    let started = unsafe {
        ffi::FSEventStreamSetDispatchQueue(stream, queue);
        ffi::FSEventStreamStart(stream) != 0
    };
    let result = match started {
        true => probe(&name).and_then(|()| collector.wait(Instant::now(), timeout)),
        false => Err(io::Error::other("FSEventStreamStart failed")),
    };
    // SAFETY: 停下、作废之后不会再有新的回调；dispatch_sync_f 等队列里正在跑的那个跑完，之后才放掉 collector
    unsafe {
        if started {
            ffi::FSEventStreamStop(stream);
        }
        ffi::FSEventStreamInvalidate(stream);
        ffi::dispatch_sync_f(queue, null_mut(), drained);
        ffi::FSEventStreamRelease(stream);
        ffi::dispatch_release(queue);
    }
    result?;
    let state = collector.state.into_inner().unwrap_or_else(|e| e.into_inner());
    Ok(state.changes)
}

/// 在临时目录里建 `name`、在里面建一个再删掉（这一下记在 `name/` 名下，独一无二），最后删掉 `name`。
fn probe(name: &str) -> io::Result<()> {
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir(&dir)?;
    let inner = dir.join("x");
    let made = std::fs::create_dir(&inner).and_then(|()| std::fs::remove_dir(&inner));
    let removed = std::fs::remove_dir(&dir);
    made.and(removed)
}

struct Collector {
    /// 探测目录的名字（`sshl-scan-sync-…`）。
    marker: Vec<u8>,
    state: Mutex<Collected>,
    arrived: Condvar,
}

#[derive(Default)]
struct Collected {
    changes: Changes,
    /// 探测目录那一条到了。
    probed: bool,
    /// 记下来的都回放完了（之后来的是新的改动）。
    replayed: bool,
}

impl Collector {
    /// 等到探测目录那一条（或者丢了记录：不用再等）；回放完过了宽限期还没到也算等到了。`probed_at`：建探测目录的时候。
    fn wait(&self, probed_at: Instant, timeout: Duration) -> io::Result<()> {
        let (grace, deadline) = (probed_at + PROBE_GRACE, probed_at + timeout);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            if state.probed || state.changes.everything || (state.replayed && now >= grace) {
                return Ok(());
            }
            if now >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "FSEvents did not catch up"));
            }
            let until = if state.replayed { grace.min(deadline) } else { deadline };
            state = self.arrived.wait_timeout(state, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

extern "C" fn on_events(_stream: *const c_void, info: *mut c_void, count: usize, paths: *mut c_void, flags: *const u32, ids: *const u64) {
    // SAFETY: info 是 changes_since 里的 Collector，流停下、这个回调跑完之前一直活着；其余三个是系统给的 count 项的数组，
    // 路径是以 NUL 结尾的 C 字符串（建流时没要 CF 类型）
    let (collector, paths, flags, ids) = unsafe {
        (
            &*(info as *const Collector),
            std::slice::from_raw_parts(paths as *const *const c_char, count),
            std::slice::from_raw_parts(flags, count),
            std::slice::from_raw_parts(ids, count),
        )
    };
    let mut state = collector.state.lock().unwrap_or_else(|e| e.into_inner());
    for ((&path, &flag), &id) in paths.iter().zip(flags).zip(ids) {
        // 探测之后的留给下次（按先后到，后面的编号都更大）
        if state.probed {
            break;
        }
        if flag & ffi::HISTORY_DONE != 0 {
            state.replayed = true;
            continue;
        }
        // SAFETY: 见上
        let path = trim_slashes(unsafe { CStr::from_ptr(path) }.to_bytes());
        if path.ends_with(&collector.marker) {
            state.probed = true;
            state.changes.until = id;
            continue;
        }
        let changes = &mut state.changes;
        if flag & (ffi::USER_DROPPED | ffi::KERNEL_DROPPED | ffi::IDS_WRAPPED) != 0 {
            changes.everything = true;
        }
        let path = path.to_vec();
        if flag & ffi::MUST_SCAN_SUBDIRS != 0 {
            changes.subtrees.push(path);
        } else {
            changes.dirs.push(path);
        }
        changes.until = changes.until.max(id);
    }
    if state.probed || state.replayed || state.changes.everything {
        collector.arrived.notify_all();
    }
}

extern "C" fn drained(_: *mut c_void) {}

fn trim_slashes(path: &[u8]) -> &[u8] {
    let start = path.iter().position(|&b| b != b'/').unwrap_or(path.len());
    let end = path.iter().rposition(|&b| b != b'/').map_or(start, |at| at + 1);
    &path[start..end.max(start)]
}

/// `path` 在它所在的卷上的路径（改动记录里的写法：相对卷的根，没有开头的 /）。数据卷上的目录经系统的固定链接
/// （firmlink）也叫 `/Users/…`、`/private/…`，这里一律换成卷上真正的位置。
pub(crate) fn device_relative(path: &str) -> Option<Vec<u8>> {
    let c_path = CString::new(path).ok()?;
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: libc::ATTR_CMNEXT_NOFIRMLINKPATH,
    };
    let mut buffer = vec![0u8; 4 + 20 + 8 + libc::PATH_MAX as usize + 1];
    // SAFETY: c_path 以 NUL 结尾；request、buffer 活着且大小如实给出
    let status = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&raw mut request).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
        )
    };
    if status != 0 {
        return None;
    }
    // 长度、实际给了哪些属性（5 组）、然后是路径的 attrreference_t（相对它自己的偏移、含 NUL 的长度）
    let read_u32 = |at: usize| Some(u32::from_ne_bytes(buffer.get(at..at + 4)?.try_into().ok()?));
    if read_u32(4 + 16)? & libc::ATTR_CMNEXT_NOFIRMLINKPATH == 0 {
        return None;
    }
    let offset = read_u32(24)? as i32;
    let length = read_u32(28)? as usize;
    let start = usize::try_from(24 + i64::from(offset)).ok()?;
    let full = buffer.get(start..start + length.saturating_sub(1))?;
    let mount = mount_point(path)?;
    let rest = full.strip_prefix(mount.as_bytes())?;
    if !rest.is_empty() && !rest.starts_with(b"/") && mount != "/" {
        return None;
    }
    Some(trim_slashes(rest).to_vec())
}

/// `path` 所在的卷挂在哪。
pub(crate) fn mount_point(path: &str) -> Option<String> {
    let c_path = CString::new(path).ok()?;
    // SAFETY: statfs 只往 info 里写；f_mntonname 是内核填的、以 NUL 结尾的路径
    unsafe {
        let mut info: libc::statfs = std::mem::zeroed();
        if libc::statfs(c_path.as_ptr(), &mut info) != 0 {
            return None;
        }
        Some(CStr::from_ptr(info.f_mntonname.as_ptr()).to_string_lossy().into_owned())
    }
}

/// `path` 所在的卷（APFS 是这一个卷，不是整个容器）用了多少字节。写进去、删掉马上就变（实测）。
pub(crate) fn volume_used(path: &str) -> Option<u64> {
    let mount = CString::new(mount_point(path)?).ok()?;
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buffer = [0u8; 4 + 20 + 8];
    // SAFETY: mount 以 NUL 结尾；request、buffer 活着且大小如实给出
    let status = unsafe { libc::getattrlist(mount.as_ptr(), (&raw mut request).cast(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };
    if status != 0 {
        return None;
    }
    let returned = u32::from_ne_bytes(buffer[8..12].try_into().ok()?);
    if returned & libc::ATTR_VOL_SPACEUSED == 0 {
        return None;
    }
    Some(u64::from_ne_bytes(buffer[24..32].try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// 回放：探测之前改过的目录都在（路径相对卷的根），回放到哪一条记下来了。
    #[test]
    fn changes_since_lists_the_folders_changed_before_it_returns() {
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = std::env::temp_dir().join(format!("sshl-fsevents-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let device = std::fs::metadata(&root).unwrap().dev();
        let since = current_id();
        std::fs::create_dir(root.join("made")).unwrap();
        std::fs::write(root.join("made/f.txt"), b"hi").unwrap();
        // 不等：刚改完马上回放，靠探测目录等记录追上
        let changes = changes_since(device, since, Duration::from_secs(10)).unwrap();
        let relative = device_relative(&root.to_string_lossy()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let made = [relative.as_slice(), b"/made"].concat();
        assert!(changes.dirs.contains(&relative), "{:?}", changes.dirs.iter().map(|d| String::from_utf8_lossy(d)).collect::<Vec<_>>());
        assert!(changes.dirs.contains(&made));
        assert!(!changes.everything);
        assert!(changes.until > since);
        assert!(!changes.dirs.iter().any(|dir| dir.windows(15).any(|w| w == b"sshl-scan-sync-")), "探测目录自己不算");
    }

    /// 数据卷上的目录经固定链接也叫 /private/…：换成卷上真正的位置；卷的根是空的。
    #[test]
    fn paths_are_relative_to_their_volume() {
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let relative = device_relative(&temp.to_string_lossy()).unwrap();
        let relative = String::from_utf8(relative).unwrap();
        assert!(!relative.starts_with('/') && temp.to_string_lossy().ends_with(&relative), "{relative}");
        assert_eq!(device_relative(&mount_point(&temp.to_string_lossy()).unwrap()), Some(Vec::new()));
        assert!(volume_used(&temp.to_string_lossy()).is_some_and(|used| used > 0));
        assert!(volume_id(std::fs::metadata(&temp).unwrap().dev()).is_some());
    }

    #[test]
    fn slashes_are_trimmed() {
        assert_eq!(trim_slashes(b"a/b/"), b"a/b");
        assert_eq!(trim_slashes(b"/"), b"");
        assert_eq!(trim_slashes(b""), b"");
    }
}
