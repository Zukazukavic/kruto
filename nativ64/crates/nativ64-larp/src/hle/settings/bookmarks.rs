//! Host coordinates only. Loading a broken file never gives permission to replace it.

use crate::hle::cheats::Position;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const LIMIT: usize = 64;
const BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Book {
    source: Option<Vec<u8>>, // None means there was no file at load time.
    next: u64,
    pub entries: Vec<(u64, Position)>,
}

impl Default for Book {
    fn default() -> Self {
        Self {
            source: None,
            next: 1,
            entries: Vec::new(),
        }
    }
}

impl Book {
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("not a regular bookmark file"));
        }
        let mut text = String::new();
        let n = file.take(BYTES + 1).read_to_string(&mut text)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid bookmark file");
        if n as u64 > BYTES {
            return Err(bad());
        }
        let mut lines = text.lines();
        let next = lines
            .next()
            .and_then(|l| l.strip_prefix("next="))
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|n| *n > 0)
            .ok_or_else(bad)?;
        let mut entries = Vec::new();
        for line in lines {
            let (id, fields) = line.split_once('=').ok_or_else(bad)?;
            let id = id.parse::<u64>().map_err(|_| bad())?;
            if entries.len() == LIMIT
                || id == 0
                || id >= next
                || entries.last().is_some_and(|&(prev, _)| id <= prev)
            {
                return Err(bad());
            }
            let mut fields = fields.split(',');
            let mut xyz = [0.0; 3];
            for v in &mut xyz {
                *v = fields
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .ok_or_else(bad)?;
            }
            let heading = fields
                .next()
                .map(|v| {
                    v.parse::<f32>()
                        .ok()
                        .filter(|n| (0.0..=std::f32::consts::TAU).contains(n))
                        .ok_or_else(bad)
                })
                .transpose()?;
            if fields.next().is_some() {
                return Err(bad());
            }
            entries.push((id, Position { xyz, heading }));
        }
        Ok(Self { next, entries, source: Some(text.into_bytes()) })
    }

    fn commit(
        &mut self,
        path: &Path,
        mut updated: Self,
        sync_all: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        let new = path.with_extension(format!("ini.{}.new", std::process::id()));
        let mut file = File::create_new(&new)?;
        let result = (|| {
            let mut bytes = Vec::new();
            writeln!(bytes, "next={}", updated.next)?;
            for &(
                id,
                Position {
                    xyz: [x, y, z],
                    heading,
                },
            ) in &updated.entries
            {
                write!(bytes, "{id}={x:e},{y:e},{z:e}")?;
                if let Some(h) = heading {
                    write!(bytes, ",{h:e}")?;
                }
                writeln!(bytes)?;
            }
            file.write_all(&bytes)?;
            sync_all(&file)?;
            drop(file);
            // Validate as close to rename as possible. An unrelated writer need
            // not cooperate: this catches edits since load, not a simultaneous rename.
            if !Self::load(path).is_ok_and(|current| current.source == self.source) {
                return Err(io::Error::other("bookmark conflict; restart to reload"));
            }
            std::fs::rename(&new, path)?;
            updated.source = Some(bytes);
            *self = updated;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(new);
        }
        result
    }

    pub fn add(&mut self, path: &Path, position: Position) -> io::Result<u64> {
        if self.entries.len() >= LIMIT
            || self.next == u64::MAX
            || !position.xyz.iter().all(|n| n.is_finite())
        {
            return Err(io::Error::other("bookmark limit or invalid position"));
        }
        let mut updated = self.clone();
        let id = updated.next;
        updated.next += 1;
        updated.entries.push((id, position));
        self.commit(path, updated, File::sync_all)?;
        Ok(id)
    }

    pub fn delete(&mut self, path: &Path, id: u64) -> io::Result<()> {
        let i = self
            .entries
            .iter()
            .position(|&(k, _)| id == k)
            .ok_or_else(|| io::Error::other("bookmark no longer exists"))?;
        let mut updated = self.clone();
        updated.entries.remove(i);
        self.commit(path, updated, File::sync_all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_failure_discards_the_temp_file_without_committing_the_edit() {
        let dir = std::env::temp_dir().join(format!("bookmark-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.ini");
        let original = b"next=2\n1=1,2,3\n";
        std::fs::write(&path, original).unwrap();
        let mut book = Book::load(&path).unwrap();
        let before = book.clone();
        let mut edited = book.clone();
        edited.entries.clear();
        let error = book.commit(&path, edited, |file| {
            assert_eq!(file.metadata()?.len(), b"next=2\n".len() as u64);
            Err(io::Error::from_raw_os_error(libc::EIO))
        }).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
        assert_eq!(book, before);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn add_distinguishes_a_missing_file_from_an_existing_empty_book() {
        let dir = std::env::temp_dir().join(format!("bookmark-presence-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.ini");
        let mut missing = Book::load(&path).unwrap();
        std::fs::write(&path, "next=1\n").unwrap();
        let mut existing = Book::load(&path).unwrap();
        let p = Position { xyz: [0.; 3], heading: None };
        assert!(missing.add(&path, p).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"next=1\n");
        std::fs::remove_file(&path).unwrap();
        assert!(existing.add(&path, p).is_err());
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_round_trips_and_deleting_the_last_entry_does_not_recycle_its_name() {
        let dir = std::env::temp_dir().join(format!("bookmark-roundtrip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cheats-bookmarks.ini");
        let mut book = Book::load(&path).unwrap();
        assert_eq!(book, Book::default());
        let id = book
            .add(
                &path,
                Position {
                    xyz: [-2.5, 0.00001, 7.0],
                    heading: Some(0.5),
                },
            )
            .unwrap();
        assert_eq!(Book::load(&path).unwrap(), book);
        book.delete(&path, id).unwrap();
        let mut reopened = Book::load(&path).unwrap();
        assert!(reopened.entries.is_empty());
        assert_eq!(
            reopened
                .add(
                    &path,
                    Position {
                        xyz: [0.0; 3],
                        heading: None
                    }
                )
                .unwrap(),
            id + 1
        );
        for corrupt in [
            "",
            "next=2\n1=1,2",
            "next=2\n1=0,0,NaN",
            "next=1\n2=1,2,3",
            "next=2\n1=1,2,3\n1=4,5,6",
        ] {
            std::fs::write(&path, corrupt).unwrap();
            assert!(Book::load(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
        }
        std::os::unix::fs::symlink(&path, dir.join("link")).unwrap();
        assert!(Book::load(&dir.join("link")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
