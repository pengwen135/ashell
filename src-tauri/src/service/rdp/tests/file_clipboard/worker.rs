use super::*;

#[test]
fn manifest_and_name_boundaries() {
    let items = |name: &str, size: u64| Item {
        name: name.into(),
        size,
        kind: ItemKind::File,
    };
    assert_eq!(validate(&[items("空文件", 0)]), Ok(0));
    for name in [
        "",
        " con",
        "COM0.txt",
        "lpt³.a",
        "a\u{200b}b",
        "../a",
        "x\\y",
        "C:a",
        "a.",
        "b.LNK",
        "a.url",
        "b.scf",
        "b\u{ad}",
    ] {
        assert!(validate(&[items(name, 0)]).is_err());
    }
    assert!(validate(&[items("A", 0), items("a", 1)]).is_err());
    assert!(validate(&[items("a", (256 << 20) + 1)]).is_err());
    let mut list: Vec<_> = (0..64).map(|i| items(&format!("x{i}"), 0)).collect();
    assert_eq!(validate(&list), Ok(0));
    for i in list.iter_mut().take(4) {
        i.size = 256 << 20;
    }
    assert_eq!(validate(&list), Ok(TOTAL));
    list[4].size = 1;
    assert!(validate(&list).is_err());
    list[4].size = 0;
    list.push(items("extra", 0));
    assert!(validate(&list).is_err());
}

#[test]
fn bounded_requests_and_exact_data_echo() {
    let mut b = Budget::default();
    let q = json!({"offerId":"x","epoch":1,"index":0,"length":1,"offset":0,"requestId":1});
    let items = [Item {
        name: "x".into(),
        size: 1,
        kind: ItemKind::File,
    }];
    assert_eq!(b.request(&q, &items), Ok((0, 0, 1)));
    assert!(b.request(&q, &items).is_err());
    let mut p = q.clone();
    p["data"] = "AQ==".into();
    assert_eq!(decode(p.clone(), &q), Ok(vec![1]));
    for key in ["epoch", "index", "length", "offset", "requestId"] {
        let mut wrong = p.clone();
        wrong[key] = 17.into();
        assert!(decode(wrong, &q).is_err());
    }
    for bad in ["", "AQ", "AQ=", "AR==", "AQI="] {
        p["data"] = bad.into();
        assert!(decode(p.clone(), &q).is_err());
    }
    assert!(b.charge(2, CHUNK + 1).is_err());
    b.bytes = 2 * TOTAL;
    assert!(b.charge(2, 1).is_err());
    b.calls = 65536;
    assert!(b.charge(2, 0).is_err());
}
