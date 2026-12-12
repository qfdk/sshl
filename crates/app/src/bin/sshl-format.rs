//! 格式化子程序（约定见 sshl-format 的 process.rs）：编辑器按「格式化文档」时 SSHL 起它，格式化器在这里跑，出了事不连累 SSHL。
//! 和 sshl 放在同一个目录（SSHL.app/Contents/MacOS/、target/debug/）。

#[global_allocator]
static ALLOCATOR: sshl_format::CappedAllocator = sshl_format::CappedAllocator::new();

fn main() {
    std::process::exit(sshl_format::child_main(&sshl_formatters::FORMATTER));
}
