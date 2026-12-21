// Only the disposable copy gets this entry point. Never run ashell-server or
// config::init (which can load a user's token and OS keyring).
import { cpSync, mkdirSync, readFileSync, writeFileSync, appendFileSync, mkdtempSync } from "node:fs"
import { join, resolve, relative, isAbsolute, sep } from "node:path"
import { execFileSync } from "node:child_process"
import { tmpdir } from "node:os"
import assert from "node:assert/strict"

const harness = String.raw`
#[tokio::main]
pub async fn ui_router() {
    let dir = config::app_dir().unwrap();
    let db_path = dir.join("test.db");
    let db = models::init_pool(&db_path).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut token = String::new();
    std::io::stdin().read_line(&mut token).unwrap();
    assert!(!token.trim().is_empty());
    let config = config::AppConfig {
        api_addr: addr.to_string(), token: token.trim().to_owned(),
        db_path, crypto_key: [42; 32],
    };
    config::set_global(config.clone());
    // Both app startup requests otherwise race the first app_settings insert
    // in ai_provider::migrate_from_env_if_needed on the empty test database.
    service::ai_provider::list_engines(&db, &config.crypto_key).await.unwrap();
    let app = routers::build_router(service::AppState {
        db, desktop: false, config: std::sync::Arc::new(config),
    });
    println!("UI_PORT {}", addr.port());
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .await.unwrap();
}
`

// The same executable is spawned through the real IPC supervisor. Its cleared
// environment contains ASHELL_RDP_SCRATCH only in the helper process.
const helper = String.raw`
use std::io::{Read, Write};
use serde_json::{json, Value};

fn packet(kind: u8, data: &[u8]) {
    let mut out = std::io::stdout().lock();
    out.write_all(&(1 + data.len() as u32).to_le_bytes()).unwrap();
    out.write_all(&[kind]).unwrap();
    out.write_all(data).unwrap();
    out.flush().unwrap();
}
fn event(kind: &str, payload: Value) {
    packet(1, &serde_json::to_vec(&json!({"type":kind,"payload":payload})).unwrap());
}
fn main() {
    if std::env::var_os("ASHELL_RDP_SCRATCH").is_none() {
        return ashell_lib::ui_router();
    }
    let mut input = std::io::stdin().lock();
    let mut seq = 0u32;
    let mut accepted = false;
    let mut incoming = false;
    let mut drive = false;
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open("events").unwrap();
    loop {
        let mut len = [0;4];
        if input.read_exact(&mut len).is_err() { return }
        let mut buf = vec![0;u32::from_le_bytes(len) as usize];
        input.read_exact(&mut buf).unwrap();
        assert_eq!(buf[0],1);
        let msg: Value = serde_json::from_slice(&buf[1..]).unwrap();
        let kind = msg["type"].as_str().unwrap();
        let p = &msg["payload"];
        match kind {
            "connect" => {
                incoming = p["textFromRemote"] == true;
                for (field, ok) in [
                    ("target", p["host"] == "rdp.invalid" && p["port"] == 3389),
                    ("credential", p["password"] == "fixture"),
                    ("sharing", p["textClipboard"] == true && p["textFromRemote"].is_boolean()
                        && p["textToRemote"] == !incoming && p["fileClipboard"] == false),
                    ("drive", p.get("drivePath").is_none() || p["drivePath"].is_string()),
                ] {
                    if !ok {
                        writeln!(log, "invalid {}", field).unwrap();
                        panic!("invalid synthetic connect field: {}", field);
                    }
                }
                drive = p["drivePath"].is_string();
                writeln!(log, "connect {}", incoming).unwrap();
                if let Some(path) = p["drivePath"].as_str() {
                    let folder = std::path::Path::new(path).join("下载").join("资料").join("sub");
                    std::fs::create_dir_all(folder.join("empty")).unwrap();
                    std::fs::write(folder.join("样本.bin"), [0,255,42,10]).unwrap();
                    std::fs::write(std::path::Path::new(path).join("下载").join("existing.bin"), [3,1,4,1,5]).unwrap();
                    std::fs::write("drive", path).unwrap();
                }
                let mut cert = json!({"host":p["host"],"port":p["port"],"subject":"CN=rdp.invalid",
                    "issuer":"IPC Test CA","changed":false,"fingerprint":if incoming {"AB".repeat(32)}
                        else if std::fs::read_to_string("rotate").as_deref().ok()==Some("yes") {"EF".repeat(32)}
                        else {"CD".repeat(32)}});
                cert["pinEligible"] = json!(true);
                if !incoming || !std::path::Path::new("omit-dates").exists() {
                    cert["validFrom"] = json!("2020-01-02T03:04:05Z");
                    cert["validTo"] = json!("2099-01-02T03:04:05Z");
                }
                match std::fs::read_to_string("certificate-case").as_deref() {
                    Ok("expired") => cert["validTo"] = json!("2021-01-02T03:04:05Z"),
                    Ok("ineligible") => cert["pinEligible"] = json!(false),
                    _ => {}
                }
                event("certificate",cert);
                writeln!(log, "cert-sent {}", drive).unwrap();
                continue
            }
            "certificateDecision" => {
                writeln!(log, "decision {}",p["accept"]).unwrap();
                if p["accept"] != true { return }
                accepted = true;
                event("ready",json!({"width":640,"height":360}));
                event("capabilities",json!({"textClipboardState":"negotiating",
                    "fileTransferState":"negotiating","dynamicResolutionState":"negotiating"}));
                event("capabilities",json!({"textClipboard":true}));
                // Later pin-only logins must not consume the drive session's markers.
                if !incoming && drive {
                    // Private test-only control files change one IPC capability at a time.
                    // Rust must merge the updates and publish real scoped WS snapshots.
                    std::thread::spawn(|| {
                        for (i, update) in [
                            json!({"fileTransfer":true,"fileTransferState":"allowed"}),
                            json!({"dynamicResolutionState":"allowed"}),
                            json!({"dynamicResolutionState":"denied"}),
                            json!({"textClipboard":false}),
                            json!({"textClipboard":null}),
                            json!({"textClipboard":true}),
                            json!({"fileTransfer":false}),
                            json!({"fileTransfer":null}),
                            json!({"fileTransfer":true,"fileTransferState":"allowed"}),
                            json!({"fileTransfer":false}),
                            json!({"fileTransfer":true,"fileTransferState":"allowed"}),
                            json!({"fileTransfer":false}),
                        ].into_iter().enumerate() {
                            let path = format!("channel-{}",i+1);
                            while !std::path::Path::new(&path).exists() {
                                std::thread::sleep(std::time::Duration::from_millis(40));
                            }
                            event("capabilities",update);
                        }
                    });
                }
                event("clipboard",json!({"text":"remote sample"}));
            }
            "refresh" if accepted => {}
            "clipboard" if !incoming && p["text"] == "local sample" => {
                writeln!(log, "outgoing").unwrap();
                continue
            }
            "ack" => { writeln!(log, "ack").unwrap(); continue }
            "resize" => { writeln!(log,"resize").unwrap(); continue }
            "text" if p["text"]=="中文" => { writeln!(log,"text").unwrap(); continue }
            "mouse" if p["flags"]==0x9000 => { writeln!(log,"mouse").unwrap(); continue }
            _ => continue,
        }
        seq += 1;
        let mut frame = Vec::new();
        for n in [1,seq,seq,0,1,1,0,0,640,360,0,640*360*4] {
            frame.extend(n.to_le_bytes());
        }
        for y in 0..360 {
            for x in 0..640 {
                frame.extend([0x0c5688ffu32,0x29b19bff,0x094364ff,0xeaa23eff]
                    [2*(y/180)+x/320].to_be_bytes());
            }
        }
        packet(2,&frame);
    }
}
`

export function prepare(root, work) {
  const src = join(work,"src-tauri")
  mkdirSync(src)
  for(const path of ["src-tauri/src","src-tauri/assets","src-tauri/resources","src-tauri/build.rs","src-tauri/Cargo.toml",
    "src-tauri/Cargo.lock","crates/rdp-renderer/src","crates/rdp-renderer/Cargo.toml"])
    cpSync(join(root,path),join(work,path),{recursive:true})
  const config = join(src,"src/config/mod.rs")
  const original = readFileSync(config,"utf8")
  const isolated = original.replace(/let home = dirs::home_dir\(\)[^\n]+\n\s*let dir = home\.join\("\.ashell"\);/,
    'let dir = PathBuf::from(std::env::var_os("UI_DATA").unwrap());')
  assert.ok(isolated!==original && !isolated.includes("dirs::home_dir()"),"Unexpected config source")
  writeFileSync(config,isolated)
  appendFileSync(join(src,"src/lib.rs"),harness)
  writeFileSync(join(src,"src/bin/ui-router.rs"),helper)
}

export function compile(root) {
  const parent = resolve(process.env.RDP_UI_TMP || tmpdir())
  const rel = relative(root,parent)
  assert.ok(isAbsolute(rel) || rel.startsWith(".."+sep) || rel==="..","Choose RDP_UI_TMP outside the repository")
  const work = mkdtempSync(join(parent,"rdp-vue-"))
  console.log("Isolated Rust build",work)
  prepare(root,work)
  const target=process.env.RDP_UI_TARGET ? resolve(process.env.RDP_UI_TARGET) : join(work,"target")
  assert.ok(/^rdp-vue-[a-z0-9]+[\\/]target$/i.test(relative(parent,target)),
    "RDP_UI_TARGET must be a previous isolated rdp-vue-*/target under RDP_UI_TMP")
  // Keep the harness in dev mode. Windows verifies the large synthetic
  // executable twice per create. Compile only the SHA-256 dependency optimized.
  const digestConfig=process.platform==="win32"?["--config","profile.dev.package.'sha2@0.11.3'.opt-level=3"]:[]
  execFileSync("cargo",["build",...digestConfig,"--offline","--locked","--no-default-features","--features","server",
    "--bin","ui-router","-j","6"],{cwd:join(work,"src-tauri"),windowsHide:true,stdio:"inherit",
    env:{...process.env,CARGO_TARGET_DIR:target,CARGO_PROFILE_DEV_DEBUG:"0",TEMP:work,TMP:work}})
  return join(target,"debug/ui-router"+(process.platform==="win32"?".exe":""))
}
