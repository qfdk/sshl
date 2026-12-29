#!/usr/bin/env python3
"""Shortcut x state matrix for SSHL, driven with real key events.

Each case starts a fresh SSHL (the test-hook build), sets up a state (local tab idle / running a program, SSH tab,
dialog, prompt, panel, minimized or full-screen window), presses keys and checks the result through the accessibility tree and the
process list. Keys go to the process with CGEventPostToPid, so the instance stays in the background and never takes
the keyboard from whoever is using the machine.

    cargo build -p sshl --release --features devhook
    python3 tests/ui/shortcuts.py                 # all cases
    python3 tests/ui/shortcuts.py ⌘Q 确认框        # cases whose name contains any of the words
    SSHL_UI_SSH=my-server python3 tests/ui/shortcuts.py   # also the SSH cases, with this saved connection

The terminal running it needs Accessibility permission (reading the tree, posting keys). The SSH cases connect for
real but only open and close the session.
"""
import json
import os
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
TOOLS = os.path.join(REPO, "target", "ui-tests")
APP = os.path.join(REPO, "target", "release", "sshl")
SOCK = "/tmp/sshl-ui-test.sock"
SSH_HOST = os.environ.get("SSHL_UI_SSH")
K = dict(w=13, q=12, t=17, n=45, k=40, comma=43, one=18, two=19, rbracket=30, i=34, o=31, p=35, d=2, m=46, f=3,
         b=11, tab=48, enter=36, esc=53, space=49, z=6, c=8, s=1, e=14)
# The SSH editor cases write this file on the server (through the terminal) and open it in the editor.
EDIT_FILE = "/tmp/sshl-ui-edit.txt"
EDIT_NAME = os.path.basename(EDIT_FILE)
# The formatting cases open this one: minified JSON that ⇧⌘F spreads over several lines.
FORMAT_FILE = "/tmp/sshl-ui-format.json"
FORMAT_NAME = os.path.basename(FORMAT_FILE)
# A shell script: formatted by the second helper, sshl-format-go (Go's shfmt), which SSHL finds next to itself.
SHELL_FILE = "/tmp/sshl-ui-format.sh"
# A git config (the user tried a .gitconfig): it has to be called .gitconfig to be recognized, so it goes in a folder of its own.
GIT_FILE = "/tmp/sshl-ui-git/.gitconfig"

pid = None
proc = None
# Where the window opened (the secondary display) before start() moved it into view; full-screen cases go back there.
home = None
# Sidebar entries right after launch: typing that leaks into the sidebar search filters them away.
sidebar = set()


def build_tools():
    os.makedirs(TOOLS, exist_ok=True)
    for name in ("keypost", "axstate"):
        src, out = os.path.join(HERE, f"{name}.swift"), os.path.join(TOOLS, name)
        if not os.path.exists(out) or os.path.getmtime(out) < os.path.getmtime(src):
            subprocess.run(["swiftc", "-O", src, "-o", out], check=True)


def start():
    global pid, proc, sidebar, home
    stop()
    if os.path.exists(SOCK):
        os.remove(SOCK)
    env = dict(os.environ, SSHL_DEV_SOCKET=SOCK, SSHL_DEV_DISPLAY="secondary", SSHL_DEV_SIZE="1200x800")
    proc = subprocess.Popen([APP], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    pid = proc.pid
    for _ in range(100):
        if os.path.exists(SOCK):
            break
        time.sleep(0.1)
    time.sleep(1.2)
    win = f'window 1 of (first process whose unix id is {pid})'
    home = subprocess.run(["osascript", "-e", f'tell application "System Events" to get position of {win}'],
                          capture_output=True, text=True).stdout.strip()
    # 窗口全被别的应用盖住时 GPUI 不重绘、无障碍树也停在旧的一帧：挪到底下露出一条（不激活、不抢焦点）
    subprocess.run(["osascript", "-e", f'tell application "System Events" to set position of window 1 of (first process whose unix id is {pid}) to {{360, 600}}'],
                   capture_output=True)
    time.sleep(0.4)
    sidebar = set(raw_state()["buttons"]) - {"", "新建连接", "设置", "收起侧边栏", "本机终端  ⌘T"}


def stop():
    global pid
    if pid and alive():
        os.kill(pid, signal.SIGTERM)
        time.sleep(0.5)
    subprocess.run(["pkill", "-f", APP], stderr=subprocess.DEVNULL)
    subprocess.run(["pkill", "-f", "sleep 70"], stderr=subprocess.DEVNULL)


def alive():
    # 自己起的子进程退出后是僵尸，kill -0 仍然成功：用 poll 收掉再看
    return proc is not None and proc.poll() is None


def dh(*cmds):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(SOCK)
    f = s.makefile("rw")
    for c in cmds:
        f.write(c + "\n")
        f.flush()
        f.readline()
    s.close()


def key(name, mods="none", wait=0.35):
    subprocess.run([f"{TOOLS}/keypost", str(pid), str(K[name]), mods])
    time.sleep(wait)


def raw_state():
    out = subprocess.run([f"{TOOLS}/axstate", str(pid)], capture_output=True, text=True).stdout
    return json.loads(out)


def state():
    d = raw_state()
    b = d["buttons"]
    settings = "还原默认" in b and "保存" in b
    return {
        "tabs": [t["name"] for t in d["tabs"]],
        "active": next((t["name"] for t in d["tabs"] if t["selected"]), None),
        "prompt": "取消" in b and not settings and "从 ~/.ssh/config 导入" not in b,
        "prompt_ok": [x for x in ("关闭", "退出", "断开") if x in b and not settings],
        "save_prompt": "不保存" in b,
        # 编辑器里开着那个文件（标签上的关闭按钮），改过没保存的带「（还没保存）」
        "editing": f"关闭 {EDIT_NAME}" in b or f"关闭 {EDIT_NAME}（还没保存）" in b,
        "unsaved": f"关闭 {EDIT_NAME}（还没保存）" in b,
        "formatting_open": f"关闭 {FORMAT_NAME}" in b or f"关闭 {FORMAT_NAME}（还没保存）" in b,
        "formatted": f"关闭 {FORMAT_NAME}（还没保存）" in b,
        # 编辑器的右键菜单开着
        "editor_menu": "格式化文档" in d.get("menu_items", []),
        "conn_dialog": "从 ~/.ssh/config 导入" in b,
        "settings": settings,
        "quick": "快速连接" in d["windows"],
        "snippets": "命令片段" in d["windows"],
        "favorites": "目录收藏" in d["windows"],
        "find": "关闭（Esc）" in b,
        "sidebar_ok": not sidebar or bool(sidebar & set(b)),
        "minimized": d["minimized"],
        "fullscreen": d["fullscreen"],
        "hidden": d["hidden"],
    }


def running(tag):
    return subprocess.run(["pgrep", "-f", f"sleep {tag}"], capture_output=True).returncode == 0


def local_tab(busy_tag=None):
    dh("keys cmd-t")
    time.sleep(1.4)
    if busy_tag:
        dh(f"type sleep {busy_tag}", "keys enter")
        time.sleep(0.6)


results = []


def case(name, fn):
    start()
    try:
        ok, detail = fn()
    except Exception as e:  # noqa: BLE001
        ok, detail = False, f"error: {e}"
    results.append((ok, name, detail))
    print(("PASS " if ok else "FAIL ") + name + (f"  — {detail}" if detail else ""), flush=True)


def expect(cond, detail):
    return (bool(cond), "" if cond else detail)


# ---------------------------------------------------------------- cases

def l_idle_cmd_w_esc():
    local_tab()
    key("w", "cmd")
    s1 = state()
    key("esc")
    s2 = state()
    return expect(s1["prompt"] and "关闭" in s1["prompt_ok"] and not s2["prompt"] and len(s2["tabs"]) == 1, f"{s1} / {s2}")


def l_idle_cmd_w_enter():
    local_tab()
    key("w", "cmd")
    key("enter", wait=0.8)
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 0, f"{s}")


def l_busy_cmd_w_enter():
    local_tab(7001)
    key("w", "cmd")
    s1 = state()
    key("enter", wait=0.8)
    s2 = state()
    return expect(s1["prompt"] and len(s2["tabs"]) == 0 and not running(7001), f"{s1} / {s2} sleep={running(7001)}")


def l_busy_cmd_w_x3_enter():
    local_tab(7002)
    for _ in range(3):
        key("w", "cmd", wait=0.15)
    key("enter", wait=0.8)
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 0, f"{s}")


def l_busy_cmd_w_twice_esc():
    local_tab(7003)
    key("w", "cmd")
    key("w", "cmd")
    key("esc")
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 1 and running(7003), f"{s} sleep={running(7003)}")


def l_busy_tab_tab_space():
    local_tab(7004)
    key("w", "cmd")
    key("tab")
    key("tab")
    key("space", wait=0.8)
    s = state()
    return expect(len(s["tabs"]) == 0 and not running(7004), f"{s}")


def l_busy_tab_enter_cancels():
    local_tab(7005)
    key("w", "cmd")
    key("tab")
    key("enter")
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 1 and running(7005), f"{s}")


def l_busy_space_closes():
    # the prompt opens with its default button selected: Space presses it
    local_tab(7008)
    key("w", "cmd")
    key("space", wait=0.8)
    s = state()
    return expect(len(s["tabs"]) == 0 and not running(7008), f"{s} sleep={running(7008)}")


def l_busy_shift_tab_enter_cancels():
    local_tab(7009)
    key("w", "cmd")
    key("tab", "shift")
    key("enter")
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 1 and running(7009), f"{s}")


def l_close_second_keyboard_reaches_first():
    local_tab(7006)
    local_tab(7007)
    key("w", "cmd")
    key("enter", wait=0.8)
    # focus must be back on the first tab's terminal: ctrl-c ends its sleep
    key("c", "ctrl", wait=0.6)
    s = state()
    return expect(len(s["tabs"]) == 1 and not running(7007) and not running(7006), f"{s} 7006={running(7006)} 7007={running(7007)}")


def q_cmd_q_esc():
    local_tab(7010)
    key("q", "cmd", wait=0.8)
    s1 = state()
    key("esc")
    return expect(alive() and s1["prompt"] and "退出" in s1["prompt_ok"] and running(7010) and not state()["prompt"], f"{s1}")


def q_cmd_q_enter():
    local_tab(7011)
    key("q", "cmd", wait=0.8)
    key("enter", wait=1.5)
    return expect(not alive() and not running(7011), f"alive={alive()}")


def q_cmd_q_x3_esc():
    local_tab(7012)
    for _ in range(3):
        key("q", "cmd", wait=0.15)
    time.sleep(0.6)
    key("esc", wait=0.6)
    s = state()
    return expect(alive() and not s["prompt"] and running(7012), f"{s}")


def q_minimized():
    local_tab(7013)
    key("m", "cmd", wait=1.2)
    s0 = state()
    key("q", "cmd", wait=1.5)
    s1 = state()
    key("esc")
    return expect(s0["minimized"] and alive() and s1["prompt"] and not s1["minimized"] and running(7013), f"{s0} / {s1}")


def q_no_tabs():
    key("q", "cmd", wait=1.5)
    return expect(not alive(), f"alive={alive()}")


def q_while_close_prompt():
    local_tab(7014)
    key("w", "cmd")
    key("q", "cmd", wait=0.8)
    s1 = state()
    key("esc")
    s2 = state()
    return expect(alive() and s1["prompt_ok"] == ["关闭"] and not s2["prompt"] and running(7014), f"{s1} / {s2}")


def frontmost():
    return subprocess.run(["osascript", "-e", 'tell application "System Events" to get bundle identifier of first process whose frontmost is true'],
                          capture_output=True, text=True).stdout.strip()


def full_screen_case(fn):
    """全屏要在窗口原来的屏幕（副屏）上进：start() 把它挪到了主屏底下，在那儿全屏会把用户的主屏整个切走。
    进全屏时系统把测试实例提到前台，测完把前台还给原来的应用。"""
    def run():
        front = frontmost()
        if not home or "," not in home:
            return False, f"window position unknown: {home!r}"
        subprocess.run(["osascript", "-e", f'tell application "System Events" to set position of window 1 of (first process whose unix id is {pid}) to {{{home}}}'],
                       capture_output=True)
        time.sleep(0.4)
        try:
            return fn()
        finally:
            if front:
                subprocess.run(["osascript", "-e", f'tell application id "{front}" to activate'], capture_output=True)
    return run


def w_full_screen_keys():
    # 🌐F、⌃⌘F 都进出原生全屏（同系统）；动画约 0.6 秒
    local_tab()
    seen = []
    for mods in ("fn", "ctrl+cmd"):
        for _ in range(2):
            key("f", mods, wait=1.6)
            seen.append(state()["fullscreen"])
    return expect(seen == [True, False, True, False], f"{seen}")


def w_full_screen_cmd_w_hides():
    # 没有标签时 ⌘W = 关窗口 = 藏起来；系统不藏全屏里的应用，要先退出全屏、退完再藏（fullscreen.rs）
    key("f", "fn", wait=1.6)
    s0 = state()
    key("w", "cmd", wait=2.0)
    s1 = state()
    return expect(s0["fullscreen"] and alive() and s1["hidden"] and not s1["fullscreen"], f"{s0} / {s1}")


def menu_items(index):
    p = f"(first process whose unix id is {pid})"
    out = subprocess.run(["osascript", "-e", f'tell application "System Events" to tell {p} to get name of every menu item of menu 1 of menu bar item {index} of menu bar 1'],
                         capture_output=True, text=True).stdout.strip()
    return [item.strip() for item in out.split(",")]


def w_english_window_menu_one_full_screen_item():
    # GPUI 只在菜单名正好是 Window（英文界面）时把它登记成系统的窗口菜单，系统就自己加一项 Enter Full Screen，
    # 和我们的 Enter / Exit Full Screen 重复（fullscreen.rs 的 no_system_menu_item 关掉了系统那一项）
    dh("language en")
    time.sleep(0.8)
    items = menu_items(4)
    full = [item for item in items if "Full Screen" in item and "Tile" not in item]
    return expect(full == ["Enter / Exit Full Screen"], f"{items}")


def m_prompt_blocks(shortcut, mods, check):
    def run():
        local_tab(7020)
        local_tab(7021)
        before = state()
        key("w", "cmd")
        key(shortcut, mods, wait=0.8)
        s = state()
        bad = check(before, s)
        key("esc")
        after = state()
        return expect(s["prompt"] and not bad and not after["prompt"] and len(after["tabs"]) == 2,
                      f"bad={bad} {s} / after={after}")
    return run


def d_conn_dialog_blocks_cmd_w():
    local_tab(7030)
    key("n", "cmd", wait=0.8)
    key("w", "cmd", wait=0.6)
    s = state()
    key("esc")
    after = state()
    return expect(s["conn_dialog"] and not s["prompt"] and len(s["tabs"]) == 1 and not after["conn_dialog"], f"{s} / {after}")


def d_conn_dialog_tab_no_leak():
    local_tab(7031)
    key("n", "cmd", wait=0.8)
    for _ in range(12):
        key("tab", wait=0.1)
    key("z", wait=0.4)
    s = state()
    key("esc")
    return expect(s["conn_dialog"] and s["sidebar_ok"], f"{s}")


def d_settings_blocks_cmd_w():
    local_tab(7032)
    key("comma", "cmd", wait=0.8)
    key("w", "cmd", wait=0.6)
    s = state()
    key("esc")
    after = state()
    return expect(s["settings"] and len(s["tabs"]) == 1 and not after["settings"], f"{s} / {after}")


def p_panel_tab(shortcut, mods, flag):
    def run():
        local_tab()
        key(shortcut, mods, wait=0.8)
        key("tab", wait=0.2)
        key("tab", "shift", wait=0.2)
        key("z", wait=0.4)
        s = state()
        key("esc")
        after = state()
        return expect(s[flag] and s["sidebar_ok"] and not after[flag], f"{s} / {after}")
    return run


def p_one_popup_at_a_time():
    """⌘K open, then ⌘⇧P: the snippets replace it (they used to open under it), and Esc leaves nothing behind."""
    local_tab()
    key("k", "cmd", wait=0.8)
    before = state()
    key("p", "cmd+shift", wait=0.8)
    s = state()
    key("esc")
    after = state()
    return expect(before["quick"] and s["snippets"] and not s["quick"] and not after["snippets"] and not after["quick"], f"{before} / {s} / {after}")


def f_find_tab():
    local_tab()
    key("f", "cmd", wait=0.6)
    key("tab", wait=0.2)
    key("z", wait=0.4)
    s = state()
    key("esc")
    after = state()
    return expect(s["find"] and s["sidebar_ok"] and not after["find"], f"{s} / {after}")


def r_connect():
    """Connect through ⌘K: with the sidebar collapsed (⌘B, saved in the settings this instance reads) it has no buttons."""
    name = SSH_HOST
    key("k", "cmd")
    if not state()["quick"]:
        return False
    dh(f"type {name}")
    key("enter")
    for _ in range(40):
        time.sleep(0.25)
        if name in state()["tabs"]:
            time.sleep(1.5)
            return True
    return False


def r_ssh_cmd_w():
    if not r_connect():
        return False, "could not connect"
    key("w", "cmd")
    s1 = state()
    key("esc")
    s2 = state()
    key("w", "cmd")
    key("enter", wait=1.0)
    s3 = state()
    return expect(s1["prompt"] and "断开" in s1["prompt_ok"] and len(s2["tabs"]) == 1 and len(s3["tabs"]) == 0, f"{s1} / {s2} / {s3}")


def r_disconnected_cmd_w():
    if not r_connect():
        return False, "could not connect"
    dh("type exit", "keys enter")
    time.sleep(2.0)
    key("w", "cmd", wait=0.8)
    s = state()
    return expect(not s["prompt"] and len(s["tabs"]) == 0, f"{s}")


def r_edit():
    """Connect, write a small file on the server and open it in the editor with one unsaved change."""
    if not r_connect():
        return False
    dh(f"type printf 'one\\ntwo\\n' > {EDIT_FILE}", "keys enter")
    time.sleep(0.8)
    dh(f"edit {EDIT_FILE}")
    for _ in range(40):
        time.sleep(0.25)
        if state()["editing"]:
            break
    else:
        return False
    dh("type x")
    time.sleep(0.4)
    return state()["unsaved"]


def r_edit_json():
    """Connect, write minified JSON on the server and open it in the editor, unchanged."""
    if not r_connect():
        return False
    dh(f"type printf '{{\"a\":1,\"b\":[1,2]}}\\n' > {FORMAT_FILE}", "keys enter")
    time.sleep(0.8)
    dh(f"edit {FORMAT_FILE}")
    for _ in range(40):
        time.sleep(0.25)
        if state()["formatting_open"]:
            return True
    return False


def r_connect_again():
    """⌘K the server that is already open: a new tab (a second connection), "<name> 2". Returns its name, or None."""
    second = f"{SSH_HOST} 2"
    key("k", "cmd")
    if not state()["quick"]:
        return None
    dh(f"type {SSH_HOST}")
    key("enter")
    for _ in range(40):
        time.sleep(0.25)
        if second in state()["tabs"]:
            time.sleep(1.0)
            return second
    return None


def r_connect_twice():
    """The new tab goes right after the server's own tab (a local tab opened in between stays last) and is selected.
    Closing it asks to disconnect it alone; the first one is still connected (⌘W on it asks too: a disconnected tab
    would just close)."""
    if not r_connect():
        return False, "could not connect"
    local_tab()
    second = r_connect_again()
    s1 = state()
    key("w", "cmd")
    s2 = state()
    key("enter", wait=1.0)
    s3 = state()
    key("one", "cmd", wait=0.6)
    key("w", "cmd")
    s4 = state()
    key("esc")
    return expect(second and s1["tabs"] == [SSH_HOST, second, "本机"] and s1["active"] == second
                  and s2["prompt"] and "断开" in s2["prompt_ok"]
                  and s3["tabs"] == [SSH_HOST, "本机"] and not s3["prompt"]
                  and s4["prompt"] and "断开" in s4["prompt_ok"], f"{s1} / {s2} / {s3} / {s4}")


def e_second_tab_close_original():
    """A file changed in the editor, a second tab on the same server, then the first tab closed: no save prompt (the
    server is still open in the other tab), the file stays open and ⌘S saves it through the other tab's connection."""
    if not r_edit():
        return False, "could not open the file"
    second = r_connect_again()
    key("one", "cmd", wait=0.6)
    key("i", "cmd", wait=0.6)
    key("w", "cmd", wait=0.6)
    s1 = state()
    key("enter", wait=1.0)
    s2 = state()
    key("e", "cmd", wait=0.8)
    s3 = state()
    key("s", "cmd", wait=1.5)
    s4 = state()
    return expect(second and s1["prompt"] and not s1["save_prompt"] and "断开" in s1["prompt_ok"]
                  and s2["tabs"] == [second] and s3["unsaved"] and s4["editing"] and not s4["unsaved"] and not s4["prompt"],
                  f"{s1} / {s2} / {s3} / {s4}")


def e_format():
    if not r_edit_json():
        return False, "could not open the file"
    before = state()
    key("f", "cmd+shift", wait=1.0)
    s = state()
    key("z", "cmd", wait=0.5)
    after = state()
    return expect(not before["formatted"] and s["formatted"] and not s["prompt"] and not s["find"] and not after["formatted"],
                  f"{before} / {s} / {after}")


def tab_of(name):
    """Is this file open in the editor, and is it changed but not saved (the close button on its tab)?"""
    b = raw_state()["buttons"]
    return f"关闭 {name}" in b or f"关闭 {name}（还没保存）" in b, f"关闭 {name}（还没保存）" in b


def r_format_file(path, content):
    """Write `content` (printf's format) to `path` on the server, open it in the editor and press ⇧⌘F:
    the text must change (the tab says it is not saved) without any prompt."""
    if not r_connect():
        return False, "could not connect"
    dh(f"type mkdir -p {os.path.dirname(path)} && printf '{content}' > {path}", "keys enter")
    time.sleep(0.8)
    dh(f"edit {path}")
    name = os.path.basename(path)
    for _ in range(40):
        time.sleep(0.25)
        if tab_of(name)[0]:
            break
    else:
        return False, "could not open the file"
    before = tab_of(name)[1]
    key("f", "cmd+shift", wait=1.5)
    prompt = state()["prompt"]
    after = tab_of(name)[1]
    return expect(not before and after and not prompt, f"unsaved before={before} after={after} prompt={prompt}")


def e_format_shell():
    return r_format_file(SHELL_FILE, "if [ -f x ];then echo  hi;fi\\n")


def e_format_gitconfig():
    return r_format_file(GIT_FILE, "[user]\\nname=qfdk\\n")


def e_context_menu():
    if not r_edit_json():
        return False, "could not open the file"
    dh("rclick 420 260")
    time.sleep(0.5)
    s1 = state()
    key("z", wait=0.3)
    s2 = state()
    key("esc", wait=0.4)
    s3 = state()
    key("z", wait=0.4)
    s4 = state()
    return expect(s1["editor_menu"] and not s2["formatted"] and not s3["editor_menu"] and s4["formatted"],
                  f"{s1} / {s2} / {s3} / {s4}")


def e_cmd_w_unsaved():
    if not r_edit():
        return False, "could not open the file"
    key("w", "cmd", wait=0.6)
    s1 = state()
    key("esc")
    s2 = state()
    key("w", "cmd", wait=0.6)
    key("d", "cmd", wait=0.6)
    s3 = state()
    return expect(s1["save_prompt"] and s2["unsaved"] and not s2["prompt"] and not s3["editing"] and len(s3["tabs"]) == 1,
                  f"{s1} / {s2} / {s3}")


def e_cmd_s():
    if not r_edit():
        return False, "could not open the file"
    key("s", "cmd", wait=1.5)
    s = state()
    return expect(s["editing"] and not s["unsaved"] and not s["prompt"], f"{s}")


def e_find_tab():
    if not r_edit():
        return False, "could not open the file"
    key("f", "cmd", wait=0.6)
    key("tab", wait=0.2)
    key("z", wait=0.4)
    s = state()
    key("esc")
    after = state()
    return expect(s["find"] and s["sidebar_ok"] and not after["find"] and after["editing"], f"{s} / {after}")


def e_quit_unsaved():
    if not r_edit():
        return False, "could not open the file"
    key("q", "cmd", wait=0.6)
    s = state()
    key("esc", wait=0.6)
    after = state()
    return expect(s["save_prompt"] and alive() and not after["prompt"] and after["unsaved"], f"{s} / {after}")


def e_close_tab_unsaved():
    if not r_edit():
        return False, "could not open the file"
    key("i", "cmd", wait=0.6)
    key("w", "cmd", wait=0.6)
    s1 = state()
    key("esc", wait=0.4)
    s2 = state()
    key("w", "cmd", wait=0.6)
    key("d", "cmd", wait=1.0)
    s3 = state()
    return expect(s1["save_prompt"] and len(s2["tabs"]) == 1 and len(s3["tabs"]) == 0, f"{s1} / {s2} / {s3}")


CASES = [
    ("本机·空闲 ⌘W → 弹框，Esc 不关", l_idle_cmd_w_esc),
    ("本机·空闲 ⌘W ↵ → 关", l_idle_cmd_w_enter),
    ("本机·跑程序 ⌘W ↵ → 关，程序结束", l_busy_cmd_w_enter),
    ("本机·跑程序 ⌘W×3 ↵ → 不叠框，一次关掉", l_busy_cmd_w_x3_enter),
    ("本机·跑程序 ⌘W ⌘W Esc → 不关，程序在", l_busy_cmd_w_twice_esc),
    ("确认框 Tab Tab 空格 → 关", l_busy_tab_tab_space),
    ("确认框 Tab ↵（=取消）→ 不关", l_busy_tab_enter_cancels),
    ("确认框 空格（默认按钮已选中）→ 关", l_busy_space_closes),
    ("确认框 ⇧Tab ↵（=取消）→ 不关", l_busy_shift_tab_enter_cancels),
    ("关掉第二个标签后键盘回到第一个", l_close_second_keyboard_reaches_first),
    ("⌘Q → 弹框，Esc 不退", q_cmd_q_esc),
    ("⌘Q ↵ → 退出", q_cmd_q_enter),
    ("⌘Q×3 Esc → 只一个框，不退", q_cmd_q_x3_esc),
    ("⌘M 最小化后 ⌘Q → 窗口拿出来并弹框", q_minimized),
    ("没有标签 ⌘Q → 直接退", q_no_tabs),
    ("🌐F / ⌃⌘F → 进出全屏", full_screen_case(w_full_screen_keys)),
    ("全屏、没有标签 ⌘W → 退出全屏并藏起来", full_screen_case(w_full_screen_cmd_w_hides)),
    ("英文界面 Window 菜单只有一个全屏项", w_english_window_menu_one_full_screen_item),
    ("关标签确认框开着时 ⌘Q → 不叠退出框", q_while_close_prompt),
    ("确认框开着 ⌘N → 不开新建连接",
     m_prompt_blocks("n", "cmd", lambda b, s: s["conn_dialog"])),
    ("确认框开着 ⌘T → 不开新标签",
     m_prompt_blocks("t", "cmd", lambda b, s: len(s["tabs"]) != len(b["tabs"]))),
    ("确认框开着 ⌘K → 不开快速连接",
     m_prompt_blocks("k", "cmd", lambda b, s: s["quick"])),
    ("确认框开着 ⌘, → 不开设置",
     m_prompt_blocks("comma", "cmd", lambda b, s: s["settings"])),
    ("确认框开着 ⌘⇧P → 不开命令片段",
     m_prompt_blocks("p", "cmd+shift", lambda b, s: s["snippets"])),
    ("确认框开着 ⌘⇧D → 不开目录收藏",
     m_prompt_blocks("d", "cmd+shift", lambda b, s: s["favorites"])),
    ("确认框开着 ⌘1 → 不切标签",
     m_prompt_blocks("one", "cmd", lambda b, s: s["active"] != b["active"])),
    ("确认框开着 ⌘⇧] → 不切标签",
     m_prompt_blocks("rbracket", "cmd+shift", lambda b, s: s["active"] != b["active"])),
    ("新建连接开着 ⌘W → 不关标签", d_conn_dialog_blocks_cmd_w),
    ("新建连接 Tab×12 打字 → 不漏到侧栏", d_conn_dialog_tab_no_leak),
    ("设置开着 ⌘W → 不关标签", d_settings_blocks_cmd_w),
    ("⌘K 面板 Tab ⇧Tab 打字 → 不漏，Esc 关", p_panel_tab("k", "cmd", "quick")),
    ("命令片段面板 Tab ⇧Tab 打字 → 不漏，Esc 关", p_panel_tab("p", "cmd+shift", "snippets")),
    ("目录收藏面板 Tab ⇧Tab 打字 → 不漏，Esc 关", p_panel_tab("d", "cmd+shift", "favorites")),
    ("⌘K 开着 ⌘⇧P → 换成命令片段，Esc 关", p_one_popup_at_a_time),
    ("⌘F 搜索条 Tab 打字 → 不漏，Esc 关", f_find_tab),
    ("SSH 已连接 ⌘W → 断开确认，Esc 不关，↵ 关", r_ssh_cmd_w),
    ("SSH 已断开 ⌘W → 直接关（里面没有进程）", r_disconnected_cmd_w),
    ("SSH ⌘K 已开着的再连一次 → 紧挨着开「名字 2」，⌘W 只断开它", r_connect_twice),
    ("SSH 编辑器改过，再连一次后关掉原标签 → 不问保存，⌘S 经新标签存上", e_second_tab_close_original),
    ("SSH 编辑器改过 ⌘W → 问保存，Esc 不关，⌘D 不保存就关", e_cmd_w_unsaved),
    ("SSH 编辑器 ⌘S → 存上", e_cmd_s),
    ("SSH 编辑器 ⌘F 查找条 Tab 打字 → 不漏，Esc 关", e_find_tab),
    ("SSH 编辑器有没保存的 ⌘Q → 问保存，Esc 不退", e_quit_unsaved),
    ("SSH 编辑器有没保存的，终端页 ⌘W → 问保存，Esc 不关，⌘D 关", e_close_tab_unsaved),
    ("SSH 编辑器 ⇧⌘F → 格式化，⌘Z 撤回", e_format),
    ("SSH 编辑器 shell 脚本 ⇧⌘F → 经 sshl-format-go 格式化", e_format_shell),
    ("SSH 编辑器 .gitconfig ⇧⌘F → 照 git 的写法格式化", e_format_gitconfig),
    ("SSH 编辑器右键 → 菜单开着打字不进文件，Esc 关后打字进文件", e_context_menu),
]

build_tools()
only = sys.argv[1:]
for name, fn in CASES:
    if only and not any(o in name for o in only):
        continue
    if name.startswith("SSH") and not SSH_HOST:
        print("SKIP " + name + "  — set SSHL_UI_SSH to a saved connection to run it")
        continue
    case(name, fn)
stop()
print(f"\n{sum(ok for ok, _, _ in results)}/{len(results)} passed")
