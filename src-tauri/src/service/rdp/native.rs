//! Renderer ownership is tied to one attachment, not to the lifetime of a login.
//! All compositor work runs outside the session mutex.
use super::{AppResult, Frame, FrameConsumer, Session, State};
use serde_json::json;
use std::io;
use tokio::sync::mpsc;

#[cfg(any(
    test,
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
pub(super) mod cursor;

#[cfg(all(windows, feature = "desktop"))]
mod win;
#[cfg(all(windows, feature = "desktop"))]
pub use win::{available, register, window_event};
#[cfg(all(
    feature = "desktop",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(super) mod linux;
#[cfg(all(
    feature = "desktop",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) use linux::prepare_x11;
#[cfg(all(
    feature = "desktop",
    target_os = "macos",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(super) mod macos;
#[cfg(any(
    test,
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
pub(super) mod unix;
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use unix::{available, register, window_event};
#[cfg(not(any(
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
pub async fn available() -> bool {
    false
}

// A new webview gets a fresh serial even if the OS reuses a handle.
// Never use the public rendezvous ID as a binding key.
#[cfg(any(
    test,
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct WindowKey {
    pub owner: usize,
    pub serial: u64,
}

pub(super) struct Binding {
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    pub window: WindowKey,
    pub id: u64,
    pub frames: mpsc::Sender<Frame>,
}

#[cfg(all(windows, feature = "desktop"))]
impl Drop for Binding {
    fn drop(&mut self) {
        win::retire(self.window, self.id);
    }
}

#[cfg(any(test, feature = "desktop"))]
pub(super) fn discard_queued(rx: &mut mpsc::Receiver<Frame>) {
    while rx.try_recv().is_ok() {}
}

impl FrameConsumer for Binding {
    fn submit(&self, frame: Frame) -> io::Result<()> {
        self.frames
            .try_send(frame)
            .map_err(|_| io::ErrorKind::WouldBlock.into())
    }
}

// The STA may process a detach after the socket, revision or binding has
// changed. Only a pending layout of that same revision can finish in between.
#[cfg(any(
    test,
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
pub(super) struct Detach {
    generation: u64,
    socket: String,
    revision: u64,
    binding: Option<u64>,
    pending: Option<WindowKey>,
}

impl State {
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    pub(super) fn capture_detach(
        &self,
        label: &str,
        view: &str,
        generation: u64,
    ) -> Option<Detach> {
        if !self.owns_window(label, view, generation) {
            return None;
        }
        Some(Detach {
            generation,
            socket: self.view.as_ref()?.key.clone(),
            revision: self.revision,
            binding: self.native.as_ref().map(|b| b.id),
            pending: self.layout_pending,
        })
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
    pub(super) fn can_detach(
        &self,
        window: WindowKey,
        label: &str,
        view: &str,
        request: &Detach,
    ) -> bool {
        self.owns_window(label, view, request.generation)
            && self.allows_window(window)
            && self.revision == request.revision
            && self.view.as_ref().is_some_and(|v| v.key == request.socket)
            && (request.pending == Some(window)
                || self.native.as_ref().map(|b| b.id) == request.binding)
    }

    pub(super) fn drop_native(&mut self) -> Option<u64> {
        #[cfg(all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        self.unix_pane.take();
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
            self.layout_pending = None;
            if self.native_cursor.take().is_some() {
                self.clear_cursor_notice();
            }
        }
        #[cfg(any(
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        {
            #[cfg(windows)]
            if self.native.is_some() && self.pacing.enabled {
                self.pacing.dirty = true;
            }
            self.shared.retire();
        }
        // Closing the queue also wakes the worker when the desktop is idle.
        #[cfg(any(test, feature = "desktop"))]
        self.flow.discard_successor();
        self.native.take().map(|b| b.id)
    }

    #[cfg(any(test, feature = "desktop"))]
    pub(super) fn owns_window(&self, label: &str, view: &str, generation: u64) -> bool {
        !self.closed
            && !self.revoked
            && self.authority.generation == generation
            && self
                .view
                .as_ref()
                .is_some_and(|v| v.id == view && !v.tx.is_closed())
            && if self.guest {
                self.native_guest.as_deref() == Some(view) && guest_id(label) == Some(view)
            } else {
                label == "main"
            }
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
    fn allows_window(&self, window: WindowKey) -> bool {
        self.layout_pending.is_none_or(|key| key == window)
            && self.native.as_ref().is_none_or(|n| n.window == window)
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
    pub(super) fn reserve(
        &mut self,
        window: WindowKey,
        label: &str,
        view: &str,
        generation: u64,
        revision: u64,
    ) -> bool {
        if !self.owns_window(label, view, generation)
            || !self.allows_window(window)
            || self.moving()
            || self.certificate.is_some()
            || self.size.is_none()
            || revision <= self.revision
            || revision > 9_007_199_254_740_991
        {
            return false;
        }
        self.revision = revision;
        self.layout_pending = Some(window);
        true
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
    pub(super) fn bound(&self, id: u64) -> bool {
        !self.closed && self.native.as_ref().is_some_and(|b| b.id == id)
    }
}

impl Session {
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    pub(super) fn window_lost(&self, window: WindowKey, destroy: bool) {
        let mut state = self.lock();
        if state.layout_pending == Some(window) {
            state.layout_pending = None;
        }
        if !state.native.as_ref().is_some_and(|b| b.window == window) {
            return;
        }
        if destroy {
            self.finish_paste(&mut state, false);
            self.stop_native(&mut state);
            state.reset_flow(false);
            let _ = self.command("releaseAll", json!({}));
        } else {
            self.fallback(&mut state, "window_hidden");
        }
    }

    pub(super) fn stop_native(&self, state: &mut State) {
        #[cfg(any(
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        if state.shared.active() {
            if let Some(n) = &state.native {
                let _ = self.command("sharedStop", json!({"id":n.id}));
            }
        }
        state.drop_native();
    }

    #[cfg(any(test, feature = "desktop"))]
    pub(super) fn detach_surface(&self, state: &mut State) -> AppResult<Option<u64>> {
        let id = state.drop_native();
        if id.is_some() {
            self.refresh(state)?;
        }
        Ok(id)
    }

    pub(super) fn refresh(&self, state: &mut State) -> AppResult<()> {
        self.finish_paste(state, false);
        state.reset_flow(true);
        self.command("releaseAll", json!({}))?;
        #[cfg(any(
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        if let Some(id) = state
            .native
            .as_ref()
            .map(|n| n.id)
            .filter(|_| state.shared.supported())
        {
            let size = state.size.ok_or_else(super::invalid)?;
            let epoch = state.flow.epoch().ok_or_else(super::invalid)?;
            match state.shared.start(id, size, epoch) {
                Ok((kind, payload)) => return self.command(kind, payload),
                Err(_) => {
                    state.drop_native();
                    self.emit(state, "nativeFallback", json!({"reason":"shared_mapping"}));
                    // Mapping unavailability is local to this surface. Keep
                    // the session alive when the canvas refresh succeeds.
                    return self.command("refresh", json!({}));
                }
            }
        }
        self.command("refresh", json!({}))
    }

    pub(super) fn acknowledge(&self, state: &mut State, seq: u32) -> AppResult<()> {
        let first = !state.flow.interactive();
        if state.flow.ack(seq) {
            self.command("ack", json!({"seq":seq}))?;
            if state.flow.needs_refresh() {
                self.refresh(state)?;
            } else if first {
                self.publish_cursor(state);
                self.resume_text_source(state);
            }
        }
        Ok(())
    }

    pub(super) fn fallback(&self, state: &mut State, reason: &'static str) {
        let detached = state.drop_native().is_some();
        if detached || reason == "overlay" {
            self.emit(state, "nativeFallback", json!({"reason":reason}));
        }
        if detached {
            let _ = self.refresh(state);
        }
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn presented(&self, id: u64, epoch: u32, seq: u32, full: bool) {
        self.finish_present(self.lock(), id, epoch, seq, full, Some("DX12"));
    }

    // Unix keeps the original allocation receipt until this one transition.
    // A transport-only test consumer has no backend to advertise.
    #[cfg(any(
        test,
        all(
            feature = "desktop",
            any(
                windows,
                all(
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            )
        )
    ))]
    pub(super) fn finish_present(
        &self,
        mut state: std::sync::MutexGuard<'_, State>,
        id: u64,
        epoch: u32,
        seq: u32,
        full: bool,
        backend: Option<&'static str>,
    ) -> bool {
        // Flow clears the base on a full offer and retains it for a delta.
        if !state.bound(id)
            || state.flow.epoch() != Some(epoch)
            || !state.flow.pending(seq)
            || full == state.flow.interactive()
        {
            return false;
        }
        let perf = state.flow.perf();
        state.flow.delivered(seq);
        if self.acknowledge(&mut state, seq).is_ok() {
            // acknowledge can itself trigger refresh or native fallback.
            if !state.bound(id)
                || state.flow.epoch() != Some(epoch)
                || !state.flow.caught_up(seq)
                || state.cursor_owner().is_none()
                || *self.stop.borrow()
            {
                return false;
            }
            // Promote only after real completion, ACK and owner revalidation.
            if let Some(next) = state.flow.promote() {
                if state
                    .native
                    .as_ref()
                    .is_none_or(|b| b.submit(next).is_err())
                {
                    self.fallback(&mut state, "native_busy");
                    return false;
                }
            } else if state.flow.needs_refresh() {
                let _ = self.refresh(&mut state);
                return false;
            }
            let Some(backend) = backend else {
                return true;
            };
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
                if full {
                    state.native_full_ack(epoch);
                }
                let mut payload = json!({
                    "epoch":epoch, "seq":seq, "full":full, "backend":backend
                });
                if let Some(mut perf) = perf {
                    if let Some(rtt) = state
                        .pacing
                        .snapshot
                        .as_ref()
                        .and_then(|p| p["rttMs"].as_u64())
                    {
                        perf["rttMs"] = rtt.into();
                    }
                    payload["perf"] = perf;
                }
                if state.offers_native_cursor() {
                    payload["cursorVersion"] = json!(1);
                }
                self.emit(&state, "nativePresented", payload);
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
            let _ = backend;
            return true;
        }
        false
    }
}

#[cfg(any(test, feature = "desktop"))]
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    sid: String,
    control_token: String,
    view_id: String,
    revision: u64,
    cursor_version: Option<u32>,
    pointer: Option<Pointer>,
    #[cfg(windows)]
    overlay_rect: Option<Overlay>,
    visible: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(all(windows, any(test, feature = "desktop")))]
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Present on enter/move, absent on leave. No remote input is synthesized.
#[cfg(any(test, feature = "desktop"))]
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    epoch: u32,
    x: u32,
    y: u32,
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
mod geometry;
#[cfg(all(windows, feature = "desktop"))]
use geometry::Rect;

#[cfg(any(test, feature = "desktop"))]
impl Layout {
    fn valid(&self) -> bool {
        super::valid_id(&self.sid)
            && super::valid_id(&self.control_token)
            && super::valid_id(&self.view_id)
            && (1..=9_007_199_254_740_991).contains(&self.revision)
            && self.cursor_version.is_none_or(|v| v == 1)
            && self.pointer.is_none_or(|p| {
                self.cursor_version == Some(1) && p.epoch != 0 && p.x < 8192 && p.y < 8192
            })
            && (!self.visible
                || [self.x, self.y, self.width, self.height]
                    .into_iter()
                    .all(f64::is_finite))
    }
}

#[cfg(any(test, feature = "desktop"))]
fn guest_id(label: &str) -> Option<&str> {
    let id = label.strip_prefix("ashell-rdp-")?;
    (id.len() == 36 && uuid::Uuid::parse_str(id).ok()?.hyphenated().to_string() == id).then_some(id)
}

#[cfg(feature = "desktop")]
pub(super) fn trusted(win: &tauri::WebviewWindow) -> bool {
    let Ok(url) = win.url() else { return false };
    win.as_ref().window().label() == win.label() && trusted_source(win.label(), &url)
}

#[cfg(feature = "desktop")]
fn trusted_source(label: &str, url: &tauri::Url) -> bool {
    let origin = (url.scheme(), url.host_str(), url.port());
    let local = matches!(
        origin,
        ("http" | "https", Some("tauri.localhost"), None) | ("tauri", Some("localhost"), None)
    ) || (cfg!(dev) && origin == ("http", Some("localhost"), Some(1420)));
    if !local
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "/" | "/index.html")
        || url.fragment().is_some()
    {
        return false;
    }
    if label == "main" {
        return url.query().is_none();
    }
    let Some(id) = guest_id(label) else {
        return false;
    };
    // Accept any order, but only the three literal fields emitted by newWindow.ts.
    // This also rejects empty fields and encoded aliases of duplicate keys.
    let mut seen = 0;
    for field in url.query().unwrap_or_default().split('&') {
        let bit = match field {
            "newwin=1" => 1,
            "kind=rdp" => 2,
            _ if field.strip_prefix("rendezvous=") == Some(id) => 4,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen == 7
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn rdp_native_layout(window: tauri::WebviewWindow, layout: Layout) -> bool {
    if !trusted(&window) || !layout.valid() {
        return false;
    }
    let Ok(control) = super::authorized(&layout.sid, &layout.control_token) else {
        return false;
    };
    #[cfg(windows)]
    {
        win::layout(window, control.session, control.generation, layout).await
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        unix::layout(window, control.session, control.generation, layout).await
    }
    #[cfg(not(any(
        windows,
        all(
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    {
        let _ = control;
        false
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn rdp_native_detach(
    window: tauri::WebviewWindow,
    sid: String,
    control_token: String,
    view_id: String,
) -> bool {
    if !trusted(&window) {
        return false;
    }
    let Ok(control) = super::authorized(&sid, &control_token) else {
        return false;
    };
    #[cfg(windows)]
    {
        win::detach(&window, &control, &view_id).await
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        unix::detach(&window, &control, &view_id).await
    }
    #[cfg(not(any(
        windows,
        all(
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    {
        let _ = (control, view_id);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::View;
    use super::*;

    #[test]
    fn layout_is_fenced_by_view_revision_and_certificate() {
        let (tx, _rx) = mpsc::channel(1);
        let mut state = State {
            view: Some(View {
                id: "inline".into(),
                key: "key".into(),
                tx,
                cursor: Default::default(),
            }),
            ..Default::default()
        };
        let key = WindowKey {
            owner: 1,
            serial: 1,
        };
        assert!(!state.reserve(key, "main", "inline", 1, 1));
        state.size = Some((1280, 720));
        assert!(!state.reserve(key, "main", "other", 1, 1));
        assert!(state.reserve(key, "main", "inline", 1, 4));
        assert!(!state.reserve(key, "main", "inline", 1, 3));
        assert!(!state.reserve(key, "main", "inline", 1, 4));
        assert!(!state.reserve(key, "main", "inline", 1, u64::MAX));
        state.drop_native();
        assert!(state.layout_pending.is_none());
        assert!(!state.reserve(key, "main", "inline", 1, 4));
        state.certificate = Some(json!({}));
        assert!(!state.reserve(key, "main", "inline", 1, 5));
        state.certificate = None;
        assert!(state.reserve(key, "main", "inline", 1, 5));
        state.guest = true;
        assert!(!state.reserve(key, "main", "inline", 1, 6));
        state.guest = false;
        let mut grant = super::super::Ticket::new(Some("other".into()), 1);
        grant.handover = true;
        state.ticket = Some(grant);
        assert!(!state.reserve(key, "main", "inline", 1, 6));
        state.ticket = None;
        state.closed = true;
        assert!(!state.reserve(key, "main", "inline", 1, 6));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn main_requires_the_local_application_source() {
        let local = tauri::Url::parse("http://tauri.localhost/").unwrap();
        assert!(trusted_source("main", &local));
        assert!(!trusted_source("ashell-win", &local));
        let development = tauri::Url::parse("http://localhost:1420/").unwrap();
        assert_eq!(trusted_source("main", &development), cfg!(dev));
        for url in ["https://tauri.localhost/", "tauri://localhost/"] {
            assert!(trusted_source("main", &tauri::Url::parse(url).unwrap()));
        }
        for url in [
            "https://tauri.localhost.example/",
            "https://other.invalid/",
            "http://tauri.localhost:8000/",
            "http://user@tauri.localhost/",
            "http://localhost:1421/",
            "http://tauri.localhost/other.html",
            "http://tauri.localhost/?newwin=1&kind=rdp",
            "http://tauri.localhost/#guest",
        ] {
            assert!(!trusted_source("main", &tauri::Url::parse(url).unwrap()));
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn guest_requires_the_exact_local_rendezvous_and_label() {
        let id = "d2fdfc01-788a-4633-88e5-91c460acf567";
        let label = format!("ashell-rdp-{id}");
        let query = format!("newwin=1&kind=rdp&rendezvous={id}");
        let accept = |name: &str, url: &str| trusted_source(name, &tauri::Url::parse(url).unwrap());
        for base in [
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
            "tauri://localhost/",
        ] {
            let url = format!("{base}?{query}");
            assert!(accept(&label, &url));
            assert!(accept(
                &label,
                &format!("{base}?rendezvous={id}&newwin=1&kind=rdp")
            ));
            for other in [
                "main",
                "ashell-win",
                "ashell-rdp-",
                "ashell-rdp-d2fdfc01-788a-4633-88e5-91c460acf568",
            ] {
                assert!(!accept(other, &url));
            }
        }
        assert_eq!(
            accept(&label, &format!("http://localhost:1420/?{query}")),
            cfg!(dev)
        );
        for base in [
            "http://tauri.localhost.example/",
            "http://tauri.localhost:1420/",
            "http://localhost:1421/",
            "http://tauri.localhost/other",
            "https://user@tauri.localhost/",
            "file:///index.html",
            "https://127.0.0.1/",
        ] {
            assert!(!accept(&label, &format!("{base}?{query}")));
        }
        let base = "http://tauri.localhost/";
        for extra in [
            "&newwin=1",
            "&kind=rdp",
            "&extra=1",
            "&",
            "#fragment",
            "&rendezvous=",
            "&%72endezvous=x",
            "&kind=ssh",
        ] {
            assert!(!accept(&label, &format!("{base}?{query}{extra}")));
        }
        for bad in [
            query.replace("kind=rdp", "kind=ssh"),
            query.replace("newwin=1", "newwin=0"),
            query.replace("newwin=1&", ""),
            query.replace("kind=rdp&", ""),
            query.replace("rendezvous", "%72endezvous"),
            "newwin=1&kind=rdp".to_owned(),
            String::new(),
        ] {
            assert!(!accept(&label, &format!("{base}?{bad}")));
        }
        for bad in [
            id.to_uppercase(),
            id.replace('-', ""),
            format!("{id}0"),
            "invalid".into(),
        ] {
            assert!(!accept(
                &format!("ashell-rdp-{bad}"),
                &format!("{base}?{}", query.replace(id, &bad))
            ));
        }
    }

    #[test]
    fn layout_matches_invoke_payload() {
        let mut layout: Layout = serde_json::from_value(json!({
            "sid":"session", "controlToken":"control", "viewId":"inline",
            "x":1.5, "y":3, "width":512, "height":300, "visible":true, "revision":7
        }))
        .unwrap();
        assert_eq!(layout.view_id, "inline");
        assert_eq!(layout.control_token, "control");
        assert_eq!(layout.revision, 7);
        assert!(layout.cursor_version.is_none() && layout.pointer.is_none());
        assert!(layout.valid());
        layout.pointer = Some(Pointer {
            epoch: 1,
            x: 0,
            y: 0,
        });
        assert!(!layout.valid());
        layout.cursor_version = Some(2);
        assert!(!layout.valid());
        layout.cursor_version = Some(1);
        assert!(layout.valid());
        layout.pointer = Some(Pointer {
            epoch: 0,
            x: 0,
            y: 0,
        });
        assert!(!layout.valid());
        layout.pointer = None;
        assert!(layout.valid());
        layout.width = f64::INFINITY;
        assert!(!layout.valid());
        layout.visible = false;
        assert!(layout.valid());
        layout.revision = 0;
        assert!(!layout.valid());
    }

    #[test]
    fn pointer_fields_are_an_explicit_strict_layout_extension() {
        let mut wire = json!({
            "sid":"session", "controlToken":"control", "viewId":"inline",
            "x":0,"y":0,"width":200,"height":200,"visible":true,"revision":2,
            "cursorVersion":1, "pointer":{"epoch":2,"x":0,"y":199}
        });
        let parse = |wire: &serde_json::Value| serde_json::from_value::<Layout>(wire.clone());
        assert!(parse(&wire).unwrap().valid());
        wire["pointer"]["extra"] = json!(true);
        assert!(parse(&wire).is_err());
        wire["pointer"] = serde_json::Value::Null;
        let leave = parse(&wire).unwrap();
        assert!(leave.valid() && leave.cursor_version == Some(1) && leave.pointer.is_none());
        wire["cursorVersion"] = json!(2);
        assert!(!parse(&wire).unwrap().valid());
        wire["unknown"] = json!(false);
        assert!(parse(&wire).is_err());
    }
}
