#!/usr/bin/env python3
"""Dexes a Gradle module's unit tests for `simee host-test --tests` (#4486, docs/host-test.md).

    python3 -I scripts/host-art/test-dex.py --project ondevice/android --module :protocol --out out

Runs crates/emu-hostart/prepare/test-dex.py, which lives in the crate because `host_test` carries it.
"""
import pathlib
import runpy

runpy.run_path(str(pathlib.Path(__file__).resolve().parents[2] / "crates/emu-hostart/prepare/test-dex.py"), run_name="__main__")
