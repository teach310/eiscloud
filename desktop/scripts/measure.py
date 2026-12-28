#!/usr/bin/env python3
"""常駐中のメモリと CPU を測る。使い方: measure.py <slint|web> <same|separate> <回数> [--no-window]

footprint はアクティビティモニタの「メモリ」と同じ値（proc_pid_rusage の ri_phys_footprint）。
WebView の子プロセス（com.apple.WebKit.*）は、窓を開いている間に増えたものを数える。
"""
import ctypes
import os
import subprocess
import sys
import time

kind, mode, times = sys.argv[1], sys.argv[2], int(sys.argv[3])
window = "--no-window" not in sys.argv

libc = ctypes.CDLL("/usr/lib/libSystem.dylib", use_errno=True)


class Usage(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (n, ctypes.c_uint64)
        for n in "user system idle_wakeups interrupt_wakeups pageins wired resident footprint start exit".split()
    ]


class Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


base = Timebase()
libc.mach_timebase_info(ctypes.byref(base))


def usage(pid):
    u = Usage()
    return u if libc.proc_pid_rusage(pid, 0, ctypes.byref(u)) == 0 else None


def processes():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,comm="], capture_output=True, text=True).stdout
    return [(int(a), int(b), c) for a, b, c in (line.split(None, 2) for line in out.splitlines())]


def webkit():
    if kind != "web":
        return {}
    return {p: c.rsplit(".", 1)[-1] for p, _, c in processes() if "com.apple.WebKit." in c}


def show(title, pids):
    total = [0, 0]
    parts = []
    for pid, name in pids:
        u = usage(pid)
        if u is None:
            continue
        total[0] += u.footprint
        total[1] += u.resident
        parts.append(f"{name} {u.footprint / 2**20:.1f}/{u.resident / 2**20:.1f}")
    print(f"  {title}: footprint {total[0] / 2**20:.1f}MB / RSS {total[1] / 2**20:.1f}MB  [{'、'.join(parts)}]", flush=True)


here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
exe = f"{here}/target/bundle/EisdriveTrial-{kind}.app/Contents/MacOS/eisdrive-trial"
args = [exe, "--control", "--quiet"] + (["--same-process"] if mode == "same" else [])
for i in range(times):
    print(f"{kind} {mode} {i + 1}回目", flush=True)
    before = webkit()
    app = subprocess.Popen(args, stdin=subprocess.PIPE, text=True)

    def say(word):
        app.stdin.write(word + "\n")
        app.stdin.flush()

    def family():
        mine = [(app.pid, "常駐")]
        mine += [(p, "設定の窓") for p, parent, _ in processes() if parent == app.pid]
        return mine + [(p, n) for p, n in webkit().items() if p not in before]

    time.sleep(4)
    show("起動直後", family())
    if window:
        say("open")
        time.sleep(4)
        show("窓を開いている間", family())
        say("close")
        time.sleep(6)
        show("窓を閉じたあと", family())
    a, t = usage(app.pid), time.time()
    time.sleep(12)
    b, t = usage(app.pid), time.time() - t
    cpu = (b.user + b.system - a.user - a.system) * base.numer / base.denom / 1e9
    print(f"  何もしていない {t:.0f} 秒: CPU {cpu / t * 100:.3f}%、起こされた回数 {b.idle_wakeups - a.idle_wakeups}", flush=True)
    if i == 0:
        out = subprocess.run(["footprint", str(app.pid)], capture_output=True, text=True).stdout
        print("  footprint コマンドの値:", next((l.split("Footprint:")[1].strip() for l in out.splitlines() if "Footprint:" in l), "読めない"))
    say("quit")
    app.wait(10)
