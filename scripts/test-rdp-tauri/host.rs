// Included only by the isolated library copy. Never calls product startup.
mod probe {
    use super::*;
    use std::{path::PathBuf, sync::Mutex};
    use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
    use tauri::{WebviewWindow, WebviewWindowBuilder, WebviewUrl, AppHandle};
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE, SW_HIDE};

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: *mut std::ffi::c_void, key: u32, data: *const u32, size: u32) -> i32;
        fn DwmGetWindowAttribute(hwnd: *mut std::ffi::c_void, key: u32, data: *mut u32, size: u32) -> i32;
    }

    fn data() -> PathBuf { std::env::var_os("UI_DATA").unwrap().into() }
    static PORTS: [AtomicU16;2] = [AtomicU16::new(0), AtomicU16::new(0)];
    static GUEST_READY: AtomicBool = AtomicBool::new(false);
    static GUEST_GONE: AtomicBool = AtomicBool::new(false);
    static SOURCE_DONE: AtomicBool = AtomicBool::new(false);
    const SOURCE_ID: &str = "00000000-0000-4000-8000-000000000003";
    pub(crate) fn peer_number(port: u16) -> usize {
        PORTS.iter().position(|p| p.load(Ordering::Acquire)==port).unwrap()+1
    }
    pub(crate) fn window_number(label: &str) -> u8 {
        if label=="main" {1} else if label.strip_prefix("ashell-rdp-")==Some(SOURCE_ID) {3}
        else if label.starts_with("ashell-rdp-") {2} else {0}
    }
    #[tauri::command]
    fn probe_state() -> (bool,bool,bool,bool) {
        (std::env::var_os("PROBE_OVERLAP").is_some(),GUEST_READY.load(Ordering::Acquire),
            GUEST_GONE.load(Ordering::Acquire),SOURCE_DONE.load(Ordering::Acquire))
    }
    fn create(app: &AppHandle, label: &str, path: String) -> Result<WebviewWindow, ()> {
        let w = WebviewWindowBuilder::new(app, label, WebviewUrl::App(path.into()))
            .title("RDP synthetic probe").visible(false).focused(false).focusable(false)
            .skip_taskbar(true).decorations(false).inner_size(1040.,740.)
            .data_directory(data().join("wv"))
            .additional_browser_args("--disable-background-networking --disable-component-update --disable-sync --disable-extensions --disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows --disable-features=CalculateNativeWinOcclusion,msEdgeSidebarV2,PasswordLeakDetection --no-proxy-server --host-resolver-rules=\"MAP * ~NOTFOUND, EXCLUDE 127.0.0.1\"")
            .build().map_err(|_| ())?;
        let hwnd = w.hwnd().map_err(|_| ())?;
        // Never show an uncloaked window, even during startup. WS_VISIBLE
        // is required by the production Viewport; DWM keeps it off desktop.
        unsafe {
            let mut flags = 0u32;
            let cloaked = |v: &mut u32| DwmGetWindowAttribute(hwnd.0,14,v,4) == 0 && *v & 1 != 0;
            if DwmSetWindowAttribute(hwnd.0,13,&1,4) != 0 || !cloaked(&mut flags) {
                println!("T CLOAK_FAILED");
                return Err(());
            }
            if label == "main" { service::rdp::native::register(&w); }
            let _ = ShowWindow(hwnd,SW_SHOWNOACTIVATE);
            if !cloaked(&mut flags) {
                let _ = ShowWindow(hwnd,SW_HIDE);
                return Err(());
            }
        }
        println!("T CLOAK {}",window_number(label));
        Ok(w)
    }

    struct Peer(Mutex<Option<String>>, u16, String);
    struct Fixture([Peer;2]);
    #[tauri::command]
    fn matches_peer(fingerprint: String, second: bool, fixture: State<'_,Fixture>) -> bool {
        fingerprint == fixture.inner().0[second as usize].2
    }
    #[tauri::command]
    fn fixture(window: WebviewWindow, second: bool, fixture: State<'_,Fixture>) -> Result<(u16,String),()> {
        if window.label() != "main" || window.url().map_err(|_|())?.host_str() != Some("tauri.localhost") {
            return Err(())
        }
        let data = &fixture.inner().0[second as usize];
        Ok((data.1,data.0.lock().unwrap().take().ok_or(())?))
    }
    #[tauri::command]
    async fn guest(window: WebviewWindow, rendezvous: String) -> Result<(),()> {
        if window.label() != "main" { return Err(()); }
        let id = uuid::Uuid::parse_str(&rendezvous).map_err(|_|())?;
        if id.to_string() != rendezvous { return Err(()); }
        create(window.app_handle(),&format!("ashell-rdp-{id}"),format!("index.html?newwin=1&kind=rdp&rendezvous={id}"))?;
        Ok(())
    }
    #[tauri::command]
    async fn resize_probe(window: WebviewWindow) -> Result<(),()> {
        if window.label() != "main" { return Err(()); }
        window.set_size(tauri::LogicalSize::new(860.,600.)).map_err(|_|())
    }
    #[tauri::command]
    fn repaint_probe(window: WebviewWindow, second: bool, serial: u8) -> Result<(),()> {
        let peer = match (window_number(window.label()), second, serial) {
            (1, true, 1 | 2) => "right",
            (2, false, 1) => "left",
            _ => return Err(()),
        };
        std::fs::OpenOptions::new().write(true).create_new(true)
            .open(data().join(peer).join(format!("repaint-{serial}"))).map_err(|_| ())?;
        Ok(())
    }
    #[tauri::command]
    fn marker(window: WebviewWindow, code: u32, a: u32, b: u32) {
        let number=window_number(window.label());
        println!("T JS {number} {code} {a} {b}");
        if number==2 && code==4 { GUEST_READY.store(true,Ordering::Release); }
    }
    #[tauri::command]
    async fn finish(window: WebviewWindow, ok: bool) {
        if window_number(window.label())==3 && ok { let _ = window.destroy(); return; }
        if window.label() != "main" {return}
        println!("T FINISH {}",u8::from(ok));
        if !ok { window.app_handle().exit(1); }
        else { let _ = window.destroy(); }
    }

    fn read_peer() -> Peer {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        let (port, rest) = line.trim_end().split_once(' ').unwrap();
        let (fingerprint,secret) = rest.split_once(' ').unwrap();
        let port = port.parse::<u16>().unwrap();
        assert_eq!(secret.len(),64);
        Peer(Mutex::new(Some(secret.into())),port,fingerprint.into())
    }
    pub fn run() {
        let credentials = Fixture([read_peer(),read_peer()]);
        for (slot, peer) in PORTS.iter().zip(&credentials.0) {slot.store(peer.1,Ordering::Release);}
        tauri::Builder::default()
            .on_page_load(|w,_| println!("T PAGE {}",u8::from(w.label()=="main")))
            .manage(credentials)
            .invoke_handler(tauri::generate_handler![super::get_api_info,fixture,matches_peer,guest,resize_probe,repaint_probe,marker,finish,probe_state,
                service::rdp::native::rdp_native_layout,service::rdp::native::rdp_native_detach])
            .on_window_event(|w,e| {
                service::rdp::native::window_event(w.label(),e);
                if matches!(e,tauri::WindowEvent::Destroyed) {
                    let number=window_number(w.label());
                    println!("T DESTROY {number}");
                    if number==2 {GUEST_GONE.store(true,Ordering::Release);}
                    if number==3 {SOURCE_DONE.store(true,Ordering::Release);}
                }
            })
            .setup(|app| {
                let ctx = AppCtx::new();
                tauri::async_runtime::block_on(async {
                    let db_path = config::app_dir().unwrap().join("probe.db");
                    let db = models::init_pool(&db_path).await.unwrap();
                    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let addr = listener.local_addr().unwrap().to_string();
                    let token = uuid::Uuid::new_v4().simple().to_string();
                    let cfg = AppConfig {api_addr:addr.clone(),token:token.clone(),db_path,crypto_key:[53;32]};
                    config::set_global(cfg.clone());
                    let router = routers::build_router(AppState {db,desktop:true,config:Arc::new(cfg)});
                    ctx.api.set(ApiInfo {base_url:format!("http://{addr}"),ws_url:format!("ws://{addr}"),addr,token}).unwrap();
                    tokio::spawn(async move {
                        axum::serve(listener,router.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
                    });
                });
                app.manage(ctx);
                println!("T ROUTER");
                // Valid guest label, invalid application URL. No session or fixture is passed.
                create(app.handle(),&format!("ashell-rdp-{SOURCE_ID}"),
                    format!("index.html?newwin=1&kind=rdp&rendezvous={SOURCE_ID}&probe=invalid"))
                    .map_err(|_|std::io::Error::other("hidden source check"))?;
                create(app.handle(),"main","index.html".into()).map_err(|_|std::io::Error::other("hidden window"))?;
                Ok(())
            })
            .run(tauri::generate_context!()).expect("probe");
    }
}
pub use probe::run as run_probe;
