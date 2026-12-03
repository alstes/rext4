#!/bin/sh
# The tests' images, made by Linux's own mkfs.ext4 (e2fsprogs), in an
# Alpine container under Podman, as macOS has none. The same every time:
# a fixed time, UUID and hash seed. Run from anywhere; the images are
# written next to this script, gzipped.
set -eu
cd "$(dirname "$0")"
podman run --rm -v "$PWD:/out" docker.io/library/alpine:3.23 sh -euc '
apk add -q e2fsprogs e2fsprogs-extra
export E2FSPROGS_FAKE_TIME=1764547200 # 2025-12-01 00:00 UTC
seed=-Ehash_seed=5e6d7c8b-0a1b-4c2d-9e3f-405162738495,lazy_itable_init=0,lazy_journal_init=0
uuid=-U6f2a1c3e-8b4d-4e5f-a617-28394a5b6c7d
cd /tmp
# mkfs.ext4 as it is today, 4 KiB blocks: extents, 64-bit, checksums,
# the journal.
mkfs.ext4 -q $uuid $seed -L rext4 -b 4096 4k.img 8M
# 1 KiB blocks, as mkfs.ext4 picks for small filesystems: block 0 is
# then the boot block, and the superblock is block 1.
mkfs.ext4 -q $uuid $seed -L rext4 -b 1024 1k.img 8M
for image in 4k 1k; do
	dumpe2fs -h $image.img > /out/$image.txt
	gzip -9n < $image.img > /out/$image.img.gz
done
'
