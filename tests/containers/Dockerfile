ARG UBUNTU_VERSION=24.04
FROM ubuntu:${UBUNTU_VERSION} AS system
WORKDIR /fixture
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    avahi-daemon avahi-utils ca-certificates curl dbus openssl python3-pytest systemd-sysv \
    && apt-get download libnss-sss && mv libnss-sss_*.deb libnss-sss.deb \
    && rm -rf /var/lib/apt/lists/*
RUN curl -qfsSL --proto '=https' https://github.com/astral-sh/uv/releases/download/0.13.16/uv-x86_64-unknown-linux-gnu.tar.gz -o uv.tar.gz \
    && echo "26978cb79bfc8ce241cbe9d991003bd83a261c4e585d54c8a02901ee4783f806  uv.tar.gz" | sha256sum -c - \
    && tar -xzOf uv.tar.gz uv-x86_64-unknown-linux-gnu/uv > uv-0.13.16 && chmod 755 uv-0.13.16

FROM rust:1.95-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY tests/*.rs tests/
RUN cargo build --locked
# Keep the self-update download and checksum check small under QEMU.
RUN strip target/debug/uma

FROM system AS guest
COPY --from=build /build/target/debug/uma /fixture/uma
COPY install.sh ./
COPY tests/containers/uma-tests.service /etc/systemd/system/
COPY tests/containers/*.py tests/containers/pytest.ini ./
RUN ln -s /sbin/init /init

FROM ubuntu:${UBUNTU_VERSION} AS emulator
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    qemu-system-x86 cpio \
    && kernel=$(apt-cache depends linux-image-virtual | awk '/Depends: linux-image-[0-9]/ {print $2; exit}') \
    && apt-get download "$kernel" && dpkg-deb -x linux-image-*.deb /kernel \
    && mv /kernel/boot/vmlinuz-* /vmlinuz && rm -rf /kernel linux-image-*.deb /var/lib/apt/lists/*

FROM emulator
RUN --mount=from=guest,target=/guest chmod 644 /vmlinuz && cd /guest && find . -print0 | cpio --null -o -H newc > /rootfs.cpio
COPY tests/containers/boot.sh /boot.sh
USER nobody
ENTRYPOINT ["/bin/bash", "/boot.sh"]
