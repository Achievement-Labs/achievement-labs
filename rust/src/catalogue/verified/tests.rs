//! Ephemeral test key only. No official endpoints or profile caches used.
use super::*;
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::json;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("labs-signed-fixture-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let dir = self.0.join("manifests");
        for name in [
            "31.json",
            "31.json.sig",
            "32.json",
            "32.json.sig",
            "33.json",
            "33.json.sig",
            "update.lock",
            "checked.txt",
        ] {
            let _ = fs::remove_file(dir.join(name));
        }
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_file(self.0.join("titles/74.123456789abc.json"));
        let _ = fs::remove_file(self.0.join("titles/74.abcdef123456.json"));
        let _ = fs::remove_dir(self.0.join("titles"));
        for name in ["manifest.json", "manifest.json.sig"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}
fn key() -> EcdsaKeyPair {
    let rng = SystemRandom::new();
    let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
    let der = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
    EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap()
}
fn sig(k: &EcdsaKeyPair, b: &[u8]) -> Vec<u8> {
    STANDARD
        .encode(k.sign(&SystemRandom::new(), b).unwrap().as_ref())
        .into_bytes()
}
fn manifest(rev: u32) -> Vec<u8> {
    serde_json::to_vec(&json!({"schema":1,"revision":rev,"titles":{
       "74":{"enabled":false,"revision":1,"path":null,"sha256":null,"size":null}
    }}))
    .unwrap()
}
fn install_test(root: &Scratch, k: &EcdsaKeyPair, b: Vec<u8>) -> R<CatalogUpdateOutcome> {
    let s = sig(k, &b);
    accept(&root.0, k.public_key().as_ref(), b, &s, 31, "today".into())
}
fn active(bytes: &[u8]) -> V {
    json!({"revision":30,"enabled":true,"path":"titles/74.123456789abc.json",
        "sha256":sha256_lower_hex(bytes),"size":bytes.len()})
}
fn checked(k: &EcdsaKeyPair, doc: V) -> R<Signed> {
    let bytes = serde_json::to_vec(&doc).unwrap();
    Signed::verify(k.public_key().as_ref(), bytes.clone(), &sig(k, &bytes))
}

#[test]
fn pinned_point_matches_csharp_release_spki() {
    let spki = STANDARD
        .decode(concat!(
            "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEiIaqzqlQ/shFS/tYo29/IajITEX4",
            "btn8NSaCx3tCVYWy1fkvBGWWqYIGKg5uouLJ93m5mFNYg8Nk7QfDDUoYEw=="
        ))
        .unwrap();
    let public = release_key().unwrap();
    assert_eq!(public.len(), 65);
    assert_eq!(public.as_slice(), &spki[26..]);
}

#[test]
fn fixed_signatures_cover_exact_file_and_are_key_bound() {
    let k = key();
    let pk = k.public_key().as_ref();
    let mut body = b"\xef\xbb\xbf".to_vec();
    body.extend(manifest(31));
    body.extend(b"\r\n");
    let mut signature = sig(&k, &body);
    signature.extend(b"\r\n");
    assert!(Signed::verify(pk, body.clone(), &signature).is_ok());
    assert!(Signed::verify(pk, manifest(31), &signature).is_err());
    assert!(Signed::verify(pk, body.clone(), b"").is_err());
    assert!(Signed::verify(pk, body.clone(), b"???").is_err());
    assert!(Signed::verify(pk, body.clone(), &[b' '; 4097]).is_err());
    assert!(Signed::verify(&release_key().unwrap(), body.clone(), &signature).is_err());
    body.push(b' ');
    assert!(Signed::verify(pk, body, &signature).is_err());
}

#[test]
fn revisions_survive_bad_updates_and_interrupted_pair_writes() {
    let dir = Scratch::new();
    let k = key();
    let pk = k.public_key().as_ref();
    assert_eq!(
        install_test(&dir, &k, manifest(31))
            .unwrap()
            .meta
            .downloaded,
        1
    );
    assert_eq!(
        install_test(&dir, &k, manifest(31))
            .unwrap()
            .meta
            .downloaded,
        0
    );
    install_test(&dir, &k, manifest(32)).unwrap();
    assert!(install_test(&dir, &k, manifest(31)).is_err());
    let mut changed = manifest(32);
    changed.push(b'\n');
    assert!(install_test(&dir, &k, changed).is_err());
    assert!(accept(
        &dir.0,
        pk,
        manifest(33),
        &sig(&k, &manifest(32)),
        31,
        String::new()
    )
    .is_err());
    let m = dir.0.join("manifests");
    assert!(!m.join("33.json").exists());
    fs::write(m.join("33.json.sig"), sig(&k, &manifest(33))).unwrap();
    assert_eq!(latest(&dir.0, pk, 31).unwrap().body, manifest(32));
    fs::write(m.join("32.json"), b"{}").unwrap();
    assert_eq!(latest(&dir.0, pk, 31).unwrap().body, manifest(31));
    assert!(latest(&dir.0, pk, 32).is_none());
    assert!(cached(&dir.0, 31).is_none());
}

#[test]
fn unsigned_legacy_cache_is_not_authoritative() {
    let dir = Scratch::new();
    let k = key();
    let pk = k.public_key().as_ref();
    fs::write(dir.0.join("manifest.json"), manifest(32)).unwrap();
    assert!(latest(&dir.0, pk, 31).is_none());
    fs::write(dir.0.join("manifest.json.sig"), sig(&k, &manifest(32))).unwrap();
    assert_eq!(latest(&dir.0, pk, 31).unwrap().body, manifest(32));
    assert!(install_test(&dir, &k, manifest(31)).is_err());
    assert!(latest(&dir.0, pk, 33).is_none());
}

#[test]
fn signed_but_malformed_data_never_replaces_current_cache() {
    let dir = Scratch::new();
    let k = key();
    install_test(&dir, &k, manifest(31)).unwrap();
    let mut doc = json!({"schema":1,"revision":32,"titles":{"74":active(b"mock")}});
    let path = dir.0.join("manifests/32.json");
    for (field, bad) in [
        ("revision", json!(33)),
        ("size", json!(0)),
        ("size", json!(67108865)),
        ("path", json!("titles/99.123456789abc.json")),
        ("path", json!("../other")),
        ("sha256", json!("")),
        ("enabled", json!(null)),
    ] {
        let mut candidate = doc.clone();
        candidate["titles"]["74"][field] = bad;
        assert!(install_test(&dir, &k, serde_json::to_vec(&candidate).unwrap()).is_err());
    }
    doc["statsTitles"] = doc["titles"].clone();
    assert!(checked(&k, doc).is_err());
    let duplicates=br#"{"schema":1,"revision":32,"titles":{"74":{"revision":1,"enabled":false},"74":{"revision":2,"enabled":false}}}"#;
    assert!(install_test(&dir, &k, duplicates.to_vec()).is_err());
    assert!(!path.exists());
    assert_eq!(
        latest(&dir.0, k.public_key().as_ref(), 31).unwrap().body,
        manifest(31)
    );
}

#[test]
fn bundle_requires_exact_identity_size_hash_and_revision() {
    let k = key();
    let doc = json!({"titleId":"74","revision":30,"data":{"Enabled":true},"template":"{}"});
    let bytes = serde_json::to_vec(&doc).unwrap();
    let signed = checked(
        &k,
        json!({"schema":1,"revision":31,"titles":{"74":active(&bytes)}}),
    )
    .unwrap();
    let entry = signed.entry("74").unwrap();
    assert!(entry.bundle("74", &bytes).is_ok());
    assert!(entry.bundle("75", &bytes).is_err());
    assert!(entry.bundle("74", &bytes[1..]).is_err());
    let mut damaged = bytes.clone();
    damaged[1] ^= 1;
    assert!(entry.bundle("74", &damaged).is_err());
    let mut invalid = active(&bytes);
    invalid["revision"] = json!(29);
    let signed = checked(
        &k,
        json!({"schema":1,"revision":31,"titles":{"74":invalid}}),
    )
    .unwrap();
    assert!(signed.entry("74").unwrap().bundle("74", &bytes).is_err());
}

#[test]
fn stats_only_reads_validate_cache_and_keep_verified_names_offline() {
    let k = key();
    let public = k.public_key().as_ref();
    let d = Scratch::new();
    let bytes = serde_json::to_vec(&json!({"titleId":"74","revision":30,"data":null,
        "template":"{}","stats":{"Stats":{"FishCaught":{},"bad/name":{}," leading":{}},
           "AdditionalStatNames":["fishcaught","Play.Time","1xx","bad\nname",null]}}))
    .unwrap();
    let mut entry = active(&bytes);
    entry.as_object_mut().unwrap().remove("enabled");
    let mut doc = json!({"schema":1,"revision":31,"titles":{},"statsTitles":{"74":entry}});
    install_test(&d, &k, serde_json::to_vec(&doc).unwrap()).unwrap();
    let read = lookup_names(&d.0, "74", 31, public, |_| Ok(bytes.clone())).unwrap();
    assert_eq!(read, ["FishCaught", "Play.Time"]);
    assert!(latest(&d.0, public, 31).unwrap().entry("74").is_err());
    assert_eq!(
        lookup_names(&d.0, "74", 31, public, |_| panic!("cache should win")).unwrap(),
        read
    );
    doc["revision"] = json!(32);
    doc["statsTitles"]["74"]["path"] = json!("titles/74.abcdef123456.json");
    doc["statsTitles"]["74"]["sha256"] = json!(sha256_lower_hex(b"new bundle"));
    install_test(&d, &k, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(
        lookup_names(&d.0, "74", 32, public, |_| Err("offline".into())).unwrap(),
        read
    );
    assert_eq!(latest(&d.0, public, 31).unwrap().index.revision, 32);
    install_test(&d, &k, manifest(33)).unwrap();
    assert!(
        lookup_names(&d.0, "74", 31, public, |_| panic!("disabled title"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn signed_event_stats_read_names_only_and_reject_wrong_bundle_kind() {
    let k = key();
    let d = Scratch::new();
    let sample = json!({"titleId":"74","revision":30,"data":{"Enabled":true},"template":"ignored",
        "stats":{"Stats":{"MyStat":{}},"StatTemplate":"ignored"}});
    let bytes = serde_json::to_vec(&sample).unwrap();
    let doc = json!({"schema":1,"revision":31,"titles":{"74":active(&bytes)}});
    install_test(&d, &k, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(
        lookup_names(&d.0, "74", 31, k.public_key().as_ref(), |_| Ok(
            bytes.clone()
        ))
        .unwrap(),
        ["MyStat"]
    );
    let wrong = checked(
        &k,
        json!({"schema":1,"revision":32,"titles":{},"statsTitles":{"74":active(&bytes)}}),
    )
    .unwrap();
    let (entry, kind) = wrong.stat_entry("74").unwrap();
    assert!(kind && entry.checked_bundle("74", &bytes, true).is_err());
    let extras = (0..200).map(|i| format!("Stat{i}")).collect::<Vec<_>>();
    assert_eq!(
        names(&json!({"stats":{"AdditionalStatNames":extras}})).len(),
        80
    );
}
