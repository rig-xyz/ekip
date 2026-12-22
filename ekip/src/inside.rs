//! What the node itself does inside a habitat: write a file, read a file, remove a file. A habitat is the
//! body's to write, and the node is not sealed, so a link the body left there must never be
//! followed: the node would write, or delete, wherever it points.
//!
//! Every step goes from an open folder to a name inside it, with `openat` and `O_NOFOLLOW`:
//! the habitat itself, then each folder of the path, then the file. A link anywhere on the
//! way is refused, and since each step starts from a descriptor and not from a path, swapping
//! a folder for a link while the node walks changes nothing. This is the one place the node
//! touches a habitat's contents; whatever later reads or writes a body's files (an `emit` from
//! a file, a `fetch` into one) belongs here.

use crate::{bad, Error, Result};
use std::path::Path;

/// A path inside a habitat: plain names with one slash between them. No `..`, no `.`, not
/// absolute, no empty name and no slash at the end: one file has one such path, as far as
/// the path's own words go. (A file system that takes no notice of case still gives a file
/// several spellings, which is why what a file *is* is asked of the file: `identity`.)
pub fn plain(path: &str) -> bool {
    // by the path's own parts, as written: a reading of the path that tidies it would let
    // `a/./b` and `a//b` through as other words for `a/b`
    let inside = Path::new(path);
    path.split('/').all(|part| !part.is_empty() && part != "." && part != "..") && !inside.is_absolute() && inside.components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Is a folder really there, as a folder and not as a link to one? `Ok(false)` when nothing
/// is there at all.
pub fn is_folder(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(Error::Bad(format!("a link, or something that is no folder, stands where a habitat's folder should be ({}): the node follows no link a body can have left", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(unix)]
mod walk {
    use super::*;
    use std::ffi::CString;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    const FOLDER: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    fn name(part: &std::ffi::OsStr) -> Result<CString> {
        CString::new(part.as_bytes()).map_err(|_| Error::Bad("a path holds a zero byte".into()))
    }

    fn refused(what: &str, e: std::io::Error) -> Error {
        match e.raw_os_error() {
            // what `O_NOFOLLOW` and `O_DIRECTORY` answer for a link, or for a file where a folder should be
            Some(libc::ELOOP) | Some(libc::ENOTDIR) | Some(libc::EMLINK) => Error::Bad(format!("a link, or something that is no folder, stands at \"{what}\" in a habitat: the node follows no link a body can have left")),
            _ => Error::Bad(format!("\"{what}\" in a habitat: {e}")),
        }
    }

    /// The habitat's own folder, opened without following a link at its name.
    fn root(habitat: &Path) -> std::io::Result<OwnedFd> {
        let path = CString::new(habitat.as_os_str().as_bytes())?;
        // SAFETY: `open` is given a string that ends in a zero byte; the descriptor it returns
        // is owned from here on.
        let fd = unsafe { libc::open(path.as_ptr(), FOLDER) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` is a descriptor `open` just returned, and nothing else holds it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// One folder further in. With `make`, it is made if it is not there.
    fn into(parent: &OwnedFd, part: &CString, make: bool) -> std::io::Result<OwnedFd> {
        // SAFETY: `mkdirat` and `openat` are given an open descriptor and a string that ends in
        // a zero byte.
        unsafe {
            if make && libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) != 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EEXIST) {
                    return Err(e);
                }
            }
            let fd = libc::openat(parent.as_raw_fd(), part.as_ptr(), FOLDER);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(OwnedFd::from_raw_fd(fd))
        }
    }

    /// The folder a path's last name is in, and that name. `None` when a folder on the way is
    /// not there and none is to be made.
    fn parent(habitat: &Path, path: &str, make: bool) -> Result<Option<(OwnedFd, CString)>> {
        if !plain(path) {
            return bad(format!("\"{path}\" is not a path inside a habitat"));
        }
        let mut at = match root(habitat) {
            Ok(fd) => fd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !make => return Ok(None),
            Err(e) => return Err(refused(&habitat.display().to_string(), e)),
        };
        let parts: Vec<&std::ffi::OsStr> = Path::new(path).iter().collect();
        let (last, folders) = parts.split_last().expect("a plain path has a name");
        for part in folders {
            at = match into(&at, &name(part)?, make) {
                Ok(fd) => fd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !make => return Ok(None),
                Err(e) => return Err(refused(&part.to_string_lossy(), e)),
            };
        }
        Ok(Some((at, name(last)?)))
    }

    pub fn write(habitat: &Path, path: &str, bytes: &[u8]) -> Result<()> {
        let Some((folder, last)) = parent(habitat, path, true)? else { return bad("the habitat is not there") };
        // SAFETY: an open descriptor and a string that ends in a zero byte. `unlinkat` removes
        // the name, never what a link at that name points at; `openat` with `O_EXCL` and
        // `O_NOFOLLOW` makes a new file or fails.
        let fd = unsafe {
            libc::unlinkat(folder.as_raw_fd(), last.as_ptr(), 0);
            libc::openat(folder.as_raw_fd(), last.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600 as libc::c_uint)
        };
        if fd < 0 {
            return Err(refused(path, std::io::Error::last_os_error()));
        }
        // SAFETY: `fd` is a descriptor `openat` just returned, and nothing else holds it.
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        Ok(file.write_all(bytes)?)
    }

    pub fn remove(habitat: &Path, path: &str) -> Result<bool> {
        let Some((folder, last)) = parent(habitat, path, false)? else { return Ok(false) };
        // SAFETY: as in `write`. The name is removed, whatever it is a name for.
        if unsafe { libc::unlinkat(folder.as_raw_fd(), last.as_ptr(), 0) } == 0 {
            return Ok(true);
        }
        // Nothing at the name is nothing removed. Something there that stays, in a folder a
        // body locked or because it is a folder, is not: whoever asked is told it is still there.
        match std::io::Error::last_os_error() {
            e if e.raw_os_error() == Some(libc::ENOENT) => Ok(false),
            e => Err(refused(path, e)),
        }
    }

    /// The file at a name in an open folder, opened for reading, and what it is. Only a
    /// file, and only one that has this one name: a second name could be anywhere, and the
    /// node would be reading a file of the owner's under a name the body gave it.
    fn look(folder: &OwnedFd, last: &CString, path: &str) -> Result<(std::fs::File, libc::stat)> {
        // SAFETY: an open descriptor and a string that ends in a zero byte. `O_NOFOLLOW`
        // refuses a link at the name, and `O_NONBLOCK` keeps a pipe nobody writes to from
        // holding the node at `open`. `fstat` is given the descriptor and a place for its answer.
        let (fd, what) = unsafe {
            let fd = libc::openat(folder.as_raw_fd(), last.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
            if fd < 0 {
                let e = std::io::Error::last_os_error();
                return Err(if e.kind() == std::io::ErrorKind::NotFound { Error::Bad(format!("no file at \"{path}\" in the caller's folder")) } else { refused(path, e) });
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let mut what: libc::stat = std::mem::zeroed();
            if libc::fstat(fd.as_raw_fd(), &mut what) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            (fd, what)
        };
        if (what.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return bad(format!("\"{path}\" is not a file"));
        }
        if what.st_nlink != 1 {
            return bad(format!("\"{path}\" has another name somewhere (a hard link), and only a file that is in the caller's folder and nowhere else is read: copy it, and name the copy"));
        }
        Ok((std::fs::File::from(fd), what))
    }

    /// Which file is at a path: its device and its number there. `None` when nothing is.
    pub fn identity(habitat: &Path, path: &str) -> Result<Option<(u64, u64)>> {
        let Some((folder, last)) = parent(habitat, path, false)? else { return Ok(None) };
        // SAFETY: an open descriptor, a string that ends in a zero byte, and a place for the
        // answer. The name itself is looked at: a link there is not followed.
        unsafe {
            let mut what: libc::stat = std::mem::zeroed();
            if libc::fstatat(folder.as_raw_fd(), last.as_ptr(), &mut what, libc::AT_SYMLINK_NOFOLLOW) != 0 {
                return Ok(None);
            }
            #[allow(clippy::unnecessary_cast)]
            let id = (what.st_dev as u64, what.st_ino as u64);
            Ok(Some(id))
        }
    }

    pub fn read(habitat: &Path, path: &str, max: usize, kept: &[(u64, u64)], between: &mut dyn FnMut()) -> Result<Option<Vec<u8>>> {
        let Some((folder, last)) = parent(habitat, path, false)? else { return bad(format!("no file at \"{path}\" in the caller's folder")) };
        let too_long = |size: u64| Error::Bad(format!("\"{path}\" is {size} bytes, and at most {max} are read from a file"));
        let (file, before) = look(&folder, &last, path)?;
        // one of the files that are not handed over, whatever this path calls it
        #[allow(clippy::unnecessary_cast)] // the two are not the same width on every Unix
        if kept.contains(&(before.st_dev as u64, before.st_ino as u64)) {
            return Ok(None);
        }
        if before.st_size as u64 > max as u64 {
            return Err(too_long(before.st_size as u64));
        }
        let mut bytes = Vec::with_capacity(before.st_size as usize);
        file.take(max as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > max {
            return Err(too_long(bytes.len() as u64));
        }
        between();
        // Looked at again, by its name: the same file, with its one name, as long and as old
        // as when the reading began, including its status change time (`ctime`, which the kernel
        // advances even if a body resets `mtime`). Then what was read is what the file held at
        // one moment, as far as its length and times can tell.
        let (_, after) = look(&folder, &last, path)?;
        let same = (
            after.st_dev,
            after.st_ino,
            after.st_size,
            after.st_mtime,
            after.st_mtime_nsec,
            after.st_ctime,
            after.st_ctime_nsec,
        ) == (
            before.st_dev,
            before.st_ino,
            before.st_size,
            before.st_mtime,
            before.st_mtime_nsec,
            before.st_ctime,
            before.st_ctime_nsec,
        );
        if !same || bytes.len() as u64 != before.st_size as u64 {
            return bad(format!("\"{path}\" changed while it was read, and nothing of it was taken: ask again when it is whole"));
        }
        Ok(Some(bytes))
    }

    /// How deep a tree is walked to give its folders back. A body can nest folders without
    /// end, and the node does not follow it down without end.
    const DEPTH: usize = 256;

    pub fn own(folder: &Path) -> Result<()> {
        let path = CString::new(folder.as_os_str().as_bytes()).map_err(|_| Error::Bad("a path holds a zero byte".into()))?;
        // SAFETY: a string that ends in a zero byte. With `AT_SYMLINK_NOFOLLOW` the mode of
        // the name itself is set: never that of what a link there points at.
        if unsafe { libc::fchmodat(libc::AT_FDCWD, path.as_ptr(), 0o700, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    /// Every folder under an open one gets its owner's rights back. Names are looked at
    /// without following a link, and a link is left alone: neither entered nor changed.
    fn unlock_under(folder: &OwnedFd, depth: usize) -> std::io::Result<()> {
        if depth > DEPTH {
            return Err(std::io::Error::other("a tree in a temporary folder is deeper than the node follows"));
        }
        // SAFETY: `dup` and `fdopendir` are given an open descriptor; the stream owns the
        // copy and closes it. `readdir` returns entries of that stream until it returns null.
        let stream = unsafe { libc::fdopendir(libc::dup(folder.as_raw_fd())) };
        if stream.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: `stream` is open; an entry's name ends in a zero byte.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            // SAFETY: as above.
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_owned();
            if name.as_bytes() != b"." && name.as_bytes() != b".." {
                names.push(name);
            }
        }
        // SAFETY: `stream` came from `fdopendir` and is closed once.
        unsafe { libc::closedir(stream) };
        for name in names {
            // SAFETY: an open descriptor, a name that ends in a zero byte, and a place for the
            // answer. Nothing follows a link: `fstatat` and `fchmodat` are told not to, and
            // `openat` is given `O_NOFOLLOW`.
            unsafe {
                let mut what: libc::stat = std::mem::zeroed();
                if libc::fstatat(folder.as_raw_fd(), name.as_ptr(), &mut what, libc::AT_SYMLINK_NOFOLLOW) != 0 || (what.st_mode & libc::S_IFMT) != libc::S_IFDIR {
                    continue;
                }
                libc::fchmodat(folder.as_raw_fd(), name.as_ptr(), 0o700, libc::AT_SYMLINK_NOFOLLOW);
            }
            if let Ok(inner) = into(folder, &name, false) {
                unlock_under(&inner, depth + 1)?;
            }
        }
        Ok(())
    }

    pub fn unlock(folder: &Path) -> Result<()> {
        own(folder)?;
        let at = root(folder).map_err(|e| refused(&folder.display().to_string(), e))?;
        Ok(unlock_under(&at, 0)?)
    }
}

#[cfg(not(unix))]
mod walk {
    use super::*;

    /// Without `openat`: each folder is looked at before it is entered. A swap between the
    /// look and the step is possible here, and no sealed habitat exists on such a system.
    fn parent(habitat: &Path, path: &str, make: bool) -> Result<Option<std::path::PathBuf>> {
        if !plain(path) {
            return bad(format!("\"{path}\" is not a path inside a habitat"));
        }
        let mut at = habitat.to_path_buf();
        let parts: Vec<_> = Path::new(path).iter().collect();
        for part in &parts[..parts.len() - 1] {
            if !is_folder(&at)? {
                return Ok(None);
            }
            at.push(part);
            if make && !is_folder(&at)? {
                std::fs::create_dir(&at)?;
            }
        }
        Ok(if is_folder(&at)? { Some(at.join(parts[parts.len() - 1])) } else { None })
    }

    pub fn write(habitat: &Path, path: &str, bytes: &[u8]) -> Result<()> {
        let Some(target) = parent(habitat, path, true)? else { return bad("the habitat is not there") };
        let _ = std::fs::remove_file(&target);
        Ok(std::io::Write::write_all(&mut std::fs::OpenOptions::new().write(true).create_new(true).open(target)?, bytes)?)
    }

    pub fn remove(habitat: &Path, path: &str) -> Result<bool> {
        let Some(target) = parent(habitat, path, false)? else { return Ok(false) };
        match std::fs::remove_file(target) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn identity(_habitat: &Path, _path: &str) -> Result<Option<(u64, u64)>> {
        Ok(None)
    }

    pub fn read(habitat: &Path, path: &str, max: usize, _kept: &[(u64, u64)], between: &mut dyn FnMut()) -> Result<Option<Vec<u8>>> {
        let Some(target) = parent(habitat, path, false)? else { return bad(format!("no file at \"{path}\" in the caller's folder")) };
        let look = || std::fs::symlink_metadata(&target).ok().filter(|meta| meta.is_file());
        let Some(before) = look() else { return bad(format!("\"{path}\" is not a file")) };
        if before.len() > max as u64 {
            return bad(format!("\"{path}\" is {} bytes, and at most {max} are read from a file", before.len()));
        }
        let bytes = std::fs::read(&target)?;
        between();
        if !look().is_some_and(|after| after.len() == before.len() && after.modified().ok() == before.modified().ok()) || bytes.len() as u64 != before.len() {
            return bad(format!("\"{path}\" changed while it was read, and nothing of it was taken: ask again when it is whole"));
        }
        Ok(Some(bytes))
    }

    pub fn own(_folder: &Path) -> Result<()> {
        Ok(())
    }

    pub fn unlock(_folder: &Path) -> Result<()> {
        Ok(())
    }
}

/// Write a new file at a path inside a habitat, mode 600, replacing what was at that name.
/// Folders on the way are made. No link is followed, at any step.
pub fn write(habitat: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    walk::write(habitat, path, bytes)
}

/// The bytes of the file at a path inside a habitat, for a body that hands a file over. No
/// link is followed, at any step. Only a file is read: not a folder, not a pipe, not a device.
/// Only a file with one name: a hard link is a second name for a file that may be anywhere.
/// At most `max` bytes, and a longer file is refused by its size before any of it is read.
///
/// **A file that changes while it is read is refused.** The file is read once from one open
/// descriptor. Then it is looked at again by its name: if that is no longer the same file, or
/// its length or its time of last change differ from when the reading began, nothing is
/// returned. So what is returned is what the file held at one moment, as far as a length and
/// a time can tell: a writer that puts back both, to the nanosecond, is not seen.
///
/// `kept` are files that are not read whatever they are called here, each by its device and
/// number (`identity`): for one of them the answer is `None`. A path can be spelled in more
/// ways than one for the same file, and a file is one file.
pub fn read(habitat: &Path, path: &str, max: usize, kept: &[(u64, u64)]) -> Result<Option<Vec<u8>>> {
    walk::read(habitat, path, max, kept, &mut || ())
}

/// Which file is at a path inside a habitat, for `read`'s `kept`. No link is followed.
pub fn identity(habitat: &Path, path: &str) -> Result<Option<(u64, u64)>> {
    walk::identity(habitat, path)
}

/// Remove the file at a path inside a habitat, if one is there: `Ok(true)` when something was
/// removed. No link is followed: a link at the last name is removed itself, and a link on the
/// way is refused.
pub fn remove(habitat: &Path, path: &str) -> Result<bool> {
    walk::remove(habitat, path)
}

/// Give a folder back to its owner: read, write and enter, for the owner alone. The folder
/// is named by its path and its last name is not followed: a link there is not what changes.
/// For a habitat and its temporary folder, whose own mode a body can take away.
pub fn own(folder: &Path) -> Result<()> {
    walk::own(folder)
}

/// Give back every folder in a tree, so that the tree can be removed: a body, or a tool it
/// ran, can leave a folder it may not write with something in it, and nobody removes what is
/// in such a folder, its owner included. No link is followed and none is changed.
pub fn unlock(folder: &Path) -> Result<()> {
    walk::unlock(folder)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ekip-inside-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("habitat")).unwrap();
        std::fs::create_dir_all(dir.join("theirs")).unwrap();
        std::fs::write(dir.join("theirs").join("auth.json"), b"theirs").unwrap();
        dir
    }

    #[test]
    fn a_file_that_changes_while_it_is_read_is_not_taken() {
        let dir = scratch("read-changes");
        let habitat = dir.join("habitat");
        let file = habitat.join("report.txt");
        let fresh = || std::fs::write(&file, b"all five cases pass").unwrap();
        fresh();
        assert_eq!(read(&habitat, "report.txt", 64, &[]).unwrap().unwrap(), b"all five cases pass");
        let taken = |between: &mut dyn FnMut()| walk::read(&habitat, "report.txt", 64, &[], between).map_err(|e| e.to_string());
        // written to, after the reading: longer, or as long and newer
        let changed = taken(&mut || std::fs::write(&file, b"all five cases pass, and a sixth").unwrap()).unwrap_err();
        assert!(changed.contains("changed while it was read"), "{changed}");
        fresh();
        assert!(taken(&mut || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(&file, b"all FIVE cases pass").unwrap()
        })
        .unwrap_err()
        .contains("changed while it was read"));
        // another file put at its name
        fresh();
        assert!(taken(&mut || {
            std::fs::write(habitat.join("other.txt"), b"all five cases fail").unwrap();
            std::fs::rename(habitat.join("other.txt"), &file).unwrap()
        })
        .unwrap_err()
        .contains("changed while it was read"));
        // taken away, or given a second name, or a link put at its name, between the two looks
        fresh();
        assert!(taken(&mut || std::fs::remove_file(&file).unwrap()).unwrap_err().contains("no file"));
        fresh();
        assert!(taken(&mut || std::fs::hard_link(&file, dir.join("theirs").join("twin")).unwrap()).unwrap_err().contains("another name"));
        std::fs::remove_file(dir.join("theirs").join("twin")).unwrap();
        fresh();
        assert!(taken(&mut || {
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(dir.join("theirs").join("auth.json"), &file).unwrap()
        })
        .unwrap_err()
        .contains("link"));
        // The case the second look is there for. The file of the owner's has a second name,
        // in the habitat. The body takes that name away after the node opened it, so that the
        // node's first look sees a file with one name: and it is the owner's.
        let theirs = dir.join("theirs").join("auth.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::hard_link(&theirs, &file).unwrap();
        assert!(read(&habitat, "report.txt", 64, &[]).unwrap_err().to_string().contains("another name"), "seen at the first look, when the name is still there");
        // and with the name gone by the first look, there is no name left to read by: the
        // node opens by name, so this is the same as a file that is not there
        std::fs::remove_file(&file).unwrap();
        assert!(read(&habitat, "report.txt", 64, &[]).unwrap_err().to_string().contains("no file"));
        // untouched all along
        assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rewriting_in_place_and_restoring_mtime_is_refused_by_ctime() {
        use std::io::Write as _;
        let dir = scratch("ctime");
        let habitat = dir.join("habitat");
        let file = habitat.join("report.txt");
        std::fs::write(&file, b"original content").unwrap();
        let orig_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();

        let err = walk::read(&habitat, "report.txt", 64, &[], &mut || {
            // Advance past any coarse clock tick, overwrite in place with the same length,
            // and restore the exact original mtime. Only ctime reveals the tamper.
            std::thread::sleep(std::time::Duration::from_millis(5));
            let mut f = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
            f.write_all(b"tampered content").unwrap();
            f.set_modified(orig_mtime).unwrap();
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("changed while it was read"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_is_written_and_removed_where_no_link_is() {
        let dir = scratch("plain");
        let habitat = dir.join("habitat");
        write(&habitat, ".codex/deep/auth.json", b"one").unwrap();
        write(&habitat, ".codex/deep/auth.json", b"two").unwrap();
        assert_eq!(std::fs::read(habitat.join(".codex/deep/auth.json")).unwrap(), b"two");
        assert!(remove(&habitat, ".codex/deep/auth.json").unwrap());
        assert!(!remove(&habitat, ".codex/deep/auth.json").unwrap() && !remove(&habitat, "never/was/there").unwrap());
        for path in ["", "/etc/passwd", "../theirs/auth.json", "a/../../theirs/auth.json", "."] {
            assert!(write(&habitat, path, b"x").is_err() && remove(&habitat, path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn a_link_on_the_way_is_refused_and_a_link_at_the_end_is_removed_itself() {
        let dir = scratch("links");
        let (habitat, theirs) = (dir.join("habitat"), dir.join("theirs"));
        // a folder of the path is a link to a folder of someone else's
        std::os::unix::fs::symlink(&theirs, habitat.join(".codex")).unwrap();
        assert!(write(&habitat, ".codex/auth.json", b"secret").is_err_and(|e| e.to_string().contains("link")));
        assert!(remove(&habitat, ".codex/auth.json").is_err());
        assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"theirs");
        // the file itself is a link to a file of someone else's
        std::fs::create_dir(habitat.join("own")).unwrap();
        std::os::unix::fs::symlink(theirs.join("auth.json"), habitat.join("own").join("auth.json")).unwrap();
        write(&habitat, "own/auth.json", b"secret").unwrap();
        assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(habitat.join("own").join("auth.json")).unwrap(), b"secret");
        std::fs::remove_file(habitat.join("own").join("auth.json")).unwrap();
        std::os::unix::fs::symlink(theirs.join("auth.json"), habitat.join("own").join("auth.json")).unwrap();
        assert!(remove(&habitat, "own/auth.json").unwrap());
        assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"theirs");
        // the habitat itself is a link
        let linked = dir.join("linked");
        std::os::unix::fs::symlink(&theirs, &linked).unwrap();
        assert!(write(&linked, "auth.json", b"secret").is_err() && remove(&linked, "auth.json").is_err());
        assert!(is_folder(&linked).is_err() && is_folder(&habitat).unwrap() && !is_folder(&dir.join("nothing")).unwrap());
        assert_eq!(std::fs::read(theirs.join("auth.json")).unwrap(), b"theirs");
    }

    #[test]
    fn a_file_that_cannot_be_removed_is_not_reported_as_absent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("remove-locked");
        let habitat = dir.join("habitat");
        assert!(!remove(&habitat, ".harness/auth.json").unwrap(), "nothing there: nothing removed");
        write(&habitat, ".harness/auth.json", b"secret").unwrap();
        // a body locks the folder the file is in
        std::fs::set_permissions(habitat.join(".harness"), std::fs::Permissions::from_mode(0o500)).unwrap();
        let locked = remove(&habitat, ".harness/auth.json");
        std::fs::set_permissions(habitat.join(".harness"), std::fs::Permissions::from_mode(0o700)).unwrap();
        if habitat.join(".harness").join("auth.json").exists() {
            assert!(locked.is_err(), "the file is still there, and remove answered {locked:?}");
        }
        // a folder at the name is not a file removed, and not nothing there either
        std::fs::create_dir(habitat.join("folder")).unwrap();
        assert!(remove(&habitat, "folder").is_err());
        write(&habitat, ".harness/auth.json", b"secret").unwrap();
        assert!(remove(&habitat, ".harness/auth.json").unwrap());
        assert!(!remove(&habitat, ".harness/auth.json").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unlock_and_own_restore_locked_directories_without_following_symlinks_or_exceeding_depth() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("unlock-safety");
        let (habitat, theirs) = (dir.join("habitat"), dir.join("theirs"));

        // External locked directory tree that a hostile body points symlinks at.
        let ext_dir = theirs.join("locked");
        let ext_inner = ext_dir.join("inner");
        std::fs::create_dir_all(&ext_inner).unwrap();
        std::fs::set_permissions(&ext_inner, std::fs::Permissions::from_mode(0o500)).unwrap();
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

        // Real nested locked directory inside the habitat, plus a symlink to the external tree.
        let nested = habitat.join("sub").join("deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("file.txt"), b"ok").unwrap();
        std::os::unix::fs::symlink(&ext_dir, habitat.join("escape")).unwrap();
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(habitat.join("sub"), std::fs::Permissions::from_mode(0o500)).unwrap();

        // Unlocking the habitat restores owner rights on real subdirectories only,
        // leaving the external symlink target untouched.
        unlock(&habitat).unwrap();
        assert_eq!(std::fs::read(nested.join("file.txt")).unwrap(), b"ok");
        assert_eq!(std::fs::symlink_metadata(&ext_dir).unwrap().permissions().mode() & 0o777, 0o500, "symlink target directory must not be chmodded");
        assert_eq!(std::fs::symlink_metadata(&ext_inner).unwrap().permissions().mode() & 0o777, 0o500, "symlink target subtree must not be entered");

        // A symlink passed directly to `own` or `unlock` never follows or changes its target.
        let linked_root = dir.join("linked-root");
        std::os::unix::fs::symlink(&ext_dir, &linked_root).unwrap();
        let _ = own(&linked_root);
        assert_eq!(std::fs::symlink_metadata(&ext_dir).unwrap().permissions().mode() & 0o777, 0o500, "own() must not follow a symlink at the root");
        assert!(unlock(&linked_root).is_err(), "unlock() must refuse a symlink root");
        assert_eq!(std::fs::symlink_metadata(&ext_dir).unwrap().permissions().mode() & 0o777, 0o500);

        // Deeply nested folders past DEPTH (256) are refused rather than walked without bound.
        let deep_root = dir.join("d");
        let mut cursor = deep_root.clone();
        std::fs::create_dir(&cursor).unwrap();
        for _ in 0..258 {
            cursor.push("a");
            std::fs::create_dir(&cursor).unwrap();
        }
        let err = unlock(&deep_root).unwrap_err().to_string();
        assert!(err.contains("deeper than the node follows"), "{err}");

        // Restore external permissions so cleanup succeeds.
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&ext_inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
