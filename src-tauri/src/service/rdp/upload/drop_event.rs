//! Wry synthesizes WindowEvent::DragDrop for a window-content webview.
//! Do not listen to JS (including JS-emitted tauri://drag-drop).
use super::{access, source, Control, Owner, Result, Window, SESSIONS, UNSAFE};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{DragDropEvent, Manager};

const TTL: Duration = Duration::from_secs(5);
pub(super) struct Receipt {
    pub(super) at: Instant,
    pub(super) owners: HashMap<String, Owner>,
    pub(super) paths: Vec<PathBuf>,
}

impl Receipt {
    pub(super) fn consume(
        self,
        sid: &str,
        current: &Owner,
        paths: &[String],
        now: Instant,
    ) -> Result<Vec<PathBuf>> {
        if now.saturating_duration_since(self.at) >= TTL
            || !self.owners.get(sid).is_some_and(|o| o.matches(current))
            || paths.len() != self.paths.len()
            || !self
                .paths
                .iter()
                .zip(paths)
                .all(|(a, b)| a.to_str() == Some(b.as_str()))
        {
            return Err(UNSAFE);
        }
        // Return the OS objects. Even Path equality would normalize aliases.
        Ok(self.paths)
    }
}

static DROPS: LazyLock<Mutex<HashMap<String, Receipt>>> = LazyLock::new(Mutex::default);

pub fn drag_event(window: &tauri::Window, event: &DragDropEvent) {
    if !matches!(
        event,
        DragDropEvent::Enter { .. } | DragDropEvent::Drop { .. }
    ) {
        return;
    }
    DROPS.lock().unwrap().remove(window.label());
    let DragDropEvent::Drop { paths, .. } = event else {
        return;
    };
    let at = Instant::now();
    if source::bounded(paths).is_err() {
        return;
    }
    let views = window.webviews();
    let [view] = views.as_slice() else { return };
    let event_instance = std::ptr::from_ref(&*window.resources_table()) as usize;
    let actual = std::ptr::from_ref(&*view.window().resources_table()) as usize;
    if event_instance != actual {
        return;
    }
    let Ok(caller) = Window::capture(view) else {
        return;
    };
    // Never wait on a busy session in the native drag handler. A missing
    // receipt safely sends the user back to the system picker.
    let sessions: Vec<_> = {
        let Ok(all) = SESSIONS.try_lock() else { return };
        all.values().cloned().collect()
    };
    let mut owners = HashMap::new();
    for session in sessions {
        if !session.sharing.drive || session.drive.is_none() {
            continue;
        }
        let Ok(state) = session.state.try_lock() else {
            continue;
        };
        if let Ok(owner) = Owner::new(&state, &caller, state.authority.generation) {
            owners.insert(session.sid.clone(), owner);
        }
    }
    if owners.is_empty() {
        return;
    }
    let mut drops = DROPS.lock().unwrap();
    if drops.len() >= super::super::SESSION_LIMIT {
        return;
    }
    drops.insert(
        window.label().to_owned(),
        Receipt {
            at,
            owners,
            paths: paths.clone(),
        },
    );
    // A single sweeper, even during a burst of OS events.
    static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SWEEPING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tauri::async_runtime::spawn(async move {
            loop {
                let remaining = {
                    let mut drops = DROPS.lock().unwrap();
                    drops.retain(|_, r| r.at.elapsed() < TTL);
                    let Some(oldest) = drops.values().map(|r| r.at).min() else {
                        SWEEPING.store(false, std::sync::atomic::Ordering::Relaxed);
                        return;
                    };
                    TTL.saturating_sub(oldest.elapsed())
                };
                tokio::time::sleep(remaining).await;
            }
        });
    }
}

pub(super) fn forget(label: &str) {
    DROPS.lock().unwrap().remove(label);
}

pub(super) fn take(control: &Control, window: &Window, paths: &[String]) -> Result<Vec<PathBuf>> {
    take_from(&DROPS, control, window, paths)
}

pub(super) fn take_from(
    drops: &Mutex<HashMap<String, Receipt>>,
    control: &Control,
    window: &Window,
    paths: &[String],
) -> Result<Vec<PathBuf>> {
    let receipt = drops.lock().unwrap().remove(&window.label).ok_or(UNSAFE)?;
    let state = control.current().map_err(|_| super::DENIED)?;
    receipt.consume(
        &control.session.sid,
        &access(control, window, &state)?,
        paths,
        Instant::now(),
    )
}

pub fn window_destroyed(label: &str) {
    DROPS.lock().unwrap().remove(label);
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for session in sessions {
        let mut state = session.lock();
        let owns = state.owns_window(
            label,
            state.view.as_ref().map_or("", |v| &v.id),
            state.authority.generation,
        );
        if owns
            || state
                .uploads
                .pending
                .as_ref()
                .is_some_and(|p| p.owner.window.label == label)
            || state
                .uploads
                .batches
                .values()
                .any(|b| b.owner.window.label == label)
        {
            state.uploads.retire();
        }
    }
}
