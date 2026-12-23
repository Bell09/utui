#!/usr/bin/env python3
"""PTY smoke tests for utui.

The tests only need `pyte`; they drive the real TUI through a pseudo terminal
and do not touch the real XDG directories.
"""

import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time
import unittest

from pyte.screens import Screen
from pyte.streams import Stream


def make_env(root):
    env = os.environ.copy()
    base = os.path.join(root, "xdg")
    for path in (base, os.path.join(base, "utui"), os.path.join(root, "home")):
        os.makedirs(path, exist_ok=True)
    with open(os.path.join(base, "utui", "config.toml"), "w") as handle:
        handle.write(
            "\n".join(
                [
                    "player = \"mpv\"",
                    "video_args = [\"--no-terminal\"]",
                    "audio_args = [\"--no-terminal\", \"--no-video\"]",
                    "playback_height = 480",
                    "results = 72",
                    "download_dir = \"~/downloads\"",
                    "account_sync = false",
                    "update_check = false",
                    "cache_ttl_secs = 600",
                    "list_view = false",
                    "grid_columns = 0",
                    "mouse = false",
                    "theme = \"auto\"",
                    "plain_glyphs = true",
                    "no_color = false",
                ]
            )
            + "\n"
        )
    env["XDG_CONFIG_HOME"] = base
    env["XDG_DATA_HOME"] = base
    env["XDG_CACHE_HOME"] = base
    env["HOME"] = os.path.join(root, "home")
    env["TERM"] = "xterm-256color"
    binary = os.environ.get("UTUI_BIN", "target/release/utui")
    return env, binary


def pump(stream, master, timeout=2.0, chunk=4096):
    deadline = time.time() + timeout
    while time.time() < deadline:
        readable, _, _ = select.select([master], [], [], 0.1)
        if readable:
            try:
                data = os.read(master, chunk)
            except OSError:
                break
            if not data:
                break
            stream.feed(data.decode("utf-8", errors="replace"))


def screen_text(screen):
    return "\n".join("".join(row) for row in screen.display)


class UtiPTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="utui-pty-")
        self.env, self.binary = make_env(self.root)
        self.master, slave = pty.openpty()
        fcntl.ioctl(
            self.master,
            termios.TIOCSWINSZ,
            struct.pack("HHHH", 24, 80, 0, 0),
        )
        process = subprocess.Popen(
            [self.binary],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=self.env,
            close_fds=True,
            start_new_session=True,
        )
        os.close(slave)
        self.process = process
        self.screen = Screen(80, 24)
        self.stream = Stream(self.screen)

    def tearDown(self):
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                try:
                    os.kill(self.process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            try:
                self.process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                pass
        try:
            os.close(self.master)
        except OSError:
            pass
        import shutil

        shutil.rmtree(self.root, ignore_errors=True)

    def send(self, data):
        os.write(self.master, data.encode("utf-8"))

    def wait_for(self, needle, timeout=5.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            text = screen_text(self.screen)
            if needle in text:
                return text
            pump(self.stream, self.master, 0.1, chunk=1024)
            time.sleep(0.02)
        text = screen_text(self.screen)
        self.fail(f"missing {needle!r} in screen:\n{text}")

    def test_plain_glyphs_help_palette_and_theme(self):
        pump(self.stream, self.master, 1.0)
        self.wait_for("f Feeds")

        # plain_glyphs = true is configured, so the decorative top rule is absent
        text = screen_text(self.screen)
        self.assertNotIn("▷", text)
        self.assertNotIn("°", text)

        self.send("?")
        self.wait_for("search accepts")
        self.send("\x1b")
        self.wait_for("f Feeds", timeout=3.0)

        self.send(":")
        self.wait_for("command")
        self.send("list")
        self.send("\r")
        self.wait_for("List view", timeout=3.0)

        self.send("T")
        self.wait_for("theme ·")
        self.send("\x1b")

        self.send("\x04")
        self.wait_for("downloads · 0 active")

        text = screen_text(self.screen)
        self.assertNotIn("▷", text)


if __name__ == "__main__":
    unittest.main()
