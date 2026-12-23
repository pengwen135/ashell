//! This test starts the separately compiled Go test binary. Only the source
//! pixels are generated locally; mapping, IPC, ACKs and DX12 are real.
use super::*;
use ::windows::{
    core::Interface,
    Win32::{
        Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionVisual,
        },
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
    },
};
use rdp_renderer::{Gpu, Screen, Tile};
use std::{os::windows::io::BorrowedHandle, process::Stdio};
use tokio::process::{ChildStdin, ChildStdout, Command};

async fn flush(
    commands: &mut crate::service::rdp::commands::Receiver,
    input: &mut ChildStdin,
    expected: &[&str],
) {
    for kind in expected {
        let cmd = commands.try_recv().unwrap();
        assert_eq!(cmd["type"], *kind);
        ipc::write(input, cmd).await.unwrap();
    }
    assert!(commands.try_recv().is_err());
}

async fn bound(s: &Session, out: &mut ChildStdout) {
    let packet = ipc::read(out).await.unwrap();
    assert!(matches!(&packet,ipc::Packet::Event(e) if e.kind=="sharedBound"));
    s.receive(packet).await.unwrap();
}

async fn texture_notice(out: &mut ChildStdout, seq: u32) -> ipc::Packet {
    let len = out.read_u32_le().await.unwrap();
    assert!(
        (2..=1024).contains(&len),
        "texture seq={seq} unexpected length={len}"
    );
    let mut wire = len.to_le_bytes().to_vec();
    wire.resize(len as usize + 4, 0);
    out.read_exact(&mut wire[4..]).await.unwrap();
    eprintln!(
        "texture expected_seq={seq} tag={} pipe_bytes={}",
        wire[4],
        wire.len()
    );
    let packet = ipc::read(&mut wire.as_slice()).await.unwrap();
    let ipc::Packet::Event(e) = &packet else {
        panic!("texture seq={seq} binary")
    };
    let kind = match e.kind.as_str() {
        k @ ("textureFrame" | "sharedFrame" | "textureFailed" | "sharedFailed" | "sharedBound"
        | "error" | "frameState") => k,
        _ => "other",
    };
    assert_eq!(kind, "textureFrame", "texture expected_seq={seq}");
    let frame = &e.payload["frame"];
    assert_eq!(frame["id"], 900);
    assert_eq!(frame["epoch"], 2);
    assert_eq!(e.payload["generation"], 2);
    assert_eq!(e.payload["format"], "rgba8");
    assert_eq!(frame["seq"], seq);
    assert_eq!(frame["base"], seq - 1);
    assert_eq!(frame["full"], seq == 1);
    assert_eq!(e.payload["fenceValue"], 2 * seq - 1);
    let part = if seq == 1 {
        [0, 0, 1920, 1080, 0, 7680]
    } else {
        [1792, 1024, 128, 56, 0, 512]
    };
    assert_eq!(frame["bytes"], part[2] * part[3] * 4);
    assert_eq!(frame["parts"], json!([part]));
    packet
}

async fn notice(out: &mut ChildStdout) -> ipc::Packet {
    let len = out.read_u32_le().await.unwrap();
    assert!(len > 1 && len < 512, "unexpected native IPC length {len}");
    assert_eq!(out.read_u8().await.unwrap(), 1);
    let mut data = vec![0; len as usize - 1];
    out.read_exact(&mut data).await.unwrap();
    let event: ipc::Event = serde_json::from_slice(&data).unwrap();
    assert_eq!(event.kind, "sharedFrame");
    assert!(event.payload.get("handle").is_none());
    eprintln!(
        "shared seq={} pipe_bytes={} rgba_bytes={}",
        event.payload["seq"],
        len + 4,
        event.payload["bytes"]
    );
    ipc::Packet::Event(event)
}

fn bind(s: &Session, id: u64) -> mpsc::Receiver<Frame> {
    bind_window(s, id, MAIN_WINDOW)
}

fn bind_window(s: &Session, id: u64, window: native::WindowKey) -> mpsc::Receiver<Frame> {
    let (frames, rx) = mpsc::channel(1);
    let mut state = s.lock();
    assert!(state.shared.supported());
    state.layout_pending = None;
    state.native = Some(native::Binding { window, id, frames });
    s.refresh(&mut state).unwrap();
    rx
}

fn draw(screen: &mut Screen, frame: &Frame) {
    let tiles = frame
        .parts
        .iter()
        .map(|p| {
            assert_eq!(p.codec, 0);
            Tile::decode(p.x, p.y, p.width, p.height, p.codec, p.data.clone()).unwrap()
        })
        .collect::<Vec<_>>();
    let at = Instant::now();
    let fence = screen
        .present(frame.epoch, frame.seq, frame.base, frame.full, &tiles)
        .unwrap();
    let upload = fence.upload_time();
    fence.wait().unwrap();
    eprintln!(
        "DX12 seq={} queue_upload_us={} present_and_wait_us={}",
        frame.seq,
        upload.as_micros(),
        at.elapsed().as_micros()
    );
}

#[tokio::test]
#[ignore = "requires ASHELL_RDP_TEST_PEER=absolute path to go test -c binary and hardware DX12"]
async fn rdp_shared_cross_process_dx12_and_canvas() {
    timeout(Duration::from_secs(60), exercise_shared(false, false))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ASHELL_RDP_TEST_PEER=absolute path to go test -c binary and hardware DX12"]
async fn rdp_shared_pipeline_cross_process_dx12_and_canvas() {
    timeout(Duration::from_secs(60), exercise_shared(true, false))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires ASHELL_RDP_TEST_PEER, DX12 and D3D11 shared fences"]
async fn rdp_texture_cross_process_dx11_dx12_and_cpu_rebase() {
    timeout(Duration::from_secs(60), exercise_shared(true, true))
        .await
        .unwrap();
}

async fn exercise_shared(pipeline: bool, texture: bool) {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let _apt = Apartment;
    let device: IDCompositionDesktopDevice = unsafe { DCompositionCreateDevice2(None) }.unwrap();
    let visual: IDCompositionVisual = unsafe { device.CreateVisual() }.unwrap().cast().unwrap();
    let gpu = Gpu::open().await.unwrap();
    let mut screen = unsafe { gpu.screen(visual.as_raw(), (640, 360), (1920, 1080)) }.unwrap();
    unsafe { device.Commit() }.unwrap();

    let path = std::path::PathBuf::from(
        std::env::var_os("ASHELL_RDP_TEST_PEER").expect("missing Go test peer"),
    );
    assert!(path.is_absolute());
    let mut child = Command::new(path)
        .arg("-test.run=^TestSharedPipePeer$")
        .env_clear()
        .env("ASHELL_RDP_TEST_PIPE", "1")
        .env("ASHELL_RDP_TEST_TEXTURE", if texture { "1" } else { "0" })
        .env("ASHELL_RDP_PIPELINE", if pipeline { "1" } else { "0" })
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .env("TEMP", std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut login = Login::new().await;
    let (key, mut ws) = login.home();
    let s = &login.session;
    // SAFETY: the test owns child throughout set_child.
    s.lock()
        .shared
        .set_child(unsafe { BorrowedHandle::borrow_raw(child.raw_handle().unwrap()) });
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert_eq!(
        json_event(&mut ws, "ready")["payload"],
        json!({"width":1920,"height":1080})
    );
    if texture {
        let slot = gpu.shared_texture((1920, 1080)).unwrap();
        s.lock().shared.texture.slot = Some(slot.clone());
        let mut frames = bind(s, 900);
        flush(
            &mut login.commands,
            &mut input,
            &["releaseAll", "textureBind"],
        )
        .await;
        bound(s, &mut out).await;
        for seq in 1..=2 {
            let packet = texture_notice(&mut out, seq).await;
            s.receive(packet).await.unwrap();
            let frame = frames.try_recv().unwrap();
            assert!(frame.parts.is_empty() && frame.bytes.is_empty());
            assert_eq!(
                (frame.epoch, frame.seq, frame.base, frame.full),
                (2, seq, seq - 1, seq == 1)
            );
            assert!(s.lock().shared.texture.take(900, 1, seq).is_none());
            let job = s.lock().shared.texture.take(900, 2, seq).unwrap();
            assert!(Arc::ptr_eq(&slot, &job.slot));
            slot.wait_ready(seq).unwrap();
            assert!(login.commands.try_recv().is_err());
            screen
                .present_shared(&slot, 2, seq, frame.base, frame.full, &job.rects)
                .unwrap()
                .wait()
                .unwrap();
            s.release_texture(&job).unwrap();
            assert!(s.release_texture(&job).is_none());
            flush(&mut login.commands, &mut input, &["sharedRelease"]).await;
            assert!(s.lock().flow.pending(seq));
            s.presented(900, 2, seq, frame.full);
            json_event(&mut ws, "nativePresented");
            flush(&mut login.commands, &mut input, &["ack"]).await;
        }
        // Retire a GPU publication already on the pipe. Do not signal an
        // obsolete lease or increment the epoch a second time.
        let stale = texture_notice(&mut out, 3).await;
        s.refresh(&mut s.lock()).unwrap();
        flush(
            &mut login.commands,
            &mut input,
            &["releaseAll", "sharedRefresh"],
        )
        .await;
        s.receive(stale).await.unwrap();
        assert!(frames.try_recv().is_err() && login.commands.try_recv().is_err());
        s.receive(notice(&mut out).await).await.unwrap();
        let full = frames.try_recv().unwrap();
        assert_eq!((full.epoch, full.seq, full.full), (3, 4, true));
        assert_eq!(full.base, 0);
        assert_eq!(full.parts.len(), 1);
        assert_eq!(
            &full.parts[0].data[1920 * 1080 * 4 - 4..],
            &[66, 55, 75, 255]
        );
        draw(&mut screen, &full);
        s.presented(900, 3, 4, true);
        flush(&mut login.commands, &mut input, &["sharedRelease", "ack"]).await;
        ipc::write(&mut input, json!({"type":"disconnect","payload":{}}))
            .await
            .unwrap();
        assert!(child.wait().await.unwrap().success());
        gpu.check().unwrap();
        s.finish();
        return;
    }
    let mut rx = bind(s, 901);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    // Until the child consumes this handle, another section cannot be queued.
    assert!(s.lock().shared.start(999, (1920, 1080), 3).is_err());
    bound(s, &mut out).await;
    let old = notice(&mut out).await;
    // Refresh arrives before the previous descriptor has been read.
    s.refresh(&mut s.lock()).unwrap();
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedRefresh"],
    )
    .await;
    s.receive(old).await.unwrap();
    assert!(rx.try_recv().is_err());
    flush(&mut login.commands, &mut input, &["sharedRelease"]).await;
    s.receive(notice(&mut out).await).await.unwrap();
    let full = rx.try_recv().unwrap();
    assert_eq!(
        (full.epoch, full.seq, full.full, full.parts.len()),
        (3, 2, true, 1)
    );
    assert!(full.bytes.is_empty());
    let pixels = &full.parts[0].data;
    assert_eq!(pixels.len(), 1920 * 1080 * 4);
    assert_eq!(&pixels[1920 * 4 + 4..1920 * 4 + 8], &[1, 1, 75, 255]);
    assert!(ws.try_recv().is_err());
    if pipeline {
        flush(&mut login.commands, &mut input, &["sharedRelease"]).await;
        s.receive(notice(&mut out).await).await.unwrap();
        // The private copy must survive slot reuse. No ACK or delta admission yet.
        flush(&mut login.commands, &mut input, &["sharedRelease"]).await;
        assert_eq!(&pixels[..4], &[0, 0, 75, 255]);
        assert!(rx.try_recv().is_err() && !s.lock().flow.interactive());
        s.presented(901, 3, 3, false);
        assert!(login.commands.try_recv().is_err() && ws.try_recv().is_err());
        s.lock().flow.start_draw(2);
    }
    draw(&mut screen, &full);
    s.presented(901, 3, 2, true);
    s.presented(901, 3, 2, true);
    let receipt = json_event(&mut ws, "nativePresented");
    if pipeline {
        assert_eq!(receipt["payload"]["perf"]["merged"], 0);
        flush(&mut login.commands, &mut input, &["ack"]).await;
    } else {
        flush(&mut login.commands, &mut input, &["sharedRelease", "ack"]).await;
        s.receive(notice(&mut out).await).await.unwrap();
    }
    let patch = rx.try_recv().unwrap();
    let p = &patch.parts[0];
    assert_eq!(
        (patch.base, patch.seq, patch.full, p.x, p.y, p.width, p.height),
        (2, 3, false, 1792, 1024, 128, 56)
    );
    assert_eq!(p.data[p.data.len() - 4], 66);
    assert_eq!(pixels[0], 0); // unchanged private full frame after slot reuse
    draw(&mut screen, &patch);
    s.presented(901, 3, 3, false);
    json_event(&mut ws, "nativePresented");
    if pipeline {
        flush(&mut login.commands, &mut input, &["ack"]).await;
    } else {
        flush(&mut login.commands, &mut input, &["sharedRelease", "ack"]).await;
    }

    let mut corrupt = notice(&mut out).await;
    let ipc::Packet::Event(ref mut event) = corrupt else {
        unreachable!()
    };
    event.payload["crc32"] = (event.payload["crc32"].as_u64().unwrap() ^ 1).into();
    s.receive(corrupt).await.unwrap();
    assert!(!s.lock().shared.active());
    assert_eq!(
        json_event(&mut ws, "nativeFallback")["payload"]["reason"],
        "shared_invalid"
    );
    s.presented(901, 3, 4, false);
    flush(&mut login.commands, &mut input, &["releaseAll", "refresh"]).await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    let Output::Frame(canvas) = ws.try_recv().unwrap() else {
        panic!("expected canvas")
    };
    assert!(canvas.full && canvas.parts.iter().any(|p| p.codec == 1));
    eprintln!(
        "canvas seq={} pipe_bytes={}",
        canvas.seq,
        canvas.bytes.len() + 5
    );
    assert!(s.canvas_pending(&key, canvas.seq));

    let mut next = bind(s, 902);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    bound(s, &mut out).await;
    s.receive(notice(&mut out).await).await.unwrap();
    assert!(next.try_recv().unwrap().full);
    flush(&mut login.commands, &mut input, &["sharedRelease"]).await;
    ipc::write(
        &mut input,
        json!({"type":"resize","payload":{"width":320,"height":200}}),
    )
    .await
    .unwrap();
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    json_event(&mut ws, "resize");
    assert!(!s.lock().shared.active());
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(matches!(
        ws.try_recv(),
        Ok(Output::Frame(Frame { full: true, .. }))
    ));
    let mut resized = bind(s, 903);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    bound(s, &mut out).await;
    s.receive(notice(&mut out).await).await.unwrap();
    assert_eq!(
        resized.try_recv().unwrap().parts[0].data.len(),
        320 * 200 * 4
    );
    s.detach(&key);
    assert!(!s.lock().shared.active());
    flush(
        &mut login.commands,
        &mut input,
        &["sharedRelease", "sharedStop", "releaseAll"],
    )
    .await;
    // A resumed socket must recover from sharedStop with a full canvas.
    let ticket = login.grant().ticket("home".into(), 1, false).unwrap();
    let (_, home, mut owner) = attach(ticket["ticket"].as_str().unwrap(), "home".into()).unwrap();
    json_event(&mut owner, "ready");
    flush(&mut login.commands, &mut input, &["refresh"]).await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(matches!(
        owner.try_recv(),
        Ok(Output::Frame(Frame { full: true, .. }))
    ));

    // A bogus full-frame sequence cannot pin the global watermark.
    let mut damaged = bind(s, 904);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    bound(s, &mut out).await;
    let mut forged = notice(&mut out).await;
    let ipc::Packet::Event(ref mut event) = forged else {
        unreachable!()
    };
    event.payload["seq"] = u32::MAX.into();
    s.receive(forged).await.unwrap();
    assert!(damaged.try_recv().is_err());
    assert_eq!(
        json_event(&mut owner, "nativeFallback")["payload"]["reason"],
        "shared_sequence"
    );
    flush(&mut login.commands, &mut input, &["releaseAll", "refresh"]).await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(matches!(
        owner.try_recv(),
        Ok(Output::Frame(Frame { full: true, .. }))
    ));

    // A same-size display reset overtakes the bind in the input pipe.
    // The old handle must still be closed, and the stale frame discarded.
    let mut obsolete = bind(s, 905);
    ipc::write(
        &mut input,
        json!({"type":"resize","payload":{"width":320,"height":200}}),
    )
    .await
    .unwrap();
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    json_event(&mut owner, "resize");
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(owner.try_recv().is_err());
    let failed = ipc::read(&mut out).await.unwrap();
    assert!(
        matches!(&failed,ipc::Packet::Event(e) if e.kind=="sharedFailed" && e.payload["id"]==905)
    );
    s.receive(failed).await.unwrap();
    assert!(obsolete.try_recv().is_err() && !s.lock().shared.active());
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(matches!(
        owner.try_recv(),
        Ok(Output::Frame(Frame { full: true, .. }))
    ));

    // Rotate ownership while a native submission is still outstanding.
    let mut native = bind(s, 906);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    bound(s, &mut out).await;
    s.receive(notice(&mut out).await).await.unwrap();
    let late = native.try_recv().unwrap();
    let label = format!("ashell-rdp-{GUEST_ID}");
    let grant = login.grant().ticket(GUEST_ID.into(), 1, true).unwrap();
    let (_, guest, mut target) =
        attach(grant["ticket"].as_str().unwrap(), GUEST_ID.into()).unwrap();
    assert!(!s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 1, 1));
    assert_eq!(
        json_event(&mut owner, "nativeFallback")["payload"]["reason"],
        "handover"
    );
    assert_eq!(json_event(&mut target, "ready")["payload"]["preview"], true);
    s.presented(906, late.epoch, late.seq, late.full);
    assert!(!s.lock().shared.active());
    flush(
        &mut login.commands,
        &mut input,
        &["sharedRelease", "releaseAll", "refresh"],
    )
    .await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    let Output::Frame(preview) = target.try_recv().unwrap() else {
        panic!("preview missing")
    };
    assert!(preview.full && !preview.bytes.is_empty());
    assert!(matches!(owner.try_recv(),Ok(Output::Frame(ref f)) if f.seq==preview.seq));
    s.delivered(&guest, preview.seq);
    login
        .send(&guest, GUEST_ID, 1, "ack", json!({"seq":preview.seq}))
        .unwrap();
    assert_eq!(
        json_event(&mut owner, "ownership")["payload"]["active"],
        false
    );
    assert_eq!(json_event(&mut target, "ownership")["generation"], 2);
    assert!(!s.canvas_pending(&home, preview.seq));
    flush(&mut login.commands, &mut input, &["releaseAll", "ack"]).await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert!(matches!(target.try_recv(),Ok(Output::Frame(ref f)) if !f.full && f.base==preview.seq));
    // Promote the direct window only after ownership. Rebind the same helper
    // to a new section and wait for the guest's first complete GPU upload.
    let guest_visual: IDCompositionVisual =
        unsafe { device.CreateVisual() }.unwrap().cast().unwrap();
    let mut guest_screen =
        unsafe { gpu.screen(guest_visual.as_raw(), (480, 300), (320, 200)) }.unwrap();
    unsafe { device.Commit() }.unwrap();
    assert!(s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 2, 1));
    let mut guest_frames = bind_window(s, 907, GUEST_WINDOW);
    flush(
        &mut login.commands,
        &mut input,
        &["releaseAll", "sharedBind"],
    )
    .await;
    bound(s, &mut out).await;
    s.receive(notice(&mut out).await).await.unwrap();
    let first = guest_frames.try_recv().unwrap();
    assert!(first.full && first.base == 0 && first.seq > preview.seq);
    assert_eq!(first.parts[0].data.len(), 320 * 200 * 4);
    s.window_lost(MAIN_WINDOW, true);
    s.presented(906, first.epoch, first.seq, true);
    assert!(target.try_recv().is_err());
    draw(&mut guest_screen, &first);
    for _ in 0..2 {
        s.presented(907, first.epoch, first.seq, true);
    }
    let shown = json_event(&mut target, "nativePresented");
    assert_eq!(shown["viewId"], GUEST_ID);
    assert_eq!(shown["generation"], 2);
    assert_eq!(shown["payload"]["seq"], first.seq);
    assert!(s.event_current(&guest, &shown));
    assert!(owner.try_recv().is_err() && target.try_recv().is_err());
    flush(&mut login.commands, &mut input, &["sharedRelease", "ack"]).await;
    s.receive(notice(&mut out).await).await.unwrap();
    let delta = guest_frames.try_recv().unwrap();
    assert!(!delta.full && delta.base == first.seq);
    s.window_lost(GUEST_WINDOW, true);
    s.presented(907, delta.epoch, delta.seq, false);
    assert!(!s.lock().shared.active() && guest_frames.is_closed());
    assert!(target.try_recv().is_err());
    flush(
        &mut login.commands,
        &mut input,
        &["sharedRelease", "sharedStop", "releaseAll"],
    )
    .await;
    ipc::write(&mut input, json!({"type":"disconnect","payload":{}}))
        .await
        .unwrap();
    assert!(child.wait().await.unwrap().success());
    gpu.check().unwrap();
    s.finish();
    assert!(!s.lock().shared.supported());
}
