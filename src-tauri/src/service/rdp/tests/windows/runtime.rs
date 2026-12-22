use super::*;
use std::fs;
use std::path::{Path, PathBuf};

fn rejected(path: &Path) {
    assert!(
        matches!(ipc::private_runtime(path), Err(crate::errors::AppError::User(ref code)) if code=="RDP_RUNTIME_UNAVAILABLE")
    );
}

#[tokio::test]
async fn rdp_runtime_requires_local_regular_private_provider() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ashell-rdp.exe");
    fs::write(&path, b"non-executable fixture").unwrap();
    let modules = root.path().join("ossl-modules");
    let provider = modules.join("legacy.dll");
    rejected(&path);
    rejected(Path::new("relative.exe"));
    rejected(Path::new(r"\\invalid.test\share\helper.exe"));
    fs::write(&modules, b"file").unwrap();
    rejected(&path);
    fs::remove_file(&modules).unwrap();
    fs::create_dir(&modules).unwrap();
    rejected(&path);
    fs::create_dir(&provider).unwrap();
    rejected(&path);
    fs::remove_dir(&provider).unwrap();
    fs::write(&provider, b"").unwrap();
    rejected(&path);
    fs::write(&provider, b"not a provider").unwrap();
    rejected(&path);
    fs::remove_file(&provider).unwrap();

    // Only the shape of the PE header is relevant to this path-lock test.
    // The loopback test below loads the real provider with the real helper.
    let mut image = [0u8; 128];
    image[..2].copy_from_slice(b"MZ");
    image[60] = 64;
    image[64..66].copy_from_slice(b"PE");
    image[87] = 0x20;
    image[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
    fs::write(&provider, image).unwrap();
    rejected(&path);
    let machine: u16 = if cfg!(target_arch = "aarch64") {
        0xaa64
    } else {
        0x8664
    };
    image[68..70].copy_from_slice(&machine.to_le_bytes());
    fs::write(&provider, image).unwrap();
    let runtime = ipc::private_runtime(&path).unwrap();
    assert_eq!(runtime.modules, modules);
    assert!(fs::rename(&provider, root.path().join("moved.dll")).is_err());
    drop(runtime);
    let db = root.path().join("test.db");
    // Valid private provider shape but an invalid executable. No session
    // supervisor is started, so spawn itself must roll back the registration.
    assert!(matches!(ipc::spawn(path.clone(), &db, None),
        Err(crate::errors::AppError::User(ref code)) if code == "RDP_HELPER_START_FAILED"));
    assert_eq!(
        fs::read_dir(root.path().join("rdp-leases"))
            .unwrap()
            .count(),
        0
    );
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let target = outside.join("legacy.dll");
    fs::rename(&provider, &target).unwrap();
    fs::hard_link(&target, &provider).unwrap();
    rejected(&path);
    fs::remove_file(&provider).unwrap();
    fs::remove_dir(&modules).unwrap();
    let junction = concat!(
        "New-Item -ItemType Junction -Path $env:ASHELL_TEST_LINK ",
        "-Target $env:ASHELL_TEST_DEST -ErrorAction Stop | Out-Null"
    );
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", junction])
        .env("ASHELL_TEST_LINK", &modules)
        .env("ASHELL_TEST_DEST", &outside)
        .status()
        .unwrap();
    assert!(status.success());
    rejected(&path);
    rejected(&modules.join("legacy.dll"));
    fs::remove_dir(&modules).unwrap();
    assert!(target.is_file());
    assert!(
        matches!(ipc::spawn(path, &root.path().join("test.db"), None),Err(crate::errors::AppError::User(ref code)) if code=="RDP_RUNTIME_UNAVAILABLE")
    );
}

#[test]
fn product_requires_matching_runtime_before_launch() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    let exe = base.join("ashell-rdp.exe");
    fs::create_dir(base.join("ossl-modules")).unwrap();
    let arm = cfg!(target_arch = "aarch64");
    let mut image = [0u8; 128];
    image[..2].copy_from_slice(b"MZ");
    image[60] = 64;
    image[64..66].copy_from_slice(b"PE");
    image[68..70].copy_from_slice(&(if arm { 0xaa64u16 } else { 0x8664u16 }).to_le_bytes());
    image[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
    let mut files = json!({});
    for name in [
        "ashell-rdp.exe",
        "ossl-modules/legacy.dll",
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
        image[87] = if name.ends_with(".dll") { 0x20 } else { 0 };
        files[name] = hex::encode(Sha256::digest(image)).into();
        fs::write(base.join(name), image).unwrap();
    }
    assert!(ipc::verified_runtime(&exe).is_err());
    let manifest = base.join("rdp-manifest.json");
    let host = if arm {
        "aarch64-pc-windows-msvc"
    } else {
        "x86_64-pc-windows-msvc"
    };
    let meta =
        json!({"files":files,"host":host,"go":"1.25.1","openssl":"4.1.1-3","freerdp":"3.35.0"});
    fs::write(manifest, meta.to_string()).unwrap();
    drop(ipc::verified_runtime(&exe).unwrap());
    let lib = base.join("libwinpr3.dll");
    image[126] = 1;
    fs::write(&lib, image).unwrap();
    assert!(ipc::verified_runtime(&exe).is_err());
    fs::remove_file(lib).unwrap();
    assert!(ipc::verified_runtime(&exe).is_err());
}

#[test]
#[ignore = "read-only check of an extracted Windows distribution"]
fn rdp_runtime_extracted_bundle() {
    let stage =
        PathBuf::from(std::env::var_os("ASHELL_RDP_TEST_STAGE").expect("missing test stage"));
    let runtime = ipc::verified_runtime(&stage.join("ashell-rdp.exe")).unwrap();
    assert!(runtime.modules == stage.join("ossl-modules"));
}

// The SDK fixture is deliberately opt-in. The executable under test is the
// manifest-verified product helper, launched by the normal IPC supervisor.
#[tokio::test]
#[ignore = "requires a Windows x64 loopback SDK snapshot and Python 3.13+"]
async fn rdp_runtime_product_loopback() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    use std::process::Stdio;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        process::Command,
    };

    let script =
        PathBuf::from(std::env::var_os("ASHELL_RDP_TEST_LOOPBACK").expect("missing test snapshot"));
    let work = script
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    assert!(
        script.is_absolute()
            && (work == Path::new("D:/tools/ashell-rdp-build/loopback")
                || work == Path::new("D:/tools/ashell-rdp-build/target-backend/cap-loop"))
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(work.join("manifest.json")).unwrap()).unwrap();
    let relative = script
        .strip_prefix(&work)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    assert!(manifest[&relative] == hex::encode(Sha256::digest(fs::read(&script).unwrap())));
    let fixture = tempfile::Builder::new()
        .prefix("parent-test-")
        .tempdir_in(&work)
        .unwrap();
    let dir = fixture.path();
    assert!(Command::new("python")
        .args([
            "-I",
            "-B",
            "-c",
            "import runpy,sys; runpy.run_path(sys.argv[1])['prepare_parent_test']()"
        ])
        .arg(&script)
        .current_dir(dir)
        .stdin(Stdio::null())
        .status()
        .await
        .unwrap()
        .success());
    let stage = dir.join("stage");
    // The SDK fixture stages the files from the verified snapshot but does
    // not run the packaging script. Use its independent expected digests.
    let mut files = json!({});
    for name in [
        "ashell-rdp.exe",
        "libwinpr3.dll",
        "libfreerdp3.dll",
        "libfreerdp-client3.dll",
        "libcrypto-4-x64.dll",
        "libssl-4-x64.dll",
        "libz-1.dll",
    ] {
        files[name] = manifest[format!("bin/{name}")].clone();
    }
    files["ossl-modules/legacy.dll"] = manifest["ucrt64/lib/ossl-modules/legacy.dll"].clone();
    fs::write(
        stage.join("rdp-manifest.json"),
        json!({
            "files":files,"host":"x86_64-pc-windows-msvc","go":"1.25.1",
            "openssl":"4.1.1-3","freerdp":"3.35.0"
        })
        .to_string(),
    )
    .unwrap();
    let helper = stage.join("ashell-rdp.exe");
    let provider = stage.join("ossl-modules/legacy.dll");
    let held = dir.join("legacy.dll");
    fs::rename(&provider, &held).unwrap();
    assert!(
        matches!(ipc::spawn(helper.clone(), &dir.join("test.db"), None), Err(crate::errors::AppError::User(ref code)) if code == "RDP_RUNTIME_UNAVAILABLE")
    );
    fs::rename(&held, &provider).unwrap();
    let inherited = std::env::var_os("OPENSSL_MODULES");
    assert!(inherited
        .as_deref()
        .is_none_or(|value| Path::new(value) != stage.join("ossl-modules")));
    let pem = fs::read_to_string(dir.join("cert.pem")).unwrap();
    let der = STANDARD
        .decode(
            pem.lines()
                .filter(|l| !l.starts_with("---"))
                .collect::<String>(),
        )
        .unwrap();
    let fingerprint = hex::encode_upper(Sha256::digest(der));
    for initial in ["new", "remembered", "rotated", "shared"] {
        let shared = initial == "shared";
        let mut peer = Command::new(stage.join("peer.exe"));
        peer.env_clear()
            .current_dir(dir)
            .env("OPENSSL_MODULES", stage.join("ossl-modules"));
        for k in ["WINDIR", "SystemRoot"] {
            peer.env(k, std::env::var_os(k).unwrap());
        }
        for k in [
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            peer.env(k, dir);
        }
        let mut peer = peer
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let password = format!("{}{}", secret(), secret());
        peer.stdin
            .take()
            .unwrap()
            .write_all(password.as_bytes())
            .await
            .unwrap();
        let mut lines = BufReader::new(peer.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(8), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let port: u16 = line.strip_prefix("PORT ").unwrap().parse().unwrap();
        assert_ne!(port, 0);
        let sharing = Sharing {
            drive: shared,
            explicit: shared,
            text_to_remote: shared,
            ..Default::default()
        };
        let mut login = Login::with_target(sharing, "127.0.0.1", port).await;
        let s = login.session.clone();
        s.lock().size = None;
        if matches!(initial, "remembered" | "rotated") {
            let prior = if initial == "remembered" {
                fingerprint.clone()
            } else {
                "FF".repeat(32)
            };
            sqlx::query("INSERT INTO rdp_certificates(host,port,fingerprint) VALUES(?,?,?)")
                .bind(&s.host)
                .bind(i64::from(port))
                .bind(prior)
                .execute(&s.db)
                .await
                .unwrap();
        }
        let (key, mut ws) = login.home();
        let rx = std::mem::replace(
            &mut login.commands,
            crate::service::rdp::commands::channel(1).1,
        );
        let db_path = dir.join("test.db");
        let proc = ipc::spawn(
            helper.clone(),
            &db_path,
            s.drive.as_deref().filter(|_| shared),
        )
        .unwrap();
        let leases = dir.join("rdp-leases");
        let record = fs::read_dir(&leases)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let scratch = std::env::temp_dir().join(record.file_name().unwrap());
        assert!(record
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("ashell-helper-"));
        recover(&db_path);
        assert!(record.is_file() && scratch.join(".owner").is_file());
        assert!(fs::rename(&provider, &held).is_err());
        let mut connect = json!({"type":"connect","payload":{"host":"127.0.0.1","port":port,
            "username":"fixture","domain":"LOOP","password":password,"width":256,"height":240,
            "textClipboard":false,"fileClipboard":false}});
        let drive = Path::new(s.drive.as_ref().unwrap().path().unwrap());
        if shared {
            fs::write(drive.join("上传/from-client.bin"), b"ashell-loopback-file").unwrap();
            connect["payload"]["drivePath"] = json!(drive);
            sharing.configure(&mut connect["payload"]);
        }
        let task = tokio::spawn(ipc::supervise(s.clone(), proc, rx, connect));
        let mut prompt = false;
        let mut ready = false;
        let mut snapshot = false;
        let mut negotiated = false;
        let mut first = true;
        timeout(Duration::from_secs(16), async {
            loop {
                match ws.recv().await.unwrap() {
                    Output::Json(msg) if msg["type"] == "certificate" => {
                        assert!(!prompt && !ready && initial != "remembered");
                        assert!(msg["payload"]["fingerprint"] == fingerprint);
                        assert_eq!(msg["payload"]["changed"], initial == "rotated");
                        prompt = true;
                        login
                            .send(
                                &key,
                                "home",
                                1,
                                "certificateDecision",
                                json!({"accept":true,"remember":true}),
                            )
                            .unwrap();
                    }
                    Output::Json(msg) if msg["type"] == "ready" => {
                        assert_eq!(prompt, initial != "remembered");
                        assert_eq!(msg["payload"], json!({"width":256,"height":240}));
                        ready = true;
                    }
                    Output::Json(msg) if msg["type"] == "capabilities" => {
                        assert!(ready);
                        let caps = &msg["payload"];
                        assert_eq!(caps["dynamicResolution"], false);
                        assert!(s.event_current(&key, &msg));
                        if shared {
                            negotiated =
                                caps["fileTransfer"] == true && caps["textClipboard"] == true;
                            if negotiated {
                                assert_eq!(caps["fileTransferState"], "allowed");
                                assert_eq!(caps["textClipboardState"], "allowed");
                            }
                        } else {
                            for k in ["fileTransfer", "textClipboard"] {
                                assert_eq!(caps.get(k), Some(&Value::Null));
                                assert_eq!(caps[format!("{k}State")], "unknown");
                            }
                        }
                        snapshot = true;
                    }
                    Output::Json(_) => panic!("unexpected product event"),
                    Output::Frame(frame) => {
                        assert!(ready && snapshot);
                        if first {
                            assert!(frame.full && frame.base == 0 && frame.seq == 1);
                        }
                        s.delivered(&key, frame.seq);
                        login
                            .send(&key, "home", 1, "ack", json!({"seq":frame.seq}))
                            .unwrap();
                        if !first {
                            continue;
                        }
                        first = false;
                        for down in [true, false] {
                            login
                                .send(
                                    &key,
                                    "home",
                                    1,
                                    "key",
                                    json!({"scanCode":30,"extended":false,"down":down}),
                                )
                                .unwrap();
                        }
                    }
                }
                if !first && (!shared || negotiated) {
                    break;
                }
            }
            if shared {
                let mut expected = vec![
                    "NLA",
                    "CONNECTED",
                    "PAINT",
                    "KEY_DOWN",
                    "KEY_UP",
                    "CLIP_JOINED",
                    "CLIP_READY",
                    "DRIVE_JOINED",
                    "DRIVE_READY",
                    "FILE_IN",
                    "FILE_OUT",
                ];
                while !expected.is_empty() {
                    let line = lines.next_line().await.unwrap().unwrap();
                    let index = expected
                        .iter()
                        .position(|v| *v == line)
                        .expect("unexpected peer event");
                    expected.swap_remove(index);
                }
                assert!(
                    fs::read(drive.join("下载/from-server.bin")).unwrap()
                        == b"ashell-loopback-file"
                );
                assert!(login.grant().with_upload(|_| Ok(())).is_ok());
            } else {
                for expected in ["NLA", "CONNECTED", "PAINT", "KEY_DOWN", "KEY_UP"] {
                    assert!(lines.next_line().await.unwrap().as_deref() == Some(expected));
                }
            }
        })
        .await
        .unwrap();
        let pin: String =
            sqlx::query_scalar("SELECT fingerprint FROM rdp_certificates WHERE host=? AND port=?")
                .bind(&s.host)
                .bind(i64::from(port))
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert!(pin == fingerprint);
        s.finish();
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(!scratch.exists() && !record.exists());
        assert!(timeout(Duration::from_secs(5), peer.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
        fs::remove_file(dir.join("fixture.sam")).unwrap();
        assert!(std::env::var_os("OPENSSL_MODULES") == inherited);
        eprintln!("Windows parent + product helper + NLA + frame ACK: {initial} passed");
    }
}
