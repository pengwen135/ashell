"""Add fixed-field telemetry only to disposable copies. Fail on source drift."""
import os


def observe(src):
    root = src/"src/service/rdp"

    def after(name, anchor, log):
        file = root/name
        text = file.read_text(encoding="utf-8")
        if text.count(anchor) != 1:
            raise RuntimeError(f"Unexpected {name} probe location: {anchor}")
        file.write_text(text.replace(anchor,anchor+"\n"+log+"\n"),encoding="utf-8")

    after("shared.rs","let pixels = Bytes::from(data);", """
        println!("T SHARED {} {} {} {} {} {}", n.id,n.epoch,n.seq,len,n.copy_micros,elapsed.as_micros());
        if n.full || n.parts.len() == 1 && n.parts[0][..4] == [0,0,128,128] {
            let mut good = [0usize;3];
            for &[x,y,width,height,offset,stride] in &n.parts {
                for row in 0..height {
                    for col in 0..width {
                        let at=(offset+row*stride+col*4) as usize;
                        let red=if x+col<128 {0x34} else {0xc2};
                        for (variant,count) in good.iter_mut().enumerate() {
                            let red=if variant>0 && x+col<32 && y+row<32 {0x70+variant as u8} else {red};
                            if pixels.get(at..at+3)==Some(&[red,0x7a,0x51][..]) { *count+=1; }
                        }
                    }
                }
            }
            if n.full {
                let (variant, count) = good.iter().enumerate().max_by_key(|(_,count)| **count).unwrap();
                println!("T COLORS {} {} {} {}",n.id,n.epoch,n.seq,count);
                println!("T PICTURE {} {} {} {}",n.id,n.epoch,n.seq,variant);
            } else {
                for variant in 1..=2 {
                    if good[variant]==16384 {
                        println!("T PATCH {} {} {} {}",n.id,n.epoch,n.seq,variant);
                    }
                }
            }
        }
    """)
    after("native/win.rs","let id = NEXT.fetch_add(1, Ordering::Relaxed);",
          'println!("T BIND {} {} {}",id,rect.width,rect.height);')
    after("native/win.rs","pane.rect = rect;",'println!("T RESIZE {} {}",rect.width,rect.height);')
    after("native/win.rs",'if !matches!(drawn, Ok(Some(()))) {\n                return Some("present");\n            }',
          'println!("T FENCE {} {} {}",self.id,header.epoch,header.seq);')
    after("native/win.rs","drop(pane);",
          'println!("T REMOVE {}",id);')
    after("native.rs","if self.acknowledge(&mut state, seq).is_ok() {",
          'println!("T NATIVE {} {} {}",id,epoch,seq);')
    after("native.rs","if !trusted(&window) || !layout.valid() {",
          'println!("T SOURCE_LAYOUT {} {}",crate::probe::window_number(window.label()),u8::from(layout.valid()));')
    after("native.rs","if !trusted(&window) {",
          'println!("T SOURCE_DETACH {}",crate::probe::window_number(window.label()));')
    after("native.rs","let Ok(control) = super::authorized(&layout.sid, &layout.control_token) else {",
          'println!("T UNAUTHORIZED {}",crate::probe::window_number(window.label()));')
    after("native/win.rs","if !state.owns_window(&label, &layout.view_id, generation) || state.moving() {",
          'println!("T VIEW_LAYOUT {} {}",crate::probe::window_number(&label),u8::from(!state.moving()));')
    after("native/win.rs","let Some(request) = session.lock().capture_detach(&label, view, generation) else {",
          'println!("T VIEW_DETACH {}",crate::probe::window_number(&label));')
    after("native/win.rs","if let Some(id) = id {",
          'println!("T DETACH {}",id);')
    after("ipc.rs","write(&mut stdin, connect).await?;", """
        static PIPE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let pipe = PIPE.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
    """)
    after("ipc.rs","while let Some(command) = commands.recv().await {", """
        let refresh = matches!(command["type"].as_str(), Some("refresh"|"sharedRefresh"|"sharedBind"));
        let probe = match command["type"].as_str() {
            Some("ack") => Some(("ACK",command["payload"]["seq"].as_u64().unwrap_or_default())),
            Some("key"|"mouse"|"text") => Some(("INPUT",0)),
            _ => None,
        };
    """)
    after("ipc.rs","write(&mut stdin, command).await?;",
          'if refresh {println!("T REFRESH {}",pipe);}\n'
          'if let Some((kind,value)) = probe {println!("T {} {} {}",kind,pipe,value);}')
    after("native/win.rs","// Also publishes swap chain replacements following surface loss.\n            self.device.Commit().ok()?;",
          'println!("T COMMIT {} {} {}",id,header.epoch,header.seq);')
    after("native/win.rs","let _probe = scene.build(&gpu, rect, (64, 64))?;",'println!("T PROBE");')
    after("native/win.rs","if !super::trusted(&win) {",'println!("T SOURCE_FAILED");')
    geometry(after)


def geometry(after):
    after("native/win.rs","let socket = {\n        let state = session.lock();",
          'println!("T REQUEST {} {}",layout.revision,u8::from(state.shared.supported()));')
    after("native/win.rs",".filter(|_| layout.visible && view.visible());",
          'println!("T VIEW {} {}",u8::from(view.visible()),u8::from(rect.is_some()));')
    after("native/win.rs","// Also publishes swap chain replacements following surface loss.\n            self.device.Commit().ok()?;",
          'println!("T UPLOAD {} {}",header.seq,completion.upload_time().as_micros());')


def identify(src):
    """Upgrade this probe's existing observation points without replacing its Rust snapshot."""
    root = src/"src/service/rdp"
    def replace(name, old, new):
        path = root/name
        text = path.read_text(encoding="utf-8")
        if text.count(new) == 1:
            return
        if text.count(old) != 1:
            raise RuntimeError(f"Unexpected {name} identity probe location")
        path.write_text(text.replace(old,new),encoding="utf-8")

    replace("ipc.rs",'''static PIPE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let pipe = PIPE.fetch_add(1,std::sync::atomic::Ordering::Relaxed);''',
            '''let pipe = crate::probe::peer_number(session.port);
        println!("T LOGIN {}",pipe);''')
    replace("mod.rs","return Ok((session, key, rx));",
            'println!("T ATTACH {} {}",crate::probe::peer_number(session.port),u8::from(handover));\n        return Ok((session, key, rx));')
    replace("native/win.rs","let ui_session = session.clone();",
            "let ui_session = session.clone();\n    let probe_window = crate::probe::window_number(win.label());")
    replace("native/win.rs",'println!("T BIND {} {} {}",id,rect.width,rect.height);',
            'println!("T BIND {} {} {} {} {}",id,crate::probe::peer_number(ui_session.port),probe_window,rect.width,rect.height);')
    replace("native/win.rs",'println!("T RESIZE {} {}",rect.width,rect.height);',
            'println!("T RESIZE {} {} {}",old.unwrap(),rect.width,rect.height);')
    # Older private snapshots used a sequence-only color marker.
    if 'println!("T COLORS {} {}",n.seq,good);' in (root/"shared.rs").read_text(encoding="utf-8"):
        replace("shared.rs",'println!("T COLORS {} {}",n.seq,good);',
                'println!("T COLORS {} {} {} {}",n.id,n.epoch,n.seq,good);')
    if "static SCENES:" in (root/"native/win.rs").read_text(encoding="utf-8"):
        replace("native/win.rs","scene.panes.insert(id, pane);\n            Some(Placement::Start",
                'scene.panes.insert(id, pane);\n            println!("T PANE {} {}", id, window.serial);\n            Some(Placement::Start')
        replace("native/win.rs","    remove_scene(window);\n}",
                '''    remove_scene(window);
    if destroy {
        SCENES.with(|cell| {
            if let Ok(scenes) = cell.try_borrow() {
                println!("T SCENE_GONE {} {} {}",crate::probe::window_number(label),window.serial,
                    u8::from(!scenes.contains_key(&window)));
            }
        });
    }
}''')
    if os.environ.get("PROBE_CURSOR") == "1":
        cursor_observations(replace)


def cursor_observations(replace):
    drop = "win::retire(self.window, self.id);"
    replace("native.rs", drop, 'println!("T C_DROP {}",self.id);\n        ' + drop)
    ack = 'Some("ack") => Some(("ACK",command["payload"]["seq"].as_u64().unwrap_or_default())),'
    replace("ipc.rs", ack, ack + '\n            Some("refresh"|"sharedRefresh"|"sharedBind") => Some(("C_REFRESH",0)),')
    # A read-only Tauri command argument can distinguish missing from explicit
    # null. Keep the product Layout deserializer and all authorization checks.
    command = """#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn rdp_native_layout(window: tauri::WebviewWindow, layout: Layout) -> bool {"""
    replace("native.rs", command, """#[cfg(feature = "desktop")]
pub struct ProbeWire(u8);
#[cfg(feature = "desktop")]
impl<'a, R: tauri::Runtime> tauri::ipc::CommandArg<'a, R> for ProbeWire {
    fn from_command(item: tauri::ipc::CommandItem<'a, R>) -> Result<Self, tauri::ipc::InvokeError> {
        let tauri::ipc::InvokeBody::Json(body) = item.message.payload() else { return Ok(Self(2)) };
        let Some(fields) = body.get("layout").and_then(|v| v.as_object()) else { return Ok(Self(2)) };
        let legacy = ["sid","controlToken","viewId","revision","visible","x","y","width","height"];
        let kind = if !legacy.iter().all(|k| fields.contains_key(*k)) { 2 }
            else if fields.len() == legacy.len() { 0 }
            else if fields.len() == legacy.len()+2
                && fields.get("cursorVersion").and_then(|v| v.as_u64()) == Some(1)
                && fields.get("pointer").is_some_and(|v| v.is_null()) { 1 }
            else { 2 };
        Ok(Self(kind))
    }
}

""" + command.replace("layout: Layout)", "layout: Layout, probe_wire: ProbeWire)"))
    call = "win::layout(window, control.session, control.generation, layout).await"
    replace("native.rs", call, """let probe_peer = crate::probe::peer_number(control.session.port);
        let probe_win = crate::probe::window_number(window.label());
        let probe_owner = control.session.lock().owns_window(window.label(), &layout.view_id, control.generation);
        if probe_owner {
            println!("T C_CALL {} {} {} {} {} {}",probe_peer,probe_win,control.generation,
                layout.revision,probe_wire.0,u8::from(window.is_focused().unwrap_or(true)));
        } else if probe_wire.0 != 0 {
            println!("T C_FOREIGN {}",probe_win);
        }
        """ + call)
    for spaces, binding in [(16, "old.unwrap()"), (12, "id")]:
        # Match complete lines so the two apply_pointer sites stay distinct.
        anchor = "\n" + " " * spaces + "state.apply_pointer(&layout, focused);"
        replace("native/win.rs", anchor, anchor + """
            println!("T C_LAYOUT {} {} {} {} {} {} {}",PROBE_ID,window.serial,
                generation,state.flow.epoch().unwrap_or_default(),revision,
                layout.cursor_version.unwrap_or_default(),u8::from(layout.pointer.is_some()));""".replace("PROBE_ID", binding))
    emit = 'self.emit(&state, "nativePresented", payload);'
    replace("native.rs", emit, """println!("T C_PRESENT {} {} {} {} {} {}",id,state.authority.generation,
                epoch,seq,u8::from(full),payload["cursorVersion"].as_u64().unwrap_or_default());
            """ + emit)
    feedback = "self.native_feedback(&state, epoch, hide);"
    replace("native/cursor.rs", feedback, """println!("T C_FENCE {} {} {} {} {} {}",id,window.serial,
            state.authority.generation,epoch,state.revision,u8::from(hide));
        """ + feedback)
    anchor = 'if matches!(event, WindowEvent::Focused(false)) {'
    replace("native/win.rs", anchor, """if matches!(event, WindowEvent::Focused(true)) {
        println!("T C_FOCUS {}",crate::probe::window_number(label));
    }
    """ + anchor)
