//! 内置编辑器：文件管理里双击服务器上的文本文件，在 SSHL 里改、⌘S 直接存回服务器（用户 2026-12-11 选的方案 A：单独一页）。

mod format;
mod highlight;
mod page;
mod palette;
mod syntax;
pub(crate) mod text;

pub use page::{CONTEXT, EditorEvent, EditorPage, FindNext, FindPrev, Find, FindReplace, Format, Save, key_bindings};
pub use text::MAX_BYTES;
