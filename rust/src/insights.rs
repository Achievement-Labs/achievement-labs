use super::*;
use std::collections::BTreeMap;
use std::io::Write;

pub(super) fn csv_text(s: &str) -> String {
    let v = s.replace(['\r', '\n', '\0'], " ");
    let sensitive = v
        .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
        || v.starts_with('\t');
    format!(
        "\"{}{}\"",
        if sensitive { "'" } else { "" },
        v.replace('"', "\"\"")
    )
}

fn row(g: &Game) -> String {
    let known = |n: u32| {
        if g.progress_known {
            n.to_string()
        } else {
            String::new()
        }
    };
    let total = if g.total > 0 {
        g.total.to_string()
    } else {
        String::new()
    };
    let percent = if g.percent() >= 0 {
        g.percent().to_string()
    } else {
        String::new()
    };
    format!(
        "{},{},{},{},{},{},{},{},{},{}\r\n",
        csv_text(&g.id),
        csv_text(&g.name),
        csv_text(&g.platform),
        known(g.completed),
        total,
        percent,
        known(g.score),
        csv_text(g.last_played.as_deref().unwrap_or_default()),
        g.definitions,
        g.progress_known
    )
}

fn spreadsheet<'a>(list: impl Iterator<Item = &'a Game>) -> String {
    let mut sheet = String::from("\u{feff}Title ID,Game,Platform,Earned,Total,Completion percent,Gamerscore,Last played,Local definitions,Progress known\r\n");
    for g in list {
        sheet.push_str(&row(g));
    }
    sheet
}

#[derive(Default)]
struct Totals {
    games: usize,
    known: usize,
    complete: usize,
    score: u64,
    earned: u64,
    total: u64,
}
impl Totals {
    fn add(&mut self, g: &Game) {
        self.games += 1;
        if g.progress_known {
            self.score += g.score as u64;
        }
        if g.percent() >= 0 && g.completed <= g.total {
            self.known += 1;
            self.complete += usize::from(g.completed == g.total);
            self.earned += g.completed as u64;
            self.total += g.total as u64;
        }
    }
    fn fact(&self, title: &str) -> Fact {
        Fact {
            title: title.into(),
            subtitle: format!(
                "{} games   ·   {} complete   ·   {} unverified   ·   {} G",
                group(self.games),
                group(self.complete),
                group(self.games - self.known),
                self.score
            )
            .into(),
            value: if self.total == 0 {
                "—".into()
            } else {
                format!("{:.1}%", self.earned as f64 * 100.0 / self.total as f64).into()
            },
        }
    }
}
fn breakdown(games: &[Game]) -> Vec<Fact> {
    let mut all = Totals::default();
    let mut platforms = BTreeMap::<String, Totals>::new();
    let mut titles = std::collections::HashSet::new();
    for g in games {
        // The library summary counts a title once, using its first record.
        // Keep all rows in the platform audit, including records without IDs.
        if !g.id.trim().is_empty() && titles.insert(g.id.to_ascii_lowercase()) {
            all.add(g);
        }
        let mut keys = g
            .platform
            .split("  ·  ")
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        let k = if keys.is_empty() {
            "Unknown".into()
        } else {
            keys.join(" + ")
        };
        platforms.entry(k).or_default().add(g);
    }
    let mut sorted: Vec<_> = platforms.into_iter().collect();
    sorted.sort_by_key(|(_, t)| std::cmp::Reverse(t.games));
    let mut result = vec![all.fact("Entire library")];
    result.extend(sorted.iter().map(|(n, t)| t.fact(n)));
    result
}
fn issues<'a>(games: &'a [Game], gaps: bool) -> Vec<&'a Game> {
    let mut result = games
        .iter()
        .filter(|g| {
            if gaps {
                g.percent() < 0 || g.completed > g.total
            } else {
                g.progress_known && g.completed > 0 && g.completed < g.total
            }
        })
        .collect::<Vec<_>>();
    result.sort_by_key(|g| {
        if gaps {
            (0, 0, g.name.to_lowercase())
        } else {
            (g.total - g.completed, -g.percent(), g.name.to_lowercase())
        }
    });
    result
}

impl App {
    pub fn insights(&self, u: &Labs, mode: i32) {
        let rows = if mode == 0 {
            breakdown(&self.lib)
        } else {
            issues(&self.lib, mode == 2)
                .into_iter()
                .map(|g| {
                    let s = if mode == 1 {
                        format!(
                            "{} left   ·   {} / {} earned",
                            g.total - g.completed,
                            g.completed,
                            g.total
                        )
                    } else if !g.progress_known {
                        "Unknown progress".into()
                    } else if g.total == 0 {
                        "Missing total".into()
                    } else {
                        "Earned exceeds total".into()
                    };
                    Fact {
                        title: g.name.as_str().into(),
                        subtitle: format!(
                            "{s}   ·   {}   ·   {} definitions",
                            g.platform, g.definitions
                        )
                        .into(),
                        value: g.id.as_str().into(),
                    }
                })
                .collect()
        };
        u.set_insight_mode(mode);
        u.set_insight_rows(model(rows));
    }
    pub fn csv(&self, u: &Labs, report: bool) -> R<String> {
        let games: Vec<_> = if report {
            match u.get_insight_mode() {
                1 => issues(&self.lib, false),
                2 => issues(&self.lib, true),
                _ => self.lib.iter().collect(),
            }
        } else {
            self.order
                .iter()
                .filter_map(|i| self.games(u).get(*i))
                .collect()
        };
        if games.is_empty() {
            return Err("No games to export.".into());
        }
        let Some(file) = rfd::FileDialog::new()
            .set_file_name("Games.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
        else {
            return Ok(String::new());
        };
        let count = games.len();
        let buf = spreadsheet(games.into_iter());
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(file)
            .map_err(|_| "Choose a new file name. Existing files are kept intact.")?;
        f.write_all(buf.as_bytes()).map_err(err)?;
        f.sync_all().map_err(err)?;
        Ok(format!("Saved {count} games to CSV."))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn title(id: &str, n: u32, d: u32) -> Game {
        Game {
            id: id.into(),
            name: id.into(),
            platform: "Xbox  ·  PC".into(),
            completed: n,
            total: d,
            progress_known: true,
            ..Default::default()
        }
    }
    #[test]
    fn csv_quotes_and_unknowns() {
        let mut g = title("4", 1, 2);
        g.name = "  =SUM(1,2) \"trial\"\r\n".into();
        assert_eq!(csv_text(&g.name), "\"'  =SUM(1,2) \"\"trial\"\"  \"");
        g.progress_known = false;
        assert!(row(&g).contains(",,2,,,"));
        assert_eq!(spreadsheet([&g, &g].into_iter()).lines().count(), 3);
        assert!(csv_text("\t@x").starts_with("\"'"));
    }
    #[test]
    fn library_completion_counts_each_nonblank_title_once() {
        let mut unknown = title("42", 2, 4);
        unknown.progress_known = false;
        let lib = vec![
            title("AbC", 1, 5),
            title("abc", 9, 9),
            title("", 1, 1),
            title("  \t", 2, 2),
            unknown,
            title("42", 4, 4),
        ];
        let totals = breakdown(&lib);
        assert_eq!(totals[0].value.as_str(), "20.0%");
        assert_eq!(
            totals[0].subtitle.as_str(),
            "2 games   ·   0 complete   ·   1 unverified   ·   0 G"
        );
    }
    #[test]
    fn progress_audit() {
        let mut lib = vec![
            title("1", 4, 10),
            title("2", 9, 10),
            title("3", 2, 0),
            title("4", 5, 4),
            title("5", 1, 1),
            title("6", 0, 3),
        ];
        lib[0].platform = "PC  ·  Xbox".into();
        lib.push(Game::default());
        let data = breakdown(&lib);
        assert_eq!(data.len(), 3);
        assert_eq!(data[0].value.as_str(), "58.3%");
        assert_eq!(
            issues(&lib, false)
                .iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "1"]
        );
        assert_eq!(issues(&lib, true).len(), 3);
    }
}
