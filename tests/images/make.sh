#!/bin/sh
# The tests' images, made by Linux's own mkfs.ext4 (e2fsprogs), in an
# Alpine container under Podman, as macOS has none. The same every time:
# a fixed time, UUID and hash seed, and the files' owners and times set;
# but for each file's ctime, which mkfs.ext4 -d copies, and which can't
# be set, so the images with files change each time, with what's said of
# them.
# Run from anywhere; the images are written next to this script, gzipped,
# each with what e2fsprogs' tools say of it, for the tests to check
# rext4 against:
#
# - NAME.txt: `dumpe2fs -h`, the superblock;
# - NAME.groups.txt: `dumpe2fs`'s groups, their descriptors;
# - NAME.inodes.txt: `debugfs`'s `stat` of each file's inode, and of the
#   filesystem's own;
# - NAME.folders.txt: `debugfs`'s `ls -p` of two folders;
# - hashes.txt: `debugfs`'s `dx_hash` of some names.
set -eu
cd "$(dirname "$0")"
podman run --rm -v "$PWD:/out" docker.io/library/alpine:3.23 sh -euc '
apk add -q e2fsprogs e2fsprogs-extra
export E2FSPROGS_FAKE_TIME=1764547200 # 2025-12-01 00:00 UTC
options=-Ehash_seed=5e6d7c8b-0a1b-4c2d-9e3f-405162738495,lazy_itable_init=0,lazy_journal_init=0,no_copy_xattrs
uuid=-U6f2a1c3e-8b4d-4e5f-a617-28394a5b6c7d
cd /tmp

# The files, for mkfs.ext4 -d to copy in.
mkdir tree tree/folder
printf "Hello, ext4!\n" > tree/hello.txt
printf "#!/bin/sh\necho hi\n" > tree/script.sh
printf "Further down.\n" > tree/folder/nested.txt
seq 1 60000 > tree/numbers.txt
# Twenty 1 KiB blocks, each its number, zero-padded, with holes between:
# more extents than fit in the inode, so a tree.
for i in $(seq 0 19); do
	printf "%01024d" $i | dd of=tree/sparse bs=1024 seek=$((i * 2)) conv=notrunc 2>/dev/null
done
: > tree/empty
ln -s hello.txt tree/link
# Symbolic links of each kind: relative, up through ..; absolute; to a
# folder; longer than the inode'"'"'s 60 bytes, so in a block; and a loop.
ln -s ../hello.txt tree/folder/up
ln -s /folder/nested.txt tree/absolute
ln -s folder tree/folder-link
ln -s folder/../folder/./../folder/../folder/../folder/../folder/nested.txt tree/long
ln -s loop-b tree/loop-a
ln -s loop-a tree/loop-b
# A big folder, hashed by e2fsck -D below: two levels of index.
mkdir tree/big
for i in $(seq -w 1 3000); do : > tree/big/a-rather-long-name-for-file-number-$i; done
chmod 755 tree/big
touch -d "2025-11-29 08:00:00" tree/big
chmod 644 tree/hello.txt tree/folder/nested.txt tree/numbers.txt tree/sparse
chmod 755 tree/script.sh tree/folder
chmod 4750 tree/empty
chown 1000:1000 tree/hello.txt tree/folder tree/folder/nested.txt
chown 0:100 tree/script.sh
touch -h -d "2025-11-30 12:34:56" tree/link
touch -d "2025-11-30 12:34:56" tree/hello.txt tree/script.sh tree/folder/nested.txt
touch -d "1969-07-20 20:17:40" tree/numbers.txt tree/sparse
touch -d "2040-01-01 00:00:00" tree/empty
touch -d "2025-11-29 08:00:00" tree/folder tree

# mkfs.ext4 as it is today, 4 KiB blocks: extents, 64-bit, checksums,
# the journal.
mkfs.ext4 -q $uuid $options -L rext4 -b 4096 4k.img 8M
# 1 KiB blocks, as mkfs.ext4 picks for small filesystems: block 0 is
# then the boot block, and the superblock is block 1.
mkfs.ext4 -q $uuid $options -L rext4 -b 1024 1k.img 8M
# Files, in four block groups.
mkfs.ext4 -q $uuid $options -L files -b 1024 -d tree files.img 32M
# The same, closer to ext3, as ext4 was made before metadata_csum
# (e2fsprogs 1.43, 2016): 32-bit block numbers, so smaller group
# descriptors, with uninit_bg'"'"'s checksums, CRC16; files'"'"' blocks in
# ext2 and 3'"'"'s block maps, not extents; each group'"'"'s bitmaps and table
# in the group, without flex_bg.
mkfs.ext4 -q $uuid $options -L old -b 1024 \
	-O ^64bit,^metadata_csum,^metadata_csum_seed,^extent,^flex_bg,uninit_bg \
	-d tree old.img 32M
# The same two without a journal, for writing before rext4 has one.
mkfs.ext4 -q $uuid $options -L plain -b 1024 -O ^has_journal -d tree plain.img 32M
mkfs.ext4 -q $uuid $options -L plain-old -b 1024 \
	-O ^has_journal,^64bit,^metadata_csum,^metadata_csum_seed,^extent,^flex_bg,uninit_bg \
	-d tree plain-old.img 32M
# Folders bigger than a block hashed (htree), as Linux does as they grow.
for image in files old plain plain-old; do
	e2fsck -fyD $image.img > /dev/null
done

for image in 4k 1k files old plain plain-old; do
	dumpe2fs -h $image.img > /out/$image.txt
	dumpe2fs $image.img 2>/dev/null | sed -n "/^Group 0:/,\$p" > /out/$image.groups.txt
	gzip -9n < $image.img > /out/$image.img.gz
done
for image in files old; do
	for folder in / /folder; do
		echo "== $folder"
		debugfs -R "ls -p $folder" $image.img 2>/dev/null
	done > /out/$image.folders.txt
done
# Directory hashes, as e2fsprogs works them out: each algorithm, with the
# images'"'"' seed and with none, for names short, long (more than one
# round of each), and with a byte past ASCII, where signed and unsigned
# differ.
# Its names are only the signed ones; the unsigned, by number: 3, 4, 5.
for algorithm in legacy half_md4 tea HASHALG_3 HASHALG_4 HASHALG_5; do
	for seed in 5e6d7c8b-0a1b-4c2d-9e3f-405162738495 00000000-0000-0000-0000-000000000000; do
		for name in hello café a-rather-long-name-for-file-number-01234 \
			a-name-of-more-than-thirty-two-bytes-so-two-rounds-of-md4-and-four-of-tea; do
			echo "$algorithm $seed $(debugfs -R "dx_hash -h $algorithm -s $seed $name" 4k.img 2>/dev/null)"
		done
	done
done > /out/hashes.txt
for image in files old; do
	for path in "<7>" "<8>" / /hello.txt /script.sh /folder /folder/nested.txt /numbers.txt /sparse /empty /link; do
		echo "== $path"
		# The resize inode'"'"'s block list cut short: it'"'"'s 15 KB.
		if [ "$path" = "<7>" ]; then cut="cut -c1-200"; else cut=cat; fi
		debugfs -R "stat $path" $image.img 2>/dev/null | $cut
	done > /out/$image.inodes.txt
done
'
