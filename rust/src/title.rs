use serde::Deserialize;
#[path = "title/platforms.rs"]
pub(crate) mod platforms;
use serde_json::{json, Value as V};
pub fn normalize(s: &str) -> String {
    const ROMANS: [&str; 31] = [
        "", "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii",
        "xiv", "xv", "xvi", "xvii", "xviii", "xix", "xx", "xxi", "xxii", "xxiii", "xxiv", "xxv",
        "xxvi", "xxvii", "xxviii", "xxix", "xxx",
    ];
    let mixed = s.bytes().any(|b| b.is_ascii_alphabetic());
    let mut result = String::new();
    for w in s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|v| !v.is_empty())
    {
        if !result.is_empty() {
            result.push(' ')
        }
        let start = result.len();
        for c in w.chars() {
            let mapped = if mixed {
                match c {
                    'А' | 'а' => 'a',
                    'В' => 'b',
                    'Е' | 'е' => 'e',
                    'К' | 'к' => 'k',
                    'М' => 'm',
                    'Н' => 'h',
                    'О' | 'о' => 'o',
                    'Р' | 'р' => 'p',
                    'С' | 'с' => 'c',
                    'Т' | 'т' => 't',
                    'У' | 'у' => 'y',
                    'Х' | 'х' => 'x',
                    _ => c,
                }
            } else {
                c
            };
            result.extend(mapped.to_lowercase());
        }
        if let Some(n) = ROMANS.iter().position(|v| *v == &result[start..]) {
            // C# preserves the pronoun only at the start of the actual input.
            if n > 1 || start > 0 || !(s.starts_with('I') || s.starts_with('i')) {
                result.truncate(start);
                result.push_str(&n.to_string())
            }
        }
    }
    result
}
#[derive(Clone, Deserialize, Default, Debug, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct Game {
    #[serde(alias = "TitleId")]
    pub id: String,
    pub name: String,
    pub devices: Vec<String>,
    pub completed: u32,
    pub total: u32,
    pub score: u32,
    pub progress_known: bool,
    pub mythic: Option<bool>,
    /// Local display fallback. Never serialize this as an account assertion.
    #[serde(skip)]
    pub cached_base: bool,
    pub image: Option<String>,
    pub last_played: Option<String>,
    #[serde(skip)]
    pub package: Option<String>,
    #[serde(skip)]
    pub kind: Option<String>,
    pub total_achievements: Option<u32>,
    pub achievements_type: Option<String>,
    #[serde(skip)]
    pub definitions: usize,
    #[serde(skip)]
    pub legacy: bool,
    #[serde(skip)]
    pub stats: String,
    #[serde(skip)]
    pub key: String,
    /// Full display name for ordering. Search normalisation removes punctuation
    /// and rewrites numerals, so its key cannot be used for alphabetical sort.
    #[serde(skip)]
    pub sort_name: Box<str>,
    #[serde(skip)]
    pub platform: String,
}
impl Game {
    pub(crate) fn sort_key(name: &str) -> Box<str> {
        if name.is_ascii() {
            name.to_ascii_uppercase().into_boxed_str()
        } else {
            name.chars().flat_map(char::to_uppercase).collect::<String>().into_boxed_str()
        }
    }

    pub fn finish(&mut self) {
        if self.total == 0 {
            self.total = self.total_achievements.unwrap_or_default()
        }
        self.key = normalize(&self.name);
        self.sort_name = Self::sort_key(&self.name);
        let mut labels = vec![];
        for d in &self.devices {
            let t = match d.as_str() {
                "XboxOne" | "XboxSeries" | "Scarlett" => "Xbox",
                "Xbox360" => "Xbox 360",
                "Win32" | "PC" | "WindowsOneCore" | "Windows" => "PC",
                "Windows8" => "Windows 8",
                "WindowsPhone" => "Windows Phone",
                _ => d,
            };
            if !labels.contains(&t) {
                labels.push(t)
            }
        }
        self.platform = if labels.is_empty() {
            "Unknown".into()
        } else {
            labels.join("  ·  ")
        };
    }
    pub fn percent(&self) -> i32 {
        if !self.progress_known || self.total == 0 || self.completed > self.total {
            -1
        } else {
            ((self.completed as u64 * 100 / self.total as u64).min(100)) as i32
        }
    }
    pub fn played(&self) -> &str {
        self.last_played
            .as_deref()
            .and_then(|d| d.get(..10))
            .unwrap_or("—")
    }
    fn has_device(&self, key: &str) -> bool {
        self.devices
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(key))
    }
    /// Exact Windows 8 aliases from the supplied original catalog. None of
    /// these five IDs has a source-v2 edition in the bundled index.
    pub fn windows8_record_id(&self) -> &str {
        match self.id.as_str() {
            "2024867567" => "1297292152",
            "1791554324" => "1297292148",
            "1941986744" => "1297292157",
            "2122543949" => "1297292194",
            "1679995514" => "1297292136",
            _ => &self.id,
        }
    }
    pub fn is_windows8(&self) -> bool {
        self.windows8_record_id() != self.id.as_str()
            || [
                "Windows8",
                "Win8",
                "Windows8.1",
                "Windows81",
                "Windows 8",
                "Windows 8.1",
            ]
            .iter()
            .any(|d| self.has_device(d))
    }
    pub fn uses_legacy_reader(&self) -> bool {
        self.legacy
            || self.is_windows8()
            || self.has_device("Xbox360")
            || self.has_device("Xbox 360")
            || self.allowed("GFWL")
    }
    pub fn allowed(&self, f: &str) -> bool {
        match f {
            "" | "All platforms" => true,
            // Library groups are deliberately broader than catalogue filters.
            "PC" => {
                self.has_device("PC")
                    || self.has_device("Windows")
                    || self.has_device("Windows10")
                    || self.is_windows8()
                    || self.allowed("GFWL")
            }
            "GFWL" => {
                self.has_device("GFWL")
                    || (self.has_device("PC")
                        && (self.has_device("Xbox360") || self.has_device("Xbox 360")))
                    || platforms::GFWL.contains(&self.id.as_str())
                    || platforms::SHARED.contains(&self.id.as_str())
            }
            "Xbox 360" => {
                (self.has_device("Xbox360") || self.has_device("Xbox 360"))
                    && !platforms::GFWL.contains(&self.id.as_str())
            }
            "Windows 8" => self.is_windows8(),
            "Xbox One/Series" | "Win32" | "iOS" | "Mobile" | "Android" | "Web" | "Apple TV"
            | "Gear VR" | "Kindle Fire" | "Nintendo Switch" | "WindowsPhone" | "Unknown" => {
                platforms::matches(&self.devices, f)
            }
            "Incomplete" => self.percent() >= 0 && self.percent() < 100,
            "Completed" => self.percent() == 100,
            "Mythics" => self.base_complete(),
            "Unverified" => self.mythic.is_none() && !self.base_complete() && self.percent() < 0,
            "Unplayed" => self.last_played.is_none(),
            "In progress" => self.percent() > 0 && self.percent() < 100,
            "With definitions" => self.definitions > 0,
            "Without definitions" => self.definitions == 0,
            "Known totals" => self.total > 0,
            "Windows 8/Legacy" => self.uses_legacy_reader(),
            _ => {
                self.devices.iter().any(|d| d.eq_ignore_ascii_case(f))
                    || self
                        .platform
                        .split("  ·  ")
                        .any(|s| s.eq_ignore_ascii_case(f))
            }
        }
    }
    pub fn base_complete(&self) -> bool {
        self.mythic.unwrap_or(self.cached_base || (
            self.progress_known && self.total > 0 && self.completed == self.total
                && (self.definitions == 0 || self.definitions == self.total as usize)
        ))
    }
    pub fn export(&self) -> V {
        json!({"Id":self.id,"Name":self.name,"Devices":self.devices,"Completed":self.completed,"Total":self.total,"Score":self.score,"ProgressKnown":self.progress_known,"Mythic":self.mythic,"LastPlayed":self.last_played})
    }
}
pub fn enrich(list: &mut [Game]) {
    use std::collections::HashMap;
    let wanted: HashMap<u32, usize> = list
        .iter()
        .enumerate()
        .map(|(i, g)| (g.id.parse().unwrap_or_default(), i))
        .collect();
    for line in include_str!("../assets/index.tsv").lines() {
        let mut row = line.split('\t');
        let id = row.next().unwrap().parse::<u32>().unwrap_or_default();
        let Some(i) = wanted.get(&id) else { continue };
        let g = &mut list[*i];
        let ver = row.next().unwrap_or("0");
        let dev: Vec<_> = row
            .next()
            .unwrap_or_default()
            .split(',')
            .filter(|v| !v.is_empty() && *v != "Unknown")
            .collect();
        if !dev.is_empty() {
            if ver == "1" || dev.contains(&"GFWL") || dev.contains(&"Windows8") {
                g.devices.clear()
            }
            for d in dev {
                if !g.devices.iter().any(|v| v == d) {
                    g.devices.push(d.into())
                }
            }
        }
        g.legacy = ver == "1"
            || g.devices
                .iter()
                .any(|d| matches!(d.as_str(), "Xbox360" | "GFWL" | "Win8" | "Windows8"));
        g.stats = row.next().unwrap_or_default().to_string();
        g.achievements_type = row.next().filter(|v| !v.is_empty()).map(str::to_string);
        g.definitions = row.next().and_then(|n| n.parse().ok()).unwrap_or_default();
    }
    for g in list {
        g.finish()
    }
}
