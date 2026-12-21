//! Main-thread-only Finder Copy. The worker may show or retire a sheet,
//! but cannot submit its affirmative action, even after a successful read.
use super::super::Decision;
use super::*;
use objc2::{
    define_class,
    runtime::{AnyClass, NSObject, NSObjectProtocol},
    sel, DefinedClass, MainThreadOnly,
};
use objc2_app_kit::{NSAlert, NSApplication, NSButton, NSWindow};
use objc2_foundation::{NSArray, NSNotificationCenter};
use std::{
    cell::{Cell, RefCell},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub(super) fn available() -> bool {
    // Check selectors only. Do not ask for the general pasteboard here.
    let Some(item) = AnyClass::get(c"NSPasteboardItem") else {
        return false;
    };
    unsafe {
        let items: Bool = msg_send![item, instancesRespondToSelector:sel!(setString:forType:)];
        let sheet: Bool = msg_send![NSWindow::class(), instancesRespondToSelector:sel!(beginSheet:completionHandler:)];
        let writer: Bool =
            msg_send![NSPasteboard::class(), instancesRespondToSelector:sel!(writeObjects:)];
        let layout: Bool = msg_send![NSAlert::class(), instancesRespondToSelector:sel!(layout)];
        items.as_bool()
            && sheet.as_bool()
            && writer.as_bool()
            && layout.as_bool()
            && AnyClass::get(c"NSTimer").is_some()
    }
}

fn active(window: &NSWindow) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    let foreground: Bool = unsafe { msg_send![&*app, isActive] };
    foreground.as_bool() && window.isVisible() && !window.isMiniaturized()
}

pub(super) fn parent(lease: &Lease) -> Result<Retained<NSWindow>> {
    MainThreadMarker::new().ok_or(FAILED)?;
    let pin = lease.window.pin.as_ref().ok_or(CHANGED)?;
    let raw = pin.ns_window().map_err(|_| CHANGED)?;
    // SAFETY: Window::capture just checked this Tauri instance on the main
    // thread. Keep the actual NSWindow alive across label/pointer reuse.
    let win = unsafe { Retained::retain(raw.cast::<NSWindow>()) }.ok_or(CHANGED)?;
    if !active(&win) || !key(&win) || win.attachedSheet().is_some() {
        return Err(CHANGED);
    }
    Ok(win)
}

fn key(window: &NSWindow) -> bool {
    let key: Bool = unsafe { msg_send![window, isKeyWindow] };
    key.as_bool()
}

// No delayed providers, text flavor, file promises or move/cut operation.
// The private batch marker is unrelated to session/offer identifiers.
struct Batch {
    items: Retained<NSArray<AnyObject>>,
    urls: Vec<String>,
    nonce: String,
}
impl Batch {
    fn new(urls: Vec<String>) -> Result<Self> {
        if !(1..=64).contains(&urls.len()) {
            return Err(FAILED);
        }
        let nonce = crate::service::rdp::secret();
        let marker = NSString::from_str(MARKER);
        let flavor = NSString::from_str(URL);
        let stamp = NSString::from_str(&nonce);
        let class = AnyClass::get(c"NSPasteboardItem").ok_or(FAILED)?;
        let mut items = Vec::with_capacity(urls.len());
        for url in &urls {
            let value = NSString::from_str(url);
            // SAFETY: these are new unattached NSPasteboardItems.
            unsafe {
                let item: Retained<AnyObject> = msg_send![class, new];
                let file: Bool = msg_send![&*item, setString:&*value forType:&*flavor];
                let tagged: Bool = msg_send![&*item, setString:&*stamp forType:&*marker];
                if !file.as_bool() || !tagged.as_bool() {
                    return Err(FAILED);
                }
                items.push(item);
            }
        }
        Ok(Self {
            items: NSArray::from_retained_slice(&items),
            urls,
            nonce,
        })
    }

    fn verify(&self, board: &NSPasteboard, version: isize, until: Instant) -> Result<()> {
        let marker = NSString::from_str(MARKER);
        let flavor = NSString::from_str(URL);
        // SAFETY: read only this publication, with a stable changeCount on
        // both sides. Compare the full ordered list, including empty files.
        unsafe {
            current(version, sequence(board), until)?;
            let items: Option<Retained<AnyObject>> = msg_send![board, pasteboardItems];
            let items = items.ok_or(FAILED)?;
            let count: usize = msg_send![&*items, count];
            super::super::readback(&self.urls, &self.nonce, count, |i, tag, expected_len| {
                current(version, sequence(board), until)?;
                let item: Retained<AnyObject> = msg_send![&*items, objectAtIndex:i];
                let kind = if tag { &*marker } else { &*flavor };
                let bytes: Option<Retained<NSData>> = msg_send![&*item, dataForType:kind];
                let bytes = bytes.ok_or(CHANGED)?;
                let n: usize = msg_send![&*bytes, length];
                if n != expected_len {
                    return Err(CHANGED);
                }
                Ok(bytes.to_vec())
            })?;
        }
        current(version, sequence(board), until)
    }
}

struct Waiting(Arc<AtomicBool>);
impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// Called on the offer's dedicated file worker, never the UI or IPC reader.
pub(super) fn confirm(
    lease: &Lease,
    version: isize,
    until: Instant,
    urls: Vec<String>,
    guard: &dyn Fn() -> Result<()>,
) -> Result<isize> {
    guard()?;
    let waiting = Waiting(Arc::new(AtomicBool::new(true)));
    let valid = waiting.0.clone();
    let (reply, rx) = mpsc::sync_channel(1);
    lease.call(move |lease, board, dispatch| {
        let mtm = MainThreadMarker::new().ok_or(FAILED)?;
        let owner = parent(lease)?;
        let batch = Batch::new(urls)?;
        let alert = unsafe { NSAlert::new(mtm) };
        let title = NSString::from_str("复制远端文件？ / Copy remote files?");
        let details = NSString::from_str(&format!(
            "将复制 {} 个普通文件，替换剪贴板当前内容。之后仍需在 Finder 中粘贴。\n\nCopying {} files will replace the current clipboard contents. You still need to paste in Finder.",
            batch.urls.len(), batch.urls.len()));
        let no = NSString::from_str("取消 / Cancel");
        let yes = NSString::from_str("复制到本机剪贴板 / Copy to Clipboard");
        // SAFETY: NSAlert supplies the layout only. Use our own button
        // targets and the parent's non-modal sheet API, no completion block.
        unsafe {
            alert.setMessageText(&title);
            alert.setInformativeText(&details);
            let cancel = alert.addButtonWithTitle(&no);
            let copy = alert.addButtonWithTitle(&yes);
            let _: () = msg_send![&*alert, layout];
            let sheet: Retained<NSWindow> = msg_send![&*alert, window];
            cancel.setKeyEquivalent(&NSString::from_str("\r"));
            copy.setKeyEquivalent(&NSString::from_str(""));
            let board = Retained::retain(std::ptr::from_ref(board).cast_mut()).ok_or(FAILED)?;
            let data = Dialog {
                owner,
                sheet,
                _alert: alert,
                cancel,
                copy,
                lease: lease.clone(),
                board,
                batch,
                decision: Decision { version, until, spent: Cell::new(false) },
                valid,
                reply,
                timer: RefCell::new(None),
            };
            let target = AShellRdpFinderCopy::alloc(mtm).set_ivars(data);
            let target: Retained<AShellRdpFinderCopy> = msg_send![super(target), init];
            let d = target.ivars();
            current(version, sequence(&d.board), dispatch.min(until))?;
            if !d.valid.load(Ordering::Acquire) || lease.copy_deadline()? != until
                || !std::ptr::eq(&*parent(lease)?, &*d.owner) {
                return Err(CHANGED);
            }
            target.present(mtm)
        }
    })?;
    loop {
        guard()?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("expired");
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(_) => return Err(CHANGED),
        }
    }
}

struct Dialog {
    owner: Retained<NSWindow>,
    sheet: Retained<NSWindow>,
    _alert: Retained<NSAlert>,
    cancel: Retained<NSButton>,
    copy: Retained<NSButton>,
    lease: Lease,
    board: Retained<NSPasteboard>,
    batch: Batch,
    decision: Decision,
    valid: Arc<AtomicBool>,
    reply: mpsc::SyncSender<Result<isize>>,
    timer: RefCell<Option<Retained<AnyObject>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Dialog]
    struct AShellRdpFinderCopy;

    unsafe impl NSObjectProtocol for AShellRdpFinderCopy {}

    impl AShellRdpFinderCopy {
        #[unsafe(method(ashellCopyFiles:))]
        fn clicked(&self, sender:&NSButton) {
            let d = self.ivars();
            if d.decision.spent.get() { return; }
            let copy = std::ptr::eq(sender, &*d.copy);
            let result = d.decision.decide(copy,
                || d.check(true), || sequence(&d.board), || d.write_now());
            self.finish(result);
        }

        #[unsafe(method(ashellLostFocus:))]
        fn lost_focus(&self, _notification:&AnyObject) {
            // Sticky even if the user comes back before the next timer tick.
            self.ivars().valid.store(false, Ordering::Release);
        }

        #[unsafe(method(ashellCheckCopy:))]
        fn tick(&self, _timer:&AnyObject) {
            let d = self.ivars();
            if d.decision.spent.get() { return; }
            let valid = d.check(false).and_then(|_| current(d.decision.version, sequence(&d.board), d.decision.until));
            if let Err(reason) = valid {
                if !d.decision.spent.replace(true) { self.finish(Err(reason)); }
            }
        }
    }
);

impl Dialog {
    fn attached(&self) -> bool {
        self.owner
            .attachedSheet()
            .is_some_and(|s| std::ptr::eq(&*s, &*self.sheet))
    }

    fn check(&self, clicking: bool) -> Result<()> {
        MainThreadMarker::new().ok_or(FAILED)?;
        if Instant::now() >= self.decision.until {
            return Err("expired");
        }
        let pin = self.lease.window.pin.as_ref().ok_or(CHANGED)?;
        if !self.valid.load(Ordering::Acquire)
            || !self
                .lease
                .window
                .same(&Window::capture(pin.as_ref()).map_err(|_| CHANGED)?)
            || pin.ns_window().map_err(|_| CHANGED)? as usize
                != Retained::as_ptr(&self.owner) as usize
            || !active(&self.owner)
            || !self.attached()
            || !super::super::focus(clicking, key(&self.owner), key(&self.sheet))
            || (clicking && !self.sheet.isVisible())
        {
            return Err(CHANGED);
        }
        // The sheet taking focus may trigger a renderer rebase. A waiting
        // sheet only needs its original lease. Copy still requires interactive
        // control and the exact unextended commit deadline.
        self.lease.live(self.decision.until)?;
        if clicking && self.lease.copy_deadline()? != self.decision.until {
            return Err(CHANGED);
        }
        Ok(())
    }

    fn before_mutation(&self, version: isize) -> Result<()> {
        // A pasteboard-server round trip can outlive a cancellation.
        current(version, sequence(&self.board), self.decision.until)?;
        if !self.valid.load(Ordering::Acquire) || self.lease.copy_deadline()? != self.decision.until
        {
            return Err(CHANGED);
        }
        Ok(())
    }

    // Called directly by the button action only. AppKit has no conditional
    // changeCount CAS. The user's ordinary Copy authorizes replacing the
    // current contents here. A different process can still race the final
    // check and clearContents. Never retry, restore or clear on any failure.
    fn write_now(&self) -> Result<isize> {
        let until = self.decision.until;
        let board = &*self.board;
        self.check(true)?;
        self.before_mutation(self.decision.version)?;
        // SAFETY: synchronous AppKit action, all items already materialized.
        let claimed: isize = unsafe { msg_send![board, clearContents] };
        if claimed <= self.decision.version {
            return Err(CHANGED);
        }
        self.before_mutation(claimed)?;
        let wrote: Bool = unsafe { msg_send![board, writeObjects:&*self.batch.items] };
        if !wrote.as_bool() {
            return Err(FAILED);
        }
        let after = sequence(board);
        if after < claimed {
            return Err(CHANGED);
        }
        self.batch.verify(board, after, until)?;
        self.check(true)?;
        Ok(after)
    }
}

impl AShellRdpFinderCopy {
    fn present(&self, mtm: MainThreadMarker) -> Result<()> {
        let d = self.ivars();
        let center = NSNotificationCenter::defaultCenter();
        let class = AnyClass::get(c"NSTimer").ok_or(FAILED)?;
        // SAFETY: the scheduled main-run-loop timer retains this target until
        // finish. All button and observer registrations are removed there.
        unsafe {
            let timer: Option<Retained<AnyObject>> = msg_send![class,
                scheduledTimerWithTimeInterval: 0.1f64, target: self, selector: sel!(ashellCheckCopy:),
                userInfo: Option::<&AnyObject>::None, repeats: Bool::YES];
            d.timer.replace(Some(timer.ok_or(FAILED)?));
            let app = NSApplication::sharedApplication(mtm);
            let observers: [(&str, &AnyObject); 5] = [
                ("NSApplicationWillResignActiveNotification", &app),
                ("NSWindowWillCloseNotification", &d.owner),
                ("NSWindowWillMiniaturizeNotification", &d.owner),
                ("NSWindowDidResignKeyNotification", &d.sheet),
                ("NSWindowWillCloseNotification", &d.sheet),
            ];
            for (name, object) in observers {
                let name = NSString::from_str(name);
                let _: () = msg_send![&*center, addObserver:self selector:sel!(ashellLostFocus:) name:&*name object:object];
            }
            for button in [&*d.cancel, &*d.copy] {
                button.setTarget(Some(self));
                button.setAction(Some(sel!(ashellCopyFiles:)));
            }
            d.owner.beginSheet_completionHandler(&d.sheet, None);
        }
        Ok(())
    }

    fn finish(&self, result: Result<isize>) {
        let d = self.ivars();
        let Some(timer) = d.timer.take() else {
            return;
        };
        // Retain the target through invalidating the timer's strong reference.
        let _keep = unsafe { Retained::retain(std::ptr::from_ref(self).cast_mut()) };
        unsafe {
            let _: () = msg_send![&*NSNotificationCenter::defaultCenter(), removeObserver:self];
            for button in [&*d.cancel, &*d.copy] {
                button.setAction(None);
                button.setTarget(None);
            }
            if d.attached() {
                d.owner.endSheet(&d.sheet);
            }
            let _: () = msg_send![&*timer, invalidate];
        }
        let _ = d.reply.try_send(result);
    }
}
