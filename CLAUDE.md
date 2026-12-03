# rext4, for Claude

ext4 in Rust, from scratch, `no_std`, reading and writing, the journal
too: made for AntonOS (`../AntonOS`), but knowing nothing of it. Start with
`README.md`, whose plan says what's done and what's next.

## How we work

- Small steps: one thing at a time, checked, committed and pushed to `main`.
- No `unsafe` (`#![forbid(unsafe_code)]`), no `std`; `alloc` is fine.
- Do it as Linux's ext4 does, unless common sense says otherwise; the
  format as the kernel's documentation has it
  (<https://docs.kernel.org/filesystems/ext4/>), checked against Linux's
  code (`fs/ext4/`, `fs/jbd2/`) and e2fsprogs where they differ.
- Each field and structure explained where it's read or written, in the
  docs' own plain voice.
- Checked against Linux: test images made by `mkfs.ext4` (e2fsprogs, in
  an Alpine container under Podman: macOS has none), and what rext4
  writes checked by `fsck.ext4 -fn`. Images the tests need are kept small.
- Test files and logs from experiments go in the scratchpad, not the repo.

## Checks

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --target aarch64-unknown-none-softfloat
cargo fmt --check
```
