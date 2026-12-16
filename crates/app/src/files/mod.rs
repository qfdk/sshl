//! 文件管理（SFTP）：左本地、右远程两栏，互拖即上传 / 下载，Finder 拖进远程即上传。

mod completion;
mod delete;
mod drag;
mod identity;
mod model;
mod open;
mod progress;
mod rename;
mod sudo;
mod view;

pub use delete::shell_quote;
pub use model::{FileSort, bookmark_label, bookmark_lines};
pub use open::{OpenWith, open_with_local, read_head};
pub use sudo::Outcome;
pub(crate) use view::MONO_FONT;
pub use view::{EditRequest, FILE_LIST_CONTEXT, FileManager, FileManagerEvent, FileSession, LoadedFile, RenameFile, SelectAllFiles, ToggleBookmark, ToggleHiddenFiles, key_bindings, remote_stamp};
