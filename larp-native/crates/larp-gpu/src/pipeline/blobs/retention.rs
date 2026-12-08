//! Only prune the leased namespace. Earlier binaries use `blobs-<hash>`
//! without locks, so their directories cannot safely be classified as idle.
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

const PREFIX: &str = "blobs-strict-v2-";
const KEEP: usize = 3;

fn open_dir(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

fn lock(dir: &File, how: i32) -> io::Result<()> {
    if unsafe { libc::flock(dir.as_raw_fd(), how) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(super) fn folder(id: &str) -> String {
    format!("{PREFIX}{id}")
}

pub(super) fn acquire(root: &Path, id: &str) -> io::Result<(PathBuf, File)> {
    fs::create_dir_all(root)?;
    // Serialize opening/creating entries with pruning; the shared scope
    // lock then protects this process (including its writer) until exit.
    let root_lock = File::open(root)?;
    lock(&root_lock, libc::LOCK_EX)?;
    let current = root.join(folder(id));
    fs::create_dir_all(&current)?;
    let lease = open_dir(&current)?;
    lock(&lease, libc::LOCK_SH)?;
    lease.set_modified(std::time::SystemTime::now())?;
    if let Err(error) = prune(root, &current) {
        tracing::warn!(%error, "pipeline blobs: strict scope pruning incomplete");
    }
    Ok((current, lease))
}

fn prune(root: &Path, current: &Path) -> io::Result<()> {
    let mut others = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name
            .to_str()
            .and_then(|n| n.strip_prefix(PREFIX))
            .is_some_and(|id| {
                id.len() == 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            || entry.path() == current
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        others.push((entry.metadata()?.modified()?, entry.path()));
    }
    others.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in others.into_iter().skip(KEEP - 1) {
        let dir = open_dir(&path)?;
        match lock(&dir, libc::LOCK_EX | libc::LOCK_NB) {
            Ok(()) => {
                fs::remove_dir_all(&path)?;
                tracing::info!(folder = %path.display(), "pipeline blobs: pruned unused strict scope");
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
