//! No pathname is ever opened for writing. Only a fresh private stage
//! can become visible, and only in the held parent on an admitted finish.
use super::*;
use crate::service::rdp::{
    files,
    save::{self, MappedFile},
};
use std::{
    io::Write,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "../../tests/mapping/write.rs"]
mod tests;

const IDLE: Duration = Duration::from_secs(60);
const LIFETIME: Duration = Duration::from_secs(15 * 60);

struct Pending {
    chain: Vec<Pin>,
    stage: MappedFile,
    allocation: Option<u64>,
    expected: Option<u64>,
    written: u64,
    idle: Instant,
    end: Instant,
}
impl Pending {
    fn live(&self) -> bool {
        Instant::now() < self.idle.min(self.end)
    }
    fn verify(&self, root: &Root) -> Result<()> {
        if !self.live() {
            return Err(Error::Changed);
        }
        verify_chain(root, &self.chain)
    }
}

// A Windows scratch entry changes directory timestamps. Verify the held
// identity, actual spelling, mount and live type, never timestamps alone.
fn verify_chain(root: &Root, chain: &[Pin]) -> Result<()> {
    if !root.creates {
        return Err(Error::Denied);
    }
    root.verify()?;
    let mut parent = root.leaf();
    for pin in chain {
        let now = parent.child(&pin.name, true).map_err(|_| Error::Changed)?;
        let held = Node::read(&pin.file).map_err(|_| Error::Changed)?;
        if !held.directory || !held.same_object(&pin.node) || !now.node.same_object(&pin.node) {
            return Err(Error::Changed);
        }
        platform::check(&pin.file, &pin.path)?;
        parent = pin;
    }
    Ok(())
}

fn publication(code: &str) -> Error {
    match code {
        save::CHANGED => Error::Conflict,
        save::UNCONFIRMED => Error::Unconfirmed,
        save::CANCELED | save::UNSAFE => Error::Denied,
        _ => Error::Io,
    }
}

pub(super) struct Writes {
    pending: HashMap<u32, Pending>,
    file: u64,
    remaining: u64,
    count: u64,
}
impl Writes {
    pub(super) fn new() -> Self {
        let limits = files::limits();
        Self {
            pending: HashMap::new(),
            file: limits["fileBytes"]
                .as_u64()
                .unwrap_or_default()
                .min(256 << 20),
            remaining: limits["sessionBytes"]
                .as_u64()
                .unwrap_or_default()
                .min(1 << 30),
            count: limits["fileCount"].as_u64().unwrap_or_default().min(512),
        }
    }
    pub(super) fn has(&self, id: u32) -> bool {
        self.pending.contains_key(&id)
    }
    pub(super) fn len(&self) -> usize {
        self.pending.len()
    }
    pub(super) fn pins(&self) -> usize {
        self.pending.values().map(|p| p.chain.len() + 2).sum()
    }
    pub(super) fn wait(&self) -> Option<Duration> {
        self.pending
            .values()
            .map(|p| p.idle.min(p.end))
            .min()
            .map(|t| t.saturating_duration_since(Instant::now()))
    }
    pub(super) fn expire(&mut self) {
        self.pending.retain(|_, p| p.live());
    }
    pub(super) fn recheck(&mut self, id: u32, root: &Root) -> bool {
        if self
            .pending
            .get(&id)
            .is_some_and(|p| p.verify(root).is_ok())
        {
            return true;
        }
        self.pending.remove(&id);
        false
    }
}

impl Tree {
    pub(super) fn mutate(
        &mut self,
        id: u32,
        op: &Action,
        active: &dyn Fn() -> bool,
    ) -> Result<Value> {
        // Remove first. Every error, including bad base64, quota exhaustion,
        // timeouts and unsupported operations, consumes the writer.
        let pending = self.writes.pending.remove(&id);
        if !self.root.creates || !active() || self.handles.contains_key(&id) {
            return Err(Error::Denied);
        }
        if let Action::Create {
            components,
            allocation,
        } = op
        {
            if pending.is_some() || !valid(components) {
                return Err(Error::Denied);
            }
            let (name, parents) = components.split_last().ok_or(Error::Denied)?;
            if components.iter().any(|part| part.starts_with('.'))
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "desktop.ini" | "autorun.inf" | "thumbs.db"
                )
            {
                return Err(Error::Denied);
            }
            let w = &mut self.writes;
            if w.len() >= 2
                || self.handles.len() + w.len() >= HANDLES
                || w.count == 0
                || w.pins()
                    + parents.len()
                    + 2
                    + self.handles.values().map(|h| h.chain.len()).sum::<usize>()
                    > PINS
                || *allocation > w.file.min(w.remaining)
            {
                return Err(Error::Limit);
            }
            self.root.verify()?;
            let mut chain: Vec<Pin> = Vec::new();
            for part in parents {
                if !active() {
                    return Err(Error::Denied);
                }
                let child = chain
                    .last()
                    .unwrap_or_else(|| self.root.leaf())
                    .child(part, true)?;
                if !child.node.directory {
                    return Err(Error::Denied);
                }
                chain.push(child);
            }
            verify_chain(&self.root, &chain)?;
            let parent = chain.last().unwrap_or_else(|| self.root.leaf());
            #[cfg(target_os = "macos")]
            let private = &self.scratch.as_ref().ok_or(Error::Denied)?.dir;
            if !active() {
                return Err(Error::Denied);
            }
            let stage = MappedFile::create(
                &parent.file,
                &parent.path,
                name,
                #[cfg(target_os = "macos")]
                private,
            )
            .map_err(publication)?;
            verify_chain(&self.root, &chain)?;
            if !active() {
                return Err(Error::Denied);
            }
            let now = Instant::now();
            w.count -= 1;
            w.pending.insert(
                id,
                Pending {
                    chain,
                    stage,
                    allocation: None,
                    expected: (*allocation != 0).then_some(*allocation),
                    written: 0,
                    idle: now + IDLE,
                    end: now + LIFETIME,
                },
            );
            return Ok(json!({}));
        }
        let mut p = pending.ok_or(Error::Changed)?;
        if matches!(op, Action::Abort {}) {
            return Ok(json!({}));
        }
        p.verify(&self.root)?;
        let w = &mut self.writes;
        match op {
            Action::Stat {} => {
                let size = p.written;
                w.pending.insert(id, p);
                return Ok(json!({"directory":false,"size":size,"modifiedMs":0}));
            }
            Action::Allocate { size } => {
                // Allocation is only a capacity hint. Without a separate
                // exact size we still refuse CLOSE on a shorter prefix.
                if *size == 0
                    || *size < p.written
                    || p.allocation.is_some_and(|a| *size < a)
                    || p.expected.is_some_and(|n| *size < n)
                {
                    return Err(Error::Denied);
                }
                if *size > w.file || *size - p.written > w.remaining {
                    return Err(Error::Limit);
                }
                p.allocation = Some(*size);
            }
            Action::Expect { size } => {
                if p.allocation.is_some_and(|a| *size == 0 || *size > a)
                    || *size < p.written
                    || p.expected.is_some_and(|n| n != *size)
                {
                    return Err(Error::Denied);
                }
                if *size > w.file || *size - p.written > w.remaining {
                    return Err(Error::Limit);
                }
                p.expected = Some(*size);
            }
            Action::Write { offset, data } => {
                if *offset != p.written || data.is_empty() || data.len() > 87384 {
                    return Err(Error::Denied);
                }
                let bytes = STANDARD.decode(data).map_err(|_| Error::Denied)?;
                let n = bytes.len() as u64;
                if n == 0
                    || n > 65536
                    || STANDARD.encode(&bytes) != *data
                    || p.allocation.is_some_and(|size| p.written + n > size)
                    || p.expected.is_some_and(|size| p.written + n > size)
                {
                    return Err(Error::Denied);
                }
                if p.written + n > w.file || n > w.remaining {
                    return Err(Error::Limit);
                }
                if !active() || !p.live() {
                    return Err(Error::Denied);
                }
                // Failed writes also consume the session's I/O budget.
                w.remaining -= n;
                p.stage.file().write_all(&bytes).map_err(|_| Error::Io)?;
                p.written += n;
                if p.stage.file().metadata().map_err(|_| Error::Io)?.len() != p.written {
                    return Err(Error::Io);
                }
                if !p.live() {
                    return Err(Error::Changed);
                }
                p.idle = Instant::now() + IDLE;
            }
            Action::Finish { size } => {
                if *size != p.written || p.expected.or(p.allocation).is_some_and(|n| n != *size) {
                    return Err(Error::Denied);
                }
                let Pending {
                    chain,
                    stage,
                    idle,
                    end,
                    ..
                } = p;
                // No session lock during sync or the actual no-replace syscall.
                // The last successful admission check is the commit boundary.
                stage
                    .publish(*size, || {
                        verify_chain(&self.root, &chain).is_ok()
                            && Instant::now() < idle.min(end)
                            && active()
                    })
                    .map_err(publication)?;
                verify_chain(&self.root, &chain).map_err(|_| Error::Unconfirmed)?;
                return Ok(json!({}));
            }
            _ => return Err(Error::Denied),
        }
        p.verify(&self.root)?;
        if !active() {
            return Err(Error::Denied);
        }
        w.pending.insert(id, p);
        Ok(json!({}))
    }
}
