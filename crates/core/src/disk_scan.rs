//! 本机的磁盘扫描：多线程并行走目录（同 gdu / dua 的做法），比单线程的 du 快几倍。远程服务器上跑不了我们的代码，还是 du。
//! 结果和 `du -xk -d <depth>` 一模一样：占用按实际占的块算（st_blocks），不跨分区，不跟随符号链接，硬链接只算一次。
//! 走到的每个目录都记成一条交给索引（`disk_index`）：之后往深处点不用再扫，重扫时只重新列改过的目录。
//!
//! macOS 上列目录用 `getattrlistbulk`（同 Mole 的 Mac 版）：一次系统调用拿回一批目录项的名字、类型、设备、inode、链接数和占用，
//! 不用每个文件再单独 lstat 一次（`read_dir` + `metadata` 是两次系统调用 / 项）。别的系统用 `read_dir`。
//! 批量列出来的是挂在上面的东西底下那个目录：挂载点（autofs 的 /home）的设备号要另外 lstat 才是真的；
//! 嫁接点（MobileAsset 把加密镜像嫁接到 `…/*.asset/.AssetData`）在上级里报「0 项」，进去却有东西——所以别拿子目录的项数
//! 跳过「空目录」（试过：这台 Mac 上少算 6.5 GB，省下的只是 5% 的内核 CPU，墙钟时间不变）。
//!
//! 快慢卡在系统读文件系统的元数据上，不在我们的代码里：扫描 98% 的 CPU 时间在内核里（打开目录、`getattrlistbulk`），
//! 我们自己的代码只占 1–2%，SIMD 之类帮不上。线程多了内核里抢锁，到 8–10 个线程就到顶了（再加只多费 CPU）。

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

/// 扫描进度（界面每秒读一次）和停止开关。
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    stopped: AtomicBool,
}

impl ScanProgress {
    /// 叫停：本机的扫描线程拿下一个目录前就收手，远程的 du 被杀掉（`disk_usage::scan`），扫描返回 `Cancelled`。
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

/// 要列的一个目录。
pub(crate) struct Task {
    pub path: PathBuf,
    /// 它在索引里的节点号。
    pub node: u32,
    /// 重列一个本来就在索引里的目录（只看这一层）：它原有的子目录，名字 → (节点号, inode 的低 32 位)。
    /// 名字和 inode 都对得上的是原来那个，不往下走（它里面有改动的话另有任务）；没见到的记成没了；别的是新的，整个往下走。
    pub known: Option<HashMap<OsString, (u32, u32)>>,
}

/// 共享的任务队列：(待走的目录, 正在走的个数)。都走完、也没人在走时结束。
struct Queue {
    state: Mutex<(Vec<Task>, usize)>,
    ready: Condvar,
}

impl Queue {
    /// 后进先出：接近深度优先，排着的目录不会堆太多。叫停了就不再给（等着的线程在别人走完一个目录时被叫醒，也看得到）。
    fn pop(&self, progress: &ScanProgress) -> Option<Task> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if progress.stopped() {
                return None;
            }
            if let Some(task) = state.0.pop() {
                state.1 += 1;
                return Some(task);
            }
            if state.1 == 0 {
                self.ready.notify_all();
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// 一个目录走完：它下面的子目录一次放进去（一个目录只拿一次锁）。
    fn finish(&self, found: Vec<Task>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let woke = !found.is_empty();
        state.0.extend(found);
        state.1 -= 1;
        let idle = state.0.is_empty() && state.1 == 0;
        drop(state);
        if woke || idle {
            self.ready.notify_all();
        }
    }
}

/// 列一个目录。
pub(crate) type Lister = fn(&Path, &ScanProgress) -> io::Result<Vec<Item>>;

/// 新出现的目录。
pub(crate) struct Created {
    pub node: u32,
    pub parent: u32,
    /// 名字在 [`Found::names`] 里的位置。
    pub name: (u32, u16),
    pub ino: u64,
    /// 目录自己占的字节。
    pub bytes: u64,
    /// 状态改变时间（[`fold_time`]）。
    pub ctime: u32,
}

/// 链接数大于 1 的文件：同一个 (设备, inode) 只算一次，算在先记下它的目录名下（索引里去重）。
pub(crate) struct Link {
    pub owner: u32,
    pub dev: u64,
    pub ino: u64,
    pub bytes: u64,
    /// 它一共有几个名字。
    pub nlink: u64,
}

/// 大文件（链接数为 1）：重扫时没有改动记录也要再看一眼大小（一直开着在写的文件关掉之前不进改动记录）。
pub(crate) struct Big {
    pub node: u32,
    pub name: (u32, u16),
    pub bytes: u64,
}

/// 一个扫描线程记下的东西，最后交给索引合起来。
#[derive(Default)]
pub(crate) struct Found {
    /// 新目录、大文件的名字，一个接一个放在这里。
    pub names: Vec<u8>,
    pub created: Vec<Created>,
    /// 列过的目录：直接放在里面的文件（链接数为 1 的）一共多少字节。
    pub listed: Vec<(u32, u64)>,
    pub unreadable: Vec<u32>,
    /// 要列的时候目录已经没了。
    pub gone: Vec<u32>,
    /// 重列时原有的子目录不见了（删了、改了名、换成了同名的另一个）。
    pub vanished: Vec<u32>,
    /// 重列时还在的原有子目录：它自己现在占多少字节（目录项多了，目录自己也会变大）、状态改变时间（权限、属主变了它就变）。
    pub kept: Vec<(u32, u64, u32)>,
    pub links: Vec<Link>,
    pub big: Vec<Big>,
}

impl Found {
    fn keep_name(&mut self, name: &OsStr) -> (u32, u16) {
        let at = self.names.len() as u32;
        self.names.extend_from_slice(name.as_bytes());
        (at, name.len() as u16)
    }

    pub fn name(&self, (at, len): (u32, u16)) -> &[u8] {
        &self.names[at as usize..at as usize + len as usize]
    }
}

/// 怎么走：哪个卷（不跨分区，du -x）、多大的文件算大文件、进度和停止开关、怎么列。
pub(crate) struct Walk<'a> {
    pub device: u64,
    pub big_file: u64,
    pub progress: &'a ScanProgress,
    pub list: Lister,
}

/// 并行列 `tasks` 和它们下面新出现的目录（阻塞，放在后台线程里调）。新目录的节点号从 `next` 往后排，
/// 上级总比下级先排到号。叫停了就少列一些（调用的人看 `progress.stopped()`，结果不用）。
pub(crate) fn walk(tasks: Vec<Task>, next: u32, how: &Walk) -> Vec<Found> {
    // 核都用上：线程是 utility 优先级（见 `yield_to_interactive_work`），前台有事时系统自己会让
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 12);
    let queue = Queue { state: Mutex::new((tasks, 0)), ready: Condvar::new() };
    let next = AtomicU32::new(next);
    let shared = Shared { queue: &queue, how, next: &next };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(|| work(&shared))).collect();
        workers.into_iter().map(|worker| worker.join().unwrap_or_default()).collect()
    })
}

struct Shared<'a> {
    queue: &'a Queue,
    how: &'a Walk<'a>,
    /// 下一个新目录的节点号。
    next: &'a AtomicU32,
}

/// 扫描线程降到 utility 优先级：SSHL 的界面（主线程是 user-interactive）和别的程序的前台工作都排在它前面，
/// 机器空闲时照样全速跑。扫描时占满几个核也不会让界面、编辑器、浏览器变卡。
fn yield_to_interactive_work() {
    #[cfg(target_os = "macos")]
    // SAFETY: 只改当前线程自己的 QoS，参数是合法的枚举值
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

/// 目录里的一项：扫描只要这些。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    name: OsString,
    dir: bool,
    /// 实际占的字节（块数 × 512）。
    bytes: u64,
    dev: u64,
    ino: u64,
    nlink: u64,
    /// 状态改变时间（[`fold_time`]）。
    ctime: u32,
}

/// 列一个目录（不跟随符号链接：链接本身算一项）。中途叫停了就少列一些（调用的人照样会收手）。
#[cfg(target_os = "macos")]
pub(crate) fn list(dir: &Path, progress: &ScanProgress) -> io::Result<Vec<Item>> {
    bulk::list(dir, progress)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn list(dir: &Path, progress: &ScanProgress) -> io::Result<Vec<Item>> {
    list_each(dir, progress)
}

/// `read_dir` + 每项一个 lstat。
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn list_each(dir: &Path, progress: &ScanProgress) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        // 一个目录里几百万个文件也不用等它列完才停
        if progress.stopped() {
            break;
        }
        let Ok(meta) = entry.metadata() else { continue };
        // 目录的链接数用不到（只有文件的硬链接要查重），同批量列法记成 1
        let nlink = if meta.is_dir() { 1 } else { meta.nlink() };
        let ctime = fold_time(meta.ctime(), meta.ctime_nsec());
        items.push(Item { name: entry.file_name(), dir: meta.is_dir(), bytes: meta.blocks() * 512, dev: meta.dev(), ino: meta.ino(), nlink, ctime });
    }
    Ok(items)
}

/// macOS：`getattrlistbulk` 一次拿回一批目录项和要的属性（格式见 getattrlist(2)）。
#[cfg(target_os = "macos")]
mod bulk {
    use std::cell::RefCell;
    use std::ffi::{CString, OsString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    use super::{Item, ScanProgress};

    /// vnode 类型里的目录（sys/vnode.h 的 VDIR）。
    const VDIR: u32 = 2;
    /// 自动挂载的触发点（sys/attr.h 的 DIR_MNTSTATUS_TRIGGER，libc 里没有）。
    const DIR_MNTSTATUS_TRIGGER: u32 = 0x2;
    /// 一次取多少字节的目录项：一项一百字节上下，一次一千多项。
    const BUFFER: usize = 128 * 1024;

    thread_local! {
        /// 每个扫描线程一块，列每个目录都用它：每次新分配的话，整个数据卷八十万个目录要清零上百 GB 内存。
        static SCRATCH: RefCell<Vec<u8>> = RefCell::new(vec![0u8; BUFFER]);
    }

    pub(super) fn list(dir: &Path, progress: &ScanProgress) -> io::Result<Vec<Item>> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: path 是以 NUL 结尾的路径；只读打开目录
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 刚打开的、只归这里的描述符
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut request = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_NAME
                | libc::ATTR_CMN_DEVID
                | libc::ATTR_CMN_OBJTYPE
                | libc::ATTR_CMN_CHGTIME
                | libc::ATTR_CMN_FILEID,
            volattr: 0,
            dirattr: libc::ATTR_DIR_MOUNTSTATUS | libc::ATTR_DIR_ALLOCSIZE,
            fileattr: libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE,
            forkattr: 0,
        };
        SCRATCH.with_borrow_mut(|buffer| read_all(&fd, &mut request, buffer, progress))
    }

    /// 把目录（`fd`）里的项一批批读完。
    fn read_all(fd: &OwnedFd, request: &mut libc::attrlist, buffer: &mut [u8], progress: &ScanProgress) -> io::Result<Vec<Item>> {
        let mut items = Vec::new();
        while !progress.stopped() {
            // SAFETY: request、buffer 都活着且大小如实给出；内核往 buffer 里最多写 buffer.len() 字节
            let count = unsafe {
                libc::getattrlistbulk(fd.as_raw_fd(), std::ptr::from_mut(request).cast(), buffer.as_mut_ptr().cast(), buffer.len(), 0)
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                break;
            }
            let mut at = 0;
            for _ in 0..count {
                let Some(length) = read_u32(buffer, at).map(|length| length as usize).filter(|length| *length > 0) else { break };
                if let Some((mut item, covered)) = parse(buffer.get(at..at + length).unwrap_or_default()) {
                    // 上面挂着别的（autofs 的 /home）：列出来的是底下那个目录，真的设备号要 lstat 它才知道（不是本分区的就不算，同 du -x）
                    if covered && !mounted_on_top(fd, &mut item) {
                        continue;
                    }
                    items.push(item);
                }
                at += length;
            }
        }
        Ok(items)
    }

    /// 挂载点 / 触发点 `item`：换成 lstat 看到的（挂在上面的那个的根）。lstat 失败就不要它。
    fn mounted_on_top(fd: &OwnedFd, item: &mut Item) -> bool {
        let Ok(name) = CString::new(item.name.as_bytes()) else { return false };
        // SAFETY: name 以 NUL 结尾，fd 是打开着的目录；fstatat 只往 meta 里写
        let mut meta: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(fd.as_raw_fd(), name.as_ptr(), &mut meta, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return false;
        }
        item.dev = meta.st_dev as u64;
        item.ino = meta.st_ino;
        item.bytes = meta.st_blocks as u64 * 512;
        item.ctime = super::fold_time(meta.st_ctime, meta.st_ctime_nsec);
        true
    }

    /// 一项：长度、实际返回了哪些属性（attribute_set_t），再按位从小到大排着各个属性；每个属性 4 字节对齐（8 字节的也只按 4 对齐）。
    /// 第二个值：上面挂着别的东西（挂载点、自动挂载的触发点）。
    fn parse(entry: &[u8]) -> Option<(Item, bool)> {
        let returned = |group: usize| read_u32(entry, 4 + group * 4).unwrap_or(0);
        let (common, dirs, files) = (returned(0), returned(2), returned(3));
        let mut at = 4 + 20;
        let mut name = None;
        if common & libc::ATTR_CMN_NAME != 0 {
            // attrreference_t：数据相对这个结构自己的偏移、长度（含结尾的 NUL）
            let offset = i32::from_ne_bytes(entry.get(at..at + 4)?.try_into().ok()?);
            let length = read_u32(entry, at + 4)? as usize;
            let start = usize::try_from(at as i64 + i64::from(offset)).ok()?;
            let bytes = entry.get(start..start + length.saturating_sub(1))?;
            name = Some(OsString::from_vec(bytes.to_vec()));
            at += 8;
        }
        let mut dev = 0;
        if common & libc::ATTR_CMN_DEVID != 0 {
            // dev_t 是 i32：同 std 的 MetadataExt::dev（有符号扩展）
            dev = i32::from_ne_bytes(entry.get(at..at + 4)?.try_into().ok()?) as u64;
            at += 4;
        }
        let mut kind = 0;
        if common & libc::ATTR_CMN_OBJTYPE != 0 {
            kind = read_u32(entry, at)?;
            at += 4;
        }
        let mut ctime = 0;
        if common & libc::ATTR_CMN_CHGTIME != 0 {
            // struct timespec：秒、纳秒各 8 字节
            ctime = super::fold_time(read_u64(entry, at)? as i64, read_u64(entry, at + 8)? as i64);
            at += 16;
        }
        let mut ino = 0;
        if common & libc::ATTR_CMN_FILEID != 0 {
            ino = read_u64(entry, at)?;
            at += 8;
        }
        let dir = kind == VDIR;
        let (mut nlink, mut bytes, mut covered) = (1, 0, false);
        if dir {
            // 文件系统给不出的属性不在 returned 里
            if dirs & libc::ATTR_DIR_MOUNTSTATUS != 0 {
                covered = read_u32(entry, at)? & (libc::DIR_MNTSTATUS_MNTPOINT | DIR_MNTSTATUS_TRIGGER) != 0;
                at += 4;
            }
            if dirs & libc::ATTR_DIR_ALLOCSIZE != 0 {
                bytes = read_u64(entry, at)?;
            }
        } else {
            if files & libc::ATTR_FILE_LINKCOUNT != 0 {
                nlink = u64::from(read_u32(entry, at)?);
                at += 4;
            }
            if files & libc::ATTR_FILE_ALLOCSIZE != 0 {
                bytes = read_u64(entry, at)?;
            }
        }
        Some((Item { name: name?, dir, bytes, dev, ino, nlink, ctime }, covered))
    }

    fn read_u32(buffer: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_ne_bytes(buffer.get(at..at + 4)?.try_into().ok()?))
    }

    fn read_u64(buffer: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_ne_bytes(buffer.get(at..at + 8)?.try_into().ok()?))
    }
}

/// 一个线程：拿目录、列出来、记账、新的子目录放回队列。账先记在自己这份里，最后再合（不抢锁）。
fn work(shared: &Shared) -> Found {
    yield_to_interactive_work();
    let how = shared.how;
    let mut found = Found::default();
    while let Some(task) = shared.queue.pop(how.progress) {
        let (mut here, mut files) = (0u64, 0u64);
        let mut next = Vec::new();
        match (how.list)(&task.path, how.progress) {
            Err(error) if is_gone(&error) => found.gone.push(task.node),
            Err(_) => found.unreadable.push(task.node),
            Ok(items) => {
                let mut seen = HashSet::new();
                for item in items {
                    // 别的分区挂在这里（du -x）：整个不算
                    if item.dev != how.device {
                        continue;
                    }
                    if item.dir {
                        let known = task.known.as_ref().and_then(|known| known.get(&item.name));
                        if let Some(&(node, _)) = known.filter(|(_, ino)| *ino == item.ino as u32) {
                            seen.insert(node);
                            found.kept.push((node, item.bytes, item.ctime));
                            continue;
                        }
                        let node = shared.next.fetch_add(1, Ordering::Relaxed);
                        let name = found.keep_name(&item.name);
                        found.created.push(Created { node, parent: task.node, name, ino: item.ino, bytes: item.bytes, ctime: item.ctime });
                        next.push(Task { path: task.path.join(&item.name), node, known: None });
                    } else {
                        files += 1;
                        if item.nlink > 1 {
                            found.links.push(Link { owner: task.node, dev: item.dev, ino: item.ino, bytes: item.bytes, nlink: item.nlink });
                            continue;
                        }
                        here += item.bytes;
                        if item.bytes >= how.big_file {
                            let name = found.keep_name(&item.name);
                            found.big.push(Big { node: task.node, name, bytes: item.bytes });
                        }
                    }
                }
                if let Some(known) = &task.known {
                    found.vanished.extend(known.values().map(|(node, _)| *node).filter(|node| !seen.contains(node)));
                }
                found.listed.push((task.node, here));
            }
        }
        how.progress.files.fetch_add(files, Ordering::Relaxed);
        how.progress.bytes.fetch_add(here, Ordering::Relaxed);
        shared.queue.finish(next);
    }
    found
}

/// 状态改变时间（秒、纳秒）折成 4 字节：只用来比变没变。
pub(crate) fn fold_time(seconds: i64, nanos: i64) -> u32 {
    (seconds as u32) ^ (nanos as u32).rotate_left(16)
}

/// 要列的时候已经没了（删了，或者换成了文件）：不算读不了。
fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ENOTDIR)
}

/// 测试用：往卷上大批写文件的测试拿读锁（彼此照样同时跑），看改动记录的测试拿写锁（独占）。卷上同时有大批改动时
/// 系统顾不上实时的改动记录流，丢记录、报「从头重看」（实测），那几个测试就测不到只重列改过的目录那条路。
#[cfg(test)]
pub(crate) mod volume_lock {
    use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

    static LOCK: RwLock<()> = RwLock::new(());

    pub(crate) fn writing() -> RwLockReadGuard<'static, ()> {
        LOCK.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn watching() -> RwLockWriteGuard<'static, ()> {
        LOCK.write().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("sshl-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn write(path: &std::path::Path, len: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; len]).unwrap();
    }

    /// 两种列法（macOS 的批量、通用的逐个 lstat）列出来的一模一样：普通文件、空文件、子目录、空目录、符号链接、硬链接、中文名，
    /// 加上 3000 个文件（批量的一次取不完，要取好几次）。
    #[test]
    fn both_ways_of_listing_agree() {
        let _volume = volume_lock::writing();
        let root = temp_dir("list");
        write(&root.join("data.bin"), 123_456);
        write(&root.join("空的"), 0);
        write(&root.join("中文 名字.txt"), 5_000);
        std::fs::create_dir_all(root.join("sub/deeper")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::hard_link(root.join("data.bin"), root.join("same.bin")).unwrap();
        std::os::unix::fs::symlink(root.join("data.bin"), root.join("link")).unwrap();
        std::os::unix::fs::symlink("/nowhere", root.join("dangling")).unwrap();
        for i in 0..3000 {
            write(&root.join(format!("many-{i:04}-with-a-longer-name-to-fill-the-buffer.txt")), 10 + i % 7000);
        }
        let progress = ScanProgress::default();
        let sorted = |mut items: Vec<Item>| {
            items.sort_by(|a, b| a.name.cmp(&b.name));
            items
        };
        let each = sorted(list_each(&root, &progress).unwrap());
        let listed = sorted(list(&root, &progress).unwrap());
        assert_eq!(each.len(), 3008);
        assert_eq!(listed, each);
        let data = each.iter().find(|item| item.name == "data.bin").unwrap();
        assert!(data.nlink == 2 && data.bytes >= 123_456 && !data.dir);
        assert!(each.iter().find(|item| item.name == "sub").unwrap().dir);
        assert!(!each.iter().find(|item| item.name == "link").unwrap().dir, "符号链接不跟过去");
        assert!(list(&root.join("nope"), &progress).is_err(), "读不了的报错（算进读不了的目录里）");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 挂载点：批量列出来的是底下那个目录（设备号是本分区的），要换成挂在上面的那个，才不会把别的分区算进来（du -x）。
    /// 每台 Mac 上 /System/Volumes/Data/home 都是 autofs 的挂载点。
    #[cfg(target_os = "macos")]
    #[test]
    fn mount_points_report_the_device_mounted_on_them() {
        let data = Path::new("/System/Volumes/Data");
        let Ok(home) = std::fs::symlink_metadata(data.join("home")) else { return };
        let data_device = std::fs::symlink_metadata(data).unwrap().dev();
        if home.dev() == data_device {
            return;
        }
        let progress = ScanProgress::default();
        let listed = list(data, &progress).unwrap();
        let item = listed.iter().find(|item| item.name == "home").unwrap();
        assert_eq!((item.dev, item.ino), (home.dev(), home.ino()));
    }

    /// 重列一个目录：原来的子目录（名字和 inode 都对得上）不往下走，不见了的记下来，新的（包括删了又建的同名目录）整个往下走。
    #[test]
    fn a_relisted_folder_reports_new_and_vanished_subfolders() {
        let _volume = volume_lock::writing();
        let root = temp_dir("relist");
        std::fs::create_dir_all(root.join("kept/inner")).unwrap();
        std::fs::create_dir_all(root.join("gone")).unwrap();
        std::fs::create_dir_all(root.join("replaced")).unwrap();
        let ino = |name: &str| std::fs::metadata(root.join(name)).unwrap().ino() as u32;
        let known: HashMap<OsString, (u32, u32)> =
            [("kept", 10), ("gone", 11), ("replaced", 12)].into_iter().map(|(name, node)| (OsString::from(name), (node, ino(name)))).collect();
        std::fs::remove_dir(root.join("gone")).unwrap();
        std::fs::remove_dir(root.join("replaced")).unwrap();
        write(&root.join("replaced/new.bin"), 5_000);
        write(&root.join("fresh/deeper/f.bin"), 3_000);
        write(&root.join("top.bin"), 2_000);
        let progress = ScanProgress::default();
        let how = Walk { device: std::fs::metadata(&root).unwrap().dev(), big_file: u64::MAX, progress: &progress, list };
        let found = walk(vec![Task { path: root.clone(), node: 1, known: Some(known) }], 100, &how);
        std::fs::remove_dir_all(&root).unwrap();
        let created: Vec<String> = found
            .iter()
            .flat_map(|f| f.created.iter().map(move |c| String::from_utf8_lossy(f.name(c.name)).into_owned()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(created, ["deeper", "fresh", "replaced"], "kept 和它下面的 inner 不再走");
        let mut vanished: Vec<u32> = found.iter().flat_map(|f| f.vanished.iter().copied()).collect();
        vanished.sort();
        assert_eq!(vanished, [11, 12], "删了的、换成同名新目录的");
        let listed: HashMap<u32, u64> = found.iter().flat_map(|f| f.listed.iter().copied()).collect();
        assert!(listed[&1] >= 2_000, "这一层的文件");
        assert_eq!(listed.len(), 4, "这一层 + 新的三个目录");
        assert!(found.iter().all(|f| f.created.iter().all(|c| c.node >= 100)), "新节点号从给的往后排");
    }
}
