use super::{denied, host, invalid, ipc::Packet, Frame, FrameConsumer, Session};
use crate::errors::AppResult;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;

fn malformed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Envelope {
    version: u8,
    sid: String,
    view_id: String,
    generation: u64,
    request_id: Value,
    #[serde(rename = "type")]
    kind: String,
    payload: Value,
}

fn number(payload: &Value, key: &str) -> Option<u32> {
    u32::try_from(payload.get(key)?.as_u64()?).ok()
}

fn size(payload: &Value) -> Option<(u32, u32)> {
    let width = number(payload, "width")?;
    let height = number(payload, "height")?;
    host::validate_size(width.into(), height.into()).ok()?;
    Some((width, height))
}

// Only helpers that checked the name, server usage and chain (or a
// self-signed leaf signature) can use a pin. Older helpers always prompt.
fn pin_eligible(cert: &Value) -> bool {
    let parse = |key: &str| {
        let value = cert[key].as_str()?;
        if value.len() != 20 || !value.ends_with('Z') {
            return None;
        }
        let date = chrono::DateTime::parse_from_rfc3339(value).ok()?;
        (date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) == value).then_some(date)
    };
    let (Some(start), Some(end)) = (parse("validFrom"), parse("validTo")) else {
        return false;
    };
    let now = chrono::Utc::now();
    cert["pinEligible"] == true
        && start <= now
        && now < end
        && ["subject", "issuer"].iter().all(|key| {
            cert[*key]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        })
}

fn pointer(flags: u32) -> bool {
    matches!(
        flags,
        0x800 | 0x1000 | 0x2000 | 0x4000 | 0x9000 | 0xa000 | 0xc000
    ) || (matches!(flags & !0x1ff, 0x200 | 0x400) && flags & 0x1ff != 0)
}

fn allowed(kind: &str, p: &Value, screen: (u32, u32), clipboard: bool) -> bool {
    let Some(fields) = p.as_object() else {
        return false;
    };
    match kind {
        "mouse" => {
            fields.len() == 3
                && number(p, "x").is_some_and(|x| x < screen.0)
                && number(p, "y").is_some_and(|y| y < screen.1)
                && number(p, "flags").is_some_and(pointer)
        }
        "key" => {
            fields.len() == 3
                && matches!(number(p, "scanCode"), Some(1..=255))
                && p["extended"].is_boolean()
                && p["down"].is_boolean()
        }
        "text" | "clipboard" => {
            fields.len() == 1
                && (kind != "clipboard" || clipboard)
                && p["text"].as_str().is_some_and(|s| {
                    !s.contains('\0') && s.len() <= if kind == "text" { 4096 } else { 128 * 1024 }
                })
        }
        "resize" => fields.len() == 2 && size(p).is_some(),
        _ => false,
    }
}

impl Session {
    pub fn input(&self, key: &str, event: Envelope) -> AppResult<()> {
        let mut state = self.lock();
        self.expire_preview(&mut state);
        if event.version != 1
            || event.sid != self.sid
            || !state.matches_socket(key, &event.view_id)
            || event.generation != state.authority.generation
            || state.closed
            || !(event.request_id.is_u64()
                || event.request_id.as_str().is_some_and(super::valid_id))
        {
            return Err(denied());
        }
        let p = event.payload;
        let fields = p.as_object().ok_or_else(invalid)?.len();
        let kind = event.kind.as_str();
        if state.preview.as_ref().is_some_and(|p| p.target.key == key) {
            if kind == "ack" && fields == 1 {
                return self.preview_ack(&mut state, number(&p, "seq").ok_or_else(invalid)?);
            }
            return Err(denied());
        }
        if state.home.as_ref().is_some_and(|v| v.key == key) {
            return if kind == "reclaim" && fields == 0 {
                self.request_return(&mut state)
            } else {
                Err(denied())
            };
        }
        match kind {
            "return" if fields == 0 => self.request_return(&mut state),
            "certificateDecision" if fields == 2 => {
                let accept = p["accept"].as_bool().ok_or_else(invalid)?;
                let remember = p["remember"].as_bool().ok_or_else(invalid)?;
                let cert = state.certificate.take().ok_or_else(denied)?;
                // Only an explicit decision by the current owner can stage a pin.
                self.command(kind, json!({"accept":accept,"remember":false}))?;
                if accept && remember && pin_eligible(&cert) {
                    state.remember = cert["fingerprint"].as_str().map(str::to_owned);
                }
                Ok(())
            }
            "releaseAll" if fields == 0 => self.command(kind, p),
            "refresh" if fields == 0 && state.size.is_some() && state.certificate.is_none() => {
                // Rebase pixels only. Replay current evidence under the same
                // owner without retiring Explorer's outstanding paste.
                if !state.moving() && (state.has_snapshot() || self.files_current(&state)) {
                    if let Some(view) = &state.view {
                        self.notify(&state, view, "capabilities", self.owner_caps(&state));
                    }
                }
                // A preview already requested the next full frame. Do not
                // invalidate it again on visibility or native fallback events.
                if state.preview.is_some() && state.flow.waiting_for_full() {
                    return Ok(());
                }
                self.refresh(&mut state)
            }
            "ack" if fields == 1 => {
                let seq = number(&p, "seq").ok_or_else(invalid)?;
                if state.native.is_none() {
                    self.acknowledge(&mut state, seq)?;
                }
                Ok(())
            }
            _ => {
                let screen = state.size.ok_or_else(denied)?;
                if state.certificate.is_some()
                    || !state.flow.interactive()
                    || (kind == "resize" && !state.can_resize())
                    || (kind == "clipboard" && state.text_denied())
                    || !allowed(
                        kind,
                        &p,
                        screen,
                        self.sharing.for_view(state.guest).text_to_remote,
                    )
                {
                    return Err(denied());
                }
                self.command(kind, p)
            }
        }
    }

    async fn certificate(&self, p: Value) -> io::Result<()> {
        let fingerprint = p["fingerprint"].as_str().ok_or_else(malformed)?;
        if p["host"].as_str() != Some(self.host.as_str())
            || number(&p, "port") != Some(self.port.into())
            || fingerprint.len() != 64
            || !fingerprint.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(malformed());
        }
        let known: Option<String> =
            sqlx::query_scalar("SELECT fingerprint FROM rdp_certificates WHERE host=? AND port=?")
                .bind(&self.host)
                .bind(i64::from(self.port))
                .fetch_optional(&self.db)
                .await
                .map_err(|_| malformed())?;
        let fingerprint = fingerprint.to_ascii_uppercase();
        let remembered = known
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&fingerprint));
        let changed = p["changed"] == true || (known.is_some() && !remembered);
        let cert = json!({
            "host":self.host,"port":self.port,"fingerprint":fingerprint,
            "subject":p["subject"].as_str().unwrap_or_default(),
            "issuer":p["issuer"].as_str().unwrap_or_default(),
            "validFrom":p["validFrom"].as_str(),
            "validTo":p["validTo"].as_str(),
            "changed":changed, "remembered":remembered,
            "pinEligible":p["pinEligible"]==true && p["changed"].is_boolean()
        });
        let mut state = self.lock();
        if state.closed || state.revoked || state.certificate.is_some() {
            return Err(malformed());
        }
        self.fail_preview(&mut state);
        self.reset_files(&mut state);
        state.reset_flow(false);
        state.flow.cursor = None;
        self.stop_native(&mut state);
        state.remember = None;
        if remembered
            && !changed
            && pin_eligible(&cert)
            && state.started
            && state.detached.is_none()
            && state
                .view
                .as_ref()
                .is_some_and(|owner| !owner.tx.is_closed())
        {
            return self
                .command(
                    "certificateDecision",
                    json!({"accept":true,"remember":false}),
                )
                .map_err(|_| malformed());
        }
        state.certificate = Some(cert.clone());
        self.emit(&state, "certificate", cert);
        Ok(())
    }

    pub(super) async fn receive(&self, packet: Packet) -> io::Result<()> {
        let event = match packet {
            Packet::Binary(bytes) => {
                let mut state = self.lock();
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                let _ = state.shared.observe_frame();
                self.expire_preview(&mut state);
                if (state.view.is_none() && state.preview.is_none()) || state.flow.stale(&bytes) {
                    return Ok(());
                }
                // PNG batches still in the pipe at the switch cannot appear
                // on the new native surface, even before its first full frame.
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                if state.shared.active() {
                    // Old PNGs were filtered by stale() above. A current
                    // canvas batch here means the Unix producer left shared
                    // mode without a receipt. Rebase instead of waiting on it.
                    #[cfg(unix)]
                    self.fallback(&mut state, "shared_transport");
                    return Ok(());
                }
                let (width, height) = state.size.ok_or_else(malformed)?;
                if state.certificate.is_some() {
                    return Err(malformed());
                }
                let frame = Frame::parse(bytes, width, height)?;
                if state.flow.offer(&frame) {
                    if frame.full {
                        // A full batch can advance epoch without a resize event.
                        // Keep the new helper state for ACK, discard queued output.
                        state.clear_cursor_notice();
                    }
                    if let Some(binding) = &state.native {
                        if binding.submit(frame).is_err() {
                            self.fallback(&mut state, "native_busy");
                        }
                    } else {
                        if let Some(preview) = state
                            .preview
                            .as_mut()
                            .filter(|p| p.seq.is_none() && frame.full)
                        {
                            preview.seq = Some(frame.seq);
                            if preview.target.submit(frame.clone()).is_err() {
                                self.fail_preview(&mut state);
                            }
                        }
                        if let Some(owner) = &state.view {
                            if let Err(e) = owner.submit(frame) {
                                if !owner.tx.is_closed() && state.preview.is_none() {
                                    return Err(e);
                                }
                            }
                        }
                    }
                } else if state.flow.needs_refresh() {
                    self.refresh(&mut state).map_err(|_| malformed())?;
                }
                return Ok(());
            }
            Packet::Event(event) => event,
        };
        let p = event.payload;
        let kind = event.kind.as_str();
        match kind {
            #[cfg(any(
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            "sharedFrame" | "sharedBound" | "sharedFailed" => self.receive_shared(kind, p).await?,
            "certificate" => self.certificate(p).await?,
            "cursor" => self.receive_cursor(p),
            #[cfg(feature = "desktop")]
            name if name.starts_with("directoryMapping") => self.receive_mapping(name, p)?,
            #[cfg(not(feature = "desktop"))]
            name if name.starts_with("directoryMapping") => return Err(malformed()),
            name if name.starts_with("fileClipboard") => self.receive_files(name, p),
            "ready" | "resize" => {
                let (width, height) = size(&p).ok_or_else(malformed)?;
                let remember = {
                    let mut state = self.lock();
                    if state.closed || state.revoked || state.certificate.is_some() {
                        return Err(malformed());
                    }
                    // A geometry update is not proof of a successful login.
                    if kind == "ready" {
                        #[cfg(feature = "desktop")]
                        state.mapping.ready(&p)?;
                        #[cfg(not(feature = "desktop"))]
                        if p.get("directoryMapping").is_some() {
                            return Err(malformed());
                        }
                        state.remember.take()
                    } else {
                        None
                    }
                };
                if let Some(fingerprint) = remember {
                    sqlx::query("INSERT OR REPLACE INTO rdp_certificates(host,port,fingerprint) VALUES(?,?,?)")
                        .bind(&self.host).bind(i64::from(self.port)).bind(fingerprint)
                        .execute(&self.db).await.map_err(|_| malformed())?;
                }
                let mut state = self.lock();
                if kind == "ready" {
                    self.files_ready(&mut state, &p)?;
                }
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                if kind == "ready" {
                    state.shared.negotiate(&p);
                }
                // Re-arm the read-only client's one ACK for the new geometry.
                if let Some(preview) = &mut state.preview {
                    preview.seq = None;
                    preview.delivered = false;
                }
                if let Some(preview) = &state.preview {
                    if !self.notify(
                        &state,
                        &preview.target,
                        "ready",
                        json!({"width":width,"height":height,"preview":true}),
                    ) {
                        self.fail_preview(&mut state);
                    }
                }
                state.reset_flow(kind == "resize");
                if kind == "ready" {
                    state.flow.cursor = (p["cursor"].as_u64() == Some(1)).then(Default::default);
                    #[cfg(unix)]
                    if let Some(drive) = &self.drive {
                        drive.negotiate_close(p["driveClose"].as_u64());
                    }
                }
                state.drop_native();
                state.size = Some((width, height));
                self.emit(&state, kind, json!({"width":width,"height":height}));
                #[cfg(feature = "desktop")]
                if kind == "ready" && state.mapping.bound() {
                    self.emit(&state, "capabilities", self.owner_caps(&state));
                }
            }
            "capabilities" => {
                let mut state = self.lock();
                if let Some(caps) = state.update_caps(&p)? {
                    self.emit(&state, kind, self.owner_caps(&state));
                    if let Some(preview) = &state.preview {
                        self.notify(
                            &state,
                            &preview.target,
                            kind,
                            caps.payload(self.sharing.for_view(!state.guest)),
                        );
                    }
                }
            }
            "clipboard" => {
                let state = self.lock();
                if !state.text_denied()
                    && self.sharing.for_view(state.guest).text_from_remote
                    && allowed(kind, &p, (0, 0), true)
                {
                    self.emit(&state, kind, p);
                }
            }
            "fileWarning" if self.sharing.drive && p["code"] == "RDP_DRIVE_LIMIT" => {
                let state = self.lock();
                if let Some(view) = &state.view {
                    if view.tx.capacity() > 2 {
                        self.notify(&state, view, kind, json!({"code":"RDP_DRIVE_LIMIT"}));
                    }
                }
            }
            "error" => {
                self.lock().remember = None;
                // Never relay a raw helper diagnostic, it may contain a private path.
                let code = p["code"]
                    .as_str()
                    .filter(|s| {
                        s.len() <= 64
                            && !s.is_empty()
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                    .unwrap_or("RDP_HELPER_ERROR");
                self.emit(
                    &self.lock(),
                    kind,
                    json!({"code":code,"message":"RDP connection or operation failed"}),
                );
            }
            "closed" => self.finish(),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rdp_validates_inputs_and_grants() {
        let screen = (1280, 720);
        assert!(allowed(
            "mouse",
            &json!({"x":0,"y":719,"flags":0x9000}),
            screen,
            false
        ));
        assert!(!allowed(
            "mouse",
            &json!({"x":1280,"y":0,"flags":0x800}),
            screen,
            false
        ));
        assert!(!allowed(
            "mouse",
            &json!({"x":0,"y":0,"flags":0xffff}),
            screen,
            false
        ));
        assert!(!allowed(
            "clipboard",
            &json!({"text":"test"}),
            screen,
            false
        ));
        assert!(allowed("clipboard", &json!({"text":"test"}), screen, true));
        assert!(!allowed(
            "key",
            &json!({"scanCode":0,"extended":false,"down":true}),
            screen,
            false
        ));
        assert!(!allowed("connect", &json!({}), screen, true));
    }
}
