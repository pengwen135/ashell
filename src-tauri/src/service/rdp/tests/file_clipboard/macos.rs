//! Synthetic pasteboard items only, even when running on macOS.
use super::*;
use std::time::Duration;

#[test]
fn finder_inbound_requires_both_private_storage_and_native_action() {
    for (private, sheet) in [(false, false), (true, false), (false, true), (true, true)] {
        let available = gate(private, sheet);
        assert!(available.to);
        assert_eq!(available.from, private && sheet);
        assert_eq!(
            available.covers(super::super::Sharing {
                file_from_remote: true,
                ..Default::default()
            }),
            private && sheet
        );
    }
}

#[test]
fn darwin_temp_and_url_generation_never_normalize_untrusted_input() {
    for raw in [
        "/var/folders/ab/c_d-1/T/",
        "/private/var/folders/ab/c_d-1/T",
    ] {
        assert_eq!(
            temporary_root(raw).unwrap(),
            PathBuf::from("/private/var/folders/ab/c_d-1/T")
        );
    }
    for raw in [
        "/tmp",
        "/var/folders/a/../T",
        "/var/folders/a//T/",
        "/var/folders/a/b/T/child",
        "/var/folders/a/b/C",
        "/Volumes/dir",
        "/var/folders/a/b/T//",
    ] {
        assert!(temporary_root(raw).is_err());
    }
    let path = PathBuf::from("/private/local/.ashell-rdp-clipboard-test/文 +#%2F");
    let url = file_url(&path).unwrap();
    assert_eq!(
        url,
        "file:///private/local/.ashell-rdp-clipboard-test/%E6%96%87%20%2B%23%252F"
    );
    assert!(decode(url.as_bytes()).is_err());
    for bad in [
        "",
        "relative",
        "//host/path",
        "/a/../b",
        "/a/./b",
        "/a//b",
        "/a/",
    ] {
        assert!(file_url(std::path::Path::new(bad)).is_err());
    }
}

fn pending() -> Decision {
    Decision {
        version: 14,
        until: Instant::now() + Duration::from_secs(5),
        spent: Default::default(),
    }
}

#[test]
fn finder_readback_requires_all_markers_and_urls_in_order() {
    let urls = [
        "file:///private/a".to_owned(),
        "file:///private/b".to_owned(),
    ];
    let check = |count, stamp: &str, swap| {
        readback(&urls, "owner", count, |i, tag, n| {
            let value = if tag {
                stamp
            } else {
                &urls[if swap { 1 - i } else { i }]
            };
            assert_eq!(n, value.len());
            Ok(value.as_bytes().to_vec())
        })
    };
    assert_eq!(check(2, "owner", false), Ok(()));
    assert_eq!(check(2, "other", false), Err(CHANGED));
    assert_eq!(check(2, "owner", true), Err(CHANGED));
    assert_eq!(check(1, "owner", false), Err(CHANGED));
    assert_eq!(check(3, "owner", false), Err(CHANGED));
    assert_eq!(
        readback(&urls, "owner", 2, |_, _, _| Err(FAILED)),
        Err(FAILED)
    );
}

#[test]
fn affirmative_action_only_once_on_the_key_sheet() {
    assert!(focus(false, true, false));
    assert!(focus(false, false, true));
    assert!(!focus(true, true, false));
    assert!(!focus(false, false, false));
    assert!(focus(true, false, true));
    let d = pending();
    let writes = std::cell::Cell::new(0);
    let version = std::cell::Cell::new(14);
    let click = || {
        d.decide(
            true,
            || Ok(()),
            || version.get(),
            || {
                writes.set(writes.get() + 1);
                version.set(15);
                assert_eq!(
                    d.decide(true, || Ok(()), || 14, || panic!("reentrant")),
                    Err(CHANGED)
                );
                Ok(15)
            },
        )
    };
    assert_eq!(writes.get(), 0);
    assert_eq!(click(), Ok(15));
    assert_eq!(click(), Err(CHANGED));
    assert_eq!(writes.get(), 1);
}

#[test]
fn cancel_changed_selection_loss_of_focus_and_expiry_consume_the_action() {
    for mode in 0..5 {
        let mut d = pending();
        if mode == 4 {
            d.until = Instant::now();
        }
        let result = d.decide(
            mode != 0,
            || {
                if mode == 1 || !focus(true, false, mode != 2) {
                    return Err(CHANGED);
                }
                Ok(())
            },
            || if mode == 3 { 15 } else { 14 },
            || panic!("unexpected write"),
        );
        assert_eq!(
            result,
            Err(match mode {
                0 => "canceled",
                4 => "expired",
                _ => CHANGED,
            })
        );
        assert_eq!(
            d.decide(true, || Ok(()), || 14, || panic!("late")),
            Err(CHANGED)
        );
    }
}

#[test]
fn ambiguous_or_failed_publication_is_not_a_receipt_and_cannot_retry() {
    // Includes a successful write whose version no longer matches.
    for response in [Ok(15), Ok(14), Ok(13), Err(CHANGED), Err(FAILED)] {
        let d = pending();
        assert!(d.decide(true, || Ok(()), || 14, || response).is_err());
        assert!(d
            .decide(true, || Ok(()), || 14, || panic!("retry"))
            .is_err());
    }
}

#[test]
fn all_items_preserve_order_and_decode_exactly_once() {
    let a = Some(b"file:///Users/test/%E6%96%87%20%2B%23.txt".to_vec());
    let b = Some(b"file:///Users/test/%252F".to_vec());
    assert_eq!(
        paths(vec![a.clone(), b]).unwrap(),
        Some(vec![
            PathBuf::from("/Users/test/文 +#.txt"),
            PathBuf::from("/Users/test/%2F")
        ])
    );
    assert_eq!(paths(vec![]), Ok(None));
    assert_eq!(paths(vec![None, None]), Ok(None));
    assert!(paths(vec![None, a.clone()]).is_err());
    assert!(paths(vec![a.clone(), a.clone()]).is_err());
    assert!(paths(vec![a; 65]).is_err());
    assert!(paths(vec![
        Some(b"file:///x".to_vec()),
        Some(b"file:///%78".to_vec())
    ])
    .is_err());
}

#[test]
fn reject_authority_reference_malformed_or_ambiguous_path() {
    for s in [
        "https://example.test/a",
        "file:/a",
        "file://host/a",
        "file://localhost/a",
        "file://u@host/a",
        "file:////server/a",
        "file:///",
        "file:///a/",
        "file:///a//b",
        "file:///a/./b",
        "file:///%2E%2e/b",
        "file:///.file/id=123",
        "file:///a?b",
        "file:///a#b",
        "file:///a%",
        "file:///a%FG",
        "file:///a%FF",
        "file:///a%00",
        "file:///a%2fb",
        "file:///a%5Cb",
        "file:///a b",
        "file:///a\nb",
        "file:///.ashell-rdp-clipboard-abc/x",
        "file:///rdp-leases/x",
        "file:///Users/test/Library/CloudStorage/x",
        "file:///Volumes/mount/object",
        "file:///NETWORK/server/share",
    ] {
        assert!(decode(s.as_bytes()).is_err());
    }
    assert!(decode(&vec![b'a'; URI_LIMIT + 1]).is_err());
}

#[test]
fn finder_alias_and_late_or_wrapped_versions_are_rejected() {
    let mut info = [0u8; 32];
    assert!(finder_info(&info));
    assert!(!finder_info(&info[..31]));
    info[8] = 0x80;
    assert!(!finder_info(&info));
    info[8] = 0;
    info[..4].copy_from_slice(b"alis");
    assert!(!finder_info(&info));
    let until = Instant::now() + Duration::from_secs(10);
    assert_eq!(current(1, 1, until), Ok(()));
    assert_eq!(current(1, 2, until), Err(CHANGED));
    assert_eq!(current(0, 0, until), Err(CHANGED));
    assert_eq!(current(-1, -1, until), Err(CHANGED));
    #[cfg(target_pointer_width = "64")]
    assert_eq!(current(1, 1 + (1isize << 32), until), Err(CHANGED));
    assert_eq!(current(1, 1, Instant::now()), Err("expired"));
}
