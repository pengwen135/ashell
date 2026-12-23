//! A preview consumes a single full canvas frame. Its delivery receipt is
//! independent of the active view's flow, which can keep advancing meanwhile.
use super::*;

pub(super) struct Preview {
    pub target: View,
    pub issued: Instant,
    pub seq: Option<u32>,
    pub delivered: bool,
}

impl State {
    fn project_mapping(&self, payload: Value) -> Value {
        #[cfg(feature = "desktop")]
        {
            let mut p = payload;
            self.mapping.project(&mut p);
            p
        }
        #[cfg(not(feature = "desktop"))]
        payload
    }

    pub(super) fn has_snapshot(&self) -> bool {
        #[cfg(feature = "desktop")]
        if self.mapping.bound() {
            return true;
        }
        self.capabilities.is_some()
    }
    pub(super) fn moving(&self) -> bool {
        self.preview.is_some() || self.ticket.as_ref().is_some_and(|t| t.handover)
    }

    fn deadline(&self) -> Option<Instant> {
        self.preview
            .as_ref()
            .map(|p| p.issued)
            .or_else(|| {
                self.ticket
                    .as_ref()
                    .filter(|t| t.handover)
                    .map(|t| t.issued)
            })
            .map(|t| t + TICKET_TTL)
    }

    pub(super) fn matches_socket(&self, key: &str, id: &str) -> bool {
        self.view
            .iter()
            .chain(&self.home)
            .chain(self.preview.iter().map(|p| &p.target))
            .any(|v| v.key == key && v.id == id)
    }
}

impl Control {
    pub fn ticket(&self, view: String, generation: u64, handover: bool) -> AppResult<Value> {
        let mut state = self.current()?;
        self.session.expire_preview(&mut state);
        #[cfg(feature = "desktop")]
        if state.mapping.blocks_attach() || (!state.started && state.mapping.bound()) {
            return Err(denied());
        }
        if generation != self.generation
            || !valid_id(&view)
            || state.detached.is_some_and(|t| t.elapsed() >= GRACE)
            || state.home.as_ref().is_some_and(|h| h.id == view)
            || state.preview.as_ref().is_some_and(|p| p.target.id == view)
        {
            return Err(denied());
        }
        if handover {
            if state.guest
                || state.moving()
                || state.size.is_none()
                || state.certificate.is_some()
                || !state
                    .view
                    .as_ref()
                    .is_some_and(|v| v.id != view && !v.tx.is_closed())
                || generation >= 9_007_199_254_740_991
            {
                return Err(denied());
            }
            self.session.finish_paste(&mut state, false);
            // Fence outstanding native layout callbacks even before attach.
            #[cfg(feature = "desktop")]
            state.saves.retire();
            #[cfg(feature = "desktop")]
            state.uploads.retire();
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            {
                state.layout_pending = None;
                if let Some(link) = state.native_cursor.as_mut() {
                    link.leave();
                    state.clear_cursor_notice();
                }
            }
        } else if state.view.is_some() {
            return Err(AppError::Conflict("RDP_VIEW_ACTIVE_OR_EXPIRED".into()));
        }
        let mut ticket = Ticket::new(Some(view), generation);
        ticket.handover = handover;
        let result =
            json!({"ticket":ticket.token,"expiresIn":TICKET_TTL.as_secs(),"generation":generation});
        state.ticket = Some(ticket);
        if handover {
            self.session.reset_files(&mut state);
            #[cfg(all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            if state.unix_pane.is_some() {
                self.session.fallback(&mut state, "handover");
            }
            self.session.handover_change.notify_one();
        }
        Ok(result)
    }
}

impl Session {
    pub(super) fn event(&self, generation: u64, view: &View, kind: &str, payload: Value) -> Output {
        Output::Json(json!({
            "version":1,"type":kind,"sid":self.sid,"viewId":view.id,
            "generation":generation,"requestId":secret(),"payload":payload
        }))
    }

    pub(super) fn notify(&self, state: &State, view: &View, kind: &str, payload: Value) -> bool {
        #[cfg(feature = "desktop")]
        let payload =
            if kind == "capabilities" && state.view.as_ref().is_some_and(|v| v.key == view.key) {
                state.project_mapping(payload)
            } else {
                payload
            };
        if kind == "capabilities" && payload.get("fileClipboardToRemote").is_some() {
            let Ok(slot) = view.tx.try_reserve() else {
                return false;
            };
            let event = self.event(state.authority.generation, view, kind, payload);
            if let Output::Json(json) = &event {
                state.clips.remember_notice(json);
            }
            slot.send(event);
            return true;
        }
        let event = self.event(state.authority.generation, view, kind, payload);
        if state.paste.sync {
            if let Output::Json(value) = &event {
                if (matches!(
                    kind,
                    "clipboard" | "remoteTextOffer" | "localClipboardChanged"
                ) || (kind == "textPublished" && value["payload"]["ok"] == true))
                    && !self.remember_text(state, value)
                {
                    return true;
                }
            }
        }
        view.tx.try_send(event).is_ok()
    }

    pub(super) fn publish_audio(&self, state: &mut State) {
        state.audio_dirty = false;
        if let (Some(view), Some(audio)) = (&state.view, &state.audio) {
            if !state.moving() && !state.revoked && !state.closed && !view.tx.is_closed() {
                // Preserve room for releases and ownership. Retry only the latest state.
                state.audio_dirty = view.tx.capacity() <= 2
                    || !self.notify(state, view, "audioState", audio.clone());
            }
        }
    }

    pub(super) fn emit(&self, state: &State, kind: &str, payload: Value) {
        if let Some(view) = &state.view {
            // Keep room for role changes even if the original window is
            // slow to drain its last renderer/clipboard notifications.
            if state.moving()
                && view.tx.capacity() <= 2
                && matches!(kind, "clipboard" | "capabilities" | "nativePresented")
            {
                return;
            }
            if !self.notify(state, view, kind, payload)
                && !view.tx.is_closed()
                && !state.moving()
                && kind != "handoverFailed"
            {
                self.stop.send_replace(true);
            }
        }
    }

    pub(super) fn begin_preview(
        &self,
        state: &mut State,
        target: View,
        issued: Instant,
    ) -> AppResult<()> {
        let (width, height) = state.size.ok_or_else(denied)?;
        if state.certificate.is_some()
            || state.preview.is_some()
            || issued.elapsed() >= TICKET_TTL
            || !self.notify(
                state,
                &target,
                "ready",
                json!({"width":width,"height":height,"preview":true}),
            )
        {
            self.emit(state, "handoverFailed", json!({}));
            return Err(denied());
        }
        if let Some(caps) = &state.capabilities {
            self.notify(
                state,
                &target,
                "capabilities",
                caps.payload(self.sharing.for_view(!state.guest)),
            );
        }
        #[cfg(feature = "desktop")]
        state.saves.retire();
        #[cfg(feature = "desktop")]
        state.uploads.retire();
        state.preview = Some(Preview {
            target,
            issued,
            seq: None,
            delivered: false,
        });
        if state.guest {
            self.reset_files(state);
        }
        self.handover_change.notify_one();
        if state.drop_native().is_some() {
            self.emit(state, "nativeFallback", json!({"reason":"handover"}));
        }
        self.refresh(state)
    }

    pub(super) fn request_return(&self, state: &mut State) -> AppResult<()> {
        if !state.guest {
            return Err(denied());
        }
        if state.preview.is_some() {
            return Ok(());
        }
        if state.certificate.is_some() || state.size.is_none() {
            if let Some(home) = &state.home {
                self.notify(state, home, "handoverFailed", json!({}));
            }
            self.emit(state, "handoverFailed", json!({}));
            return Err(denied());
        }
        let Some(home) = state.home.take() else {
            self.emit(state, "handoverFailed", json!({}));
            return Err(denied());
        };
        self.finish_paste(state, false);
        self.begin_preview(state, home, Instant::now())
    }

    pub(super) fn fail_preview(&self, state: &mut State) {
        if !state.moving() {
            return;
        }
        if state.ticket.as_ref().is_some_and(|t| t.handover) {
            state.ticket = None;
        }
        if let Some(preview) = state.preview.take() {
            // A failed return leaves home paired, with only reclaim permission.
            if state.guest && self.notify(state, &preview.target, "handoverFailed", json!({})) {
                state.home = Some(preview.target);
            }
        }
        self.emit(state, "handoverFailed", json!({}));
        self.publish_audio(state);
        self.publish_pacing(state);
        self.reset_files(state);
        #[cfg(feature = "desktop")]
        self.replay_mapping(state);
    }

    pub(super) fn expire_preview(&self, state: &mut State) {
        if state.deadline().is_some_and(|t| t <= Instant::now()) {
            self.fail_preview(state);
        }
    }

    // Independent of the potentially slow exchange-directory audit.
    pub(super) async fn handover_timer(&self) {
        loop {
            let deadline = self.lock().deadline();
            match deadline {
                Some(t) => tokio::select! {
                    _ = tokio::time::sleep_until(t.into()) => self.expire_preview(&mut self.lock()),
                    _ = self.handover_change.notified() => {}
                },
                None => self.handover_change.notified().await,
            }
        }
    }

    pub(super) fn preview_ack(&self, state: &mut State, seq: u32) -> AppResult<()> {
        let preview = state.preview.as_ref().ok_or_else(denied)?;
        if !preview.delivered || preview.seq != Some(seq) || state.certificate.is_some() {
            return Err(denied());
        }
        // The target may have a queue full of old-generation notifications.
        // Leave room for ownership and its replay before rotating authority.
        if state.has_snapshot() && preview.target.tx.capacity() < 2 {
            self.fail_preview(state);
            return Err(denied());
        }
        let Ok(slot) = preview.target.tx.clone().try_reserve_owned() else {
            self.fail_preview(state);
            return Err(denied());
        };
        self.command("releaseAll", json!({}))?;
        if state.flow.pending(seq) {
            // The owner may be hidden, gone, or still writing to its socket.
            state.flow.delivered(seq);
            self.acknowledge(state, seq)?;
        } else if !state.flow.caught_up(seq) && !state.flow.waiting_for_full() {
            // The owner already ACKed this batch and may have received deltas.
            // Rebase once. Never send a delta over a skipped base.
            state.reset_flow(true);
            self.command("refresh", json!({}))?;
        }
        let generation = state.authority.generation + 1;
        state.authority = Authority {
            token: secret(),
            generation,
        };
        state.ticket = None;
        state.detached = None;
        state.drop_native();
        #[cfg(any(
            test,
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        {
            state.revision = 0;
        }
        let target = state.preview.take().unwrap().target;
        if let Some(old) = state.view.take() {
            old.cursor.send_replace(None);
            if self.notify(state, &old, "ownership", json!({"active":false})) && !state.guest {
                state.home = Some(old);
            }
        }
        state.guest = !state.guest;
        #[cfg(any(test, feature = "desktop"))]
        {
            state.native_guest = state.guest.then(|| target.id.clone());
        }
        let grant = self.sharing.for_view(state.guest);
        let mut ownership = json!({
            "active":true, "controlToken":state.authority.token,
            "drive":grant.drive, "textClipboard":grant.text(),
            "textToRemote":grant.text_to_remote,"textFromRemote":grant.text_from_remote
        });
        if grant.clips() {
            grant.file_grant(&mut ownership);
        }
        #[cfg(feature = "desktop")]
        state.mapping.ownership(&mut ownership);
        slot.send(self.event(generation, &target, "ownership", ownership));
        state.view = Some(target);
        self.reset_text(state)?;
        self.reset_files(state);
        // Preview notifications still queued at the ACK carry the retiring
        // generation. Replay the latest snapshot under the new authority.
        if state.has_snapshot() {
            self.emit(
                state,
                "capabilities",
                state.capabilities.unwrap_or_default().payload(grant),
            );
        }
        self.publish_cursor(state);
        self.publish_audio(state);
        self.publish_pacing(state);
        Ok(())
    }

    pub fn detach(&self, key: &str) {
        let mut state = self.lock();
        if state.home.as_ref().is_some_and(|v| v.key == key) {
            state.home = None;
        } else if state.preview.as_ref().is_some_and(|p| p.target.key == key) {
            state.preview = None;
            self.reset_files(&mut state);
            self.emit(&state, "handoverFailed", json!({}));
            self.publish_audio(&mut state);
            self.publish_pacing(&mut state);
            #[cfg(feature = "desktop")]
            self.replay_mapping(&state);
        } else if state.view.as_ref().is_some_and(|v| v.key == key) {
            #[cfg(feature = "desktop")]
            state.uploads.retire();
            #[cfg(feature = "desktop")]
            if state.moving() || (state.guest && state.home.is_some()) {
                state.saves.retire();
            } else {
                state.saves.detached(key);
            }
            self.stop_native(&mut state);
            state.view = None;
            self.finish_paste(&mut state, false);
            state.detached = Some(Instant::now());
            self.reset_files(&mut state);
            let _ = self.command("releaseAll", json!({}));
            if state.guest && state.home.is_some() {
                let _ = self.request_return(&mut state);
            } else if state.preview.is_none() {
                state.reset_flow(false);
            }
        }
    }

    // Queue entries may outlive their role. Check the socket and generation
    // again immediately before writing, including for non-renderer events.
    pub fn event_current(&self, key: &str, event: &Value) -> bool {
        let state = self.lock();
        if event["generation"] != state.authority.generation {
            return false;
        }
        let kind = event["type"].as_str().unwrap_or_default();
        if state.closed {
            // Allow a queued ownership transition through before closed:
            // the frontend checks that closed uses its current generation.
            return matches!(kind, "closed" | "error" | "ownership")
                || (kind == "textPasteResult"
                    && !state.revoked
                    && Self::terminal_paste(&state, key, event));
        }
        if kind == "ownership" && event["payload"]["active"] == false {
            return true; // final message on the retiring guest's own queue
        }
        if !event["viewId"]
            .as_str()
            .is_some_and(|id| state.matches_socket(key, id))
        {
            return false;
        }
        if state.view.as_ref().is_some_and(|v| v.key == key) {
            return match kind {
                "cursor" => self.cursor_current(&state, key, event),
                #[cfg(any(
                    test,
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                "nativeCursor" => !*self.stop.borrow() && self.native_cursor_current(&state, event),
                #[cfg(not(any(
                    test,
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                )))]
                "nativeCursor" => false,
                "clipboard" | "remoteTextOffer" => {
                    self.remote_text_current(&state) && self.text_notice_current(&state, event)
                }
                "textFrameReady" => self.text_frame_current(&state, event),
                "localClipboardChanged" => {
                    self.local_change_current(&state) && self.text_notice_current(&state, event)
                }
                "textPublished" => {
                    !state.revoked
                        && !state.moving()
                        && (event["payload"]["ok"] == false
                            || (self.local_change_current(&state)
                                && self.text_notice_current(&state, event)))
                }
                "textPasteReady" => self.paste_ready_current(&state, &event["payload"]),
                "frameState" => {
                    !state.revoked
                        && !state.moving()
                        && state.graphics_snapshot().as_ref() == Some(&event["payload"])
                }
                "audioState" => {
                    !state.revoked
                        && !state.moving()
                        && state.audio.as_ref() == Some(&event["payload"])
                }
                "textPasteResult" => !state.revoked && !state.moving(),
                // The socket, view and control generation were checked above.
                // A terminal receipt outlives the capability it retires.
                "fileClipboardEnded" => !state.revoked,
                "capabilities" if event["payload"].get("fileClipboardToRemote").is_some() => {
                    self.files_current(&state)
                        && state.clips.notice_current(event)
                        && event["payload"] == state.project_mapping(self.owner_caps(&state))
                }
                #[cfg(feature = "desktop")]
                "capabilities" if state.mapping.bound() => {
                    !*self.stop.borrow()
                        && event["payload"]
                            == state.project_mapping(
                                state
                                    .capabilities
                                    .unwrap_or_default()
                                    .payload(self.sharing.for_view(state.guest)),
                            )
                }
                #[cfg(any(
                    test,
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                "nativePresented" => {
                    // The layout or control grant may have changed while the
                    // event was queued. Never forward an expired v1 offer.
                    event["sid"] == self.sid
                        && !*self.stop.borrow()
                        && state.native.is_some()
                        && state
                            .cursor_owner()
                            .is_some_and(|v| v.key == key && event["viewId"] == v.id)
                        && state.flow.epoch().map(u64::from) == event["payload"]["epoch"].as_u64()
                        && event["payload"]
                            .get("cursorVersion")
                            .is_none_or(|v| v.as_u64() == Some(1) && state.offers_native_cursor())
                }
                #[cfg(not(any(
                    test,
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                )))]
                "nativePresented" => false,
                "nativeFallback" => state.native.is_none(),
                "handoverFailed" => !state.moving(),
                "ready" => event["payload"]["preview"] != true,
                "ownership" => {
                    event["payload"]["active"] == true
                        && event["payload"]["controlToken"] == state.authority.token
                }
                _ => true,
            };
        }
        (state.preview.as_ref().is_some_and(|p| p.target.key == key)
            && ((kind == "capabilities"
                && event["payload"].get("directoryMapping").is_none()
                && event["payload"].get("fileClipboardToRemote").is_none())
                || (kind == "ready" && event["payload"]["preview"] == true)))
            || (kind == "handoverFailed" && state.home.as_ref().is_some_and(|v| v.key == key))
    }

    pub fn canvas_pending(&self, key: &str, seq: u32) -> bool {
        let state = self.lock();
        state.native.is_none()
            && !state.closed
            && ((state.view.as_ref().is_some_and(|v| v.key == key) && state.flow.pending(seq))
                || state
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.target.key == key && p.seq == Some(seq)))
    }

    pub fn delivered(&self, key: &str, seq: u32) {
        let mut state = self.lock();
        if state.native.is_none() && state.view.as_ref().is_some_and(|v| v.key == key) {
            state.flow.delivered(seq);
        } else if let Some(p) = state
            .preview
            .as_mut()
            .filter(|p| p.target.key == key && p.seq == Some(seq))
        {
            p.delivered = true;
        }
    }
}
