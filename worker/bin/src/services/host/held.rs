//! What the worker does with its own rights in a host service's directory,
//! each act by descriptor and following no link: the service's user owns
//! what is in `files/`, and may change any name there at any moment, so the
//! worker never goes there by a name that may have become a link.

use std::ffi::{CString, OsString};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

/// A directory held open: every act on what is in it goes through it.
pub(super) struct Held {
    fd: OwnedFd,
    path: PathBuf,
}

/// What a name in a held directory is, as it is, never through a link.
pub(super) struct Found {
    pub kind: libc::mode_t,
    pub uid: u32,
    /// The kernel's own types, which differ by architecture (a link count
    /// is 64 bits on x86-64, 32 on aarch64).
    pub links: libc::nlink_t,
    pub device: libc::dev_t,
    pub inode: libc::ino_t,
}

/// Which files with more than one link a tree's giving gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Links {
    /// None: the tree may be reached by others, who may link into it.
    None,
    /// Those whose every link lies in the tree: one only the worker could
    /// reach while it was made.
    Inside,
}

impl Found {
    pub fn is_dir(&self) -> bool {
        self.kind == libc::S_IFDIR
    }

    pub fn is_file(&self) -> bool {
        self.kind == libc::S_IFREG
    }
}

fn name(of: &std::ffi::OsStr) -> anyhow::Result<CString> {
    CString::new(of.as_bytes()).context("a name has no NUL")
}

fn checked(said: libc::c_int, what: impl FnOnce() -> String) -> anyhow::Result<()> {
    if said == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error()).with_context(what)
    }
}

const DIRECTORY: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// The worker's own user and group.
pub(super) fn own() -> (u32, u32) {
    // SAFETY: neither call can fail or touches memory.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

impl Held {
    /// `path` itself, a directory, never a link to one.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let at = CString::new(path.as_os_str().as_bytes()).context("a path has no NUL")?;
        // SAFETY: the path is NUL-terminated and lives across the call.
        let fd = unsafe { libc::open(at.as_ptr(), DIRECTORY) };
        Self::from(fd, path.to_owned())
            .with_context(|| format!("{} cannot be opened", path.display()))
    }

    fn from(fd: RawFd, path: PathBuf) -> anyhow::Result<Self> {
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: the descriptor was just opened and is owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Self { fd, path })
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// The directory `entry` in this one, never a link to one.
    pub fn sub(&self, entry: impl AsRef<std::ffi::OsStr>) -> anyhow::Result<Self> {
        let entry = entry.as_ref();
        let at = name(entry)?;
        // SAFETY: the name is NUL-terminated and lives across the call.
        let fd = unsafe { libc::openat(self.fd(), at.as_ptr(), DIRECTORY) };
        Self::from(fd, self.path.join(entry)).with_context(|| {
            format!(
                "{} cannot be opened as a directory",
                self.path.join(entry).display()
            )
        })
    }

    /// This directory as it is.
    pub fn found(&self) -> anyhow::Result<Found> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `stat` is a live buffer of the size the call writes.
        checked(unsafe { libc::fstat(self.fd(), stat.as_mut_ptr()) }, || {
            String::from("a directory cannot be looked at")
        })?;
        // SAFETY: fstat filled it.
        Ok(found(&unsafe { stat.assume_init() }))
    }

    /// What `entry` is, itself and not what a link names; none when there is
    /// no such name. Looked at as the kernel last knew it, never asking the
    /// filesystem anew: a filesystem the service's user mounted there (FUSE)
    /// cannot hold the worker up by not answering.
    pub fn found_at(&self, entry: &std::ffi::OsStr) -> anyhow::Result<Option<Found>> {
        found_in(self.fd(), entry)
    }

    /// The names in this directory, read through the descriptor itself.
    pub fn names(&self) -> anyhow::Result<Vec<OsString>> {
        // The descriptor's own entry in /proc is the open directory itself,
        // whatever its name has become.
        Ok(fs::read_dir(format!("/proc/self/fd/{}", self.fd()))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()?)
    }

    pub fn give(&self, uid: u32, gid: u32) -> anyhow::Result<()> {
        // SAFETY: a plain call on a descriptor this holds.
        checked(unsafe { libc::fchown(self.fd(), uid, gid) }, || {
            format!("a directory cannot be given to {uid}:{gid}")
        })
    }

    pub fn mode(&self, mode: libc::mode_t) -> anyhow::Result<()> {
        // SAFETY: a plain call on a descriptor this holds.
        checked(unsafe { libc::fchmod(self.fd(), mode) }, || {
            format!("a directory cannot be given the mode {mode:o}")
        })
    }

    /// Removes the name `entry`: a directory with all it holds.
    pub fn remove(&self, entry: &str) -> anyhow::Result<()> {
        self.remove_tree(entry.as_ref())
    }

    /// Removes the name `entry` and, when it is a directory, all it holds,
    /// however deep, in work that grows with what it holds and in memory
    /// and descriptors that do not grow with it. No recursion: the
    /// directories being emptied are on a stack of the worker's own, each
    /// held by its descriptor alone with its own name and the names of one
    /// read of it ([`BATCH`] bytes). No more than [`DEEPEST`] are held at
    /// once: a directory found deeper is moved up into the tree's top under
    /// a name of the worker's, by descriptors, and emptied from there.
    /// Each name is looked at by `statx`, following no link; a directory is
    /// gone into only when it is on the tree's device and what was opened
    /// is what was looked at. A mount is never gone into: it is left with a
    /// warning, and so is each directory that holds it.
    pub fn remove_tree(&self, entry: &std::ffi::OsStr) -> anyhow::Result<()> {
        let Some(found) = self.found_at(entry)? else {
            return Ok(());
        };
        if !found.is_dir() {
            return self.unlink(entry, 0);
        }
        let device = self.found()?.device;
        if found.device != device {
            tracing::warn!(
                entry = %self.path.join(entry).display(),
                "a mount where the worker removes a host service's tree is left as it is"
            );
            return Ok(());
        }
        let Some(top) = opened_as(self.fd(), entry, &found)? else {
            bail!(
                "{} changed as it was opened",
                self.path.join(entry).display()
            );
        };
        let mut stack = vec![Level::new(top, entry.to_owned())];
        let mut buffer = vec![0_u8; BATCH];
        let mut left = 0_usize;
        let mut aside = 0_u64;
        while let Some(level) = stack.last_mut() {
            if level.names.is_empty() && !level.read_all {
                match read_names(&level.fd, &mut buffer)? {
                    Some(names) => level.names = names,
                    None => level.read_all = true,
                }
                continue;
            }
            let Some(name) = level.names.pop() else {
                let Some(mut done) = stack.pop() else { break };
                let above = stack.last().map_or(self.fd(), |level| level.fd.as_raw_fd());
                if unlink_at(above, &done.name, libc::AT_REMOVEDIR).is_ok() {
                    continue;
                }
                if done.changed || !done.again {
                    // SAFETY: a plain call on a descriptor this holds.
                    if unsafe { libc::lseek(done.fd.as_raw_fd(), 0, libc::SEEK_SET) } == 0 {
                        done.again = true;
                        done.changed = false;
                        done.read_all = false;
                        stack.push(done);
                        continue;
                    }
                }
                left += 1;
                continue;
            };
            let fd = level.fd.as_raw_fd();
            let Some(found) = found_in(fd, &name)? else {
                continue;
            };
            if !found.is_dir() {
                if unlink_at(fd, &name, 0).is_err() {
                    left += 1;
                }
                continue;
            }
            if found.device != device {
                tracing::warn!(
                    entry = %self.walked(&stack, &name).display(),
                    "a mount where the worker removes a host service's tree is left as it is"
                );
                left += 1;
                continue;
            }
            if stack.len() >= DEEPEST {
                let top = stack[0].fd.as_raw_fd();
                match move_up(fd, &name, top, &mut aside) {
                    Ok(()) => stack[0].changed = true,
                    Err(_) => left += 1,
                }
                continue;
            }
            match opened_as(fd, &name, &found)? {
                Some(below) => stack.push(Level::new(below, name)),
                None => left += 1,
            }
        }
        if left > 0 {
            bail!(
                "{} cannot be removed whole: {left} names are left",
                self.path.join(entry).display()
            );
        }
        Ok(())
    }

    /// The path of `name` in the deepest directory of `stack`, for words.
    fn walked(&self, stack: &[Level], name: &std::ffi::OsStr) -> PathBuf {
        let mut path = self.path.clone();
        for level in stack {
            path.push(&level.name);
        }
        path.join(name)
    }

    /// Removes the name `entry` here, a directory with `AT_REMOVEDIR`; one
    /// gone already is no failure.
    fn unlink(&self, entry: &std::ffi::OsStr, flags: libc::c_int) -> anyhow::Result<()> {
        unlink_at(self.fd(), entry, flags)
            .with_context(|| format!("{} cannot be removed", self.path.join(entry).display()))
    }

    /// A directory `entry` of the worker's own here, `mode`, of `group`:
    /// whatever had the name before is removed first.
    pub fn own_directory(
        &self,
        entry: &str,
        mode: libc::mode_t,
        group: u32,
    ) -> anyhow::Result<Self> {
        let (uid, _) = own();
        if let Some(found) = self.found_at(entry.as_ref())?
            && !(found.is_dir() && found.uid == uid)
        {
            self.remove(entry)?;
        }
        if self.found_at(entry.as_ref())?.is_none() {
            let at = name(entry.as_ref())?;
            checked(
                // SAFETY: the name is NUL-terminated and lives across the call.
                unsafe { libc::mkdirat(self.fd(), at.as_ptr(), 0o700) },
                || format!("{entry} cannot be made"),
            )?;
        }
        let held = self.sub(entry)?;
        held.give(uid, group)?;
        held.mode(mode)?;
        Ok(held)
    }

    /// The directory `entry`, the service's own to keep things in: made once,
    /// `uid`:`gid` and 0700, when the name is free. One that is already the
    /// service's is left as it is, and nothing in it is opened, looked at or
    /// given: whatever the service keeps there, the worker never goes below
    /// the name. One the worker made and had not yet given, as a power loss
    /// may leave it, is given now, itself alone. Anything else under the
    /// name, made under a layout before, a mount above all, is left as it
    /// is: it is never removed, followed or gone into.
    pub fn users_directory(&self, entry: &str, uid: u32, gid: u32) -> anyhow::Result<()> {
        let found = match self.found_at(entry.as_ref())? {
            Some(found) => found,
            None => {
                let at = name(entry.as_ref())?;
                checked(
                    // SAFETY: the name is NUL-terminated and lives across the call.
                    unsafe { libc::mkdirat(self.fd(), at.as_ptr(), 0o700) },
                    || format!("{entry} cannot be made"),
                )?;
                return self.give_made(entry, uid, gid);
            }
        };
        if found.device != self.found()?.device {
            tracing::warn!(
                entry = %self.path.join(entry).display(),
                "a mount on a host service's directory to keep things in is left as it is"
            );
            return Ok(());
        }
        if found.is_dir() && found.uid == uid {
            return Ok(());
        }
        if found.is_dir() && found.uid == own().0 {
            return self.give_made(entry, uid, gid);
        }
        tracing::warn!(
            entry = %self.path.join(entry).display(),
            "the name of a host service's directory to keep things in holds neither a directory of its user's nor one of the worker's: it is left as it is"
        );
        Ok(())
    }

    /// The directory `entry` the worker made here, given to `uid`:`gid` by
    /// its descriptor: only the worker changes the names here.
    fn give_made(&self, entry: &str, uid: u32, gid: u32) -> anyhow::Result<()> {
        let made = self.sub(entry)?;
        made.mode(0o700)?;
        made.give(uid, gid)
    }

    /// Keeps the file `entry` as the worker's own: a file the worker wrote
    /// and the service's user was given (a layout before) is taken back by
    /// the file itself; anything else under the name, a link above all, is
    /// removed.
    pub fn take_back_file(&self, entry: &str) -> anyhow::Result<()> {
        let (uid, gid) = own();
        let Some(found) = self.found_at(entry.as_ref())? else {
            return Ok(());
        };
        if found.is_file() && found.uid == uid && found.links == 1 {
            return Ok(());
        }
        if found.is_file() && found.links == 1 {
            let at = name(entry.as_ref())?;
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            // SAFETY: the name is NUL-terminated and lives across the call.
            let fd = unsafe { libc::openat(self.fd(), at.as_ptr(), flags) };
            if let Ok(file) = Self::from(fd, self.path.join(entry))
                && file
                    .found()
                    .is_ok_and(|now| now.is_file() && now.links == 1)
            {
                file.give(uid, gid)?;
                file.mode(0o600)?;
                return Ok(());
            }
        }
        tracing::warn!(
            entry,
            "a name the worker keeps in a host service's directory is no file of the worker's: it is removed"
        );
        self.remove(entry)
    }

    /// Gives what is in this directory, and below, to `uid`:`gid`, each by
    /// the descriptor of what was opened, never by a name: a directory by
    /// `openat(O_DIRECTORY|O_NOFOLLOW)` and `fchown`, anything else by
    /// `openat(O_PATH|O_NOFOLLOW)`, `fstat` of that descriptor and `fchownat`
    /// of it with `AT_EMPTY_PATH`, so what is given is what was looked at,
    /// whatever a name has become meanwhile. A link itself is given, never
    /// what it names. A file with more than one link is given only under
    /// `Links::Inside`, and only when every one of its links lies in this
    /// tree: one also linked from elsewhere is never given.
    pub fn give_below(&self, uid: u32, gid: u32, links: Links) -> anyhow::Result<()> {
        let device = self.found()?.device;
        let mut inside = std::collections::BTreeMap::new();
        if links == Links::Inside {
            self.count_links(device, &mut inside)?;
        }
        self.give_tree(uid, gid, links, device, &inside)
    }

    fn count_links(
        &self,
        device: libc::dev_t,
        seen: &mut std::collections::BTreeMap<(libc::dev_t, libc::ino_t), libc::nlink_t>,
    ) -> anyhow::Result<()> {
        for entry in self.names()? {
            let Some(found) = self.found_at(&entry)? else {
                continue;
            };
            if found.is_dir() {
                if found.device == device
                    && let Ok(below) = self.sub(&entry)
                {
                    below.count_links(device, seen)?;
                }
            } else if found.links > 1 {
                *seen.entry((found.device, found.inode)).or_default() += 1;
            }
        }
        Ok(())
    }

    fn give_tree(
        &self,
        uid: u32,
        gid: u32,
        links: Links,
        device: libc::dev_t,
        inside: &std::collections::BTreeMap<(libc::dev_t, libc::ino_t), libc::nlink_t>,
    ) -> anyhow::Result<()> {
        for entry in self.names()? {
            let Some(found) = self.found_at(&entry)? else {
                continue;
            };
            if found.is_dir() {
                if found.device != device {
                    tracing::warn!(
                        entry = %self.path.join(&entry).display(),
                        "a mount in a host service's files is not gone into"
                    );
                    continue;
                }
                let Ok(below) = self.sub(&entry) else {
                    continue;
                };
                below.give_tree(uid, gid, links, device, inside)?;
                below.give(uid, gid)?;
                continue;
            }
            let Ok(opened) = self.path_of(&entry) else {
                continue;
            };
            let found = opened.found()?;
            if found.is_dir() || found.uid == uid {
                continue;
            }
            let all_inside = links == Links::Inside
                && inside.get(&(found.device, found.inode)) == Some(&found.links);
            if found.links != 1 && !all_inside {
                tracing::warn!(
                    entry = %self.path.join(&entry).display(),
                    "a file also linked from elsewhere is not given to the host service's user"
                );
                continue;
            }
            opened.give_itself(uid, gid)?;
        }
        Ok(())
    }

    /// `entry` itself, whatever it is, a link included, held by an
    /// `O_PATH` descriptor that opens nothing.
    fn path_of(&self, entry: &std::ffi::OsStr) -> anyhow::Result<Self> {
        let at = name(entry)?;
        // SAFETY: the name is NUL-terminated and lives across the call.
        let fd = unsafe {
            libc::openat(
                self.fd(),
                at.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        Self::from(fd, self.path.join(entry))
    }

    /// Gives what this descriptor holds, whatever it is, to `uid`:`gid`.
    fn give_itself(&self, uid: u32, gid: u32) -> anyhow::Result<()> {
        // SAFETY: the empty name is NUL-terminated; AT_EMPTY_PATH acts on the
        // descriptor itself.
        checked(
            unsafe { libc::fchownat(self.fd(), c"".as_ptr(), uid, gid, libc::AT_EMPTY_PATH) },
            || format!("{} cannot be given to {uid}:{gid}", self.path.display()),
        )
    }

    /// Writes `bytes` as `entry`, the worker's own, of `group` with `mode`:
    /// a new file renamed over the name, so no link there is followed.
    pub fn write(
        &self,
        entry: &str,
        bytes: &[u8],
        mode: libc::mode_t,
        group: u32,
    ) -> anyhow::Result<()> {
        let making = format!(".{entry}.making");
        let at = name(making.as_ref())?;
        let into = name(entry.as_ref())?;
        // SAFETY: the name is NUL-terminated and lives across the call.
        unsafe { libc::unlinkat(self.fd(), at.as_ptr(), 0) };
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: the name is NUL-terminated and lives across the call.
        let fd = unsafe { libc::openat(self.fd(), at.as_ptr(), flags, 0o600) };
        let file = Self::from(fd, self.path.join(&making))
            .with_context(|| format!("{entry} cannot be written"))?;
        let mut written = fs::File::from(file.fd);
        std::io::Write::write_all(&mut written, bytes)?;
        let file = Self {
            fd: written.into(),
            path: self.path.join(&making),
        };
        file.give(own().0, group)?;
        file.mode(mode)?;
        // SAFETY: both names are NUL-terminated and live across the call.
        checked(
            unsafe { libc::renameat(self.fd(), at.as_ptr(), self.fd(), into.as_ptr()) },
            || format!("{entry} cannot be put in place"),
        )
    }

    /// Opens `entry` to append to, the worker's own, made when it is not
    /// there: never through a link.
    pub fn append(&self, entry: &str) -> anyhow::Result<fs::File> {
        let at = name(entry.as_ref())?;
        let flags = libc::O_WRONLY
            | libc::O_APPEND
            | libc::O_CREAT
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | libc::O_CLOEXEC;
        // SAFETY: the name is NUL-terminated and lives across the call.
        let fd = unsafe { libc::openat(self.fd(), at.as_ptr(), flags, 0o600) };
        let file = Self::from(fd, self.path.join(entry))
            .with_context(|| format!("{entry} cannot be opened"))?;
        if !file.found()?.is_file() {
            bail!("{entry} is no file");
        }
        // Only the worker writes the name itself; the service writes through
        // the descriptor it is handed.
        Ok(fs::File::from(file.fd))
    }

    /// Opens the file `relative`, resolved beneath this directory as the
    /// kernel would resolve it from here with no way above it: a link that
    /// leads outside, absolute or by `..`, is refused, not followed.
    pub fn open_beneath(&self, relative: &Path) -> anyhow::Result<Self> {
        let path = CString::new(relative.as_os_str().as_bytes()).context("a path has no NUL")?;
        // SAFETY: open_how is plain integers, for which all zeroes is valid.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags =
            u64::try_from(libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
                .unwrap_or_default();
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS | libc::RESOLVE_NO_XDEV;
        // SAFETY: the path is NUL-terminated, `how` a live open_how of the
        // size given; the call answers a new descriptor or -1.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                self.fd(),
                path.as_ptr(),
                &raw const how,
                std::mem::size_of::<libc::open_how>(),
            )
        };
        let fd = RawFd::try_from(fd).unwrap_or(-1);
        Self::from(fd, self.path.join(relative)).with_context(|| {
            format!(
                "{} cannot be found inside the service's files",
                relative.display()
            )
        })
    }

    /// Sets the extended attribute `key` of the file this holds.
    pub fn set_attribute(&self, key: &std::ffi::CStr, value: &[u8]) -> anyhow::Result<()> {
        // SAFETY: the key is NUL-terminated, the value a live buffer of its
        // length.
        checked(
            unsafe {
                libc::fsetxattr(
                    self.fd(),
                    key.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            },
            || format!("{} cannot be set", key.to_string_lossy()),
        )
    }
}

fn found(stat: &libc::stat) -> Found {
    Found {
        kind: stat.st_mode & libc::S_IFMT,
        uid: stat.st_uid,
        links: stat.st_nlink,
        device: stat.st_dev,
        inode: stat.st_ino,
    }
}

/// The deepest a removal holds directories open at once.
///
/// 64 keeps a removal to 64 descriptors and 64 reads' names (256 KiB) at
/// any depth, far below any limit a worker runs under, and moves one
/// directory up for each 63 levels gone through, which is work of the
/// order of the removal's own; a deeper cap holds more for nothing.
const DEEPEST: usize = 64;

/// How many bytes of names a removal reads of a directory at a time.
const BATCH: usize = 4096;

/// A directory a removal is emptying: its descriptor, its own name in the
/// directory above, and the names of the last read of it not yet removed.
struct Level {
    fd: OwnedFd,
    name: OsString,
    names: Vec<OsString>,
    /// Its reads have come to the end of it.
    read_all: bool,
    /// It has been read through once more, found not empty at its end.
    again: bool,
    /// Something was moved into it since it was last read from the start.
    changed: bool,
}

impl Level {
    fn new(fd: OwnedFd, name: OsString) -> Self {
        Self {
            fd,
            name,
            names: Vec::new(),
            read_all: false,
            again: false,
            changed: false,
        }
    }
}

/// What `entry` in the directory `at` is, by `statx` as the kernel last
/// knew it, following no link; none when there is no such name.
fn found_in(at: RawFd, entry: &std::ffi::OsStr) -> anyhow::Result<Option<Found>> {
    let name_of = name(entry)?;
    let mut stat = std::mem::MaybeUninit::<libc::statx>::uninit();
    // SAFETY: the name is NUL-terminated, `stat` a live buffer of its size.
    let said = unsafe {
        libc::statx(
            at,
            name_of.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC,
            libc::STATX_TYPE | libc::STATX_UID | libc::STATX_NLINK | libc::STATX_INO,
            stat.as_mut_ptr(),
        )
    };
    if said != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).with_context(|| format!("{} cannot be looked at", entry.display()));
    }
    // SAFETY: statx filled it.
    let stat = unsafe { stat.assume_init() };
    Ok(Some(Found {
        kind: libc::mode_t::from(stat.stx_mode) & libc::S_IFMT,
        uid: stat.stx_uid,
        links: libc::nlink_t::from(stat.stx_nlink),
        device: libc::makedev(stat.stx_dev_major, stat.stx_dev_minor),
        inode: stat.stx_ino,
    }))
}

/// The directory `entry` in `at`, opened following no link, when what was
/// opened is what was `looked` at (its device and inode): none when the
/// name was swapped meanwhile, or is gone.
fn opened_as(
    at: RawFd,
    entry: &std::ffi::OsStr,
    looked: &Found,
) -> anyhow::Result<Option<OwnedFd>> {
    let name_of = name(entry)?;
    // SAFETY: the name is NUL-terminated and lives across the call.
    let fd = unsafe { libc::openat(at, name_of.as_ptr(), DIRECTORY) };
    if fd < 0 {
        return Ok(None);
    }
    // SAFETY: the descriptor was just opened and is owned by nothing else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is a live buffer of the size the call writes.
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Ok(None);
    }
    // SAFETY: fstat filled it.
    let now = found(&unsafe { stat.assume_init() });
    Ok((now.is_dir() && now.device == looked.device && now.inode == looked.inode).then_some(fd))
}

/// The names of one read of the directory `fd` from where its last read
/// ended, into `buffer`, `.` and `..` not among them; none once the read
/// is at its end.
fn read_names(fd: &OwnedFd, buffer: &mut [u8]) -> anyhow::Result<Option<Vec<OsString>>> {
    // SAFETY: `buffer` is live and as long as said; the call writes only in it.
    let read = unsafe {
        libc::syscall(
            libc::SYS_getdents64,
            fd.as_raw_fd(),
            buffer.as_mut_ptr(),
            buffer.len(),
        )
    };
    let read = usize::try_from(read)
        .map_err(|_| std::io::Error::last_os_error())
        .context("a directory cannot be read")?;
    if read == 0 {
        return Ok(None);
    }
    let mut names = Vec::new();
    let mut at = 0;
    // Each record: inode (8 bytes), offset (8), its length (2), its type (1),
    // then its name, NUL-terminated.
    while at + 19 <= read {
        let length = usize::from(u16::from_ne_bytes([buffer[at + 16], buffer[at + 17]]));
        if length < 19 || at + length > read {
            break;
        }
        let record = &buffer[at + 19..at + length];
        let name = &record[..record
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(record.len())];
        if name != b"." && name != b".." {
            names.push(OsString::from(std::ffi::OsStr::from_bytes(name)));
        }
        at += length;
    }
    Ok(Some(names))
}

/// Removes `entry` in the directory `at`, a directory with `AT_REMOVEDIR`;
/// one gone already is no failure.
fn unlink_at(at: RawFd, entry: &std::ffi::OsStr, flags: libc::c_int) -> std::io::Result<()> {
    let Ok(name_of) = name(entry) else {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    };
    // SAFETY: the name is NUL-terminated and lives across the call.
    if unsafe { libc::unlinkat(at, name_of.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        return Ok(());
    }
    Err(error)
}

/// Moves the directory `entry` of `from` up into `top`, under a name of the
/// worker's no name there has: by descriptors, never replacing a name.
fn move_up(
    from: RawFd,
    entry: &std::ffi::OsStr,
    top: RawFd,
    aside: &mut u64,
) -> std::io::Result<()> {
    let Ok(name_of) = name(entry) else {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    };
    loop {
        *aside += 1;
        let Ok(to) = CString::new(format!(".virtax-removing-{aside}")) else {
            return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        };
        // SAFETY: both names are NUL-terminated and live across the call.
        let said = unsafe {
            libc::renameat2(
                from,
                name_of.as_ptr(),
                top,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if said == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(error);
        }
    }
}
