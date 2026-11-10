#!/usr/bin/env python3
"""
Capture the README screenshots from the running poly TUI.

Runs `poly` in a pseudo-terminal, drives it with keys, and renders three
frames through `freeze`: the Markets list, a market's detail screen, and the
order form (dry-run on, never submitted).

    pip install pyte            # terminal emulator used to read the screen
    brew install charmbracelet/tap/freeze
    python3 docs/capture_screenshots.py

Writes docs/screenshot.png, docs/screenshot-detail.png and
docs/screenshot-order.png. The TUI runs without credentials (throwaway home
directory, POLY_* variables removed), so only public market data can appear,
and against an empty temporary data folder, so the filter it sets for the capture never
reaches your saved state or snapshot database.
"""
import fcntl
import os
import pty
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

import pyte

COLS, ROWS = 120, 34
DOCS = os.path.dirname(os.path.abspath(__file__))
BG = "#0a0a12"  # theme::BG

# pyte reports the 16 named colours by name; the TUI itself only uses RGB.
NAMED = {
    "black": "000000", "red": "cd3131", "green": "0dbc79", "brown": "e5e510",
    "blue": "2472c8", "magenta": "bc3fbc", "cyan": "11a8cd", "white": "e5e5e5",
}


def rgb(colour):
    colour = NAMED.get(colour, colour)
    if len(colour) != 6:
        return None
    try:
        return tuple(int(colour[i:i + 2], 16) for i in (0, 2, 4))
    except ValueError:
        return None


def frame_as_ansi(screen):
    """Re-encode the emulated screen as truecolor ANSI text for freeze."""
    lines = []
    for y in range(screen.lines):
        out, last = [], None
        for x in range(screen.columns):
            ch = screen.buffer[y][x]
            fg, bg = ch.fg, ch.bg
            if ch.reverse:
                fg, bg = bg, fg
            style = (rgb(fg), rgb(bg), ch.bold)
            if style != last:
                codes = ["0"]
                if style[2]:
                    codes.append("1")
                if style[0]:
                    codes.append("38;2;%d;%d;%d" % style[0])
                if style[1]:
                    codes.append("48;2;%d;%d;%d" % style[1])
                out.append("\x1b[%sm" % ";".join(codes))
                last = style
            out.append(ch.data or " ")
        lines.append("".join(out) + "\x1b[0m")
    return "\n".join(lines) + "\n"


def main():
    poly = shutil.which("poly")
    if not poly or not shutil.which("freeze"):
        sys.exit("poly and freeze must both be on PATH")

    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    data_home = tempfile.mkdtemp(prefix="poly-shots-")

    pid, fd = pty.fork()
    if pid == 0:
        os.environ["TERM"] = "xterm-256color"
        os.environ["COLORTERM"] = "truecolor"
        # No credentials: a throwaway home, no POLY_* variables and no .env in
        # the working directory, so no screen can show an account's figures.
        for key in [k for k in os.environ if k.startswith("POLY")]:
            del os.environ[key]
        os.environ["XDG_DATA_HOME"] = data_home
        os.environ["XDG_CONFIG_HOME"] = data_home
        os.environ["HOME"] = data_home
        os.chdir(data_home)
        os.execv(poly, ["poly"])
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

    def pump(secs):
        end = time.time() + secs
        while time.time() < end:
            if select.select([fd], [], [], 0.05)[0]:
                try:
                    stream.feed(os.read(fd, 65536))
                except OSError:
                    return

    def keys(data, settle=0.5):
        os.write(fd, data)
        pump(settle)

    def shot(name):
        path = os.path.join(DOCS, name)
        subprocess.run(
            ["freeze", "--language", "ansi", "--font.size", "13",
             "--line-height", "1.3", "--padding", "20", "--border.radius", "8",
             "--background", BG, "--window", "-o", path],
            input=frame_as_ansi(screen).encode(), check=True,
            stdout=subprocess.DEVNULL,
        )
        # freeze renders at 2x; halve it to keep the repo small.
        if shutil.which("sips"):
            subprocess.run(["sips", "-Z", "1950", path], check=True,
                           stdout=subprocess.DEVNULL)
        print("wrote", path)

    try:
        pump(3)
        keys(b"\x1b", 1)        # dismiss the first-run setup wizard
        pump(8)                 # markets load
        keys(b"ddddd", 1)       # date filter → 24h: a livelier mix than the default
        shot("screenshot.png")
        keys(b"\r", 5)          # open the top market; book + history load
        shot("screenshot-detail.png")
        keys(b"b", 2)           # buy form for the first outcome
        keys(b"d")              # dry-run on
        keys(b"10")             # a size, so the fill and fee estimates show
        shot("screenshot-order.png")
        keys(b"\x1b")           # Esc: close the form without submitting
    finally:
        os.write(fd, b"\x03")
        pump(0.5)
        try:
            os.kill(pid, 9)
        except ProcessLookupError:
            pass
        shutil.rmtree(data_home, ignore_errors=True)


if __name__ == "__main__":
    main()
