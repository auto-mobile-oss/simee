# simee's Linux CI runner on Fly Machines (docs/development.md "Fly runners"): a GitHub Actions
# runner whose build state lives on the machine's volume (/work), so a job finds the last job's
# target directory, cargo registry and toolchains still there. scripts/ci/fly-runners.sh builds,
# creates and registers it.
FROM ubuntu:24.04

ARG RUNNER_VERSION=2.339.1
ARG RUNNER_SHA256=54f810059f43463d2caf9d57fec2fc04fab8f57fd207c6d77be57ff7f07ba11f

ENV DEBIAN_FRONTEND=noninteractive
# What CI's Linux jobs install with scripts/ci/apt-install.sh (mold, nasm, ffmpeg), rustup (its
# toolchains go on the volume, in HOME), what the runner needs, and the build tools the workspace's
# C dependencies use.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git git-lfs jq sudo unzip xz-utils zstd tini procps \
      build-essential clang cmake pkg-config nasm mold ffmpeg python3 python3-venv rustup \
      libicu74 libkrb5-3 zlib1g liblttng-ust1t64 libssl3t64 \
 && rm -rf /var/lib/apt/lists/*

RUN mkdir -p /opt/runner && cd /opt/runner \
 && curl -fsSL -o runner.tgz "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-linux-x64-${RUNNER_VERSION}.tar.gz" \
 && echo "${RUNNER_SHA256}  runner.tgz" | sha256sum -c - \
 && tar xzf runner.tgz && rm runner.tgz \
 && echo "${RUNNER_VERSION}" > /opt/runner/VERSION

# Jobs run as `runner` (uid 1001, passwordless sudo), as on GitHub's hosted runners: tests that
# check permissions pass as root when they should fail.
RUN useradd --create-home --uid 1001 --shell /bin/bash runner \
 && echo 'runner ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/runner && chmod 440 /etc/sudoers.d/runner

COPY entrypoint.sh runner.sh job-started.sh job-completed.sh /opt/simee/
RUN chmod +x /opt/simee/*.sh

ENTRYPOINT ["/usr/bin/tini", "--", "/opt/simee/entrypoint.sh"]
