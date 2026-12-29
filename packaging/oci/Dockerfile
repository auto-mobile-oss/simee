# Android devices on a Linux x86_64 KVM host (#4245): simee and emu from a release archive, and what the
# renderer links to. docs/install.md "Linux: a container image" has how to run it.
#
#   docker build -t simee:0.6.0 --build-context dist=DIR \
#     --build-arg ARCHIVE=simee-v0.6.0-x86_64-unknown-linux-gnu.tar.gz packaging/oci
#
# DIR holds the archive and its .sha256, from a release or release.yml's `dist-x86_64-unknown-linux-gnu`
# artifact. Nothing is compiled here. No QEMU: emu runs the guest on its own x86 board. None of Google's
# packages either: the entrypoint downloads them once the Android SDK License is accepted.
FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09

# The libraries: docs/install.md "Linux: Android with KVM", and docs/android.md "Rendering modes" for lavapipe.
# curl is what `emu -provision` downloads with; tini reaps the devices' processes; procps has the entrypoint's pgrep and pkill.
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl procps tini \
      libgl1 libpulse0 libx11-6 libx11-xcb1 libxkbfile1 libxshmfence1 \
      libxcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-shm0 libxcb-sync1 libxcb-xfixes0 \
 && rm -rf /var/lib/apt/lists/*

ARG ARCHIVE
RUN --mount=type=bind,from=dist,target=/dist \
    cd /dist && sha256sum -c "$ARCHIVE.sha256" \
 && mkdir /opt/simee && tar xzf "$ARCHIVE" -C /opt/simee --strip-components=1 --no-same-owner
COPY --chmod=0755 entrypoint.sh /opt/simee/entrypoint.sh

# Everything that outlives a container is under /data, one volume. A new named volume takes its owner.
RUN userdel --remove ubuntu \
 && useradd --uid 1000 --home-dir /data --create-home --shell /bin/bash simee
ENV HOME=/data \
    ANDROID_HOME=/data/sdk \
    ANDROID_SDK_ROOT=/data/sdk \
    ANDROID_AVD_HOME=/data/avd \
    SIMEE_STATE_DIR=/data/state \
    PATH=/opt/simee:/data/sdk/platform-tools:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR /data
USER 1000:1000

ENTRYPOINT ["/usr/bin/tini", "--", "/opt/simee/entrypoint.sh"]
CMD ["serve"]
