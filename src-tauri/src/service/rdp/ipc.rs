use super::{Session, MAX_JSON};
use crate::errors::{AppError, AppResult};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};

const MAX_FRAME: usize = 72 * 1024 * 1024;

// Offline feature discovery for old installations. The ready message must
// independently echo the marker before we send any new IPC command.
pub(super) const PASTE_V1: &str = "ashell-cliprdr-paste-v1";
pub(super) const SYNC_V1: &str = "ashell-cliprdr-sync-v1-stamped";
pub(super) const PACING: &str = "ashell-frame-pacing-v1";
pub(super) const AUDIO_V1: &str = "ashell-rdpsnd-waveout-v1";
pub(super) const AUDIO_INIT: &str = "ashell-rdpsnd-init-v1";
pub(super) fn supports_paste(path: &std::path::Path) -> bool {
    has_marker(path, PASTE_V1)
}

pub(super) fn has_marker(path: &std::path::Path, marker: &str) -> bool {
    use std::io::Read;
    if !path.is_file() {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut file = file.take(64 * 1024 * 1024);
    let mut buf = vec![0u8; 64 * 1024];
    let mut kept = 0;
    loop {
        let Ok(n) = file.read(&mut buf[kept..]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let end = kept + n;
        if buf[..end]
            .windows(marker.len())
            .any(|part| part == marker.as_bytes())
        {
            return true;
        }
        kept = end.min(marker.len() - 1);
        buf.copy_within(end - kept..end, 0);
    }
}

fn unavailable() -> AppError {
    AppError::User("RDP_HELPER_UNAVAILABLE: ashell-rdp is not installed or executable".into())
}

pub(super) fn helper() -> AppResult<PathBuf> {
    if std::env::var("ASHELL_RDP_ENABLED").as_deref() == Ok("0") {
        return Err(AppError::Forbidden("RDP_DISABLED".into()));
    }
    let path = match std::env::var_os("ASHELL_RDP_HELPER") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()
            .map_err(|_| unavailable())?
            .with_file_name(format!("ashell-rdp{}", std::env::consts::EXE_SUFFIX)),
    };
    if !path.is_absolute() {
        return Err(unavailable());
    }
    #[cfg(not(windows))]
    if !path.is_file() {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path
            .metadata()
            .map_err(|_| unavailable())?
            .permissions()
            .mode()
            & 0o111
            == 0
        {
            return Err(unavailable());
        }
    }
    #[cfg(windows)]
    if !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(unavailable());
    }
    // Capabilities must report the same dependency error as spawn.
    #[cfg(windows)]
    verified_runtime(&path).map_err(|error| match error {
        AppError::User(ref code) if code == "RDP_HELPER_START_FAILED" => runtime_error(),
        other => other,
    })?;
    Ok(path)
}

#[cfg(windows)]
fn runtime_error() -> AppError {
    AppError::User("RDP_RUNTIME_UNAVAILABLE".into())
}

#[cfg(windows)]
fn local_path(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(path.components().next(),Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && path.components().all(|c| match c {
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|s| !s.contains(':') && !s.ends_with([' ', '.'])),
            Component::CurDir | Component::ParentDir => false,
            _ => true,
        })
}

#[cfg(windows)]
pub(super) struct Runtime {
    pub(super) modules: PathBuf,
    // Keep the helper and provider paths pinned until the child exits. WinPR
    // may load legacy.dll well after spawn, during licensing.
    _handles: Vec<std::fs::File>,
}

#[cfg(all(windows, test))]
pub(super) fn private_runtime(helper: &std::path::Path) -> AppResult<Runtime> {
    inspect_runtime(helper, false)
}

// The low-level path/PE fixture uses private_runtime. Both public capability
// discovery and launch additionally require the complete packaged runtime.
#[cfg(windows)]
pub(super) fn verified_runtime(helper: &std::path::Path) -> AppResult<Runtime> {
    inspect_runtime(helper, true)
}

#[cfg(windows)]
fn inspect_runtime(helper: &std::path::Path, complete: bool) -> AppResult<Runtime> {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom};
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    fn pin(path: &Path, directory: bool) -> AppResult<File> {
        let mut opts = OpenOptions::new();
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        if directory {
            opts.access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        } else {
            opts.read(true).share_mode(FILE_SHARE_READ);
        }
        let file = opts.open(path).map_err(|_| runtime_error())?;
        let meta = file.metadata().map_err(|_| runtime_error())?;
        if !super::storage::ordinary(&meta)
            || (directory && !meta.is_dir())
            || (!directory && (!meta.is_file() || meta.len() == 0))
        {
            return Err(runtime_error());
        }
        if !directory {
            // SAFETY: the File owns the live handle and info is an output buffer.
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
                || info.nNumberOfLinks != 1
            {
                return Err(runtime_error());
            }
        }
        Ok(file)
    }

    if !local_path(helper) {
        return Err(runtime_error());
    }
    let base = helper.parent().ok_or_else(runtime_error)?;
    let modules = base.join("ossl-modules");
    let mut handles = Vec::new();
    // Open each component without following reparse points, starting at the
    // local volume. Reject junctions even in the configured helper prefix.
    for dir in base.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if dir.parent().is_some() {
            handles.push(pin(dir, true)?);
        }
    }
    // Only check existence after all parent components are pinned. A
    // Path::is_file() preflight could follow a junction out of the bundle.
    if std::fs::symlink_metadata(helper).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(unavailable());
    }
    let mut exe = pin(helper, false)?;
    handles.push(pin(&modules, true)?);
    let mut dll = pin(&modules.join("legacy.dll"), false)?;
    fn image(file: &mut File, library: bool) -> AppResult<()> {
        let mut header = [0u8; 64];
        file.read_exact(&mut header).map_err(|_| runtime_error())?;
        let offset = u32::from_le_bytes(header[60..64].try_into().unwrap());
        if &header[..2] != b"MZ" || offset < 64 {
            return Err(runtime_error());
        }
        file.seek(SeekFrom::Start(offset.into()))
            .map_err(|_| runtime_error())?;
        file.read_exact(&mut header).map_err(|_| runtime_error())?;
        let machine = if cfg!(target_arch = "aarch64") {
            0xaa64
        } else {
            0x8664
        };
        if &header[..4] != b"PE\0\0"
            || u16::from_le_bytes([header[4], header[5]]) != machine
            || (header[23] & 0x20 != 0) != library
            || u16::from_le_bytes([header[24], header[25]]) != 0x20b
        {
            return Err(runtime_error());
        }
        file.rewind().map_err(|_| runtime_error())?;
        Ok(())
    }
    image(&mut dll, true)?;
    if complete {
        use sha2::{Digest, Sha256};
        image(&mut exe, false).map_err(|_| AppError::User("RDP_HELPER_START_FAILED".into()))?;
        let mut manifest = pin(&base.join("rdp-manifest.json"), false)?;
        if manifest.metadata().map_err(|_| runtime_error())?.len() > 1024 * 1024 {
            return Err(runtime_error());
        }
        let meta: Value = serde_json::from_reader(&mut manifest).map_err(|_| runtime_error())?;
        let arm = cfg!(target_arch = "aarch64");
        let host = if arm {
            "aarch64-pc-windows-msvc"
        } else {
            "x86_64-pc-windows-msvc"
        };
        if meta["host"] != host
            || meta["freerdp"] != "3.35.0"
            || meta["openssl"] != "4.1.1-3"
            || meta["go"] != "1.25.1"
        {
            return Err(runtime_error());
        }
        // Never open a path supplied by the manifest. Hash the pinned handles
        // using the same fixed inventory as the Windows staging script.
        let verify = |file: &mut File, name: &str| -> AppResult<()> {
            let mut digest = Sha256::new();
            let mut buffer = vec![0; 65536];
            loop {
                let n = file.read(&mut buffer).map_err(|_| runtime_error())?;
                if n == 0 {
                    break;
                }
                digest.update(&buffer[..n]);
            }
            if meta["files"][name] != hex::encode(digest.finalize()) {
                return Err(runtime_error());
            }
            Ok(())
        };
        verify(&mut exe, "ashell-rdp.exe")?;
        verify(&mut dll, "ossl-modules/legacy.dll")?;
        for name in [
            "libfreerdp3.dll",
            "libfreerdp-client3.dll",
            "libwinpr3.dll",
            "libz-1.dll",
            if arm {
                "libcrypto-4-arm64.dll"
            } else {
                "libcrypto-4-x64.dll"
            },
            if arm {
                "libssl-4-arm64.dll"
            } else {
                "libssl-4-x64.dll"
            },
        ] {
            let mut dependency = pin(&base.join(name), false)?;
            image(&mut dependency, true)?;
            verify(&mut dependency, name)?;
            handles.push(dependency);
        }
        handles.push(manifest);
    }
    handles.push(exe);
    handles.push(dll);
    Ok(Runtime {
        modules,
        _handles: handles,
    })
}

pub(super) struct Helper {
    child: Child,
    #[cfg(all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    channel: Option<std::os::unix::net::UnixDatagram>,
    #[cfg(windows)]
    runtime: Runtime,
    // Kept outside the redirected tree. A revoked helper may be killed
    // before its Go defers can remove the private WinPR cache.
    scratch: super::cleanup::LeasedDir,
}

#[cfg(test)]
pub(super) fn spawn(
    path: PathBuf,
    db: &std::path::Path,
    drive: Option<&super::files::Drive>,
) -> AppResult<Helper> {
    spawn_with_audio(path, db, drive, None, "auto", false, false)
}

pub(super) fn spawn_with_audio(
    path: PathBuf,
    db: &std::path::Path,
    drive: Option<&super::files::Drive>,
    audio: Option<u8>,
    frame_mode: &str,
    disable_avc: bool,
    stamp_text: bool,
) -> AppResult<Helper> {
    let scratch = super::cleanup::LeasedDir::scratch(db).map_err(super::files::storage_error)?;
    #[cfg(windows)]
    let runtime = verified_runtime(&path)?;
    let mut guards = vec![scratch.child_guard().map_err(super::files::storage_error)?];
    if let Some(drive) = drive {
        guards.push(drive.child_guard().map_err(super::files::storage_error)?);
    }
    let mut command = Command::new(&path);
    command
        .env_clear()
        // Private opt-in. Old helpers ignore the environment variable and
        // would reject any new connect field or command.
        .env("ASHELL_RDP_CURSOR", "1")
        .env("ASHELL_RDP_PIPELINE", "1")
        .env("ASHELL_RDP_FRAME_MODE", frame_mode)
        .env("ASHELL_RDP_QUEUE_METRICS", "1")
        .env("ASHELL_RDP_SCRATCH", scratch.path())
        .current_dir(path.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if stamp_text {
        command.env("ASHELL_RDP_CLIPBOARD_STAMP", "1");
    }
    if disable_avc {
        command.env("ASHELL_RDP_DISABLE_AVC", "1");
    }
    if let Some(volume) = audio.filter(|_| cfg!(all(windows, feature = "desktop"))) {
        command.env("ASHELL_RDP_VOLUME", volume.to_string());
        command.env("ASHELL_RDP_AUDIO", "1");
    }
    #[cfg(windows)]
    {
        command.env("OPENSSL_MODULES", &runtime.modules);
        command.creation_flags(0x08000000);
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    if drive.is_some() {
        command.env(
            "ASHELL_RDP_DRIVE_FILE_BYTES",
            super::files::limits()["fileBytes"].to_string(),
        );
    }
    #[cfg(unix)]
    if let Some(drive) = drive {
        // Optional, independent of rendering. Old helpers ignore the offer.
        let _ = drive.prepare_close(&mut command);
    }
    // No frame object at spawn. Only a private descriptor courier, and only
    // for an explicitly opted-in desktop. Failure leaves the legacy pipe intact.
    #[cfg(all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    let channel = if std::env::var("ASHELL_RDP_UNIX_SHARED").as_deref() == Ok("1")
        && std::env::var("ASHELL_RDP_NATIVE").as_deref() != Ok("0")
    {
        super::shared::prepare_child(&mut command).ok()
    } else {
        None
    };
    let child = spawn_guarded(command, guards)
        .map_err(|_| AppError::User("RDP_HELPER_START_FAILED".into()))?;
    Ok(Helper {
        child,
        #[cfg(all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        channel,
        scratch,
        #[cfg(windows)]
        runtime,
    })
}

// Keep a read-only marker open in the exact spawned process until OS exit.
// No PID lookup, inherited database handle or extra IPC fields are needed.
pub(super) fn spawn_guarded(mut command: Command, guards: Vec<std::fs::File>) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: only async-signal-safe fcntl calls run between fork and
        // exec. The child shares the locked open file descriptions; changing
        // CLOEXEC in the child cannot leak them into other concurrent spawns.
        unsafe {
            command.pre_exec(move || {
                for file in &guards {
                    if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    let child = command.spawn()?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS},
            System::Threading::GetCurrentProcess,
        };
        let process = child.raw_handle().ok_or(io::ErrorKind::BrokenPipe)?;
        for file in guards {
            let mut remote = std::ptr::null_mut();
            // SAFETY: both handles are live and owned. The duplicate belongs
            // only to the child, which has not yet been sent a connect message.
            if unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    file.as_raw_handle(),
                    process,
                    &mut remote,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(child)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
}

pub(super) enum Packet {
    Event(Event),
    Binary(Bytes),
}

pub(super) async fn read(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Packet> {
    let len = input.read_u32_le().await? as usize;
    if !(2..=MAX_FRAME + 1).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let kind = input.read_u8().await?;
    if !matches!(kind, 1 | 2) || (kind == 1 && len > MAX_JSON + 1) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; len - 1];
    input.read_exact(&mut buf).await?;
    if kind == 2 {
        return Ok(Packet::Binary(Bytes::from(buf)));
    }
    let event: Event = serde_json::from_slice(&buf).map_err(|_| io::ErrorKind::InvalidData)?;
    if event.kind.starts_with("directoryMapping") && buf.len() > 96 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if event.kind == "ready"
        || event.kind == "textPublished"
        || event.kind == "clipboardOffer"
        || event.kind.starts_with("fileClipboard")
        || event.kind.starts_with("directoryMapping")
    {
        super::file_clipboard::check_packet(&buf)?;
    }
    #[cfg(feature = "desktop")]
    if event.kind == "ready" && event.payload.get("directoryMapping").is_some() {
        super::mapping::check_echo(&buf)?;
    }
    Ok(Packet::Event(event))
}

pub(super) async fn write(out: &mut (impl AsyncWrite + Unpin), message: Value) -> io::Result<()> {
    let buf = serde_json::to_vec(&message).map_err(|_| io::ErrorKind::InvalidData)?;
    drop(message);
    if buf.len() > MAX_JSON {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    out.write_u32_le((buf.len() + 1) as u32).await?;
    out.write_u8(1).await?;
    out.write_all(&buf).await?;
    out.flush().await
}

pub(super) async fn supervise(
    session: Arc<Session>,
    helper: Helper,
    mut commands: crate::service::rdp::commands::Receiver,
    connect: Value,
) {
    let Helper {
        mut child,
        #[cfg(all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        channel,
        #[cfg(windows)]
            runtime: _runtime,
        scratch,
    } = helper;
    #[cfg(all(windows, feature = "desktop"))]
    if let Some(handle) = child.raw_handle() {
        // SAFETY: this is the owned helper process, still alive and not reaped.
        let borrowed = unsafe { <std::os::windows::io::BorrowedHandle>::borrow_raw(handle) };
        let mut state = session.lock();
        if !state.closed {
            state.shared.set_child(borrowed);
        }
    }
    #[cfg(all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if let Some(channel) = channel {
        let mut state = session.lock();
        if !state.closed {
            state.shared.set_channel(channel);
        }
    }
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stop = session.stop.subscribe();
    let read_loop = async {
        while let Ok(packet) = read(&mut stdout).await {
            if session.receive(packet).await.is_err() {
                break;
            }
        }
        let mut state = session.lock();
        if !state.closed {
            session.paste_pipe_closed(&mut state);
            session.emit(
                &state,
                "error",
                json!({
                    "code":"RDP_HELPER_EXITED","message":"RDP helper stopped unexpectedly"
                }),
            );
        }
    };
    let mut connected = false;
    let write_loop = async {
        // Wait for a validated attach. A lost create response must never initiate login.
        session.start.notified().await;
        #[cfg(feature = "desktop")]
        let connect = session.lock().mapping.connect(connect)?;
        write(&mut stdin, connect).await?;
        connected = true;
        #[cfg(feature = "desktop")]
        let mapped = session.lock().mapping.bound();
        let mut commands = super::file_clipboard::Writer::new(&session, &mut commands);
        while let Some(command) = commands.recv().await {
            if !session.paste_write_allowed(&command) {
                continue;
            }
            #[cfg(feature = "desktop")]
            if mapped {
                connected = false;
            }
            #[cfg(feature = "desktop")]
            if command["type"] == "directoryMappingResult" {
                session.write_mapping(&mut stdin, command).await?;
                connected = true;
                continue;
            }
            write(&mut stdin, command).await?;
            connected = true;
        }
        Ok::<(), io::Error>(())
    };
    let mapping_expiry = async {
        #[cfg(feature = "desktop")]
        session.mapping_expiry().await;
        #[cfg(not(feature = "desktop"))]
        std::future::pending::<()>().await;
    };
    tokio::select! {
        biased;
        _ = stop.wait_for(|x| *x) => {}
        _ = mapping_expiry => {}
        _ = read_loop => {}
        _ = write_loop => {}
        _ = session.expire_detached() => {}
        _ = session.paste_timer() => {}
        _ = session.handover_timer() => {}
        _ = session.file_notices() => {}
    }
    session.finish();
    // Closing the pipes also signals EOF to a cooperative helper.
    #[cfg(feature = "desktop")]
    let revoke = session.lock().mapping.revoke();
    let must_kill = session.lock().revoked;
    #[cfg(feature = "desktop")]
    let must_kill = must_kill || (!connected && revoke.is_some());
    if must_kill {
        // Never append to a partial record. A Windows blocking pipe write
        // may outlive its canceled future, so terminate the reader now.
        let _ = child.start_kill();
    } else if connected {
        fn disconnect() -> Value {
            json!({"type":"disconnect","payload":{}})
        }
        #[cfg(feature = "desktop")]
        let message = revoke.unwrap_or_else(disconnect);
        #[cfg(not(feature = "desktop"))]
        let message = disconnect();
        let _ = timeout(Duration::from_millis(200), write(&mut stdin, message)).await;
    }
    drop(stdin);
    drop(stdout);
    let done = matches!(
        timeout(Duration::from_secs(1), child.wait()).await,
        Ok(Ok(_))
    );
    if done || child.kill().await.is_ok() {
        drop(scratch);
        session.exited.send_replace(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::rdp::cleanup::{recover, LeasedDir};

    #[test]
    fn child_waits_for_eof() {
        if std::env::var_os("ASHELL_LEASE_TEST_CHILD").is_some() {
            let mut input = [0; 1];
            assert_eq!(
                std::io::Read::read(&mut io::stdin(), &mut input).unwrap(),
                0
            );
        }
    }

    #[tokio::test]
    async fn live_child_protects_both_roots_after_host_locks_disappear() {
        let app = tempfile::tempdir().unwrap();
        let db = app.path().join("test.db");
        let scratch = LeasedDir::scratch(&db).unwrap();
        let drive = LeasedDir::drive(&db).unwrap();
        let roots = [scratch.path().to_owned(), drive.path().to_owned()];
        for root in &roots {
            std::fs::write(root.join("keep"), b"fixture").unwrap();
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .env("ASHELL_LEASE_TEST_CHILD", "1")
            .args(["--exact", "service::rdp::ipc::tests::child_waits_for_eof"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        // This is the Rust test executable, which needs Cargo's DLL lookup
        // path (including the isolated ConPTY/WinPTY artifacts).
        command
            .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
            .env("PATH", std::env::var_os("PATH").unwrap());
        let guards = vec![scratch.child_guard().unwrap(), drive.child_guard().unwrap()];
        let mut child = spawn_guarded(command, guards).unwrap();
        drop(scratch);
        drop(drive);
        recover(&db);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(child.try_wait().unwrap().is_none());
        for root in &roots {
            assert!(root.join("keep").exists());
        }
        drop(child.stdin.take());
        assert!(timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
        timeout(Duration::from_secs(5), async {
            while roots.iter().any(|r| r.exists())
                || std::fs::read_dir(app.path().join("rdp-leases"))
                    .unwrap()
                    .count()
                    != 0
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
    }
}
