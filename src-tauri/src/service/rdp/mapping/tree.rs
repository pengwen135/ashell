//! Synchronous, worker-only directory view. A handle owns its whole chain
//! below the grant. Never interpret a remote component as a native path.
use super::{platform, Action, Request};
use crate::service::rdp::{
    storage,
    upload::{
        self,
        source::{self, Node},
    },
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, MAIN_SEPARATOR},
    sync::Arc,
    time::UNIX_EPOCH,
};

mod write;
const BYTES: u64 = 4 << 30;
const ENTRIES: usize = 65536;
const HANDLES: usize = 128;
const PINS: usize = 512;

#[cfg(test)]
#[path = "../tests/mapping/tree.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    Denied,
    Conflict,
    Unconfirmed,
    NotFound,
    Changed,
    Limit,
    Io,
    End,
}
pub(super) type Result<T> = std::result::Result<T, Error>;
impl Error {
    fn status(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Conflict => "conflict",
            Self::Unconfirmed => "unconfirmed",
            Self::NotFound => "notFound",
            Self::Changed => "changed",
            Self::Limit => "limit",
            Self::Io => "io",
            Self::End => "end",
        }
    }
}

pub(super) fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 |
        0x8e2 | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f |
        0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f |
        0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f)
}

pub(super) fn safe(name: &str) -> bool {
    if !storage::component(name) || name.trim() != name || name.chars().any(invisible) {
        return false;
    }
    let lower = name.to_lowercase();
    !matches!(
        lower.as_str(),
        "device"
            | "globalroot"
            | "dosdevices"
            | "pipe"
            | "mailslot"
            | "rdp-leases"
            | ".file"
            | "cloudstorage"
            | "mobile documents"
    ) && !["volume{", "ashell-rdp-", "ashell-helper-", ".ashell"]
        .iter()
        .any(|p| lower.starts_with(p))
        && ![
            ".lnk",
            ".url",
            ".webloc",
            ".scf",
            ".website",
            ".library-ms",
            ".search-ms",
            ".appref-ms",
            ".desktop",
            ".directory",
        ]
        .iter()
        .any(|s| lower.ends_with(s))
}

fn valid(parts: &[String]) -> bool {
    let sep = parts.len().saturating_sub(1);
    parts.len() <= 32
        && parts.iter().all(|p| safe(p))
        && parts.iter().map(String::len).sum::<usize>() + sep <= 4096
        && parts
            .iter()
            .map(|p| p.encode_utf16().count())
            .sum::<usize>()
            + sep
            <= 2048
}

struct Pin {
    file: File,
    name: String,
    path: String,
    node: Node,
}
impl Pin {
    fn child(&self, name: &str, below: bool) -> Result<Self> {
        if !self.node.directory || !safe(name) {
            return Err(Error::Denied);
        }
        let file = platform::child(&self.file, name, below, false, false)?;
        let path = format!(
            "{}{MAIN_SEPARATOR}{name}",
            self.path.trim_end_matches(MAIN_SEPARATOR)
        );
        let node = Node::read(&file).map_err(|_| Error::Denied)?;
        if below && node.volume() != self.node.volume() {
            return Err(Error::Denied);
        }
        platform::check(&file, &path)?;
        Ok(Self {
            file,
            path,
            name: name.into(),
            node,
        })
    }

    fn verify(&self, parent: &Pin, below: bool) -> Result<()> {
        // A share mask alone is not evidence that the original name still
        // denotes our handle (e.g. POSIX replacement on Windows).
        #[cfg(windows)]
        platform::check(&self.file, &self.path).map_err(|_| Error::Changed)?;
        let now = parent
            .child(&self.name, below)
            .map_err(|_| Error::Changed)?;
        let held = Node::read(&self.file).map_err(|_| Error::Changed)?;
        if !now.node.same_object(&self.node)
            || !held.same_object(&self.node)
            || (below && (held != self.node || now.node != self.node))
        {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn access(&self, parent: &Pin, below: bool) -> Result<File> {
        let file = platform::child(
            &parent.file,
            &self.name,
            below,
            self.node.directory,
            !self.node.directory,
        )?;
        platform::check(&file, &self.path)?;
        if Node::read(&file).ok() != Some(self.node) {
            return Err(Error::Changed);
        }
        Ok(file)
    }
}

pub(super) struct Root {
    pub(super) creates: bool,
    pins: Vec<Pin>,
}
impl Root {
    pub(super) fn select(path: &Path) -> Result<Self> {
        let text = path
            .to_str()
            .filter(|s| s.len() <= 4096)
            .ok_or(Error::Denied)?;
        let (file, root, rest) = source::mapping_root(text).map_err(|_| Error::Denied)?;
        if rest.is_empty()
            || matches!(
                rest.split(MAIN_SEPARATOR).next(),
                Some("net" | "Network" | "proc" | "sys" | "dev")
            )
        {
            return Err(Error::Denied);
        }
        let node = Node::read(&file).map_err(|_| Error::Denied)?;
        let mut pins = vec![Pin {
            file,
            name: String::new(),
            path: root.into(),
            node,
        }];
        for name in rest.split(MAIN_SEPARATOR) {
            if pins.len() > 64 {
                return Err(Error::Limit);
            }
            let next = pins.last().unwrap().child(name, false)?;
            if !next.node.directory {
                return Err(Error::Denied);
            }
            pins.push(next);
        }
        let selection = Self {
            pins,
            creates: false,
        };
        selection.verify()?;
        selection
            .leaf()
            .access(&selection.pins[selection.pins.len() - 2], false)?;
        Ok(selection)
    }
    fn leaf(&self) -> &Pin {
        self.pins.last().unwrap()
    }
    pub(super) fn path(&self) -> &str {
        &self.leaf().path
    }
    pub(super) fn verify(&self) -> Result<()> {
        let (current, _, _) = source::mapping_root(self.path()).map_err(|_| Error::Changed)?;
        if !Node::read(&current)
            .map_err(|_| Error::Changed)?
            .same_object(&self.pins[0].node)
        {
            return Err(Error::Changed);
        }
        for pair in self.pins.windows(2) {
            pair[1].verify(&pair[0], false)?;
        }
        Ok(())
    }
}

fn metadata(node: Node) -> Result<Value> {
    let time = node
        .modified
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Denied)?
        .as_millis();
    if node.size > BYTES || time > 253402300799999 {
        return Err(Error::Limit);
    }
    Ok(json!({"directory":node.directory,"size":node.size,"modifiedMs":time as u64}))
}

struct Handle {
    chain: Vec<Pin>,
    node: Node,
    readable: bool,
    scan: Option<(String, std::vec::IntoIter<String>)>,
}
impl Handle {
    fn leaf<'a>(&'a self, root: &'a Root) -> &'a Pin {
        self.chain.last().unwrap_or_else(|| root.leaf())
    }
    fn verify(&self, root: &Root) -> Result<()> {
        root.verify()?;
        let mut parent = root.leaf();
        for pin in &self.chain {
            pin.verify(parent, true)?;
            parent = pin;
        }
        if Node::read(&parent.file).ok() != Some(self.node) {
            return Err(Error::Changed);
        }
        Ok(())
    }
    fn access(&self, root: &Root) -> Result<File> {
        let leaf = self.leaf(root);
        let parent = match self.chain.len() {
            0 => &root.pins[root.pins.len() - 2],
            1 => root.leaf(),
            n => &self.chain[n - 2],
        };
        // A directory may have changed between choosing and opening the root.
        let file = if self.chain.is_empty() {
            platform::child(&parent.file, &leaf.name, false, true, false)?
        } else {
            leaf.access(parent, true)?
        };
        if Node::read(&file).ok() != Some(self.node) {
            return Err(Error::Changed);
        }
        Ok(file)
    }
    fn list(
        &mut self,
        root: &Root,
        remaining: &mut usize,
        restart: bool,
        pattern: &str,
        active: &dyn Fn() -> bool,
    ) -> Result<(Pin, Value)> {
        if !self.readable || !self.node.directory || (pattern != "*" && !safe(pattern)) {
            return Err(Error::Denied);
        }
        if restart {
            self.scan = None;
            let file = self.access(root)?;
            // Charge entries as observed, including aborted or invalid scans.
            if *remaining == 0 {
                return Err(Error::Limit);
            }
            let names = source::mapping_names(&file, *remaining, &mut || {
                if !active() || *remaining == 0 {
                    return false;
                }
                *remaining -= 1;
                true
            })
            .map_err(|e| {
                if e == upload::QUOTA {
                    Error::Limit
                } else {
                    Error::Io
                }
            })?;
            self.scan = Some((pattern.into(), names.into_iter()));
        }
        loop {
            if !active() {
                return Err(Error::Denied);
            }
            let (filter, iter) = self.scan.as_mut().ok_or(Error::Denied)?;
            if filter != pattern {
                return Err(Error::Denied);
            }
            let Some(name) = iter.next() else {
                self.scan = None;
                return Err(Error::End);
            };
            if !safe(&name) || (pattern != "*" && name != pattern) {
                continue;
            }
            // Never disclose even the name of a rejected object.
            let entry = match self.leaf(root).child(&name, true) {
                Ok(pin) => pin,
                Err(Error::Denied) => continue,
                Err(e) => return Err(e),
            };
            let Ok(mut item) = metadata(entry.node) else {
                continue;
            };
            entry.verify(self.leaf(root), true)?;
            item["name"] = name.into();
            return Ok((entry, item));
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) struct Scratch {
    dir: File,
    _lease: crate::service::rdp::cleanup::LeasedDir,
}
#[cfg(target_os = "macos")]
impl Scratch {
    pub(super) fn new(db: &Path, root: &Root) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        // Never give this lease to the child or resolve it again per write.
        let lease = crate::service::rdp::cleanup::LeasedDir::scratch(db)?;
        let dir = storage::open_dir(lease.path())?;
        if dir.metadata()?.dev() != root.leaf().node.volume() {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        Ok(Self { dir, _lease: lease })
    }
}

pub(super) struct Tree {
    root: Arc<Root>,
    handles: HashMap<u32, Handle>,
    listed: Option<Pin>,
    remaining: usize,
    bytes: u64,
    writes: write::Writes,
    #[cfg(target_os = "macos")]
    pub(super) scratch: Option<Scratch>,
}

impl Tree {
    pub(super) fn new(root: Arc<Root>) -> Self {
        Self {
            root,
            handles: HashMap::new(),
            listed: None,
            remaining: ENTRIES,
            bytes: 0,
            writes: write::Writes::new(),
            #[cfg(target_os = "macos")]
            scratch: None,
        }
    }

    pub(super) fn writer_wait(&self) -> Option<std::time::Duration> {
        self.writes.wait()
    }
    pub(super) fn expire(&mut self) {
        self.writes.expire()
    }

    fn operate(&mut self, id: u32, op: &Action, active: &dyn Fn() -> bool) -> Result<Value> {
        self.expire();
        if self.writes.has(id)
            || matches!(
                op,
                Action::Create { .. }
                    | Action::Write { .. }
                    | Action::Allocate { .. }
                    | Action::Expect { .. }
                    | Action::Abort {}
                    | Action::Finish { .. }
            )
        {
            return self.mutate(id, op, active);
        }
        if !active() {
            return Err(Error::Denied);
        }
        if let Action::Open {
            components,
            kind,
            readable,
        } = op
        {
            if !valid(components) || self.handles.contains_key(&id) {
                return Err(Error::Denied);
            }
            if self.handles.len() + self.writes.len() >= HANDLES
                || self.handles.values().map(|h| h.chain.len()).sum::<usize>()
                    + components.len()
                    + self.writes.pins()
                    > PINS
            {
                return Err(Error::Limit);
            }
            self.root.verify()?;
            let mut chain: Vec<Pin> = Vec::new();
            for name in components {
                if !active() {
                    return Err(Error::Denied);
                }
                let parent = chain.last().unwrap_or_else(|| self.root.leaf());
                chain.push(parent.child(name, true)?);
            }
            let node = Node::read(&chain.last().unwrap_or_else(|| self.root.leaf()).file)
                .map_err(|_| Error::Changed)?;
            match kind.as_str() {
                "any" => {}
                "directory" if node.directory => {}
                "file" if !node.directory => {}
                _ => return Err(Error::Denied),
            }
            let data = metadata(node)?;
            let handle = Handle {
                node,
                chain,
                readable: *readable,
                scan: None,
            };
            if *readable {
                if !active() {
                    return Err(Error::Denied);
                }
                handle.access(&self.root)?;
            }
            handle.verify(&self.root)?;
            self.handles.insert(id, handle);
            return Ok(data);
        }
        if matches!(op, Action::Close {}) {
            return self
                .handles
                .remove(&id)
                .map(|_| json!({}))
                .ok_or(Error::Changed);
        }
        let h = self.handles.get_mut(&id).ok_or(Error::Changed)?;
        h.verify(&self.root)?;
        let output = match op {
            Action::Stat {} => metadata(h.node),
            Action::Read { offset, length } => {
                let len = u64::from(*length);
                if !h.readable
                    || h.node.directory
                    || (len == 0 && *offset != h.node.size)
                    || *offset > h.node.size
                    || len > h.node.size - *offset
                {
                    return Err(Error::Denied);
                }
                if len > 65536 || self.bytes + len > BYTES {
                    return Err(Error::Limit);
                }
                let mut file = h.access(&self.root)?;
                if !active() {
                    return Err(Error::Denied);
                }
                let mut bytes = vec![0; *length as usize];
                let read = file
                    .seek(SeekFrom::Start(*offset))
                    .and_then(|_| file.read_exact(&mut bytes));
                if Node::read(&file).ok() != Some(h.node) {
                    return Err(Error::Changed);
                }
                read.map_err(|_| Error::Io)?;
                self.bytes += len;
                Ok(json!({"data":STANDARD.encode(bytes)}))
            }
            Action::List { restart, pattern } => {
                let (pin, item) =
                    h.list(&self.root, &mut self.remaining, *restart, pattern, active)?;
                self.listed = Some(pin);
                Ok(item)
            }
            _ => Err(Error::Denied),
        };
        h.verify(&self.root)?;
        output
    }

    pub(super) fn answer(&mut self, q: &Request, active: impl Fn() -> bool) -> Value {
        self.listed = None;
        let (status, mut p) = match self.operate(q.handle, &q.action, &active) {
            Ok(data) => ("ok", data),
            Err(e) => {
                if !matches!(e, Error::End | Error::NotFound) {
                    log::trace!("RDP AShellDir op={} status={}", q.action.name(), e.status());
                }
                if e == Error::Changed {
                    self.handles.remove(&q.handle);
                }
                (e.status(), json!({}))
            }
        };
        p["epoch"] = q.epoch.into();
        p["requestId"] = q.id.into();
        p["op"] = q.action.name().into();
        p["handle"] = q.handle.into();
        p["status"] = status.into();
        json!({"type":"directoryMappingResult","payload":p})
    }

    // Called on the worker again once the writer has drained higher priority
    // traffic. Do not reread data or advance the enumeration a second time.
    pub(super) fn recheck(&mut self, mut result: Value) -> Value {
        let p = &mut result["payload"];
        let id = p["handle"].as_u64().unwrap() as u32;
        self.expire();
        let valid = if self.writes.has(id)
            || matches!(
                p["op"].as_str(),
                Some("create" | "write" | "allocate" | "expect")
            ) {
            self.writes.recheck(id, &self.root)
        } else {
            self.handles.get(&id).is_some_and(|h| {
                h.verify(&self.root).is_ok()
                    && self
                        .listed
                        .as_ref()
                        .is_none_or(|pin| pin.verify(h.leaf(&self.root), true).is_ok())
            })
        };
        if !valid {
            self.handles.remove(&id);
            self.listed = None;
            *p = json!({"epoch":p["epoch"],"requestId":p["requestId"],"handle":id,
                "op":p["op"],"status":"changed"});
        }
        result
    }
}
