#!/usr/bin/env python3
"""Runs Bazel and ends it when nothing on grotz has finished for a long time (simee#6372).

    scripts/grotz-watch.py SECONDS -- bazel test --show_progress --curses=no ...

A long build without a finished action looks the same as a remote action that is never answered, unless one reads
Bazel's own count. So Bazel prints its progress here, `[done / known] what runs`, and this program keeps those lines to
itself. When the count stands still for SECONDS, it prints the last ones, interrupts Bazel and exits with 91: nothing
was judged. The clock runs only while Bazel executes, not while it waits for another command in the same checkout.
Otherwise the exit code is Bazel's.
"""

import re
import signal
import subprocess
import sys
import threading
import time

STOOD_STILL = 91
COUNT = re.compile(r"^(?:\(\d\d:\d\d:\d\d\) )?\[([\d,]+) / ([\d,]+)\]")
# What Bazel says before it executes: progress too, and nothing a reader of the result needs.
BEFORE = re.compile(r"^(?:\(\d\d:\d\d:\d\d\) )?(?:Computing main repo mapping|Loading|Analyzing):|^ +currently loading:")


class Watch:
    def __init__(self):
        self.lock = threading.Lock()
        self.count = None
        self.moved = None
        self.last = ""

    def line(self, text):
        """Takes a line of Bazel's in; whether it is to be shown."""
        found = COUNT.match(text)
        with self.lock:
            if found:
                self.last = text.strip()
                # The second number grows while Bazel finds more to do, which isn't an answer from grotz.
                if self.count != found[1]:
                    self.count, self.moved = found[1], time.monotonic()
                return False
            return not BEFORE.match(text)

    def still(self):
        with self.lock:
            return 0 if self.moved is None else time.monotonic() - self.moved


def end(bazel):
    """As Ctrl-C does: the third one ends Bazel's server too, which is what is left when it doesn't answer."""
    for wait in (30, 10, 10):
        bazel.send_signal(signal.SIGINT)
        try:
            bazel.wait(wait)
            return
        except subprocess.TimeoutExpired:
            pass
    bazel.kill()
    bazel.wait()


def main(args):
    if len(args) < 3 or args[1] != "--" or not args[0].isdigit() or args[0] == "0":
        print("usage: grotz-watch.py SECONDS -- COMMAND...", file=sys.stderr)
        return 2
    limit = int(args[0])
    watch = Watch()
    running = []
    # Set before Bazel starts: a shell's background job ignores the interrupt, and so would Bazel, as it inherits that.
    for name in (signal.SIGINT, signal.SIGTERM):
        signal.signal(name, lambda *_: [p.send_signal(signal.SIGINT) for p in running])
    # Its own session, so that Ctrl-C reaches Bazel once, from here.
    bazel = subprocess.Popen(args[2:], stderr=subprocess.PIPE, text=True, errors="replace", start_new_session=True)
    running.append(bazel)

    def read():
        for text in bazel.stderr:
            if watch.line(text):
                sys.stderr.write(text)
                sys.stderr.flush()

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    while True:
        try:
            status = bazel.wait(min(limit / 4, 5))
            break
        except subprocess.TimeoutExpired:
            pass
        if watch.still() >= limit:
            print(f"grotz: nothing finished for {limit} s, so this run is ended. Bazel's last word:", file=sys.stderr)
            print(f"  {watch.last}", file=sys.stderr)
            end(bazel)
            return STOOD_STILL
    reader.join(5)
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
