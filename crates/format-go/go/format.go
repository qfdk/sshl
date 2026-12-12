// sshl-format-go 里 Go 写的那一半：Go 用 gofmt 那一套（go/format），shell 脚本用 shfmt 那一套（mvdan.cc/sh/v3/syntax）。
// 编成静态库（c-archive，见 ../build.rs）链接进 sshl-format-go 这一个程序，SSHL 和 sshl-format 都不带 Go 的运行时。
package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"bytes"
	"errors"
	"go/format"
	"os"
	"regexp"
	"runtime/debug"
	"runtime/metrics"
	"strings"
	"time"
	"unsafe"

	"mvdan.cc/sh/v3/fileutil"
	"mvdan.cc/sh/v3/syntax"
)

// c-archive 要有 main 包和 main 函数，不会被调用。
func main() {}

// 内存超了上限时的退出码（同 sshl-format 的 OUT_OF_MEMORY）。
const outOfMemory = 3

// gofmt、shfmt 的报错开头是「行:列: 」。
var position = regexp.MustCompile(`^(\d+):(\d+): `)

// reply 把结果交给 Rust：放在 malloc 出来的一块里（Rust 用完 free），返回 0 是格式化好的字、1 是报错
// （位置写成「Line 3, column 1: 」，同 sshl-format 里的那些格式化器）。
func reply(text []byte, err error, out **C.char, outLen *C.size_t) C.int {
	status := C.int(0)
	if err != nil {
		text, status = []byte(position.ReplaceAllString(err.Error(), "Line $1, column $2: ")), 1
	}
	*out = (*C.char)(C.CBytes(text))
	*outLen = C.size_t(len(text))
	return status
}

// sshl_format_go 同 gofmt（不加 -s）：缩进一律是制表符，文件自己的缩进不管。
//
//export sshl_format_go
func sshl_format_go(src *C.char, srcLen C.size_t, out **C.char, outLen *C.size_t) C.int {
	formatted, err := format.Source(C.GoBytes(unsafe.Pointer(src), C.int(srcLen)))
	return reply(formatted, err, out, outLen)
}

// sshl_format_shell 同 shfmt：indent 是缩进几个空格，0 是制表符。
//
//export sshl_format_shell
func sshl_format_shell(path *C.char, pathLen C.size_t, src *C.char, srcLen C.size_t, indent C.uint, out **C.char, outLen *C.size_t) C.int {
	name := C.GoStringN(path, C.int(pathLen))
	formatted, err := formatShell(name, C.GoBytes(unsafe.Pointer(src), C.int(srcLen)), uint(indent))
	return reply(formatted, err, out, outLen)
}

// sshl_limit_memory 让这个进程的 Go 堆不超过 limit 字节：超了就退出（outOfMemory）。Go 的内存不经过 Rust 的分配器，
// sshl-format 那样在分配器里数不到，所以开一个 goroutine 每几毫秒看一眼。栈最多 256 MB（同 sshl-format），超了 Go 自己报错退出。
//
//export sshl_limit_memory
func sshl_limit_memory(limit C.size_t) {
	debug.SetMaxStack(256 << 20)
	// 快到上限时 GC 勤快些，用不了那么多的就不会被误杀
	debug.SetMemoryLimit(int64(limit))
	go func() {
		sample := []metrics.Sample{{Name: "/memory/classes/heap/objects:bytes"}}
		for {
			metrics.Read(sample)
			if sample[0].Value.Uint64() > uint64(limit) {
				os.Exit(outOfMemory)
			}
			time.Sleep(5 * time.Millisecond)
		}
	}()
}

func formatShell(path string, src []byte, indent uint) ([]byte, error) {
	lang := shellLang(path, src)
	file, err := parseShell(src, lang)
	var langErr syntax.LangError
	// #!/bin/sh 的脚本里常有 bash 的写法（CentOS 上的 sh 就是 bash），按 POSIX 读不下来就按 bash 读
	if lang == syntax.LangPOSIX && errors.As(err, &langErr) {
		file, err = parseShell(src, syntax.LangBash)
	}
	if err != nil {
		return nil, err
	}
	style := styleOf(file)
	printer := syntax.NewPrinter(
		syntax.Indent(indent),
		syntax.SwitchCaseIndent(style.caseIndent),
		syntax.SpaceRedirects(style.spaceRedirects),
		syntax.BinaryNextLine(style.binaryNextLine),
		syntax.FunctionNextLine(style.functionNextLine),
	)
	var buf bytes.Buffer
	if err := printer.Print(&buf, file); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func parseShell(src []byte, lang syntax.LangVariant) (*syntax.File, error) {
	return syntax.NewParser(syntax.KeepComments(true), syntax.Variant(lang)).Parse(bytes.NewReader(src), "")
}

// shellLang 照 shfmt 认是哪种 shell：先看文件名（.bashrc、.zshrc 这些配置、.bash / .zsh / .mksh / .bats），再看第一行的 #!，都没有按 bash。
func shellLang(path string, src []byte) syntax.LangVariant {
	name := path[strings.LastIndexByte(path, '/')+1:]
	switch strings.TrimPrefix(name, ".") {
	case "bash_profile", "bashrc", "bash_logout":
		return syntax.LangBash
	case "zshenv", "zprofile", "zshrc", "zlogin", "zlogout":
		return syntax.LangZsh
	}
	if dot := strings.LastIndexByte(name, '.'); dot > 0 {
		switch name[dot+1:] {
		case "bash":
			return syntax.LangBash
		case "zsh":
			return syntax.LangZsh
		case "mksh":
			return syntax.LangMirBSDKorn
		case "bats":
			return syntax.LangBats
		}
	}
	var lang syntax.LangVariant
	if shebang := fileutil.Shebang(src); shebang != "" && lang.Set(shebang) == nil {
		return lang
	}
	return syntax.LangBash
}

// style 是 shfmt 那几个写法选项，照文件里多的那种（同 JavaScript 的引号、分号）：格式化后改动少。
type style struct {
	caseIndent       bool // case 的各个分支比 case 缩进一层
	spaceRedirects   bool // `> file`，不是 `>file`
	binaryNextLine   bool // 折行时 && || | 放在下一行开头
	functionNextLine bool // 函数的 { 另起一行
}

func styleOf(file *syntax.File) style {
	var caseIn, caseOut, spaced, tight, opNext, opEnd, braceNext, braceSame int
	syntax.Walk(file, func(node syntax.Node) bool {
		switch n := node.(type) {
		case *syntax.CaseClause:
			// 分支和 case 写在一行里的不算
			if len(n.Items) > 0 && n.Items[0].Pos().Line() > n.Case.Line() {
				if n.Items[0].Pos().Col() > n.Case.Col() {
					caseIn++
				} else {
					caseOut++
				}
			}
		case *syntax.Redirect:
			// 2>&1 这种 shfmt 从不加空格；<(…) 前面总有空格
			if n.Word != nil && len(n.Word.Parts) > 0 && n.Op != syntax.DplIn && n.Op != syntax.DplOut {
				if _, ok := n.Word.Parts[0].(*syntax.ProcSubst); !ok {
					if n.Word.Pos().Offset() > n.OpPos.Offset()+uint(len(n.Op.String())) {
						spaced++
					} else {
						tight++
					}
				}
			}
		case *syntax.BinaryCmd:
			if n.Y.Pos().Line() > n.X.End().Line() {
				if n.OpPos.Line() > n.X.End().Line() {
					opNext++
				} else {
					opEnd++
				}
			}
		case *syntax.FuncDecl:
			if n.Body != nil && n.Body.Pos().Line() > n.Position.Line() {
				braceNext++
			} else {
				braceSame++
			}
		}
		return true
	})
	return style{caseIn > caseOut, spaced > tight, opNext > opEnd, braceNext > braceSame}
}
