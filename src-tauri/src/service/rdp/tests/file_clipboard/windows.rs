//! No OpenClipboard calls. Synthetic DROPFILES and private fixture handles.
use super::*;

#[test]
fn boundary_avoids_echo_and_validates_unicode() {
    assert!(!text_writable(true, true, false));
    assert!(!text_writable(true, false, false));
    assert!(!text_writable(false, false, false));
    assert!(text_writable(false, true, false));
    assert!(text_writable(false, false, true));
    assert_eq!(
        decode_text(&encode_text("文\n字\r\n🙂")).unwrap(),
        "文\r\n字\r\n🙂"
    );
    assert_eq!(kind(true, true, true), "own");
    assert_eq!(kind(true, false, true), "own");
    assert_eq!(kind(false, true, true), "files");
    assert_eq!(kind(false, false, true), "text");
    assert_eq!(kind(false, false, false), "other");
    let bytes: Vec<_> = "远程🙂\0padding"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(decode_text(&bytes).unwrap(), "远程🙂");
    assert!(decode_text(&[1, 0]).is_err());
    assert!(decode_text(&[0, 216, 0, 0]).is_err());
}

#[test]
fn refuse_cut_links_devices_and_truncated_drop() {
    assert!(copy_only(&1u32.to_le_bytes()));
    for effect in [0u32, 2, 3, 4, 7] {
        assert!(!copy_only(&effect.to_le_bytes()));
    }
    let files = [Path::new(r"C:\目录\空.txt"), Path::new(r"D:\x")];
    let encoded = drop_list(&files).unwrap();
    assert_eq!(paths(&encoded).unwrap(), files.map(Path::to_path_buf));
    for name in [
        r"\\server\x",
        r"\\?\C:\x",
        r"C:\x\..\y",
        r"C:\file:stream",
        r"\x",
        r"C:\NUL",
    ] {
        assert!(paths(&drop_list(&[Path::new(name)]).unwrap()).is_err());
    }
    assert!(paths(&encoded[..encoded.len() - 2]).is_err());
    let mut ansi = encoded;
    ansi[16] = 0;
    assert!(paths(&ansi).is_err());
}

#[test]
fn private_stage_requires_exact_completion_and_drops_only_its_handles() {
    let temp = tempfile::tempdir().unwrap();
    let keep = temp.path().join("keep");
    std::fs::write(&keep, b"keep").unwrap();
    let items = [
        Item {
            name: "空".into(),
            size: 0,
            kind: super::super::worker::ItemKind::File,
        },
        Item {
            name: "file".into(),
            size: 3,
            kind: super::super::worker::ItemKind::File,
        },
    ];
    let mut stage = Stage::new(temp.path(), &items).unwrap();
    assert!(stage.paths().is_err());
    assert!(stage.write(1, 1, &[1, 2]).is_err());
    stage.write(0, 0, &[]).unwrap();
    stage.write(1, 0, &[1]).unwrap();
    assert!(stage.paths().is_err());
    stage.write(1, 1, &[2, 3]).unwrap();
    assert_eq!(stage.readback(&|| Err(CHANGED)), Err(CHANGED));
    stage.readback(&|| Ok(())).unwrap();
    assert!(stage.write(1, 3, &[]).is_err());
    let output: Vec<_> = stage
        .paths()
        .unwrap()
        .into_iter()
        .map(Path::to_owned)
        .collect();
    assert!(Local::open(output[1].clone()).is_err());
    for path in &output {
        assert!(std::fs::write(path, b"replace").is_err());
    }
    drop(stage);
    assert!(output.iter().all(|p| !p.exists()));
    assert_eq!(std::fs::read(keep).unwrap(), b"keep");
}

#[test]
fn source_pin_refuses_links_and_keeps_the_exact_file() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    std::fs::write(&file, b"abc").unwrap();
    let source = Local::open(file.clone()).unwrap();
    assert!(std::fs::write(&file, b"def").is_err());
    source.verify().unwrap();
    drop(source);
    std::fs::hard_link(&file, temp.path().join("other")).unwrap();
    assert!(Local::open(file).is_err());
    assert!(Local::open(temp.path().to_owned()).is_err());
}
