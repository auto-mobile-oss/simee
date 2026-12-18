#!/usr/bin/env bash
# Runs after every job on a Fly runner: the idle clock starts now.
date +%s >/work/last-job
