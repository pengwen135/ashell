//! A selection is a chain of identities rooted in the native dialog/drop.
//! No path from the manifest or a transfer request is used for local opens.
use super::super::{files::Drive, storage};
use super::{Kind, Result, CHANGED, FOLDER, QUOTA, READ, UNSAFE};
use std::{fs::File, path::PathBuf, time::SystemTime};

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    volume: u64,
    number: u64,
    change: (i64, i64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) struct Node {
    identity: Identity,
    pub(in super::super) directory: bool,
    pub(in super::super) modified: SystemTime,
    pub(in super::super) size: u64,
}

impl Node {
    pub(in super::super) fn read(file: &File) -> Result<Self> {
        let meta = file.metadata().map_err(|_| READ)?;
        if !storage::ordinary(&meta) || !(meta.is_dir() || meta.is_file()) {
            return Err(UNSAFE);
        }
        let identity = platform::identity(file, &meta)?;
        let size = if meta.is_dir() { 0 } else { meta.len() };
        Ok(Self {
            identity,
            directory: meta.is_dir(),
            modified: meta.modified().map_err(|_| READ)?,
            size,
        })
    }

    pub(in super::super) fn same_object(&self, other: &Self) -> bool {
        self.directory == other.directory
            && self.identity.volume == other.identity.volume
            && self.identity.number == other.identity.number
    }

    pub(in super::super) fn volume(&self) -> u64 {
        self.identity.volume
    }
}

// Keep the platform primitives private to this walker. Mapping independently
// checks the mount, actual spelling and every retained object in its chain.
pub(in super::super) fn mapping_root(text: &str) -> Result<(File, &str, &str)> {
    let (root, rest) = platform::split(text)?;
    Ok((platform::root(root)?, root, rest))
}

#[cfg(not(target_os = "linux"))]
pub(in super::super) fn mapping_child(
    parent: &File,
    name: &str,
    list: bool,
    read: bool,
) -> Result<File> {
    safe(name)?;
    let mode = if list {
        Access::List
    } else if read {
        Access::Read
    } else {
        #[cfg(windows)]
        let pin = Access::Pin;
        #[cfg(not(windows))]
        let pin = Access::Inspect;
        pin
    };
    platform::child(parent, name, mode)
}

pub(in super::super) fn mapping_names(
    dir: &File,
    max: usize,
    allow: &mut dyn FnMut() -> bool,
) -> Result<Vec<String>> {
    platform::names_checked(dir, max, allow)
}

#[derive(Clone)]
pub(in super::super) struct Source {
    root: String,
    // Entries before 'selected' are ancestors outside the granted subtree.
    // Unrelated sibling updates there must not invalidate a selection.
    chain: Vec<(String, Node)>,
    selected: usize,
    pub(in super::super) relative: String,
}

// Reuse the no-follow walker for the private clipboard staging parent.
#[cfg(windows)]
pub(in super::super) fn clipboard_parent(path: &std::path::Path) -> Result<Vec<File>> {
    let (root, rest) = platform::split(path.to_str().ok_or(UNSAFE)?)?;
    let mut pins = vec![platform::root(root)?];
    for name in rest.split('\\') {
        safe(name)?;
        if pins.len() > 128 {
            return Err(UNSAFE);
        }
        let parent = platform::child(pins.last().unwrap(), name, Access::Inspect)?;
        if !Node::read(&parent)?.directory {
            return Err(UNSAFE);
        }
        pins.push(parent);
    }
    Ok(pins)
}

fn safe(name: &str) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    if !storage::component(name)
        || lower == "rdp-leases"
        || [".lnk", ".url", ".webloc"]
            .iter()
            .any(|ext| lower.ends_with(*ext))
        || ["ashell-rdp-", "ashell-helper-"].iter().any(|prefix| {
            lower
                .strip_prefix(*prefix)
                .is_some_and(|tail| tail.len() == 24)
        })
    {
        return Err(UNSAFE);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Access {
    #[cfg(windows)]
    Pin,
    Inspect,
    List,
    Read,
}

impl Source {
    #[cfg(windows)]
    pub(in super::super) fn clipboard(path: PathBuf) -> Result<Self> {
        Self::select(path, Kind::Files)
    }

    fn select(path: PathBuf, kind: Kind) -> Result<Self> {
        let text = path.to_str().ok_or(UNSAFE)?;
        let (root, rest) = platform::split(text)?;
        let mut current = platform::root(root)?;
        let mut chain = vec![(String::new(), Node::read(&current)?)];
        for name in rest.split(std::path::MAIN_SEPARATOR) {
            safe(name)?;
            if chain.len() > 128 || !chain.last().unwrap().1.directory {
                return Err(UNSAFE);
            }
            current = platform::child(&current, name, Access::Inspect)?;
            chain.push((name.to_owned(), Node::read(&current)?));
        }
        let selected = chain.len() - 1;
        let (name, node) = &chain[selected];
        if selected == 0
            || (kind == Kind::Files && node.directory)
            || (kind == Kind::Folder && !node.directory)
        {
            return Err(UNSAFE);
        }
        Ok(Self {
            root: root.into(),
            selected,
            relative: name.clone(),
            chain,
        })
    }

    pub(in super::super) fn size(&self) -> u64 {
        self.node().size
    }
    pub(super) fn name(&self) -> &str {
        &self.chain.last().unwrap().0
    }
    fn node(&self) -> Node {
        self.chain.last().unwrap().1
    }

    fn reopen(&self, access: Access) -> Result<File> {
        let mut file = platform::root(&self.root).map_err(recheck)?;
        for (i, (name, expected)) in self.chain.iter().enumerate() {
            if i != 0 {
                let mode = if i + 1 == self.chain.len() {
                    access
                } else {
                    Access::Inspect
                };
                file = platform::child(&file, name, mode).map_err(recheck)?;
            }
            let actual = Node::read(&file).map_err(recheck)?;
            if !actual.same_object(expected) || (i >= self.selected && actual != *expected) {
                return Err(CHANGED);
            }
        }
        Ok(file)
    }

    pub(in super::super) fn reader(&self) -> Result<File> {
        if self.node().directory {
            return Err(UNSAFE);
        }
        self.reopen(Access::Read)
    }

    pub(in super::super) fn verify_handle(&self, file: &File) -> Result<()> {
        if Node::read(file).map_err(recheck)? != self.node() {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(in super::super) fn verify(&self, file: &File) -> Result<()> {
        self.verify_handle(file)?;
        self.reopen(Access::Inspect)?;
        self.verify_handle(file)
    }
}

fn recheck(code: &'static str) -> &'static str {
    if code == UNSAFE {
        CHANGED
    } else {
        code
    }
}

pub(super) fn bounded(paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Err(UNSAFE);
    }
    if paths.len() > Drive::upload_limits().0 {
        return Err(QUOTA);
    }
    let mut bytes = 0;
    for path in paths {
        let text = path.to_str().ok_or(UNSAFE)?;
        if text.len() > 4096 {
            return Err(UNSAFE);
        }
        bytes += text.len();
        if bytes > 512 * 1024 {
            return Err(QUOTA);
        }
    }
    Ok(())
}

pub(super) fn select(
    paths: Vec<PathBuf>,
    kind: Kind,
    check: impl Fn() -> Result<()>,
) -> Result<Vec<Source>> {
    bounded(&paths)?;
    if kind == Kind::Folder && paths.len() != 1 {
        return Err(UNSAFE);
    }
    paths
        .into_iter()
        .map(|path| {
            check()?;
            Source::select(path, kind)
        })
        .collect()
}

struct Scan<F> {
    check: F,
    files: Vec<Source>,
    directories: usize,
    total: u64,
}

impl<F: Fn() -> Result<()>> Scan<F> {
    fn walk(&mut self, source: Source) -> Result<()> {
        (self.check)()?;
        let (limit, max_file, max_bytes) = Drive::upload_limits();
        if !source.node().directory {
            if self.files.len() >= limit || source.size() > max_file {
                return Err(QUOTA);
            }
            self.total += source.size();
            if self.total > max_bytes {
                return Err(QUOTA);
            }
            source.reopen(Access::Inspect)?;
            self.files.push(source);
            return Ok(());
        }
        self.directories += 1;
        if self.directories > limit {
            return Err(QUOTA);
        }
        let dir = source.reopen(Access::List)?;
        let mut names = platform::names(&dir, 2 * limit - self.directories - self.files.len())?;
        if names.is_empty() {
            return Err(FOLDER);
        }
        names.sort_unstable();
        for name in names {
            (self.check)()?;
            safe(&name)?;
            let relative = format!("{}/{}", source.relative, name);
            if !storage::relative(&relative, &name) {
                return Err(UNSAFE);
            }
            let file = platform::child(&dir, &name, Access::Inspect)?;
            let node = Node::read(&file)?;
            if node.identity.volume != source.node().identity.volume {
                return Err(UNSAFE);
            }
            let mut child = source.clone();
            child.relative = relative;
            child.chain.push((name, node));
            self.walk(child)?;
        }
        source.verify(&dir)
    }
}

pub(super) fn scan(roots: Vec<Source>, check: impl Fn() -> Result<()>) -> Result<Vec<Source>> {
    let mut scan = Scan {
        check,
        files: Vec::new(),
        directories: 0,
        total: 0,
    };
    for root in roots {
        scan.walk(root)?;
    }
    for file in &scan.files {
        (scan.check)()?;
        file.reopen(Access::Inspect)?;
    }
    Ok(scan.files)
}
