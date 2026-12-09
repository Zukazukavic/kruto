//! Read upstream larp saves without migrating, repairing or pruning the source.
//! Conversion can only write to a new staging directory. The launcher owns the
//! backup and installation of staged files into the live save folder.
use super::{bad, commit, container_path, provider_path, valid_container_name, Source, QUOTA};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

fn decode(s: &str) -> Option<String> {
    if s.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
        } else {
            b
        });
    }
    String::from_utf8(out).ok().filter(|s| !s.contains('\0'))
}

fn upstream_folder(name: &str) -> String {
    let mut prefix = String::new();
    let mut hash = 0xcbf29ce484222325u64;
    for b in name.bytes() {
        hash = (hash ^ b as u64).wrapping_mul(0x100000001b3);
        if prefix.len() < 100 {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
                prefix.push(b as char);
            } else {
                prefix.push_str(&format!("%{b:02X}"));
            }
        }
    }
    prefix.truncate(100);
    format!("{prefix}~{hash:016x}")
}

type Ids = HashSet<(u64, u64)>;

// The title can also be visible through a bind mount of its parent. An open
// source file has the same identity through either name.
fn destination_files(title: &Path) -> io::Result<Ids> {
    fn walk(dir: File, visited: &mut Ids, files: &mut Ids) -> io::Result<()> {
        let meta = dir.metadata()?;
        if !visited.insert((meta.dev(), meta.ino())) {
            return Ok(());
        }
        for entry in fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
            let entry = entry?;
            let meta = entry.metadata()?; // does not follow symlinks
            if meta.is_file() {
                files.insert((meta.dev(), meta.ino()));
            } else if meta.is_dir() {
                let child = File::options()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                    .open(entry.path())?;
                walk(child, visited, files)?;
            }
        }
        Ok(())
    }
    let mut files = Ids::new();
    match File::open(title) {
        Ok(dir) => walk(dir, &mut Ids::new(), &mut files)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(files)
}

#[derive(Clone, Copy)]
struct Tree<'a> {
    root: &'a Path,
    exclude: Option<&'a Ids>,
    device: Option<u64>, // Only a whole-drive scan is restricted to this device and non-links.
}

impl Tree<'_> {
    fn metadata(self, p: &Path) -> io::Result<fs::Metadata> {
        let meta = if let Some(dev) = self.device {
            let m = p.symlink_metadata()?;
            if m.dev() != dev || m.is_symlink() {
                return Err(io::Error::other(format!(
                    "drive scan skipped link or other device: {}",
                    p.display()
                )));
            }
            m
        } else {
            p.metadata()?
        };
        Ok(meta)
    }

    fn directory(self, p: &Path) -> io::Result<bool> {
        let meta = self.metadata(p)?;
        if meta.is_dir() {
            for ancestor in p
                .ancestors()
                .skip(1)
                .take_while(|a| a.starts_with(self.root))
            {
                let a = ancestor.metadata()?;
                if (a.dev(), a.ino()) == (meta.dev(), meta.ino()) {
                    return Err(bad(&format!("directory loop at {}", p.display())));
                }
            }
        }
        Ok(meta.is_dir())
    }

    fn regular(self, path: &Path) -> io::Result<File> {
        self.metadata(path)?;
        let flags = if self.device.is_some() {
            libc::O_NOFOLLOW
        } else {
            0
        };
        let f = File::options()
            .read(true)
            .custom_flags(flags | libc::O_NONBLOCK)
            .open(path)?;
        let m = f.metadata()?;
        if !m.is_file() || self.device.is_some_and(|d| d != m.dev()) {
            return Err(io::Error::other(format!(
                "not a readable regular file: {}",
                path.display()
            )));
        }
        if self
            .exclude
            .is_some_and(|ids| ids.contains(&(m.dev(), m.ino())))
        {
            return Err(bad(&format!(
                "source file points inside destination title: {}",
                path.display()
            )));
        }
        Ok(f)
    }
}

fn limited(f: File, max: u64) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    f.take(max + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max {
        return Err(bad("save exceeds size limit"));
    }
    Ok(out)
}

fn parse_manifest(raw: &[u8]) -> Option<Vec<String>> {
    let mut rest = raw;
    let mut names = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        names.push(std::str::from_utf8(tail.get(..len)?).ok()?.to_string());
        rest = &tail[len..];
    }
    (names.len() >= 2).then_some(names)
}

struct Save {
    name: String,
    display: String,
    blobs: BTreeMap<String, PathBuf>,
    newest: u64,
    committed: Option<std::time::SystemTime>,
    size: u64,
}

fn mtime(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs())
}

impl Save {
    fn add(&mut self, tree: Tree, name: String, path: PathBuf) -> io::Result<()> {
        if self.blobs.len() >= 1 << 16 {
            return Err(bad("too many blobs"));
        }
        let size = tree.regular(&path)?.metadata()?.len();
        self.size = self
            .size
            .checked_add(size)
            .filter(|&n| n <= QUOTA)
            .ok_or_else(|| bad("container exceeds quota"))?;
        if self.committed.is_none() {
            self.newest = self.newest.max(mtime(&path)?);
        }
        if self.blobs.insert(name, path).is_some() {
            return Err(bad("duplicate blob name"));
        }
        Ok(())
    }

    fn stage(&self, tree: Tree, root: &Path, relative: &Path) -> io::Result<u64> {
        let mut blobs = Vec::new();
        let mut left = QUOTA;
        for (name, path) in &self.blobs {
            let bytes = limited(tree.regular(path)?, left)?;
            left -= bytes.len() as u64;
            blobs.push((name.as_bytes(), bytes));
        }
        let table = blobs
            .iter()
            .map(|(n, b)| (*n, Source::New(b)))
            .collect::<Vec<_>>();
        commit(
            root,
            &root.join(relative),
            &self.name,
            &self.display,
            &table,
            None,
        )?;
        if let Some(time) = self.committed {
            let file = File::open(root.join(relative))?;
            file.set_modified(time)?;
            file.sync_all()?;
        }
        Ok(QUOTA - left)
    }
}

const MANIFEST_LIMIT: u64 = 16 << 20;

fn complete(tree: Tree, dir: &Path, folder: &str) -> io::Result<Option<Vec<String>>> {
    let mut raw = Vec::new();
    match tree.regular(&dir.join("manifest")) {
        Ok(f) => f.take(MANIFEST_LIMIT + 1).read_to_end(&mut raw)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if raw.len() as u64 > MANIFEST_LIMIT {
        return Err(bad("manifest exceeds 16 MiB: unsupported; no import"));
    }
    let Some(fields) = parse_manifest(&raw) else {
        return Ok(None);
    };
    if !folder.eq_ignore_ascii_case(&upstream_folder(&fields[0])) {
        return Ok(None);
    }
    let mut complete = true;
    for i in 0..fields.len() - 2 {
        match tree.metadata(&dir.join(i.to_string())) {
            Ok(m) => complete &= m.is_file(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => complete = false,
            Err(e) => return Err(e),
        }
    }
    Ok(complete.then_some(fields))
}

fn version(tree: Tree, dir: &Path, fields: Vec<String>) -> io::Result<Save> {
    if fields.iter().any(|s| s.len() > 1 << 20 || s.contains('\0')) {
        return Err(bad("selected manifest has an unsupported field"));
    }
    let path = dir.join("manifest");
    let mut fields = fields.into_iter();
    let name = fields.next().unwrap();
    let mut save = Save {
        name,
        display: fields.next().unwrap(),
        blobs: BTreeMap::new(),
        newest: mtime(&path)?,
        committed: Some(fs::metadata(&path)?.modified()?),
        size: 0,
    };
    for (i, blob) in fields.enumerate() {
        save.add(tree, blob, dir.join(i.to_string()))?;
    }
    Ok(save)
}

fn load(tree: Tree, dir: &Path, folder: &str) -> io::Result<Save> {
    if folder.contains('~') {
        let mut versions = BTreeMap::new();
        for e in fs::read_dir(dir)? {
            let e = e?;
            let file = e.file_name();
            if let Some(n) = file
                .to_str()
                .and_then(|s| s.strip_prefix('v'))
                .and_then(|s| s.parse::<u64>().ok())
            {
                if n != 0
                    && file == format!("v{n}").as_str()
                    && e.file_type()?.is_dir()
                    && tree.directory(&e.path())?
                {
                    versions.insert(n, e.path());
                }
            }
        }
        for (_, v) in versions.into_iter().rev() {
            if let Some(fields) = complete(tree, &v, folder)? {
                return version(tree, &v, fields);
            }
        }
        return Err(bad("no committed version"));
    }
    let mut save = Save {
        name: decode(folder).ok_or_else(|| bad("invalid old container name"))?,
        display: String::new(),
        blobs: BTreeMap::new(),
        newest: mtime(dir)?,
        committed: None,
        size: 0,
    };
    let mut problems = Vec::new();
    for e in fs::read_dir(dir)? {
        let entry = e?;
        let path = entry.path();
        let file = entry.file_name();
        let result = (|| {
            if file == ".display" {
                save.display = String::from_utf8(limited(tree.regular(&path)?, 1 << 20)?)
                    .map_err(|_| bad("invalid display name"))?;
                if save.display.contains('\0') {
                    return Err(bad("NUL in display name"));
                }
                save.newest = save.newest.max(mtime(&path)?);
                Ok(())
            } else {
                let name = file
                    .to_str()
                    .and_then(decode)
                    .ok_or_else(|| bad("not an encoded legacy blob name"))?;
                save.add(tree, name, path.clone())
            }
        })();
        if let Err(e) = result {
            problems.push(format!("{}: {e}", path.display()));
        }
    }
    if !problems.is_empty() {
        return Err(bad(&problems.join("\n")));
    }
    Ok(save)
}

fn source_dirs(
    tree: Tree,
    p: &Path,
    errors: &mut Vec<Record>,
) -> io::Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for e in fs::read_dir(p)? {
        let e = e?;
        let path = e.path();
        let result = tree.directory(&path).and_then(|is_dir| {
            if is_dir {
                let name = e
                    .file_name()
                    .into_string()
                    .map_err(|_| bad("non-UTF8 directory name"))?;
                out.push((name, path.clone()));
            } else if e.file_type()?.is_symlink() {
                return Err(bad("source link does not name a directory"));
            }
            Ok(())
        });
        if let Err(e) = result {
            errors.push(Record {
                label: path.display().to_string(),
                result: Err(e),
            });
        }
    }
    out.sort();
    Ok(out)
}

fn dirs(p: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for e in fs::read_dir(p)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            out.push((
                e.file_name()
                    .into_string()
                    .map_err(|_| bad("non-UTF8 directory name"))?,
                e.path(),
            ));
        }
    }
    out.sort();
    Ok(out)
}

struct Record {
    label: String,
    result: io::Result<(PathBuf, u64)>,
}

#[derive(Default)]
struct Options<'a> {
    native: Option<&'a Path>,
    configs: Vec<&'a str>,
    inspect: bool,
    overwrite: bool,
    deep: bool,
}

fn target_provider(source: &str, opts: &Options, only_source: bool) -> io::Result<PathBuf> {
    let path = |c: &str| provider_path(Path::new(""), Some(c.as_bytes()));
    let is_default = source.eq_ignore_ascii_case("default");
    let checked = |c: &str| {
        let p = path(c);
        if p.file_name().unwrap().len() > 255 {
            Err(bad("escaped configuration name is too long"))
        } else {
            Ok(p)
        }
    };
    let mut choices = opts.configs.iter().copied().filter_map(|c| {
        if is_default {
            if let Some(id) = c.strip_prefix("default=") {
                return Some(id);
            }
            if c == "~none" || (only_source && opts.configs.len() == 1) {
                return Some(c);
            }
        }
        c.eq_ignore_ascii_case(source).then_some(c)
    });
    if let Some(c) = choices.next() {
        if choices.next().is_some() {
            return Err(bad("conflicting native configuration IDs"));
        }
        return checked(if c == "~none" { "" } else { c });
    }
    let need_choice =
        || bad("choose the native configuration ID (--config ID, or ~none for no ID)");
    if is_default {
        return Err(need_choice());
    }
    let candidate = checked(source)?;
    let mut exact = false;
    if let Some(native) = opts.native {
        let user = native.join(format!("{:016X}", crate::xuser::XUID));
        if user.try_exists()? {
            for (folder, _) in dirs(&user)? {
                if super::unescape(&folder)
                    .is_some_and(|id| id.eq_ignore_ascii_case(source.as_bytes()))
                {
                    if candidate.file_name() != Some(folder.as_ref()) {
                        return Err(need_choice());
                    }
                    exact = true;
                }
            }
        }
    }
    if exact || !source.chars().any(|c| c.is_alphabetic()) {
        return Ok(candidate);
    }
    Err(need_choice())
}

// Use payload sizes from the native reader, not the length of the encoded file.
fn projected(provider: &Path, updates: BTreeMap<PathBuf, u64>, overwrite: bool) -> io::Result<u64> {
    fn walk(dir: &Path, prefix: &str, sizes: &mut BTreeMap<PathBuf, u64>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((piece, ext)) = name.to_str().and_then(|n| n.rsplit_once('.')) else {
                continue;
            };
            let text = format!("{prefix}{piece}");
            let path = entry.path();
            if ext == super::LEVEL && entry.file_type()?.is_dir() {
                walk(&path, &text, sizes)?;
            } else if ext == super::SAVED && super::unescape(&text).is_some() {
                let file = File::options()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                    .open(&path)?;
                if !file.metadata()?.is_file() {
                    return Err(bad(&format!(
                        "not a regular native save: {}",
                        path.display()
                    )));
                }
                let c = super::contents_from_file(file)
                    .map_err(|e| bad(&format!("{}: {e}", path.display())))?;
                if super::unescape(&text).as_deref() != Some(c.name.as_bytes()) {
                    return Err(bad("native container name mismatch"));
                }
                sizes.insert(path, c.size());
            }
        }
        Ok(())
    }
    let mut sizes = BTreeMap::new();
    if provider.try_exists()? {
        walk(provider, "", &mut sizes)?;
    }
    for (path, size) in updates {
        if overwrite || !path.try_exists()? {
            sizes.insert(path, size);
        }
    }
    Ok(sizes.values().copied().sum())
}

fn convert(
    id: &str,
    saves: &Path,
    stage: Option<&Path>,
    opts: &Options,
) -> io::Result<Vec<Record>> {
    let saves = saves.canonicalize()?;
    if id.len() != 8
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || saves.file_name().is_none_or(|n| n != "saves")
        || !saves
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n.eq_ignore_ascii_case(id))
    {
        return Err(bad("saves folder does not match the requested title ID"));
    }
    let user = saves.join(format!("{:016X}", crate::xuser::XUID));
    let exclude = if opts.inspect {
        None
    } else {
        opts.native.map(destination_files).transpose()?
    };
    let tree = Tree {
        root: &saves,
        exclude: exclude.as_ref(),
        device: if opts.deep {
            Some(saves.metadata()?.dev())
        } else {
            None
        },
    };
    if !tree.directory(&user)? {
        return Err(bad("not a user directory"));
    }
    if let Some(stage) = stage {
        if stage
            .parent()
            .ok_or_else(|| bad("no staging parent"))?
            .canonicalize()?
            .starts_with(&saves)
        {
            return Err(bad("staging inside source"));
        }
        fs::create_dir(stage)?; // Never accept an existing tree (including symlinks).
    }
    let mut out = Vec::new();
    let mut seen = BTreeMap::new();
    let mut inspected = std::collections::BTreeSet::new();
    let mut updates = BTreeMap::<PathBuf, BTreeMap<PathBuf, u64>>::new();
    let configs = source_dirs(tree, &user, &mut out)?;
    let only_source = configs.len() == 1 && out.is_empty();
    for (config, path) in configs {
        let mut folders = match source_dirs(tree, &path, &mut out) {
            Ok(d) => d,
            Err(e) => {
                out.push(Record {
                    label: config,
                    result: Err(e),
                });
                continue;
            }
        };
        // If migration was interrupted, the committed version supersedes the old folder.
        folders.sort_by_key(|(name, _)| !name.contains('~'));
        for (folder, dir) in folders {
            if folder.ends_with(".gone") {
                continue;
            } // Upstream tombstone, not a save.
            let mut label = format!("{config}/{folder}");
            let result = (|| {
                let config = decode(&config).ok_or_else(|| bad("invalid configuration name"))?;
                let save = load(tree, &dir, &folder)?;
                if !valid_container_name(save.name.as_bytes()) {
                    return Err(bad("invalid container name"));
                }
                label = format!("{config}/{}", save.name);
                if opts.inspect {
                    return Ok(inspected
                        .insert((config, save.name))
                        .then_some((PathBuf::new(), save.newest)));
                }
                let provider = target_provider(&config, opts, only_source)?;
                let rel = container_path(&provider, &save.name);
                if let Some(previous) = seen.get(&rel) {
                    if previous != &config {
                        return Err(bad("source configurations map to the same container"));
                    }
                    return Ok(None);
                }
                let size = if let Some(stage) = stage {
                    save.stage(tree, stage, &rel)?
                } else {
                    save.size
                };
                if let Some(native) = opts.native {
                    updates
                        .entry(native.join(provider))
                        .or_default()
                        .insert(native.join(&rel), size);
                }
                seen.insert(rel.clone(), config);
                Ok(Some((rel, save.newest)))
            })();
            if let Some(result) = result.transpose() {
                out.push(Record { label, result });
            }
        }
    }
    for (provider, changes) in updates {
        let usage = projected(&provider, changes, opts.overwrite)?;
        if usage > QUOTA {
            out.push(Record {
                label: provider.display().to_string(),
                result: Err(bad(&format!(
                    "projected provider usage {usage} exceeds the 256 MiB quota"
                ))),
            });
        }
    }
    Ok(out)
}

/// Private launcher protocol: header then NUL-terminated fields. Names may contain newlines.
pub fn convert_args(args: &[String]) -> io::Result<()> {
    const HEADER: &[u8] = b"larp-import-4\0";
    if args == ["--protocol"] {
        return io::stdout().write_all(HEADER);
    }
    if args.len() < 3 {
        return Err(bad(
            "expected TITLEID SAVES NATIVE [--stage DIR] [--config ID]",
        ));
    }
    let mut opts = Options {
        native: Some(Path::new(&args[2])),
        ..Default::default()
    };
    let mut stage = None;
    let mut rest = args[3..].iter();
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--inspect" => opts.inspect = true,
            "--deep" => opts.deep = true,
            "--overwrite" => opts.overwrite = true,
            "--stage" => stage = Some(Path::new(rest.next().ok_or_else(|| bad("missing stage"))?)),
            "--config" => opts
                .configs
                .push(rest.next().ok_or_else(|| bad("missing config"))?),
            _ => return Err(bad("unknown converter option")),
        }
    }
    let rows = convert(&args[0], Path::new(&args[1]), stage, &opts).unwrap_or_else(|e| {
        vec![Record {
            label: args[1].clone(),
            result: Err(e),
        }]
    });
    let mut out = io::stdout().lock();
    out.write_all(HEADER)?;
    for row in rows {
        match row.result {
            Ok((path, time)) => write!(out, "{}\0{}\0{time}\0\0", row.label, path.display())?,
            Err(e) => write!(out, "{}\0\0{}\0{e}\0", row.label, 0)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xgamesave::{read_blobs, read_contents, Container};

    fn write_v(dir: &Path, v: &str, name: &str, data: &[u8]) {
        let v = dir.join(v);
        fs::create_dir_all(&v).unwrap();
        let mut header = Vec::new();
        for s in [name, "Display ☂", "B.l/ob"] {
            header.extend_from_slice(&(s.len() as u32).to_le_bytes());
            header.extend_from_slice(s.as_bytes());
        }
        fs::write(v.join("manifest"), header).unwrap();
        fs::write(v.join("0"), data).unwrap();
    }

    #[test]
    fn torn_nonregular_blob_and_non_version_links_do_not_hide_current() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("larp-torn-link-{}", std::process::id()));
        write_v(&dir, "v1", "slot", b"keep");
        write_v(&dir, "v2", "slot", b"torn");
        fs::remove_file(dir.join("v2/0")).unwrap();
        symlink(&dir, dir.join("v2/0")).unwrap(); // not a regular file; not a directory traversal
        symlink(dir.join("missing"), dir.join("v3")).unwrap(); // current() enumerates real vN dirs
        let save = load(
            Tree {
                root: &dir,
                exclude: None,
                device: None,
            },
            &dir,
            &upstream_folder("slot"),
        )
        .unwrap();
        assert_eq!(fs::read(&save.blobs["B.l/ob"]).unwrap(), b"keep");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_omissions_are_named_and_abort_the_container() {
        let path = std::env::temp_dir().join(format!("larp-omissions-{}", std::process::id()));
        fs::create_dir_all(path.join("not_a_blob")).unwrap();
        fs::write(path.join("bad.name"), b"x").unwrap();
        let error = load(
            Tree {
                root: &path,
                exclude: None,
                device: None,
            },
            &path,
            "slot",
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("not_a_blob") && error.contains("bad.name"));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn chosen_tree_follows_links_but_scan_reports_links_devices_and_loops() {
        use std::os::unix::fs::symlink;
        let tmp = std::env::temp_dir().join(format!("larp-links-{}", std::process::id()));
        let src = tmp.join("ABCD1234/saves");
        let user = src.join("0009000000000001");
        let config = tmp.join("config");
        let old = tmp.join("old");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&user).unwrap();
        symlink(&config, user.join("123")).unwrap();
        symlink(&old, config.join("slot")).unwrap();
        fs::write(tmp.join("payload"), b"text").unwrap();
        for name in [".display", "blob"] {
            symlink(tmp.join("payload"), old.join(name)).unwrap();
        }
        symlink(&user, user.join("loop")).unwrap();
        let opts = Options::default();
        let rows = convert("ABCD1234", &src, Some(&tmp.join("stage")), &opts).unwrap();
        assert_eq!(rows.iter().filter(|r| r.result.is_ok()).count(), 1);
        assert!(rows.iter().any(|r| {
            r.result
                .as_ref()
                .is_err_and(|e| e.to_string().contains("loop"))
        }));
        let rows = convert("ABCD1234", &src, None, &Options { deep: true, ..opts }).unwrap();
        assert_eq!(rows.iter().filter(|r| r.result.is_err()).count(), 2);
        assert!(Tree {
            root: &src,
            exclude: None,
            device: Some(user.metadata().unwrap().dev() + 1)
        }
        .metadata(&user)
        .is_err());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn opened_source_is_checked_by_inode_not_spelling() {
        let tmp = std::env::temp_dir().join(format!("larp-inode-{}", std::process::id()));
        let native = tmp.join("native/provider");
        fs::create_dir_all(&native).unwrap();
        fs::write(native.join("slot"), b"old").unwrap();
        fs::hard_link(native.join("slot"), tmp.join("alias")).unwrap();
        std::os::unix::fs::symlink(tmp.join("alias"), tmp.join("blob")).unwrap();
        let ids = destination_files(&tmp.join("native")).unwrap();
        let tree = Tree {
            root: &tmp,
            exclude: Some(&ids),
            device: None,
        };
        assert!(tree
            .regular(&tmp.join("blob"))
            .unwrap_err()
            .to_string()
            .contains("inside destination title"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn quota_counts_kept_skipped_and_replaced_payloads_once() {
        let tmp = std::env::temp_dir().join(format!("larp-quota-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let path = container_path(&tmp, "slot");
        commit(
            &tmp,
            &path,
            "slot",
            "",
            &[(b"x", Source::New(b"12345"))],
            None,
        )
        .unwrap();
        let changes = BTreeMap::from([(path, 3), (tmp.join("new.sav"), QUOTA - 4)]);
        assert_eq!(projected(&tmp, changes.clone(), false).unwrap(), QUOTA + 1);
        assert_eq!(projected(&tmp, changes, true).unwrap(), QUOTA - 1);
        fs::write(tmp.join("broken.sav"), b"broken").unwrap();
        assert!(projected(&tmp, BTreeMap::new(), false).is_err());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn ambiguous_config_requires_choice_or_known_provider() {
        let tmp = std::env::temp_dir().join(format!("larp-config-{}", std::process::id()));
        let mut opts = Options {
            native: Some(&tmp),
            ..Default::default()
        };
        assert!(target_provider("default", &opts, false).is_err());
        assert!(target_provider(&"A".repeat(128), &opts, false)
            .unwrap_err()
            .to_string()
            .contains("too long"));
        opts.configs.push("default");
        assert!(target_provider("DEFAULT", &opts, false)
            .unwrap()
            .ends_with("default"));
        opts.configs.clear();
        let id = "ABcd0123-1234-1234-1234-123456789abc";
        let provider = provider_path(Path::new(""), Some(id.as_bytes()));
        fs::create_dir_all(tmp.join(&provider)).unwrap();
        assert!(target_provider("default", &opts, false).is_err());
        fs::create_dir_all(tmp.join(provider.parent().unwrap()).join("~none")).unwrap();
        assert!(target_provider("default", &opts, false).is_err());
        assert_eq!(target_provider(id, &opts, false).unwrap(), provider);
        assert!(target_provider(&id.to_uppercase(), &opts, false).is_err());
        opts.configs = vec![id];
        assert_eq!(
            target_provider(&id.to_uppercase(), &opts, false).unwrap(),
            provider
        );
        assert_eq!(target_provider("default", &opts, true).unwrap(), provider);
        assert!(target_provider("default", &opts, false).is_err());
        let mapping = format!("default={id}");
        opts.configs = vec![&mapping, "Other"];
        assert_eq!(target_provider("default", &opts, false).unwrap(), provider);
        opts.configs = vec!["~none", "MyId", "OtHer"];
        for (src, native) in [("DEFAULT", ""), ("myid", "MyId"), ("other", "OtHer")] {
            assert_eq!(
                target_provider(src, &opts, false).unwrap(),
                provider_path(Path::new(""), Some(native.as_bytes()))
            );
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn complete_unsupported_version_never_falls_back() {
        let dir = std::env::temp_dir().join(format!("larp-current-{}", std::process::id()));
        write_v(&dir, "v1", "slot", b"old");
        write_v(&dir, "v2", "slot", b"new");
        let header = ["slot", &"x".repeat((1 << 20) + 1), "blob"]
            .into_iter()
            .flat_map(|s| (s.len() as u32).to_le_bytes().into_iter().chain(s.bytes()))
            .collect::<Vec<_>>();
        fs::write(dir.join("v2/manifest"), header).unwrap();
        assert!(load(
            Tree {
                root: &dir,
                exclude: None,
                device: None
            },
            &dir,
            &upstream_folder("slot")
        )
        .err()
        .unwrap()
        .to_string()
        .contains("unsupported"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_manifest_never_selects_previous_checkpoint() {
        let dir = std::env::temp_dir().join(format!("larp-manifest-limit-{}", std::process::id()));
        write_v(&dir, "v1", "slot", b"old");
        write_v(&dir, "v2", "slot", b"new");
        File::create(dir.join("v2/manifest"))
            .unwrap()
            .set_len(MANIFEST_LIMIT + 1)
            .unwrap();
        let error = load(
            Tree {
                root: &dir,
                device: None,
                exclude: None,
            },
            &dir,
            &upstream_folder("slot"),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("unsupported; no import"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_and_new_round_trip_through_native_reader() {
        let tmp = std::env::temp_dir().join(format!("larp-save-round-trip-{}", std::process::id()));
        let src = tmp.join("ABCD1234/saves");
        let user = src.join("0009000000000001");
        let old = user.join("default/Old%2ESlot");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(".display"), "Exact Old Name").unwrap();
        fs::write(old.join("Blob%2FOne"), [255, 0, 9]).unwrap();
        let name = format!("Dir/{}.sav", "A".repeat(112));
        // Precomputed independently from the manifest name. An upper-case name also
        // forces the destination to split its escaped path into multiple components.
        let folder = format!("Dir%2F{}~7ff5d9a51fd0c1b5", "A".repeat(94));
        let dir = user.join("Sc%2EId").join(folder);
        write_v(&dir, "v1", &name, b"older");
        write_v(&dir, "v12", &name, b"newest complete");
        write_v(&dir, "v13", &name, b"torn");
        fs::remove_file(dir.join("v13/0")).unwrap();
        write_v(&dir, "v14.new", &name, b"uncommitted");
        fn snapshot(p: &Path) -> Vec<(PathBuf, Vec<u8>)> {
            let mut out = Vec::new();
            for e in fs::read_dir(p).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    out.push((p.clone(), vec![]));
                    out.extend(snapshot(&p));
                } else {
                    out.push((p.clone(), fs::read(p).unwrap()));
                }
            }
            out.sort();
            out
        }
        let time = UNIX_EPOCH + std::time::Duration::new(1_234_567, 333);
        File::open(dir.join("v12/manifest"))
            .unwrap()
            .set_modified(time)
            .unwrap();
        let before = snapshot(&src);
        let stage = tmp.join("staged");
        let native = tmp.join("native");
        for config in ["Sc.Id", ""] {
            fs::create_dir_all(provider_path(&native, Some(config.as_bytes()))).unwrap();
        }
        let opts = Options {
            configs: vec!["~none"],
            native: Some(&native),
            ..Default::default()
        };
        assert!(convert("DEADBEEF", &src, Some(&stage), &opts).is_err());
        let inspection = convert(
            "ABCD1234",
            &src,
            None,
            &Options {
                inspect: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(inspection.len(), 2);
        assert!(inspection.iter().all(|r| r.result.is_ok()));
        assert!(inspection
            .iter()
            .any(|r| r.result.as_ref().unwrap().1 == 1_234_567));
        let plan = convert("ABCD1234", &src, None, &opts).unwrap();
        assert_eq!(plan.len(), 2);
        assert!(!stage.exists());
        let rows = convert("abcd1234", &src, Some(&stage), &opts).unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            let (rel, _) = row.result.unwrap();
            let path = stage.join(&rel);
            let contents = read_contents(&path).unwrap().unwrap();
            let old = contents.name == "Old.Slot";
            if !old {
                assert_eq!(path.metadata().unwrap().modified().unwrap(), time);
            }
            assert_eq!(contents.name, if old { "Old.Slot" } else { &name });
            assert_eq!(
                contents.display,
                if old { "Exact Old Name" } else { "Display ☂" }
            );
            assert_eq!(
                contents.blobs[0].name,
                if old { &b"Blob/One"[..] } else { b"B.l/ob" }
            );
            assert!(rel.starts_with(if old {
                "0009000000000001/~none"
            } else {
                "0009000000000001/^sc%2E^id"
            }));
            let c = Container {
                name: contents.name,
                root: stage.clone(),
                path,
            };
            let blobs = read_blobs(&c, None).unwrap();
            assert_eq!(blobs.len(), 1);
            assert_eq!(
                blobs[0].1,
                if old {
                    &[255, 0, 9][..]
                } else {
                    b"newest complete"
                }
            );
        }
        assert_eq!(snapshot(&src), before);
        fs::remove_dir_all(tmp).unwrap();
    }
}
