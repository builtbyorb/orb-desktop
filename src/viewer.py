"""ORB viewer transport inside a Pip-compatible Webtop."""
import json
import os
import re
import struct
import subprocess
import sys
import time

if os.path.isfile("/config/.XDG/Xauthority"):
    os.environ["XAUTHORITY"] = "/config/.XDG/Xauthority"


def reply(tag, body=b""):
    sys.stdout.buffer.write(tag + struct.pack(">I", len(body)) + body)
    sys.stdout.buffer.flush()


def xdotool(*args, data=b""):
    return subprocess.run(
        ["xdotool", *map(str, args)], input=data, stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, timeout=4, check=True,
    ).stdout


def handle(event, width, height):
    if not isinstance(event, list) or len(event) < 2:
        return
    kind, arg = event[:2]
    if kind in ("move", "drag") and all(type(n) is int for n in event[1:]):
        def point(x, y):
            return min(width - 1, max(0, x)), min(height - 1, max(0, y))
        if kind == "move" and len(event) == 3:
            xdotool("mousemove", *point(*event[1:]))
        if kind == "drag" and len(event) == 5:
            xdotool("mousemove", *point(*event[1:3]))
            xdotool("mousedown", 1)
            try:
                xdotool("mousemove", *point(*event[3:]))
            finally:
                xdotool("mouseup", 1)
    elif kind == "click" and type(arg) is int and arg in (1, 2, 3, 4, 5):
        xdotool("click", arg)
    elif kind == "key" and isinstance(arg, str) and re.fullmatch(r"[A-Za-z0-9_+]{1,64}", arg):
        xdotool("key", "--clearmodifiers", arg)
    elif kind == "type" and isinstance(arg, str) and len(arg) <= 4096 and "\x00" not in arg:
        xdotool("type", "--clearmodifiers", "--delay", "0", "--file", "-", data=arg.encode())


def run():
    import gi
    gi.require_version("Gdk", "3.0")
    from gi.repository import Gdk

    display = None
    for _ in range(50):
        display = Gdk.Display.get_default() or Gdk.Display.open(os.environ.get("DISPLAY", ":1"))
        if display:
            break
        time.sleep(.3)
    if not display:
        raise RuntimeError("The desktop display did not become ready.")
    root = display.get_default_screen().get_root_window()
    def geometry():
        try:
            output = subprocess.check_output(["xrandr", "--current"], timeout=4)
            active = re.search(rb"current (\d+) x (\d+)", output)
            if active:
                return int(active[1]), int(active[2])
        except (OSError, subprocess.SubprocessError):
            pass
        return root.get_width(), root.get_height()

    width, height = geometry()
    if width > 4096 or height > 4096:
        # New X11 servers can start on an oversized virtual framebuffer.
        # Select the same fixed HD mode as Pip before opening the viewer.
        subprocess.run(["xrandr", "--size", "1920x1080"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=4, check=False)
        width, height = geometry()
    if not 0 < width <= 4096 or not 0 < height <= 4096:
        raise RuntimeError(f"The desktop resolution {width}×{height} is unsupported.")

    last = None
    while line := sys.stdin.buffer.readline(65536):
        if not line.endswith(b"\n"):
            raise ValueError("Desktop request is too large.")
        request = json.loads(line)
        for event in request.get("events", [])[:32]:
            handle(event, width, height)
        pix = Gdk.pixbuf_get_from_window(root, 0, 0, width, height)
        if not pix:
            raise RuntimeError("The desktop display is unavailable.")
        checksum = hash(pix.get_pixels())
        if last == checksum:
            reply(b"S")
        else:
            reply(b"J", pix.save_to_bufferv("jpeg", ["quality"], ["78"])[1])
            last = checksum


try:
    run()
except Exception as error:
    reply(b"E", str(error).encode()[:1024])
