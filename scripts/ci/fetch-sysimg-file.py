#!/usr/bin/env python3
"""Fetches one file out of an Android system image archive without downloading the archive.

    fetch-sysimg-file.py <archive> <member> <sha256> <output>
    fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu <sha256> kernel-ranchu

Google's SDK repository serves byte ranges, so the 20 MB kernel of a 1.8 GB image is a few requests:
the archive's directory, then the member. The SHA-256 is of the file itself, and the output is
written only when it matches. For CI jobs that boot a kernel and need nothing else; everything else
provisions the image with `emu -provision`. The system image is under the Android SDK License.
"""

import hashlib
import io
import os
import sys
import urllib.request
import zipfile

REPOSITORY = "https://dl.google.com/android/repository/sys-img/"
# One request's size: a member is read in a few of these instead of zipfile's 4 KiB pieces.
READ_AHEAD = 8 << 20


class RangeFile(io.RawIOBase):
    """A read-only file over HTTP byte ranges."""

    def __init__(self, url):
        self.url, self.at = url, 0
        with urllib.request.urlopen(urllib.request.Request(url, method="HEAD"), timeout=30) as r:
            self.size = int(r.headers["Content-Length"])

    def seekable(self):
        return True

    def readable(self):
        return True

    def tell(self):
        return self.at

    def seek(self, offset, whence=os.SEEK_SET):
        self.at = {os.SEEK_SET: 0, os.SEEK_CUR: self.at, os.SEEK_END: self.size}[whence] + offset
        return self.at

    def readinto(self, buffer):
        end = min(self.at + len(buffer), self.size)
        if end <= self.at:
            return 0
        request = urllib.request.Request(self.url, headers={"Range": f"bytes={self.at}-{end - 1}"})
        with urllib.request.urlopen(request, timeout=60) as r:
            if r.status != 206:
                raise OSError(f"{self.url}: asked for a byte range, got status {r.status}")
            data = r.read()
        if len(data) != end - self.at:
            raise OSError(f"{self.url}: a short answer ({len(data)} of {end - self.at} bytes)")
        buffer[: len(data)] = data
        self.at = end
        return len(data)


def main():
    if len(sys.argv) != 5:
        sys.exit(__doc__)
    archive, member, want, output = sys.argv[1:]
    remote = io.BufferedReader(RangeFile(REPOSITORY + archive), READ_AHEAD)
    data = zipfile.ZipFile(remote).read(member)
    got = hashlib.sha256(data).hexdigest()
    if got != want:
        sys.exit(f"{archive} {member}: SHA-256 {got}, expected {want}")
    with open(output, "wb") as f:
        f.write(data)
    print(f"{member} of {archive}: {len(data)} bytes, SHA-256 {got}")


if __name__ == "__main__":
    main()
