//! 编辑器读进来、存回去的字。只编辑 UTF-8 文本；开头的 BOM 和 Windows 的行尾（CRLF）读的时候拿掉、存的时候照原样放回，
//! 存回服务器时除了改过的地方，一个字节都不变。

/// 超过这么大的文件不进编辑器，照旧用默认程序打开。
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;

const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

/// 读进编辑器的文件：编辑器里只有 \n，行尾和 BOM 记在这里，存的时候放回去。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub text: String,
    pub line_ending: LineEnding,
    pub bom: bool,
}

/// 能在编辑器里改的才给（没有零字节、是 UTF-8）；不能的照旧交给默认程序。
/// 行尾以多数为准：CRLF 比单独的 \n 多就按 CRLF 记，存的时候每行都是 CRLF（同 VS Code）。
pub fn decode(bytes: &[u8]) -> Option<Loaded> {
    let (bom, body) = match bytes.strip_prefix(BOM) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    if memchr::memchr(0, body).is_some() {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let crlf = text.matches("\r\n").count();
    let lf = memchr::memchr_iter(b'\n', body).count() - crlf;
    let (text, line_ending) = if crlf > lf { (text.replace("\r\n", "\n"), LineEnding::Crlf) } else { (text.to_string(), LineEnding::Lf) };
    Some(Loaded { text, line_ending, bom })
}

/// 编辑器里的字按读进来时的样子写回去。
pub fn encode(text: &str, line_ending: LineEnding, bom: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + BOM.len());
    if bom {
        out.extend_from_slice(BOM);
    }
    match line_ending {
        LineEnding::Lf => out.extend_from_slice(text.as_bytes()),
        LineEnding::Crlf => {
            for (index, line) in text.split('\n').enumerate() {
                if index > 0 {
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(line.as_bytes());
            }
        }
    }
    out
}

/// 按 Tab 时插什么、制表符显示多宽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub width: usize,
    pub tabs: bool,
}

/// 照文件自己的缩进：行首用制表符的多就插制表符（显示 4 格宽），否则看相邻两行缩进差得最多的是几个空格。
/// 没有缩进的文件用 `default_width`。
pub fn detect_indent(text: &str, default_width: usize) -> Indent {
    let (mut tab_lines, mut space_lines) = (0usize, 0usize);
    let mut steps = [0usize; 9];
    let mut previous = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tab_lines += 1;
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 0 {
            space_lines += 1;
        }
        if indent > previous && indent - previous < steps.len() {
            steps[indent - previous] += 1;
        }
        previous = indent;
    }
    if tab_lines > space_lines {
        return Indent { width: 4, tabs: true };
    }
    // 一样多的取小的（2 和 4 的文件里，缩两格的那几行也算数）
    let best = (2..steps.len()).filter(|&step| steps[step] > 0).max_by_key(|&step| (steps[step], std::cmp::Reverse(step)));
    Indent { width: best.unwrap_or(default_width), tabs: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8]) -> Vec<u8> {
        let loaded = decode(bytes).expect("能编辑");
        encode(&loaded.text, loaded.line_ending, loaded.bom)
    }

    /// 改都没改就存回去，文件一个字节都不能变：BOM、CRLF、末尾有没有换行、空文件都照原样。
    #[test]
    fn saving_an_unchanged_file_gives_back_the_same_bytes() {
        for bytes in [
            &b""[..],
            b"server {\n    listen 80;\n}\n",
            b"no newline at the end",
            b"[Unit]\r\nDescription=app\r\n",
            b"a\r\nb",
            b"\xEF\xBB\xBFkey=value\n",
            b"\xEF\xBB\xBF[section]\r\nk=v\r\n",
            "中文注释 # 配置\n".as_bytes(),
            b"\n\n\n",
            b"\r\n",
        ] {
            assert_eq!(round_trip(bytes), bytes, "{:?}", String::from_utf8_lossy(bytes));
        }
    }

    #[test]
    fn crlf_and_the_bom_stay_out_of_the_editor() {
        let loaded = decode(b"\xEF\xBB\xBFa=1\r\nb=2\r\n").unwrap();
        assert_eq!(loaded, Loaded { text: "a=1\nb=2\n".into(), line_ending: LineEnding::Crlf, bom: true });
        let loaded = decode(b"a\nb\n").unwrap();
        assert_eq!(loaded.line_ending, LineEnding::Lf);
        assert!(!loaded.bom);
    }

    /// 行尾混着的按多的那种算：CRLF 多的，单独的 \n 存回去也成了 CRLF；\n 多的，CRLF 那几行原样留着 \r。
    #[test]
    fn mixed_line_endings_follow_the_majority() {
        let loaded = decode(b"a\r\nb\r\nc\n").unwrap();
        assert_eq!(loaded.line_ending, LineEnding::Crlf);
        assert_eq!(encode(&loaded.text, loaded.line_ending, loaded.bom), b"a\r\nb\r\nc\r\n");
        let loaded = decode(b"a\nb\nc\r\n").unwrap();
        assert_eq!(loaded.line_ending, LineEnding::Lf);
        assert_eq!(loaded.text, "a\nb\nc\r\n");
    }

    #[test]
    fn binary_and_non_utf8_files_are_not_edited() {
        assert_eq!(decode(b"ELF\0\x01\x02"), None, "有零字节");
        assert_eq!(decode(b"caf\xE9 latin-1\n"), None, "不是 UTF-8");
        assert_eq!(decode(b"\xEF\xBB\xBF\0"), None);
        assert!(decode(b"\xF0\x9F\x98\x80 emoji\n").is_some());
    }

    #[test]
    fn edits_are_written_with_the_original_line_endings() {
        assert_eq!(encode("a\nb\n", LineEnding::Crlf, false), b"a\r\nb\r\n");
        assert_eq!(encode("a\nb", LineEnding::Crlf, true), b"\xEF\xBB\xBFa\r\nb");
        assert_eq!(encode("a\nb\n", LineEnding::Lf, false), b"a\nb\n");
    }

    #[test]
    fn indentation_follows_the_file() {
        let nginx = "server {\n    listen 80;\n    location / {\n        root /var/www;\n    }\n}\n";
        assert_eq!(detect_indent(nginx, 2), Indent { width: 4, tabs: false });
        let yaml = "services:\n  web:\n    image: nginx\n    ports:\n      - 80:80\n";
        assert_eq!(detect_indent(yaml, 4), Indent { width: 2, tabs: false });
        let tabs = "server {\n\tlisten 80;\n\tlocation / {\n\t\troot /var/www;\n\t}\n}\n";
        assert_eq!(detect_indent(tabs, 2), Indent { width: 4, tabs: true });
        assert_eq!(detect_indent("a=1\nb=2\n", 4), Indent { width: 4, tabs: false }, "没有缩进：用默认");
        assert_eq!(detect_indent("", 2), Indent { width: 2, tabs: false });
        // 续行对齐的那一行（缩进差 6）不左右结果
        let python = "def f(a,\n      b):\n    return 1\n\ndef g():\n    pass\n";
        assert_eq!(detect_indent(python, 2).width, 4);
    }
}
