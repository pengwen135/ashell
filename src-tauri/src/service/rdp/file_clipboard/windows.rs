//! CF_HDROP is a list of paths, never an authority to follow arbitrary
//! shell objects. The only path-to-handle conversion uses the upload walker.
mod render;
pub(super) fn listen() -> Result<()> {
    render::listen()
}
mod stage;
#[cfg(test)]
#[path = "../tests/file_clipboard/windows.rs"]
mod tests;
use super::super::{save::Window, secret, upload::source::Source};
use super::worker::{Item, Platform, Result, CHANGED, FAILED};
use ::windows::{
    core::w,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{
                GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
            },
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, IsWindowVisible},
    },
};
use stage::Stage;
use std::{
    fs::File,
    os::windows::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

const DROP: u32 = 15;
const MAX_DROP: usize = 512 * 1024;
struct Open;
impl Open {
    fn acquire(hwnd: Option<HWND>) -> Result<Self> {
        // SAFETY: opened and closed by this worker, no await or thread switch.
        unsafe { OpenClipboard(hwnd) }.map_err(|_| FAILED)?;
        Ok(Self)
    }
    fn bytes(&self, format: u32, max: usize) -> Result<Vec<u8>> {
        // SAFETY: system retains the global block until CloseClipboard.
        // Bound the allocation before locking, copy and unlock immediately.
        unsafe {
            let handle = HGLOBAL(GetClipboardData(format).map_err(|_| FAILED)?.0);
            let size = GlobalSize(handle);
            if size == 0 || size > max {
                return Err(FAILED);
            }
            let ptr = GlobalLock(handle).cast::<u8>();
            if ptr.is_null() {
                return Err(FAILED);
            }
            let data = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = GlobalUnlock(handle);
            Ok(data)
        }
    }
    fn has(&self, f: u32) -> bool {
        // SAFETY: queries a format ID, no pointer or ownership transfer.
        unsafe { IsClipboardFormatAvailable(f).is_ok() }
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: one close for a successful open on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct Block(HGLOBAL);
impl Block {
    fn new(bytes: &[u8]) -> Result<Self> {
        // SAFETY: allocate movable storage as required by SetClipboardData.
        unsafe {
            let block =
                Self(GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()).map_err(|_| FAILED)?);
            let ptr = GlobalLock(block.0).cast::<u8>();
            if ptr.is_null() {
                return Err(FAILED);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            let _ = GlobalUnlock(block.0);
            Ok(block)
        }
    }
    fn put(self, _open: &Open, format: u32) -> Result<()> {
        self.transfer(format)
    }
    fn transfer(self, format: u32) -> Result<()> {
        // SAFETY: successful SetClipboardData transfers ownership to Windows.
        let HGLOBAL(pointer) = self.0;
        unsafe { SetClipboardData(format, Some(HANDLE(pointer))) }.map_err(|_| FAILED)?;
        std::mem::forget(self);
        Ok(())
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: only untransferred blocks reach Drop.
        unsafe {
            let _ = GlobalFree(Some(self.0));
        }
    }
}

pub(super) fn sequence() -> Result<u32> {
    // SAFETY: zero denotes unavailable access, never a usable lease.
    let value = unsafe { GetClipboardSequenceNumber() };
    (value != 0).then_some(value).ok_or(FAILED)
}

const UNICODE: u32 = 13;
const DIB: u32 = 8;
const MAX_DIB: usize = 16 * 1024 * 1024;

fn valid_dib(bytes: &[u8]) -> bool {
    if bytes.len() < 40 || bytes.len() > MAX_DIB {
        return false;
    }
    let u32at = |n: usize| u32::from_le_bytes(bytes[n..n + 4].try_into().unwrap());
    let i32at = |n: usize| i32::from_le_bytes(bytes[n..n + 4].try_into().unwrap());
    let header = u32at(0);
    if !matches!(header, 40 | 108 | 124)
        || i32at(4) <= 0
        || i32at(8) == 0
        || i32at(8).unsigned_abs() > 8192
    {
        return false;
    }
    let planes = u16::from_le_bytes(bytes[12..14].try_into().unwrap());
    let bits = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
    let compression = u32at(16);
    planes == 1 && matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) && compression == 0
}

fn text_writable(files: bool, text: bool, empty: bool) -> bool {
    !files && (text || empty)
}

fn encode_text(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn kind(own: bool, files: bool, text: bool) -> &'static str {
    match (own, files, text) {
        (true, _, _) => "own",
        (_, true, _) => "files",
        (_, _, true) => "text",
        _ => "other",
    }
}

fn decode_text(bytes: &[u8]) -> Result<String> {
    let mut units = Vec::new();
    for pair in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([pair[0], pair[1]]);
        if u == 0 {
            let text = String::from_utf16(&units).map_err(|_| FAILED)?;
            return (text.len() <= 128 * 1024).then_some(text).ok_or(FAILED);
        }
        units.push(u);
    }
    Err(FAILED)
}

pub(super) fn boundary(
    window: &Window,
    action: &str,
    expected: Option<u32>,
    text: Option<&str>,
    guard: &dyn Fn() -> Result<()>,
    authorize_write: &dyn Fn() -> Result<()>,
) -> Result<serde_json::Value> {
    use serde_json::json;
    let hwnd = window
        .pin
        .as_ref()
        .ok_or(FAILED)?
        .hwnd()
        .map_err(|_| FAILED)?;
    let check = || {
        guard()?;
        if unsafe { GetForegroundWindow() != hwnd || !IsWindowVisible(hwnd).as_bool() } {
            return Err(CHANGED);
        }
        Ok(())
    };
    let marker = unsafe { RegisterClipboardFormatW(w!("AShell.Private.RDP.Files.v1")) };
    if marker == 0 {
        return Err(FAILED);
    }
    check()?;
    let open = Open::acquire(Some(hwnd))?;
    let seq = sequence()?;
    if expected.is_some_and(|s| s != seq) {
        return Err(CHANGED);
    }
    // Windows synthesizes CF_UNICODETEXT from ANSI/OEM using CF_LOCALE.
    // Ask Windows for the conversion instead of decoding an assumed code page.
    let formats = unsafe {
        [
            RegisterClipboardFormatW(w!("FileGroupDescriptorW")),
            RegisterClipboardFormatW(w!("FileGroupDescriptor")),
            RegisterClipboardFormatW(w!("FileContents")),
            RegisterClipboardFormatW(w!("Shell IDList Array")),
        ]
    };
    if formats.contains(&0) {
        return Err(FAILED);
    }
    let files = open.has(DROP) || formats.into_iter().any(|f| open.has(f));
    let plain = open.has(UNICODE) || open.has(1) || open.has(7);
    let ty = kind(open.has(marker), files, plain);
    check()?;
    match action {
        "snapshot" => Ok(json!({"sequence":seq,"kind":ty})),
        "read" if ty == "text" => {
            let value = decode_text(&open.bytes(UNICODE, 256 * 1024 + 64)?)?;
            check()?;
            if sequence()? != seq {
                return Err(CHANGED);
            }
            Ok(json!({"sequence":seq,"kind":ty,"text":value}))
        }
        "write" | "manualWrite"
            if text_writable(files, plain, unsafe {
                ::windows::Win32::System::DataExchange::CountClipboardFormats() == 0
            }) =>
        {
            let bytes = encode_text(text.ok_or(FAILED)?);
            let value = Block::new(&bytes)?;
            let token = Block::new(secret().as_bytes())?;
            let exclude = unsafe {
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"))
            };
            let local = Block::new(&[0; 4])?;
            check()?;
            if exclude == 0 || sequence()? != seq {
                return Err(CHANGED);
            }
            // Consume only while OpenClipboard excludes competing copies.
            authorize_write()?;
            unsafe { EmptyClipboard() }.map_err(|_| FAILED)?;
            local.put(&open, exclude)?;
            token.put(&open, marker)?;
            check()?;
            value.put(&open, UNICODE)?;
            Ok(json!({"sequence":sequence()?,"kind":"own"}))
        }
        _ => Err(FAILED),
    }
}

fn paths(bytes: &[u8]) -> Result<Vec<PathBuf>> {
    if bytes.len() < 24 || bytes.len() > MAX_DROP || bytes.len() % 2 != 0 {
        return Err(FAILED);
    }
    let n = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if n < 20 || n % 2 != 0 || n > bytes.len() - 4 || bytes[16..20] != 1u32.to_le_bytes() {
        return Err(FAILED);
    }
    let mut names = Vec::new();
    let mut units = Vec::new();
    for (index, b) in bytes[n..].chunks_exact(2).enumerate() {
        let u = u16::from_le_bytes([b[0], b[1]]);
        if u != 0 {
            if units.len() >= 4096 {
                return Err(FAILED);
            }
            units.push(u);
        } else if units.is_empty() {
            if names.is_empty() || bytes[n + index * 2..].iter().any(|&b| b != 0) {
                return Err(FAILED);
            }
            return Ok(names);
        } else {
            let text = String::from_utf16(&units).map_err(|_| FAILED)?;
            let raw = text.as_bytes();
            if names.len() >= 64
                || raw.len() > 4096
                || raw.len() <= 3
                || !raw[0].is_ascii_alphabetic()
                || &raw[1..3] != b":\\"
                || text[3..]
                    .split('\\')
                    .any(|s| !super::super::storage::component(s))
            {
                return Err(FAILED);
            }
            names.push(PathBuf::from(text));
            units.clear();
        }
    }
    Err(FAILED)
}

fn drop_list(paths: &[&Path]) -> Result<Vec<u8>> {
    let mut data = vec![0; 20];
    data[0] = 20;
    data[16] = 1;
    for path in paths {
        for unit in path.to_str().ok_or(FAILED)?.encode_utf16().chain(Some(0)) {
            data.extend_from_slice(&unit.to_le_bytes());
        }
    }
    data.extend_from_slice(&[0, 0]);
    Ok(data)
}

fn copy_only(bytes: &[u8]) -> bool {
    // Explorer may also permit creating a shortcut. Never accept MOVE.
    bytes.len() >= 4 && matches!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), 1 | 5)
}

struct Local {
    source: Option<Source>,
    file: Option<File>,
    path: PathBuf,
    directory: bool,
    relative: String,
}
impl Local {
    fn open(path: PathBuf, relative: String) -> Result<Self> {
        let meta = std::fs::symlink_metadata(&path).map_err(|_| FAILED)?;
        if !super::super::storage::ordinary(&meta) {
            return Err(FAILED);
        }
        if meta.is_dir() {
            return Ok(Self {
                source: None,
                file: None,
                path,
                directory: true,
                relative,
            });
        }
        let source = Source::clipboard(path.clone()).map_err(|_| FAILED)?;
        let file = source.reader().map_err(|_| FAILED)?;
        let attr = file.metadata().map_err(|_| FAILED)?.file_attributes();
        if attr & (0x1000 | 0x40000 | 0x400000) != 0 {
            return Err(FAILED);
        }
        let mut source = source;
        source.relative = relative.clone();
        Ok(Self {
            source: Some(source),
            file: Some(file),
            path,
            directory: false,
            relative,
        })
    }
    fn verify(&self) -> Result<()> {
        let meta = std::fs::symlink_metadata(&self.path).map_err(|_| CHANGED)?;
        if !super::super::storage::ordinary(&meta) || meta.is_dir() != self.directory {
            return Err(CHANGED);
        }
        if let (Some(source), Some(file)) = (&self.source, &self.file) {
            source.verify(file).map_err(|_| CHANGED)?;
        }
        Ok(())
    }
}

fn collect_tree(path: PathBuf, relative: String, out: &mut Vec<Local>) -> Result<()> {
    let meta = std::fs::symlink_metadata(&path).map_err(|_| FAILED)?;
    if !super::super::storage::ordinary(&meta) {
        return Err(FAILED);
    }
    if meta.is_dir() {
        out.push(Local::open(path.clone(), relative.clone())?);
        let mut names = std::fs::read_dir(&path)
            .map_err(|_| FAILED)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| FAILED)?;
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let name = entry.file_name().into_string().map_err(|_| FAILED)?;
            if !super::super::storage::component(&name) {
                return Err(FAILED);
            }
            let child = if relative.is_empty() {
                name.clone()
            } else {
                format!("{}\\{}", relative, name)
            };
            collect_tree(entry.path(), child, out)?;
            if out.len() > 64 {
                return Err(FAILED);
            }
        }
    } else {
        out.push(Local::open(path, relative)?);
    }
    Ok(())
}

pub(super) struct Clipboard {
    hwnd: HWND,
    seq: u32,
    marker: u32,
    effect: u32,
    token: String,
    sources: Vec<Local>,
    stage: Option<Stage>,
    published: bool,
    owner: Option<render::Owner>,
    rendering: bool,
    image: Option<Vec<u8>>,
}

impl Clipboard {
    pub(super) fn new(window: &Window, version: u32) -> Result<Self> {
        let hwnd = window
            .pin
            .as_ref()
            .ok_or(FAILED)?
            .hwnd()
            .map_err(|_| FAILED)?;
        // SAFETY: static, null-terminated format names. No file content.
        let (marker, effect) = unsafe {
            (
                RegisterClipboardFormatW(w!("AShell.Private.RDP.Files.v1")),
                RegisterClipboardFormatW(w!("Preferred DropEffect")),
            )
        };
        if marker == 0 || effect == 0 || sequence()? != version {
            return Err(FAILED);
        }
        Ok(Self {
            hwnd,
            seq: version,
            marker,
            effect,
            token: secret(),
            sources: Vec::new(),
            stage: None,
            published: false,
            owner: None,
            rendering: false,
            image: None,
        })
    }

    fn owner_hwnd(&self) -> HWND {
        self.owner.as_ref().map_or(self.hwnd, |o| o.0)
    }

    fn owns(&self, open: &Open) -> bool {
        // SAFETY: check both the live native owner and our private marker.
        (unsafe { GetClipboardOwner().ok() == Some(self.owner_hwnd()) })
            && open
                .bytes(self.marker, 64)
                .is_ok_and(|b| b.starts_with(self.token.as_bytes()))
    }
}

impl Platform for Clipboard {
    fn version(&self) -> Option<u32> {
        Some(self.seq)
    }
    fn check(&self) -> Result<()> {
        if sequence()? != self.seq || !unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            return Err(CHANGED);
        }
        Ok(())
    }
    fn initiating(&self) -> Result<()> {
        if unsafe { GetForegroundWindow() != self.hwnd || !IsWindowVisible(self.hwnd).as_bool() } {
            return Err(CHANGED);
        }
        self.check()
    }
    fn select(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<Option<Vec<Item>>> {
        let names = {
            guard()?;
            let open = Open::acquire(None)?;
            self.initiating()?;
            if !open.has(DROP) {
                if open.has(DIB) {
                    let bytes = open.bytes(DIB, MAX_DIB)?;
                    if !valid_dib(&bytes) {
                        return Err(FAILED);
                    }
                    self.image = Some(bytes);
                    return Ok(Some(vec![Item {
                        name: "clipboard.dib".into(),
                        size: self.image.as_ref().unwrap().len() as u64,
                        kind: super::worker::ItemKind::ImageDib,
                    }]));
                }
                return Ok(None);
            }
            if open.has(self.marker)
                || !open.has(self.effect)
                || !copy_only(&open.bytes(self.effect, 64)?)
            {
                return Err(FAILED);
            }
            let names = paths(&open.bytes(DROP, MAX_DROP)?)?;
            self.check()?;
            names
        };
        let mut items = Vec::new();
        for path in names {
            guard()?;
            self.check()?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(FAILED)?
                .to_owned();
            let start = self.sources.len();
            collect_tree(path, name, &mut self.sources)?;
            for source in &self.sources[start..] {
                let item = if source.directory {
                    Item {
                        name: source.relative.clone(),
                        size: 0,
                        kind: super::worker::ItemKind::Directory,
                    }
                } else {
                    let s = source.source.as_ref().ok_or(FAILED)?;
                    Item {
                        name: s.relative.clone(),
                        size: s.size(),
                        kind: super::worker::ItemKind::File,
                    }
                };
                items.push(item);
            }
        }
        Ok(Some(items))
    }
    fn verify_sources(&self) -> Result<()> {
        for source in &self.sources {
            source.verify()?;
        }
        self.check()
    }
    fn verify(&self) -> Result<()> {
        self.verify_sources()?;
        if let Some(stage) = &self.stage {
            stage.paths()?;
        }
        self.check()
    }
    fn read(&self, index: usize, offset: u64, len: usize) -> Result<Vec<u8>> {
        if let Some(image) = &self.image {
            if index != 0 || offset > image.len() as u64 || len > image.len() - offset as usize {
                return Err(FAILED);
            }
            return Ok(image[offset as usize..offset as usize + len].to_vec());
        }
        let source = self.sources.get(index).ok_or(FAILED)?;
        source.verify()?;
        let file = source.file.as_ref().ok_or(FAILED)?;
        let mut bytes = vec![0; len];
        let mut n = 0;
        while n < len {
            self.check()?;
            let got = file
                .seek_read(&mut bytes[n..], offset + n as u64)
                .map_err(|_| FAILED)?;
            if got == 0 {
                return Err(CHANGED);
            }
            n += got;
        }
        source.verify()?;
        self.check()?;
        Ok(bytes)
    }
    fn stage(&mut self, items: &[Item]) -> Result<()> {
        let parent: PathBuf = std::env::temp_dir().components().collect();
        self.stage = Some(Stage::new(&parent, items)?);
        Ok(())
    }
    fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> Result<()> {
        self.stage
            .as_mut()
            .ok_or(FAILED)?
            .write(index, offset, bytes)
    }
    fn advertise(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<bool> {
        self.owner = Some(render::Owner::new()?);
        let marker = Block::new(self.token.as_bytes())?;
        let effect = Block::new(&1u32.to_le_bytes())?;
        let exclude =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        if exclude == 0 {
            return Err(FAILED);
        }
        let local = Block::new(&[0; 4])?;
        let open = Open::acquire(Some(self.owner_hwnd()))?;
        self.initiating()?;
        guard()?;
        unsafe { EmptyClipboard() }.map_err(|_| FAILED)?;
        local.put(&open, exclude)?;
        marker.put(&open, self.marker)?;
        effect.put(&open, self.effect)?;
        guard()?;
        // A null return is normal for delayed formats. Check registration
        // without calling GetClipboardData, which would itself request bytes.
        unsafe {
            let _ = SetClipboardData(DROP, None);
            let _ = SetClipboardData(DIB, None);
        }
        self.seq = sequence()?;
        self.published = true;
        if !open.has(DROP) || !self.owns(&open) {
            return Err(FAILED);
        }
        Ok(true)
    }
    fn delayed_owner(&self) -> bool {
        self.published
    }
    fn rendering(&self) -> bool {
        self.rendering
    }
    fn render(
        &mut self,
        guard: &dyn Fn() -> Result<()>,
        fetch: &mut dyn FnMut(&mut dyn Platform) -> Result<()>,
    ) -> Result<()> {
        let hwnd = self.owner_hwnd();
        loop {
            guard()?;
            self.check()?;
            if let Some(result) = render::pump(hwnd, || {
                guard()?;
                self.check()?;
                self.rendering = true;
                fetch(self)?;
                self.publish(guard)
            }) {
                self.rendering = false;
                return result;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }
    fn publish(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<()> {
        let stage = self.stage.as_ref().ok_or(FAILED)?;
        stage.readback(&|| {
            guard()?;
            self.check()
        })?;
        if let Some(image) = stage.image()? {
            let block = Block::new(&image)?;
            guard()?;
            self.check()?;
            if !self.rendering || unsafe { GetClipboardOwner().ok() } != Some(self.owner_hwnd()) {
                return Err(CHANGED);
            }
            block.transfer(DIB)?;
            self.seq = sequence()?;
            return Ok(());
        }
        let files = Block::new(&drop_list(&stage.paths()?)?)?;
        guard()?;
        self.check()?;
        if !self.rendering || unsafe { GetClipboardOwner().ok() } != Some(self.owner_hwnd()) {
            return Err(CHANGED);
        }
        // WM_RENDERFORMAT runs with the requesting app holding the clipboard.
        // Never reopen or empty it here.
        files.transfer(DROP)?;
        self.seq = sequence()?;
        Ok(())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        if !self.published {
            return;
        }
        // Another application may have copied something in the meantime.
        // Even if busy, release all staged handles. Never clear by HWND alone.
        for attempt in 0..4 {
            if self.check().is_err() {
                return;
            }
            let Ok(open) = Open::acquire(Some(self.owner_hwnd())) else {
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                continue;
            };
            if self.check().is_ok() && self.owns(&open) && self.check().is_ok() {
                // SAFETY: the same sequence, marker and native owner under lock.
                unsafe {
                    let _ = EmptyClipboard();
                }
            }
            return;
        }
    }
}
