//! Desktop-only adapter inside files. Keep the task running until the
//! destination is published. The HTTP stream still completes on its last byte.
use super::super::save::{SaveResult, CANCELED, CHANGED, CLEANUP, DENIED, IO, UNCONFIRMED};
use super::{conflict, denied, snapshot::Node, Drive, Index, Running, Start};
use std::{fs::File, sync::Arc};

pub(super) struct Origin {
    file_id: String,
    archive: bool,
    ordinal: usize,
    identity: Option<Node>,
}

impl Origin {
    pub(super) fn from_request(request: &Start, index: &Index) -> Option<Self> {
        let Start::Download {
            file_id,
            confirm_snapshot,
        } = request
        else {
            return None;
        };
        let entry = index.incoming.values().find(|e| e.id == *file_id)?;
        Some(Self {
            file_id: file_id.clone(),
            archive: *confirm_snapshot,
            // Monotonic even after terminal task eviction.
            ordinal: index.next,
            identity: entry.identity.clone(),
        })
    }
}

#[derive(PartialEq, Eq)]
pub(in super::super) struct SaveSource {
    #[cfg(unix)]
    proof: Option<super::drive_ready::Proof>,
    path: String,
    file_id: String,
    archive: bool,
    identity: Option<Node>,
}

pub(in super::super) struct SaveRead {
    running: Running,
    expected: SaveSource,
    total: u64,
}

impl Drive {
    // Only for a claimed desktop download after loss of a worker reply or
    // terminal update. A completed task cannot substitute for a saved receipt.
    pub(in super::super) fn save_worker_error(&self, id: &str) -> &'static str {
        let index = self.index.lock().unwrap();
        match index.tasks.get(id) {
            Some(t) if t.committing || t.error == Some(UNCONFIRMED) || t.status == "completed" => {
                UNCONFIRMED
            }
            Some(t) if t.status == "canceled" => CANCELED,
            _ => IO,
        }
    }

    // Match only the last listed, eligible source. Fail closed if e.g. both
    // "docs.zip" and a directory "docs" project to the same suggestion.
    pub(in super::super) fn save_source(&self, name: &str) -> SaveResult<(SaveSource, usize)> {
        let index = self.index.lock().unwrap();
        if index.revoked {
            return Err(DENIED);
        }
        let mut found = None;
        for (path, e) in &index.incoming {
            let archive = e.tree.is_some();
            let matches = if archive {
                name.strip_suffix(".zip") == Some(path.as_str())
            } else {
                name == path.as_str()
            };
            if !matches || !e.ready {
                continue;
            }
            if found.is_some()
                || (!archive && e.identity.is_none())
                || (archive && !super::directories_enabled())
            {
                return Err(CHANGED);
            }
            #[cfg(unix)]
            if !archive {
                self.check_proof(path, e.proof).map_err(|_| CHANGED)?;
            }
            found = Some(SaveSource {
                #[cfg(unix)]
                proof: e.proof,
                path: path.clone(),
                file_id: e.id.clone(),
                archive,
                identity: e.identity.clone(),
            });
        }
        Ok((found.ok_or(CHANGED)?, index.next))
    }

    pub(in super::super) fn claim_save(
        self: &Arc<Self>,
        id: String,
        total: u64,
        expected: SaveSource,
        after: usize,
    ) -> SaveResult<SaveRead> {
        let running = self
            .claim(id, false, |t| {
                let origin = t.origin.as_ref().ok_or_else(denied)?;
                #[cfg(unix)]
                if t.proof != expected.proof {
                    return Err(conflict());
                }
                if origin.ordinal < after
                    || origin.file_id != expected.file_id
                    || origin.archive != expected.archive
                    || origin.identity != expected.identity
                    || t.path != expected.path
                    || t.preparing
                    || t.reader.is_some() != expected.archive
                    || t.total != total
                    || t.done != 0
                {
                    return Err(conflict());
                }
                Ok(())
            })
            .map_err(|_| CHANGED)?;
        Ok(SaveRead {
            running,
            expected,
            total,
        })
    }
}

impl SaveRead {
    // Only the running download can obtain this pin. TMPDIR may include
    // /var -> /private/var. Verify the lease through the already pinned
    // redirected download directory, without trusting a canonicalized string.
    #[cfg(target_os = "macos")]
    pub(in super::super) fn private_dir(&self) -> SaveResult<File> {
        use super::storage;
        use std::os::unix::fs::MetadataExt;
        self.check()?;
        let store = &self.running.drive.storage;
        store.check_roots().map_err(|_| CHANGED)?;
        let private = storage::open_dir(store.private.path()).map_err(|_| CHANGED)?;
        let share = storage::child_at(&private, "share", true, false).map_err(|_| CHANGED)?;
        let download = storage::child_at(&share, "下载", true, false).map_err(|_| CHANGED)?;
        let actual = download.metadata().map_err(|_| IO)?;
        let pinned = store.download.metadata().map_err(|_| IO)?;
        if (actual.dev(), actual.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(CHANGED);
        }
        Ok(private)
    }

    pub(in super::super) fn open(&self) -> SaveResult<File> {
        self.check()?;
        let (len, stamp) = self
            .running
            .drive
            .open_download(&self.running)
            .map_err(|_| CHANGED)?;
        if len != self.total || stamp.is_none() != self.expected.archive {
            return Err(CHANGED);
        }
        let reader = self
            .running
            .update(|task| task.reader.take().ok_or_else(conflict))
            .map_err(|_| CANCELED)?;
        // Both readers are newly opened, with no pending Tokio operations.
        let file = reader.try_into_std().map_err(|_| IO)?;
        self.verify(&file)?;
        Ok(file)
    }

    pub(in super::super) fn verify(&self, file: &File) -> SaveResult<()> {
        self.check()?;
        if file.metadata().map_err(|_| IO)?.len() != self.total {
            return Err(CHANGED);
        }
        if let Some(expected) = &self.expected.identity {
            if &Node::read(file).map_err(|_| CHANGED)? != expected {
                return Err(CHANGED);
            }
            let (current, _) = self
                .running
                .drive
                .storage
                .open(&self.expected.path)
                .map_err(|_| CHANGED)?;
            if &Node::read(&current).map_err(|_| CHANGED)? != expected {
                return Err(CHANGED);
            }
        }
        Ok(())
    }

    pub(in super::super) fn check(&self) -> SaveResult<()> {
        if *self.running.cancel.borrow() {
            return Err(CANCELED);
        }
        #[cfg(unix)]
        if !self.expected.archive {
            self.running
                .drive
                .check_proof(&self.expected.path, self.expected.proof)
                .map_err(|_| CHANGED)?;
        }
        Ok(())
    }

    pub(in super::super) fn progress(&self, done: u64) -> SaveResult<()> {
        self.running
            .update(|task| {
                if done < task.done || done > task.total {
                    return Err(conflict());
                }
                task.done = done;
                Ok(())
            })
            .map_err(|_| CANCELED)
    }

    // Serialized with Drive::cancel, after all blocking flushes, before the
    // single no-replace operation. No session or index lock spans that I/O.
    pub(in super::super) fn committing(&self) -> SaveResult<()> {
        #[cfg(unix)]
        self.check()?;
        self.running
            .update(|task| {
                if task.done != self.total || task.total != self.total || task.committing {
                    return Err(conflict());
                }
                task.committing = true;
                Ok(())
            })
            .map_err(|_| CANCELED)
    }

    pub(in super::super) fn finish(&self, result: SaveResult<()>) -> SaveResult<()> {
        let updated = self.running.update(|t| {
            t.committing = false;
            match result {
                Ok(()) => {
                    t.saved_locally = true;
                    t.status = "completed";
                    t.reserved = 0;
                }
                Err(CANCELED) => t.stop(),
                Err(UNCONFIRMED) => t.fail(UNCONFIRMED),
                Err(CHANGED) => t.fail("RDP_SNAPSHOT_CHANGED"),
                Err(_) => t.fail("RDP_FILE_IO"),
            }
            Ok(())
        });
        if updated.is_err() {
            if matches!(result, Ok(()) | Err(UNCONFIRMED))
                || self.running.drive.save_worker_error(&self.running.id) == UNCONFIRMED
            {
                return Err(UNCONFIRMED);
            }
            if result == Err(CLEANUP) {
                return result;
            }
            return Err(CANCELED);
        }
        result
    }
}

impl Drop for SaveRead {
    fn drop(&mut self) {
        // On unwind after commit admission, retire this desktop download
        // before Running::drop can record an ordinary interrupted stream.
        let _ = self.running.update(|task| {
            if task.committing {
                task.committing = false;
                task.fail(UNCONFIRMED);
            }
            Ok(())
        });
    }
}
