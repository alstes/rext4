//! Paths: names, folder by folder, from the root, through symbolic links,
//! as Linux's path walk does (`fs/namei.c`).

use alloc::vec::Vec;

use crate::inode::{Inode, Kind, ROOT};
use crate::{Disk, Error, Filesystem};

/// How many symbolic links a path may go through (Linux's `MAXSYMLINKS`).
const MOST_LINKS: usize = 40;

impl<D: Disk> Filesystem<D> {
    /// The inode at `path`: from the root, whether it starts with `/` or
    /// not, as the filesystem has no other folder to start from. Symbolic
    /// links on the way are followed, and the last too if `follow` (as
    /// `stat` does, where `lstat` doesn't).
    pub fn resolve(&self, path: &[u8], follow: bool) -> Result<Inode, Error<D::Error>> {
        // What's still to walk, last first, so a link's target goes on
        // top; and each piece's whether it may be followed if a link.
        let mut rest: Vec<(Vec<u8>, bool)> = Vec::new();
        push(&mut rest, path, follow);
        let mut folder = self.inode(ROOT)?;
        let mut links = 0;
        while let Some((name, follow)) = rest.pop() {
            if name == b"." {
                continue;
            }
            let entry = self.find(&folder, &name)?.ok_or(Error::NotFound)?;
            let inode = self.inode(entry.inode)?;
            if inode.kind() == Some(Kind::Symlink) && (follow || !rest.is_empty()) {
                links += 1;
                if links > MOST_LINKS {
                    return Err(Error::Loop);
                }
                let target = self.read_link(&inode)?;
                // Absolute: from the root again; else from the folder the
                // link is in.
                if target.first() == Some(&b'/') {
                    folder = self.inode(ROOT)?;
                }
                push(&mut rest, &target, follow);
                continue;
            }
            if rest.is_empty() {
                // A path ending in `/` names a folder.
                if path.last() == Some(&b'/') && inode.kind() != Some(Kind::Directory) {
                    return Err(Error::NotDirectory);
                }
                return Ok(inode);
            }
            if inode.kind() != Some(Kind::Directory) {
                return Err(Error::NotDirectory);
            }
            folder = inode;
        }
        Ok(folder)
    }

    /// A symbolic link's target: in the inode, if it's short, else in its
    /// data.
    pub fn read_link(&self, inode: &Inode) -> Result<Vec<u8>, Error<D::Error>> {
        if inode.kind() != Some(Kind::Symlink) {
            return Err(Error::Corrupt("not a symbolic link"));
        }
        if inode.size() == 0 || inode.size() > 4096 {
            return Err(Error::Corrupt("a symbolic link's size"));
        }
        self.read_file(inode)
    }
}

/// `path`'s pieces onto `rest`, so the first is on top; the last
/// followed, if a link, if `follow`, the others always. A path ending
/// in `/` wants a folder, so its last is followed too.
fn push(rest: &mut Vec<(Vec<u8>, bool)>, path: &[u8], follow: bool) {
    let follow = follow || path.last() == Some(&b'/');
    let pieces: Vec<&[u8]> = path
        .split(|&byte| byte == b'/')
        .filter(|piece| !piece.is_empty())
        .collect();
    for (index, piece) in pieces.iter().enumerate().rev() {
        rest.push((piece.to_vec(), index + 1 < pieces.len() || follow));
    }
}
