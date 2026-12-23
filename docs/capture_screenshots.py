#!/usr/bin/env python3
"""
Capture the README screenshots from the running poly TUI.

Runs `poly` in a pseudo-terminal, drives it with keys, and renders three
frames through `freeze`: the Markets list, a market's detail screen, and the
order form (dry-run on, never submitted).

    pip install pyte pillow     # terminal emulator; drawing the chart dots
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

import math

import pyte
from PIL import Image, ImageDraw

COLS, ROWS = 150, 38
DOCS = os.path.dirname(os.path.abspath(__file__))
BG = "#0a0a12"  # theme::BG
TEXT = (196, 196, 196)  # freeze's default text colour

# freeze's layout, in its own units: where the first cell starts and the size
# of a cell at --font.size 13, --line-height 1.3, --padding 20 with --window.
# freeze's font has no braille (the price chart), star or Enter arrow, and its PNG
# renderer takes no other font, so those cells are drawn here instead.
FONT_SIZE, LINE_HEIGHT, PADDING = 13, 1.3, 20
CELL_W, CELL_H = FONT_SIZE * 0.6, FONT_SIZE * LINE_HEIGHT
ORIGIN_X, ORIGIN_Y = PADDING, 38.75
# Braille dot n is bit n-1 of the code point: (column, row) in the 2x4 cell.
BRAILLE_DOTS = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)]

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


def hand_drawn(data):
    return data in ("\u2605", "\u21b5") or "\u2800" < data <= "\u28ff"


def draw_missing_glyphs(path, cells):
    """Draw the braille, star and Enter-arrow cells freeze left blank onto its PNG."""
    im = Image.open(path).convert("RGB")
    scale = im.width / (2 * PADDING + COLS * CELL_W)
    draw = ImageDraw.Draw(im)
    for col, row, data, colour in cells:
        x0 = (ORIGIN_X + col * CELL_W) * scale
        y0 = (ORIGIN_Y + row * CELL_H) * scale
        w, h = CELL_W * scale, CELL_H * scale
        if data == "\u2605":
            cx, cy, r = x0 + w / 2, y0 + h / 2, w * 0.62
            points = []
            for i in range(10):
                a = math.pi * (i / 5 - 0.5)
                rr = r if i % 2 == 0 else r * 0.4
                points.append((cx + rr * math.cos(a), cy + rr * math.sin(a)))
            draw.polygon(points, fill=colour)
            continue
        if data == "\u21b5":
            left, right, mid = x0 + w * 0.1, x0 + w * 0.85, y0 + h * 0.6
            line = max(1, round(w * 0.1))
            draw.line([(right, y0 + h * 0.3), (right, mid), (left, mid)],
                      fill=colour, width=line)
            head = w * 0.3
            draw.polygon([(left, mid), (left + head, mid - head),
                          (left + head, mid + head)], fill=colour)
            continue
        bits, r = ord(data) - 0x2800, w * 0.13
        for n, (dx, dy) in enumerate(BRAILLE_DOTS):
            if bits >> n & 1:
                cx = x0 + w * (0.25 + 0.5 * dx)
                cy = y0 + h * (0.125 + 0.25 * dy)
                draw.ellipse((cx - r, cy - r, cx + r, cy + r), fill=colour)
    im.save(path)


def frame_as_ansi(screen):
    """Re-encode the emulated screen as truecolor ANSI text for freeze.

    Returns the text and the cells freeze cannot draw, left blank in it:
    (column, row, character, colour).
    """
    lines, cells = [], []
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
            if hand_drawn(ch.data):
                cells.append((x, y, ch.data, style[0] or TEXT))
                out.append(" ")
            else:
                out.append(ch.data or " ")
        lines.append("".join(out) + "\x1b[0m")
    return "\n".join(lines) + "\n", cells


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
        ansi, cells = frame_as_ansi(screen)
        subprocess.run(
            ["freeze", "--language", "ansi", "--font.size", "13",
             "--line-height", "1.3", "--padding", "20", "--border.radius", "8",
             "--background", BG, "--window", "-o", path],
            input=ansi.encode(), check=True,
            stdout=subprocess.DEVNULL,
        )
        draw_missing_glyphs(path, cells)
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
        keys(b"p", 5)           # price filter → 5–95¢: markets still open; preview loads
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
