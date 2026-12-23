use super::super::frame::FrameConsumer;
use super::*;
use rdp_renderer::SharedTexture;
use windows_sys::Win32::Foundation::{DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS};

#[derive(Default)]
pub(crate) struct Transport {
    pub enabled: bool,
    pub slot: Option<Arc<SharedTexture>>,
    generation: u32,
    pending: Option<Job>,
    completed: bool,
    pub failure: Option<&'static str>,
}

#[derive(Clone)]
pub(crate) struct Job {
    pub slot: Arc<SharedTexture>,
    pub rects: Vec<[u32; 4]>,
    id: u64,
    epoch: u32,
    seq: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publication {
    frame: Notice,
    width: u32,
    height: u32,
    generation: u32,
    luid: u64,
    format: String,
    fence_value: u64,
}

impl Publication {
    fn valid(&self, id: u64, size: (u32, u32), epoch: u32, luid: u64, seq: u32) -> bool {
        let n = &self.frame;
        (self.width, self.height) == size
            && self.generation == epoch
            && n.epoch == epoch
            && self.luid == luid
            && self.format == "rgba8"
            && n.seq == seq
            && seq != 0
            && self.fence_value == 2 * u64::from(seq) - 1
            && n.merged.is_some()
            && n.crc32 == 0
            && n.validate(id, size).is_ok()
    }
}

impl Transport {
    pub fn retire(&mut self) {
        self.slot = None;
        self.pending = None;
        self.completed = false;
        self.generation = 0;
        self.failure = None;
    }
    pub fn status(&self, mut snapshot: Value) -> Value {
        snapshot["sharedTexture"] = self.completed.into();
        if let Some(reason) = self.failure {
            snapshot["fallbackReason"] = reason.into();
        }
        snapshot
    }
    pub fn take(&mut self, id: u64, epoch: u32, seq: u32) -> Option<Job> {
        let job = self.pending.as_ref()?;
        if (job.id, job.epoch, job.seq) != (id, epoch, seq) {
            return None;
        }
        self.pending.take()
    }
    pub fn bind(
        &mut self,
        child: &OwnedHandle,
        id: u64,
        epoch: u32,
        size: (u32, u32),
        handle: usize,
    ) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let slot = self.slot.clone()?;
        let mut remote = [null_mut(); 2];
        // SAFETY: only the spawn-derived limited handle and fresh unnamed
        // objects. Roll back only copies never sent on the private pipe.
        unsafe {
            let process = child.as_raw_handle();
            for (i, src) in slot.handles().iter().enumerate() {
                if DuplicateHandle(
                    GetCurrentProcess(),
                    src.as_raw_handle(),
                    process,
                    &mut remote[i],
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    if i == 1 {
                        DuplicateHandle(
                            process,
                            remote[0],
                            null_mut(),
                            null_mut(),
                            0,
                            0,
                            DUPLICATE_CLOSE_SOURCE,
                        );
                    }
                    self.retire();
                    self.failure = Some("transport");
                    return None;
                }
            }
        }
        self.generation = epoch;
        log::trace!("RDP texture generation={epoch} adapter={:#x}", slot.luid());
        Some(
            json!({"id":id,"epoch":epoch,"generation":epoch,"format":"rgba8","luid":slot.luid(),
            "width":size.0,"height":size.1,"handle":handle,"resource":remote[0] as usize,"fence":remote[1] as usize}),
        )
    }
}

impl Session {
    pub(crate) fn receive_texture(&self, kind: &str, p: Value) -> io::Result<()> {
        let mut state = self.lock();
        let seq = if kind == "textureFrame" {
            state.shared.observe_frame().ok_or_else(bad)?
        } else {
            0
        };
        let Some(binding) = state.shared.active.clone() else {
            return Ok(());
        };
        let meta = if kind == "textureFrame" {
            &p["frame"]
        } else {
            &p
        };
        let id = binding.id;
        if !state.bound(id)
            || meta["id"].as_u64().is_some_and(|v| v < id)
            || meta["epoch"]
                .as_u64()
                .is_some_and(|v| Some(v) < state.flow.epoch().map(u64::from))
        {
            return Ok(());
        }
        if kind == "textureFailed"
            && (meta.as_object().is_none_or(|o| o.len() != 2)
                || meta["id"] != id
                || meta["epoch"].as_u64() != state.flow.epoch().map(u64::from))
        {
            return Err(bad());
        }
        let Some(slot) = state.shared.texture.slot.clone() else {
            return Ok(());
        };
        let generation = state.shared.texture.generation;
        let incoming = serde_json::from_value::<Publication>(p).ok().filter(|n| {
            state.shared.in_transit.is_none()
                && state.shared.texture.pending.is_none()
                && state.flow.epoch() == Some(generation)
                && n.valid(id, binding.size, generation, slot.luid(), seq)
                && if n.frame.full {
                    state.flow.waiting_for_full()
                } else {
                    state.flow.caught_up(n.frame.base)
                }
        });
        if let Some(n) = incoming {
            let n = n.frame;
            // Only this private path can submit an empty parts vector.
            let frame = Frame {
                epoch: generation,
                seq,
                base: n.base,
                full: n.full,
                bytes: Bytes::new(),
                parts: vec![],
            };
            if state.flow.offer(&frame) {
                state.flow.set_merged(n.merged);
                state
                    .flow
                    .helper_wait(seq, n.queue_micros.unwrap_or_default());
                state.shared.texture.pending = Some(Job {
                    id,
                    epoch: generation,
                    seq,
                    slot,
                    rects: n
                        .parts
                        .into_iter()
                        .map(|[x, y, w, h, _, _]| [x, y, w, h])
                        .collect(),
                });
                if state
                    .native
                    .as_ref()
                    .is_some_and(|b| b.submit(frame).is_ok())
                {
                    return Ok(());
                }
            }
        }
        // Never hand back an uncertain lease. Rebase the independent CPU slot.
        self.refresh(&mut state).map_err(|_| bad())?;
        state.shared.texture.failure = Some(if kind == "textureFailed" {
            "device"
        } else {
            "transport"
        });
        self.publish_pacing(&mut state);
        Ok(())
    }

    pub(crate) fn release_texture(&self, job: &Job) -> Option<()> {
        let mut state = self.lock();
        if !state.bound(job.id)
            || state.flow.epoch() != Some(job.epoch)
            || !state.flow.pending(job.seq)
            || !state
                .shared
                .texture
                .slot
                .as_ref()
                .is_some_and(|slot| Arc::ptr_eq(slot, &job.slot))
        {
            return None;
        }
        job.slot.release(job.seq).ok()?;
        self.command(
            "sharedRelease",
            json!({"id":job.id,"epoch":job.epoch,"slot":0,"seq":job.seq}),
        )
        .ok()?;
        log::trace!(
            "RDP texture completed generation={} seq={}",
            job.epoch,
            job.seq
        );
        if !state.shared.texture.completed {
            state.shared.texture.completed = true;
            self.publish_pacing(&mut state);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn texture_requires_current_generation_adapter_base_and_odd_fence() {
        let p = json!({"frame":{"id":1,"epoch":2,"seq":9,"base":8,"full":false,"merged":2,"slot":0,
            "parts":[[0,0,256,128,0,1024]],"bytes":131072,"crc32":0,"copyMicros":10},
            "width":256,"height":256,"generation":2,"format":"rgba8","luid":123,"fenceValue":17});
        let valid = |p| {
            serde_json::from_value::<Publication>(p)
                .is_ok_and(|n| n.valid(1, (256, 256), 2, 123, 9))
        };
        assert!(valid(p.clone()));
        for key in [
            "generation",
            "format",
            "luid",
            "fenceValue",
            "resource",
            "width",
            "height",
        ] {
            let mut bad = p.clone();
            bad[key] = 18.into();
            assert!(!valid(bad));
        }
        for key in ["id", "epoch", "seq", "base", "slot", "bytes", "crc32"] {
            let mut bad = p.clone();
            bad["frame"][key] = 12.into();
            assert!(!valid(bad));
        }
    }
}
