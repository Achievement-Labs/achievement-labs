use super::*;
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
struct Trial(PathBuf);
impl Trial {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("labs-release-{:016x}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Trial {
    fn drop(&mut self) {
        if self.0.parent() == Some(std::env::temp_dir().as_path())
            && self
                .0
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("labs-release-")
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn release(root: &Path, version: &str) -> Vec<u8> {
    let rng = SystemRandom::new();
    let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
    let doc = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(alg, doc.as_ref(), &rng).unwrap();
    let content = b"MZoffline-only-example";
    let manifest=json!({"product":PRODUCT,"version":version,"sha256":format!("{:x}",Sha256::digest(content)),"bytes":content.len()}).to_string();
    fs::write(root.join(EXE), content).unwrap();
    fs::write(root.join("release.json"), &manifest).unwrap();
    fs::write(
        root.join("release.sig"),
        pair.sign(&rng, manifest.as_bytes()).unwrap().as_ref(),
    )
    .unwrap();
    pair.public_key().as_ref().to_vec()
}
#[test]
fn original_program_integrity_cases() {
    let cases: V = serde_json::from_str(include_str!("../../qa/csharp-oracle.json")).unwrap();
    assert_eq!(cases["update"].as_array().unwrap().len(), 4);
    for case in cases["update"].as_array().unwrap() {
        let m = Manifest {
            product: PRODUCT.into(),
            version: CURRENT.into(),
            sha256: case["sha"].as_str().unwrap().into(),
            bytes: case["size"].as_u64().unwrap(),
        };
        assert_eq!(
            verify_and_copy(&m, &b"MZcomparison-data"[..], std::io::sink()).is_ok(),
            case["accepted"].as_bool().unwrap()
        );
        assert!(verify_and_copy(&m, &b"PKcomparison-data"[..], std::io::sink()).is_err())
    }
}
#[test]
fn signed_side_by_side_is_idempotent_and_rejects_replaced_files() {
    let source = Trial::new();
    let target = Trial::new();
    let key = release(&source.0, "0.9.8");
    let expected = inspect(&source.0, &key).unwrap();
    assert!(inspect(&source.0, PUBLIC).is_err());
    let installed = install(&source.0, &target.0, &expected, &key).unwrap();
    assert!(installed.ends_with("Versions/0.9.8"));
    assert_eq!(
        install(&source.0, &target.0, &expected, &key).unwrap(),
        installed
    );
    fs::write(installed.join(EXE), "MZexisting").unwrap();
    assert!(install(&source.0, &target.0, &expected, &key).is_err());
    assert_eq!(fs::read(installed.join(EXE)).unwrap(), b"MZexisting");
}
#[test]
fn payload_change_after_check_is_never_installed() {
    let source = Trial::new();
    let target = Trial::new();
    let key = release(&source.0, "2.0.0");
    let m = inspect(&source.0, &key).unwrap();
    fs::write(source.0.join(EXE), "MZchanged").unwrap();
    assert!(install(&source.0, &target.0, &m, &key).is_err());
    assert_eq!(fs::read_dir(target.0.join("Versions")).unwrap().count(), 0);
}
#[test]
fn no_downgrades_unexpected_paths_or_network_drives() {
    let source = Trial::new();
    let key = release(&source.0, "0.8.9");
    assert!(inspect(&source.0, &key).is_err());
    assert!(local_dir(Path::new(r"\\network\share")).is_err());
    for name in ["..", "v1.0.0", "001.1.1", "1.2.3/evil", "1.2..3", "1.2.3.4"] {
        assert!(version(name).is_err())
    }
    assert!(version("0.10.0").unwrap() > version("0.9.9").unwrap());
}
#[test]
fn real_signed_local_package_if_provided() {
    let Some(source) = std::env::var_os("LABS_TEST_RELEASE").map(PathBuf::from) else {
        return;
    };
    let temp = Trial::new();
    let m = inspect(&source, PUBLIC).unwrap();
    assert_eq!(m.version, CURRENT);
    let home = install(&source, &temp.0, &m, PUBLIC).unwrap();
    assert_eq!(inspect(&home, PUBLIC).unwrap(), m);
    assert_eq!(sha_file(&home.join(EXE)), sha_file(&source.join(EXE)));
    println!("Actual signed Windows package installed in a new temporary profile and reverified, {} bytes.",m.bytes);
}
fn sha_file(p: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(p).unwrap()))
}
