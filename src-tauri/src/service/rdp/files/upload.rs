//! Desktop jobs take the same claim, staging, quota and publication path as
//! PUT. The source and ticket stay outside the task and its public snapshot.
use super::super::upload::{source::Source, Result, CHANGED, DENIED, IO, LIMIT, READ};
use super::{denied, AppError, Drive, Running, LIMITS};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read, Write},
    sync::Arc,
    time::{Duration, Instant},
};

pub(in super::super) struct LocalUpload(Running);

impl Drive {
    pub(in super::super) fn upload_limits() -> (usize, u64, u64) {
        (LIMITS.count, LIMITS.file, LIMITS.session)
    }

    pub(in super::super) fn upload_floor(&self) -> usize {
        self.index.lock().unwrap().next
    }

    pub(in super::super) fn claim_local(
        self: &Arc<Self>,
        id: String,
        after: usize,
        source: &Source,
    ) -> Result<LocalUpload> {
        self.claim(id, true, |task| {
            if task.ordinal < after
                || task.path != source.relative
                || task.total != source.size()
                || task.done != 0
            {
                return Err(denied());
            }
            Ok(())
        })
        .map(LocalUpload)
        .map_err(|err| match err {
            AppError::Conflict(code) if code == LIMIT => LIMIT,
            _ => DENIED,
        })
    }
}

impl LocalUpload {
    // Run only on the blocking pool. DELETE / revoke and late failures race
    // through Running::update, so an existing terminal snapshot always wins.
    pub(in super::super) fn run(self, source: &Source, progress: impl FnMut(u64)) -> Result<Value> {
        self.run_with(
            source,
            progress,
            |file, buf| file.read(buf),
            |file, buf| file.write_all(buf),
        )
    }

    pub(in super::super) fn run_with(
        self,
        source: &Source,
        mut progress: impl FnMut(u64),
        mut read: impl FnMut(&mut File, &mut [u8]) -> io::Result<usize>,
        mut write: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<Value> {
        let running = &self.0;
        let drive = &running.drive;
        let result = (|| {
            let check = || running.check_chunk(0).map_err(|_| DENIED);
            check()?;
            let mut input = source.reader()?;
            check()?;
            let temp = running
                .create_upload(drive.storage.private.path())
                .map_err(|_| IO)?;
            let (mut output, path) = temp.into_parts();
            let mut buffer = vec![0; 64 * 1024];
            let mut last: Option<Instant> = None;
            let mut done = 0;
            while done < source.size() {
                check()?;
                source.verify_handle(&input)?;
                let limit = (source.size() - done).min(buffer.len() as u64) as usize;
                let n = read(&mut input, &mut buffer[..limit]).map_err(|_| READ)?;
                if n == 0 || n > limit {
                    return Err(CHANGED);
                }
                source.verify_handle(&input)?;
                running.check_chunk(n).map_err(|_| DENIED)?;
                running
                    .upload_io(write(&mut output, &buffer[..n]))
                    .map_err(|_| IO)?;
                done = running.advance(n).map_err(|_| DENIED)?;
                let now = Instant::now();
                if last.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(100)) {
                    progress(done);
                    last = Some(now);
                }
            }
            check()?;
            if read(&mut input, &mut buffer[..1]).map_err(|_| READ)? != 0 {
                return Err(CHANGED);
            }
            running.upload_io(output.flush()).map_err(|_| IO)?;
            running.upload_io(output.sync_all()).map_err(|_| IO)?;
            if running.upload_io(output.metadata()).map_err(|_| IO)?.len() != source.size() {
                return Err(IO);
            }
            drop(output);
            check()?;
            source.verify(&input)?;
            drive.finish_upload(&running.id, path).map_err(|_| IO)
        })();
        match result {
            Ok(snapshot) => Ok(snapshot),
            Err(code) => {
                let _ = running.fail_upload::<()>(code, AppError::User(code.into()));
                let index = drive.index.lock().unwrap();
                let task = index.tasks.get(&running.id).ok_or(DENIED)?;
                match task.status {
                    "canceled" => Ok(task.snapshot(&drive.sid, &running.id)),
                    _ => Err(task.error.unwrap_or(IO)),
                }
            }
        }
    }
}
