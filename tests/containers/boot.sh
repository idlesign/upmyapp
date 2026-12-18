#!/bin/bash
set -euo pipefail

scenario=${1:-lifecycle}
[[ "$scenario" =~ ^[a-zA-Z0-9_]+$ ]] || exit 2

timeout 360 qemu-system-x86_64 -accel tcg -cpu max -m 1536 -smp 2 \
    -nodefaults -display none -serial stdio -nic none -no-reboot \
    -kernel /vmlinuz -initrd /rootfs.cpio \
    -append "console=ttyS0 quiet panic=1 systemd.unit=uma-tests.service systemd.setenv=UMA_CASE=$scenario" \
    | tee /tmp/console
# systemd may send terminal queries on the same line as the success marker.
grep -qw $'UMA_TESTS_PASSED\r*$' /tmp/console
