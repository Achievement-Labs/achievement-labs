#[allow(dead_code)]
#[path = "src/title.rs"]
mod title;

// Compile the search keys, platform labels, totals and default order once.
// The app can drop this list on exit from the catalogue without a long rebuild.
fn catalogue(out: &std::path::Path) {
    #[derive(serde::Deserialize)]
    struct Titles {
        #[serde(rename = "Titles")]
        list: Vec<title::Game>,
    }
    let input = fs::File::open("assets/titles.gz").unwrap();
    let mut rows: Titles = serde_json::from_reader(flate2::read::GzDecoder::new(input)).unwrap();
    // The fallback uses raw catalog totals, before enrich() fills any display fields.
    // Build an allocation-free, sorted lookup instead of inflating titles.gz at launch.
    let totals: std::collections::BTreeMap<u32, u32> = rows.list.iter().filter_map(|g| {
        let total = g.total_achievements.filter(|&n| n > 0)?;
        let id = g.id.parse::<u32>().expect("numeric catalog title ID");
        assert_eq!(id.to_string(), g.id, "noncanonical catalog title ID");
        Some((id, total))
    }).collect();
    let table = totals.into_iter().collect::<Vec<_>>();
    fs::write(out.join("catalogue_totals.rs"), format!("&{table:?}")).unwrap();
    title::enrich(&mut rows.list);
    rows.list
        .sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));
    fn word(buf: &mut Vec<u8>, n: usize) {
        buf.extend_from_slice(&u32::try_from(n).unwrap().to_le_bytes())
    }
    fn text(buf: &mut Vec<u8>, s: &str) {
        word(buf, s.len());
        buf.extend_from_slice(s.as_bytes())
    }
    let mut buf = Vec::new();
    word(&mut buf, rows.list.len());
    for g in rows.list {
        for s in [&g.id, &g.name, &g.key, &g.platform, &g.stats] {
            text(&mut buf, s);
        }
        text(&mut buf, g.achievements_type.as_deref().unwrap_or_default());
        for v in [
            g.total as usize,
            g.total_achievements.is_some() as usize,
            g.legacy as usize,
            g.definitions,
            g.devices.len(),
        ] {
            word(&mut buf, v);
        }
        for d in &g.devices {
            text(&mut buf, d);
        }
    }
    fs::write(out.join("catalogue.bin"), buf).unwrap();
    for file in ["assets/titles.gz", "assets/index.tsv", "src/title.rs"] {
        println!("cargo:rerun-if-changed={file}");
    }
}
use std::{env, fs, path::PathBuf, process::Command};
// Embed a sorted table of independently compressed game definitions. A game
// lookup reads one small member, avoiding a full-catalog parse on every click.
fn assets(out: &std::path::Path) {
    use flate2::{read::GzDecoder, write::GzEncoder, Compression};
    use std::{collections::BTreeMap, io::Write};
    let rows: BTreeMap<u32, Box<serde_json::value::RawValue>> =
        serde_json::from_reader(GzDecoder::new(fs::File::open("assets/packs.gz").unwrap()))
            .unwrap();
    let mut keys = String::from("&[");
    let mut compressed = Vec::new();
    for (id, rows) in rows {
        let start = compressed.len();
        let mut gz = GzEncoder::new(&mut compressed, Compression::fast());
        gz.write_all(rows.get().as_bytes()).unwrap();
        gz.finish().unwrap();
        keys.push_str(&format!("({id},{start},{}),", compressed.len()));
    }
    keys.push(']');
    fs::write(out.join("titles.rs"), keys).unwrap();
    fs::write(out.join("definitions.bin"), compressed).unwrap();
    println!("cargo:rerun-if-changed=assets/packs.gz");
    let mut pixels = Vec::new();
    for name in [
        "xbox-logo.jpg",
        "steam-logo.webp",
        "epic-logo.png",
        "ubisoft-logo.png",
        "ea-play-logo.png",
        "gog-galaxy-logo.png",
    ] {
        println!("cargo:rerun-if-changed=assets/{name}");
        let src = image::open(format!("assets/{name}"))
            .unwrap()
            .thumbnail(46, 46)
            .to_rgba8();
        let mut tile = image::RgbaImage::new(48, 48);
        image::imageops::overlay(
            &mut tile,
            &src,
            ((48 - src.width()) / 2).into(),
            ((48 - src.height()) / 2).into(),
        );
        pixels.extend_from_slice(tile.as_raw());
    }
    fs::write(out.join("logos.rgba"), pixels).unwrap();
}
fn main() {
    slint_build::compile("ui/main.slint").unwrap();
    let dir = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap()).join(r"Windows Kits\10\bin");
    let rc = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|d| d.path().join(r"x64\rc.exe"))
        .filter(|f| f.is_file())
        .max()
        .expect("Windows SDK");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    assets(&out);
    catalogue(&out);
    fs::copy("assets/labs.ico", out.join("labs.ico")).unwrap();
    fs::write(out.join("labs.rc"), "1 ICON \"labs.ico\"\n").unwrap();
    assert!(Command::new(rc)
        .args(["/nologo", "/fo", "labs.res", "labs.rc"])
        .current_dir(&out)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-arg={}", out.join("labs.res").display());
    println!("cargo:rerun-if-changed=assets/labs.ico");
}
