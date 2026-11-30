#!/usr/bin/env bash
# The pins for simee's LGPL ffmpeg (#1076): sourced by scripts/ffmpeg-build.sh (macOS builds from
# source) and scripts/ffmpeg-mirror.sh (Linux assets copied from FFmpeg-Builds). Data only.
#
# To bump a source: change its version and SHA-256 together (ffmpeg's from the release's `.asc`-
# signed tarball, which ffmpeg-build.sh also checks against FFMPEG_KEY_FINGERPRINT). To bump the Linux
# mirror: pick a new `autobuild-*` tag from https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases
# and copy each asset's `sha256:` digest. Release assets are named after FFMPEG_VERSION and
# RELEASE_REV: bump RELEASE_REV when only the build recipe changes.

# shellcheck disable=SC2034 # a sourced data file: the scripts that source it read the names
FFMPEG_VERSION=9.1
FFMPEG_URL=https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
# The release signing key's full fingerprint; ffmpeg-build.sh insists the signature is from it.
FFMPEG_KEY_URL=https://ffmpeg.org/ffmpeg-devel.asc
FFMPEG_KEY_FINGERPRINT=FCF986EA15E6E293A5644F10B4322F04D67658D8

LIBVPX_VERSION=1.17.0
LIBVPX_URL=https://storage.googleapis.com/downloads.webmproject.org/releases/webm/libvpx-$LIBVPX_VERSION.tar.gz
LIBVPX_SHA256=7f98aae5c52c46e85b7b26feabcab9b1554605e771bd1df1d6e6a00ee22fa8ed

OPUS_VERSION=1.5.2
OPUS_URL=https://github.com/xiph/opus/releases/download/v$OPUS_VERSION/opus-$OPUS_VERSION.tar.gz
OPUS_SHA256=65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1

RELEASE_REV=1

# The macOS deployment target of the build (simee's own floor).
MACOS_DEPLOYMENT_TARGET=13.0

# FFmpeg-Builds' `lgpl` Linux assets (their daily tags are deleted after 14 days).
FFB_TAG=autobuild-2026-11-30-12-45
FFB_BASE=https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/$FFB_TAG
FFB_LINUX_AMD64_ASSET=ffmpeg-n9.1-7-gb19b76de55-linux64-lgpl-9.1.tar.xz
FFB_LINUX_AMD64_SHA256=bf268ec74d429d326b1aabcce78012d463f383ada0a2d1c438f9343a753cb1d6
FFB_LINUX_ARM64_ASSET=ffmpeg-n9.1-7-gb19b76de55-linuxarm64-lgpl-9.1.tar.xz
FFB_LINUX_ARM64_SHA256=73e935cda863b75a3b6d7ff9e4ce69c6a07620de345f6bca4d4a1052ae011f34
