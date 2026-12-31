//! Windows and legacy console classification as used by the original title search.
// The known lists are shared by the library, legacy reader and GFWL browser.
pub(crate) const GFWL: &[&str] = &[
    "1297287434",
    "1464995744",
    "1396901887",
    "1414793308",
    "1128466446",
    "1112737750",
    "1162676180",
    "1129121839",
    "1414793275",
    "1297287183",
    "1414596639",
    "1396901867",
    "1096157225",
    "1414596663",
    "1128466423",
    "1128468385",
    "1279330283",
    "1480657387",
    "1297287233",
];
pub(crate) const SHARED: &[&str] = &["1096288213", "1297287425", "1128466398", "1297287126"];
pub(crate) const CATALOG_FILTERS: [&str; 17] = [
    "Xbox Series X|S",
    "Xbox One",
    "Xbox 360",
    "PC",
    "GFWL",
    "Win32",
    "Windows 8",
    "Mobile",
    "iOS",
    "Android",
    "Windows Phone",
    "Web",
    "Apple TV",
    "Kindle Fire",
    "Gear VR",
    "Nintendo Switch",
    "Other / unknown",
];
pub(crate) fn groups(devices: &[String]) -> Vec<&'static str> {
    let mut raw_pc = false;
    let mut ids = Vec::with_capacity(devices.len() + 1);
    let mut add = |s| {
        if !ids.contains(&s) {
            ids.push(s)
        }
    };
    for d in devices {
        let token: String = d
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_uppercase())
            .collect();
        match token.as_str() {
            "GFWL" => add("gfwl"),
            "XBOX360" => add("360"),
            "XBOXONE" => add("one"),
            "XBOXSERIES" | "XBOXSERIESXS" | "SCARLETT" => add("series"),
            "PC" => {
                raw_pc = true;
                add("pc")
            }
            "WINDOWS" | "WINDOWS10" => add("pc"),
            "WIN32" => add("win32"),
            "WIN8" | "WINDOWS8" | "WINDOWS81" => add("win8"),
            "IOS" => {
                add("ios");
                add("mobile")
            }
            "ANDROID" => {
                add("android");
                add("mobile")
            }
            "WINDOWSPHONE" => {
                add("phone");
                add("mobile")
            }
            "MOBILE" => add("mobile"),
            "WEB" => add("web"),
            "APPLETV" => add("appletv"),
            "KINDLEFIRE" => {
                add("kindle");
                add("mobile")
            }
            "GEARVR" => add("vr"),
            "NINTENDOSWITCH" | "SWITCH" => add("switch"),
            _ => add("other"),
        }
    }
    if ids.contains(&"gfwl") {
        return if ids.contains(&"360") {
            vec!["gfwl", "360"]
        } else {
            vec!["gfwl"]
        };
    }
    if ids.contains(&"360") && raw_pc {
        return vec!["gfwl"];
    }
    if ids.is_empty() {
        ids.push("other")
    }
    ids
}
pub(crate) fn matches_group(ids: &[&str], filter: &str) -> bool {
    let key = match filter {
        "Xbox One/Series" => return ids.iter().any(|&s| s == "one" || s == "series"),
        "Xbox One" => "one",
        "Xbox Series X|S" => "series",
        "GFWL" => "gfwl",
        "Xbox 360" => "360",
        "Windows 8" => "win8",
        "Win32" => "win32",
        "PC" => "pc",
        "WindowsPhone" | "Windows Phone" => "phone",
        "iOS" => "ios",
        "Mobile" => "mobile",
        "Web" => "web",
        "Android" => "android",
        "Apple TV" => "appletv",
        "Gear VR" => "vr",
        "Kindle Fire" => "kindle",
        "Nintendo Switch" => "switch",
        "Unknown" | "Other / unknown" => "other",
        _ => return false,
    };
    ids.contains(&key)
}
pub(super) fn matches(devices: &[String], filter: &str) -> bool {
    matches_group(&groups(devices), filter)
}
#[cfg(test)]
mod tests {
    #[test]
    fn compare_original_classifier_and_search_keys() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../qa/csharp-oracle.json")).unwrap();
        let platforms = fixture["platforms"].as_array().unwrap();
        assert_eq!(platforms.len(), 26);
        for case in platforms {
            let devices: Vec<String> = serde_json::from_value(case["devices"].clone()).unwrap();
            let mut tags = super::groups(&devices);
            tags.sort();
            assert_eq!(serde_json::json!(tags), case["tags"], "{devices:?}");
        }
        let cases = fixture["search"].as_array().unwrap();
        assert_eq!(cases.len(), 13);
        for case in cases {
            assert_eq!(
                crate::title::normalize(case["name"].as_str().unwrap()),
                case["key"].as_str().unwrap(),
                "{case}"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn parity_audit_pc_library() {
    let actual = ["Windows8", "GFWL", "PC", "Xbox360"].map(|d| {
        super::Game {
            devices: vec![d.into()],
            ..Default::default()
        }
        .allowed("PC")
    });
    let n = crate::catalogue()
        .iter()
        .filter(|g| g.devices.iter().any(|d| d == "Windows8" || d == "GFWL") && !g.allowed("PC"))
        .count();
    println!("OBS PC for Windows8, GFWL, PC, Xbox360={actual:?}, missing catalog examples={n}");
    assert_eq!(actual, [true, true, true, false]);
}
#[cfg(test)]
#[test]
fn parity_audit_edge_keys() {
    let tags = groups(&["P.C.".into(), "Xbox 360".into()]);
    let robot = super::normalize(" I, Robot");
    let mixed = super::normalize("Aв");
    println!("OBS classifier P.C. + Xbox 360={tags:?}, whitespace={robot:?}, mixed={mixed:?}");
    assert!(tags == ["gfwl"] && robot == "1 robot" && mixed == "aв");
}
