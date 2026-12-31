use super::*;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
const LIMIT: u64 = 16777216;
const PLAN: &str = "platform-plan-v1";
mod discovery;
mod history;
pub(crate) use history::{backup_games, has_previous, restore_games, snapshot_count, undo};
mod steam;
pub(super) use discovery::Scan;
#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct Badge {
    #[serde(alias = "id")]
    pub id: String,
    #[serde(alias = "name")]
    pub name: String,
    #[serde(alias = "description")]
    pub description: String,
    #[serde(alias = "unlocked", default)]
    pub unlocked: Option<bool>,
    #[serde(alias = "globalPercent", default)]
    pub global_percent: Option<f64>,
    #[serde(alias = "unlockTime", default)]
    pub unlock_time: Option<String>,
    #[serde(alias = "imageUrl", default)]
    pub image_url: Option<String>,
}
#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct PlatformGame {
    #[serde(alias = "schemaVersion")]
    schema_version: u32,
    #[serde(alias = "platform")]
    pub platform: String,
    #[serde(alias = "gameId")]
    pub game_id: String,
    #[serde(alias = "title")]
    pub title: String,
    #[serde(alias = "accountId", default)]
    account_id: Option<String>,
    #[serde(alias = "catalogComplete", default)]
    pub catalog_complete: bool,
    #[serde(alias = "achievements")]
    pub achievements: Vec<Badge>,
    #[serde(alias = "imageUrl", default)]
    image_url: Option<String>,
}
impl PlatformGame {
    // PlatformSnapshot uses case-insensitive property names. Decode known
    // fields only once so an alternate spelling cannot shadow a progress flag.
    fn snapshot(b: &[u8]) -> R<Self> {
        fn canonical(value: &mut V, keys: &[&str]) -> R<()> {
            let obj = value.as_object_mut().ok_or("Expected a snapshot object.")?;
            let mut mapped = serde_json::Map::new();
            for (name, value) in std::mem::take(obj) {
                if let Some(key) = keys.iter().find(|k| k.eq_ignore_ascii_case(&name)) {
                    if mapped.insert((*key).to_owned(), value).is_some() {
                        return Err(format!("Snapshot repeats the field {key}."));
                    }
                }
            }
            *obj = mapped;
            Ok(())
        }
        let mut object: V = serde_json::from_slice(b).map_err(err)?;
        canonical(&mut object, &["SchemaVersion","Platform","GameId","Title","AccountId",
                                 "CatalogComplete","Achievements","ImageUrl"])?;
        if let Some(rows) = object.get_mut("Achievements").and_then(V::as_array_mut) {
            if rows.len() > 20000 {
                return Err("Snapshot exceeds 20,000 achievements.".into());
            }
            for row in rows {
                canonical(row, &["Id","Name","Description","Unlocked","GlobalPercent",
                                 "UnlockTime","ImageUrl"])?;
            }
        }
        serde_json::from_value(object).map_err(err)
    }
    pub fn parse(b: &[u8]) -> R<Self> {
        Self::parse_at(b, None)
    }
    pub(crate) fn parse_at(b: &[u8], path: Option<&Path>) -> R<Self> {
        if b.len() as u64 > LIMIT {
            return Err("Snapshot exceeds 16 MiB.".into());
        }
        let b = b.strip_prefix(&[239, 187, 191]).unwrap_or(b);
        let g: Self = match Self::snapshot(b) {
            Ok(native) => native,
            Err(message) if message.starts_with("Snapshot ") => return Err(message),
            Err(_) => steam::player(b, path)?,
        };
        let valid = |s: &str, max: usize| {
            !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(|c| c.is_control())
        };
        if g.schema_version != 1
            || !matches!(
                g.platform.as_str(),
                "EA" | "Epic" | "GOG" | "Ubisoft" | "Steam"
            )
            || !valid(&g.game_id, 500)
            || !valid(&g.title, 1000)
            || g.achievements.len() > 20000
        {
            return Err("Unsupported platform, version or game metadata.".into());
        }
        if g.achievements.iter().any(|a| a.unlocked.is_some())
            && g.account_id.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err("Player progress requires the snapshot’s account ID.".into());
        }
        let mut seen = HashSet::new();
        if g.achievements.iter().any(|a| {
            !valid(&a.id, 1024)
                || !valid(&a.name, 16384)
                || !seen.insert(a.id.clone())
                || a.global_percent
                    .is_some_and(|p| !(0.0..=100.0).contains(&p))
        }) {
            return Err("Check unique achievement IDs (up to 1,024 characters), nonempty names (up to 16,384 characters) and rarity from 0 to 100.".into());
        }
        // Retain original image metadata only for snapshot round trips.
        // It is never passed to a downloader, image loader or launcher.
        Ok(g)
    }
    pub fn key(&self) -> String {
        let data = serde_json::to_vec(&(
            &self.platform,
            &self.game_id,
            self.account_id.as_deref().unwrap_or(""),
        ))
        .unwrap();
        format!("{:x}", Sha256::digest(data))
    }
    pub fn state(&self) -> String {
        let known = self
            .achievements
            .iter()
            .filter(|a| a.unlocked.is_some())
            .count();
        let earned = self
            .achievements
            .iter()
            .filter(|a| a.unlocked == Some(true))
            .count();
        let n = self.achievements.len();
        if n == 0 {
            "Library entry".into()
        } else if known == 0 {
            format!("{n} listed")
        } else if known < n || !self.catalog_complete {
            format!("{earned} earned · partial")
        } else {
            format!("{earned} / {n}")
        }
    }
    fn entries(&self, filter: i32, q: &str) -> Vec<&Badge> {
        let q = q.trim().to_lowercase();
        self.achievements
            .iter()
            .filter(|a| {
                (match filter {
                    1 => a.unlocked == Some(true),
                    2 => a.unlocked == Some(false),
                    3 => a.global_percent.is_some_and(|v| v <= 5.),
                    4 => a.unlocked.is_none(),
                    _ => true,
                }) && (q.is_empty()
                    || [a.name.as_str(), &a.description, &a.id]
                        .iter()
                        .any(|v| v.to_lowercase().contains(&q)))
            })
            .collect()
    }
    pub fn plan(&self, db: &Db) -> Vec<String> {
        let saved: Vec<String> =
            serde_json::from_str(&db.get(PLAN, &self.key())).unwrap_or_default();
        let available: HashSet<&str> = self
            .achievements
            .iter()
            .filter(|a| a.unlocked != Some(true))
            .map(|a| a.id.as_str())
            .collect();
        saved
            .into_iter()
            .filter(|key| available.contains(key.as_str()))
            .collect()
    }
    pub fn toggle_plan(&self, db: &Db, id: &str) -> R<String> {
        if !self
            .achievements
            .iter()
            .any(|a| a.id == id && a.unlocked != Some(true))
        {
            return Err("Choose an unearned achievement.".into());
        }
        let mut plan = self.plan(db);
        let change = if let Some(i) = plan.iter().position(|v| v == id) {
            plan.remove(i);
            "Removed from local plan."
        } else {
            plan.push(id.to_owned());
            "Added to local plan."
        };
        let json = if plan.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&plan).map_err(err)?
        };
        db.set(PLAN, &self.key(), &json)?;
        Ok(format!("{change} {} remaining.", plan.len()))
    }
    pub fn reference_dialog(&self, db: &Db) -> R<Option<String>> {
        if !self.achievements.iter().any(|a| a.unlocked == Some(false)) {
            return Err(
                "Open your own achievement snapshot containing locked achievements first.".into(),
            );
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Choose a reference achievement snapshot for this game")
            .add_filter("Platform snapshot", &["json"])
            .pick_file()
        else {
            return Ok(None);
        };
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= LIMIT) {
            return Err("Choose a regular platform snapshot up to 16 MiB.".into());
        }
        let bytes = fs::read(&path).map_err(err)?;
        let reference = Self::parse_at(&bytes, Some(&path))?;
        let count = self.append_reference(db, &reference)?;
        Ok(Some(format!(
            "Added {count} local targets in reference order. No account data was changed."
        )))
    }
    fn append_reference(&self, db: &Db, reference: &Self) -> R<usize> {
        if (self.platform.as_str(), self.game_id.as_str())
            != (reference.platform.as_str(), reference.game_id.as_str())
        {
            return Err("The reference must be from the same platform and game ID.".into());
        }
        let mut plan = self.plan(db);
        let before = plan.len();
        let mut locked: HashSet<&str> = self
            .achievements
            .iter()
            .filter(|a| a.unlocked == Some(false))
            .map(|a| a.id.as_str())
            .collect();
        for id in &plan {
            locked.remove(id.as_str());
        }
        let mut additions: Vec<_> = reference
            .achievements
            .iter()
            .filter(|a| a.unlocked == Some(true) && locked.contains(a.id.as_str()))
            .collect();
        if additions.is_empty() {
            return Err(
                "No new locked targets matched earned reference IDs. The current plan was kept."
                    .into(),
            );
        }
        // Dated achievements first, stable snapshot order for ties or undated rows.
        // Only local achievement IDs are stored. No reference player data is retained.
        additions.sort_by_cached_key(|a| {
            let time = a.unlock_time.as_deref().and_then(|s| {
                xbox::parse_rfc3339_utc(s).or_else(|| {
                    std::time::UNIX_EPOCH.checked_add(Duration::from_secs(s.parse::<u64>().ok()?))
                })
            });
            (time.is_none(), time)
        });
        plan.extend(additions.into_iter().map(|a| a.id.clone()));
        db.set(
            PLAN,
            &self.key(),
            &serde_json::to_string(&plan).map_err(err)?,
        )?;
        Ok(plan.len() - before)
    }
    fn selected(&self, filter: i32, q: &str, plan: &[String]) -> Vec<(&Badge, Option<usize>)> {
        let order: HashMap<&str, usize> = plan
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i + 1))
            .collect();
        let mut items: Vec<_> = self
            .entries(filter, q)
            .into_iter()
            .map(|a| (a, order.get(a.id.as_str()).copied()))
            .filter(|(_, pos)| filter != 5 || pos.is_some())
            .collect();
        if filter == 5 {
            items.sort_by_key(|(_, pos)| *pos)
        }
        items
    }
    pub fn desk_rows(&self, filter: i32, q: &str, plan: &[String]) -> Vec<DeskRow> {
        self.ordered_rows(filter, q, plan, 0)
    }
    fn ordered(
        &self,
        filter: i32,
        q: &str,
        plan: &[String],
        sort: i32,
    ) -> Vec<(&Badge, Option<usize>)> {
        let mut rows = self.selected(filter, q, plan);
        match sort {
            1 => rows.sort_by_cached_key(|(a, _)| a.name.to_lowercase()),
            2 => rows.sort_by(|(a, _), (b, _)| {
                a.global_percent
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.global_percent.unwrap_or(f64::INFINITY))
            }),
            3 => rows.sort_by_cached_key(|(a, _)| std::cmp::Reverse(history::seconds(a))),
            4 | 8 => rows.sort_by_cached_key(|(a, _)| {
                let rank = match a.unlocked {
                    Some(done) if done == (sort == 4) => 0,
                    Some(_) => 1,
                    None => 2,
                };
                (rank, a.name.to_lowercase())
            }),
            5 => rows.sort_by_cached_key(|(a, _)| history::seconds(a).unwrap_or(u64::MAX)),
            6 => rows.sort_by_cached_key(|(a, _)| std::cmp::Reverse(a.name.to_lowercase())),
            7 => rows.sort_by(|(a, _), (b, _)| {
                b.global_percent.unwrap_or(-1.).total_cmp(&a.global_percent.unwrap_or(-1.))
            }),
            _ => {}
        }
        rows
    }
    pub fn ordered_rows(&self, filter: i32, q: &str, plan: &[String], sort: i32) -> Vec<DeskRow> {
        self.ordered(filter, q, plan, sort)
            .into_iter()
            .map(|(a, pos)| {
                let time = a
                    .unlock_time
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(|v| format!("{}   ·   ", history::time_text(v)))
                    .unwrap_or_default();
                let rarity = a
                    .global_percent
                    .map(|n| format!("   ·   {n:.2}%"))
                    .unwrap_or_default();
                let title = pos
                    .map(|n| format!("#{n}   ·   {}", a.name))
                    .unwrap_or_else(|| a.name.clone());
                desk::line(
                    title,
                    format!("{time}{}", a.description),
                    if a.unlocked == Some(true) {
                        ""
                    } else {
                        a.id.as_str()
                    },
                    format!("{}{rarity}", a.state()),
                )
            })
            .collect()
    }
}
impl Badge {
    fn state(&self) -> &'static str {
        match self.unlocked {
            Some(true) => "Earned",
            Some(false) => "Locked",
            None => "Unknown",
        }
    }
}
fn acf(b: &[u8]) -> R<PlatformGame> {
    let s = std::str::from_utf8(b).map_err(|_| "Unsupported Steam manifest encoding.")?;
    let field = |key: &str| {
        s.lines().find_map(|line| {
            let mut p = line.split('"');
            p.next()?;
            if !p.next()?.eq_ignore_ascii_case(key) {
                return None;
            }
            p.next()?;
            Some(p.next()?.trim().to_owned())
        })
    };
    let id = field("appid")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|v| *v != 0)
        .ok_or("Missing Steam app ID.")?;
    let name = field("name")
        .filter(|s| !s.is_empty() && s.len() < 1000)
        .ok_or("Missing Steam game name.")?;
    Ok(PlatformGame {
        schema_version: 1,
        platform: "Steam".into(),
        game_id: id.to_string(),
        title: name,
        ..Default::default()
    })
}
pub fn setup(db: &Db) -> R<()> {
    db.conn.execute_batch("CREATE TABLE IF NOT EXISTS platform_games_v1 (k TEXT PRIMARY KEY,platform TEXT NOT NULL,title TEXT NOT NULL,label TEXT NOT NULL,body TEXT NOT NULL) WITHOUT ROWID;").map_err(err)?;
    history::setup(db)
}
pub fn put(db: &Db, g: &PlatformGame) -> R<usize> {
    let key = g.key();
    let label = g.state();
    let encoded = serde_json::to_string(g).map_err(err)?;
    if encoded.len() > LIMIT as usize {
        return Err("Platform report too large.".into());
    }
    let sql = if g.achievements.is_empty() {
        "INSERT OR IGNORE INTO platform_games_v1 VALUES (?1,?2,?3,?4,?5)"
    } else {
        "INSERT INTO platform_games_v1 VALUES (?1,?2,?3,?4,?5) ON CONFLICT(k) DO UPDATE SET platform=excluded.platform,title=excluded.title,label=excluded.label,body=excluded.body"
    };
    db.conn
        .execute(sql, params![key, g.platform, g.title, label, encoded])
        .map_err(err)
}
pub fn remove(db: &Db, game: &PlatformGame) -> R<()> {
    let tx = db.conn.unchecked_transaction().map_err(err)?;
    let key = game.key();
    db.set(PLAN, &key, "")?;
    tx.execute("DELETE FROM platform_revisions WHERE k=?1", [&key])
        .map_err(err)?;
    tx.execute("DELETE FROM platform_games_v1 WHERE k=?1", [key])
        .map_err(err)?;
    tx.commit().map_err(err)
}
struct Summary {
    key: String,
    game_id: String,
    platform: String,
    title: String,
    label: String,
}
impl Summary {
    fn row(self) -> (String, String, String, String) {
        let copy = self.key.get(..6).unwrap_or("");
        let subtitle = format!("{}   ·   {}   ·   Copy {copy}", self.platform, self.game_id);
        (self.title, subtitle, self.label, self.key)
    }
}
fn library(db: &Db, search: &str, filter: i32, snapshots_only: bool) -> R<Vec<Summary>> {
    let platforms = ["All", "Steam", "EA", "Epic", "GOG", "Ubisoft"];
    let Some(platform) = platforms.get(filter as usize) else {
        return Ok(Vec::new());
    };
    let mut q = db
        .conn
        .prepare(
            "SELECT k,platform,title,label,json_extract(body,'$.GameId')
        FROM platform_games_v1 WHERE (?1='All' OR platform=?1)
        AND (?2=0 OR label NOT IN ('Library entry','Detected','Previously seen'))
        ORDER BY title COLLATE NOCASE,platform,k",
        )
        .map_err(err)?;
    let items = q
        .query_map(params![platform, snapshots_only], |r| {
            Ok(Summary {
                key: r.get(0)?,
                platform: r.get(1)?,
                title: r.get(2)?,
                label: r.get(3)?,
                game_id: r.get(4)?,
            })
        })
        .map_err(err)?;
    let term = search.trim().to_lowercase();
    let mut out = Vec::new();
    for row in items {
        let g = row.map_err(err)?;
        if term.is_empty()
            || [&g.title, &g.platform, &g.game_id]
                .iter()
                .any(|v| v.to_lowercase().contains(&term))
        {
            out.push(g)
        }
    }
    Ok(out)
}
pub fn games(db: &Db, search: &str, filter: i32) -> R<Vec<(String, String, String, String)>> {
    sorted_games(db, search, filter, 0)
}
fn sorted_library(db: &Db, search: &str, filter: i32, sort:i32) -> R<Vec<Summary>> {
    let mut list=library(db,search,filter,false)?;
    // Labels come from state(). Unknown and incomplete totals must not be
    // treated as zero completion or as 100% of a partial snapshot.
    match sort {
        1 => list.sort_by_cached_key(|s|std::cmp::Reverse(s.title.to_lowercase())),
        2 | 3 => list.sort_by_cached_key(|s|{
            s.label.split_once(" / ").and_then(|(a,b)|{
                let n=a.parse::<u64>().ok()?;
                let d=b.parse::<u64>().ok()?;
                let ratio=n.checked_mul(1_000_000_000)?.checked_div(d)?;
                Some(if sort==2 {u64::MAX-1-ratio} else {ratio})
            }).unwrap_or(u64::MAX)
        }),
        4 => list.sort_by_cached_key(|s|{
            std::cmp::Reverse(s.label.split_once(" / ").or_else(||s.label.split_once(" earned"))
                .and_then(|(first,_)|first.parse::<usize>().ok()))
        }),
        5 => list.sort_by_cached_key(|s|(s.game_id.parse::<u64>().unwrap_or(u64::MAX),s.game_id.to_lowercase())),
        _ => {}
    }
    Ok(list)
}
pub fn sorted_games(db: &Db, search:&str, filter:i32, sort:i32) -> R<Vec<(String,String,String,String)>> {
    Ok(sorted_library(db, search, filter,sort)?
        .into_iter()
        .map(Summary::row)
        .collect())
}
pub fn snapshots(db: &Db) -> R<Vec<(String, String, String, String)>> {
    Ok(library(db, "", 0, true)?
        .into_iter()
        .map(Summary::row)
        .collect())
}
fn csv_rows(g: &PlatformGame, filter: i32, q: &str, plan: &[String]) -> Vec<Vec<String>> {
    sorted_csv_rows(g, filter, q, plan, 0)
}
fn sorted_csv_rows(
    g: &PlatformGame,
    filter: i32,
    q: &str,
    plan: &[String],
    sort: i32,
) -> Vec<Vec<String>> {
    g.ordered(filter, q, plan, sort)
        .into_iter()
        .map(|(a, pos)| {
            vec![
                g.platform.clone(),
                g.game_id.clone(),
                g.title.clone(),
                a.id.clone(),
                a.name.clone(),
                a.description.clone(),
                a.state().into(),
                a.global_percent.map(|n| n.to_string()).unwrap_or_default(),
                a.unlock_time
                    .as_deref()
                    .map(history::time_text)
                    .unwrap_or_default(),
                pos.map(|n| n.to_string()).unwrap_or_default(),
            ]
        })
        .collect()
}
pub fn csv(
    db: &Db,
    selection: Option<&PlatformGame>,
    filter: i32,
    q: &str,
    sort: i32,
) -> R<String> {
    if let Some(g) = selection {
        let rows = sorted_csv_rows(g, filter, q, &g.plan(db), sort);
        classic::save_csv("Platform achievements.csv","Platform,Game ID,Game,Achievement ID,Name,Description,Status,Global percent,Time,Plan order",rows)
    } else {
        let rows = sorted_library(db, q, filter, sort)?
            .into_iter()
            .map(|g| vec![g.platform, g.game_id, g.title, g.label])
            .collect();
        classic::save_csv(
            "Platform library.csv",
            "Platform,Game ID,Game,Progress",
            rows,
        )
    }
}
pub fn get(db: &Db, id: &str) -> R<PlatformGame> {
    let s: String = db
        .conn
        .query_row("SELECT body FROM platform_games_v1 WHERE k=?1", [id], |r| {
            r.get(0)
        })
        .map_err(err)?;
    PlatformGame::parse(s.as_bytes())
}
pub fn import(db: &Db, steam: bool, selected: i32) -> R<Option<(String,Option<String>)>> {
    let dialog = rfd::FileDialog::new();
    let mut list = if steam {
        let Some(mut dir) = dialog
            .set_title("Choose Steam library or steamapps folder")
            .pick_folder()
        else {
            return Ok(None);
        };
        if dir.join("steamapps").is_dir() {
            dir.push("steamapps")
        }
        fs::read_dir(dir)
            .map_err(err)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.starts_with("appmanifest_") && s.ends_with(".acf"))
            })
            .take(5001)
            .collect::<Vec<_>>()
    } else {
        let Some(files) = dialog
            .add_filter("Platform snapshots or Steam player achievements", &["json"])
            .pick_files()
        else {
            return Ok(None);
        };
        files
    };
    if list.is_empty() {
        return Err("No Steam manifests found here.".into());
    }
    if list.len() > 5000 {
        return Err("Choose up to 5,000 files.".into());
    }
    list.sort();
    let mut total = 0;
    let mut added = 0;
    let mut skipped = 0;
    let mut last = None;
    let mut steam_players = HashSet::new();
    let mut first = None;
    let tx = db.conn.unchecked_transaction().map_err(err)?;
    for f in list {
        let Some(m) = fs::symlink_metadata(&f).ok().filter(|m| {
            m.file_type().is_file() && m.len() <= if steam { 1024 * 1024 } else { LIMIT }
        }) else {
            skipped += 1;
            continue;
        };
        total += m.len();
        if total > 128 * 1024 * 1024 {
            return Err("Batch exceeds 128 MiB. No changes were saved.".into());
        }
        let Ok(b) = fs::read(&f) else {
            skipped += 1;
            continue;
        };
        let g = if steam {
            acf(&b)
        } else {
            PlatformGame::parse_at(&b, Some(&f))
        };
        match g {
            Ok(v) => {
                if !steam
                    && selected > 0
                    && ["All", "Steam", "EA", "Epic", "GOG", "Ubisoft"]
                        .get(selected as usize)
                        .copied()
                        != Some(v.platform.as_str())
                {
                    return Err(format!("This snapshot is for {}. Select that platform or All platforms. No changes were saved.",v.platform));
                }
                if !v.achievements.is_empty() && !steam_players.insert(v.key()) {
                    return Err("Two snapshots refer to the same player and game. Choose one. No changes were saved.".into());
                }
                if put(db, &v)? > 0 {
                    if !steam && !v.achievements.is_empty() && added == 0 { first=Some(v.key()); }
                    added += 1
                } else {
                    skipped += 1
                }
            }
            Err(e) => {
                skipped += 1;
                last = Some(e)
            }
        }
    }
    tx.commit().map_err(err)?;
    Ok(Some((format!(
        "Saved {added} games. Skipped {skipped}. {}",
        last.unwrap_or_default()
    ), first.filter(|_| added==1))))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_case_fields_roundtrip_with_progress_and_image_metadata() {
        let name="e".repeat(2049);
        let mut doc=json!({"SCHEMAVERSION":1,"PLATFORM":"Epic","gameID":"10","Title":"Sample",
            "AccountID":"player","CATALOGCOMPLETE":true,"IMAGEURL":"sample",
            "acHievements":[{"ID":"badge","NAme":name,"DESCRIPTION":"","UNLOCKED":true,
             "GlobalPERCENT":4.5,"UNLOCKtime":"2026-03-01","ImageURL":"art"}]});
        let parse=|v:&V|PlatformGame::parse(&serde_json::to_vec(v).unwrap());
        let game=parse(&doc).unwrap();
        assert_eq!(game.state(),"1 / 1");
        let game=parse(&serde_json::to_value(game).unwrap()).unwrap();
        let badge=&game.achievements[0];
        assert_eq!(badge.global_percent,Some(4.5));
        assert_eq!(badge.unlock_time.as_deref(),Some("2026-03-01"));
        assert_eq!(badge.name,name);
        assert_eq!(badge.image_url.as_deref(),Some("art"));
        assert_eq!(game.image_url.as_deref(),Some("sample"));
        doc["acHievements"][0]["unlocked"]=json!(false);
        assert!(parse(&doc).is_err());
    }

    #[test]
    fn library_sort_keeps_unknown_completion_last_and_respects_platform_filter() {
        let db=Db::open(None).unwrap();
        setup(&db).unwrap();
        for (id,title,platform,known,done) in [
            ("20","Apple","GOG",true,false),
            ("10","Berry","GOG",false,false),
            ("2","Cherry","GOG",true,true),
            ("4","Date","Epic",true,true),
        ] {
            let g=PlatformGame { game_id:id.into(), platform:platform.into(),title:title.into(),
                schema_version:1,account_id:Some("player".into()),catalog_complete:true,
                achievements:vec![Badge{id:"1".into(),name:"Hero".into(),unlocked:known.then_some(done),..Default::default()}],
                ..Default::default() };
            put(&db,&g).unwrap();
        }
        let order=|s|sorted_library(&db,"",4,s).unwrap().into_iter().map(|g|g.game_id).collect::<Vec<_>>();
        assert_eq!(order(0),["20","10","2"]);
        assert_eq!(order(1),["2","10","20"]);
        assert_eq!(order(2),["2","20","10"]);
        assert_eq!(order(3),["20","2","10"]);
        assert_eq!(order(4),["2","20","10"]);
        assert_eq!(order(5),["2","10","20"]);
    }

    #[test]
    fn snapshot_round_trip() {
        let mut a = json!({"schemaVersion":1,"platform":"GOG","gameId":"88","title":"Sample","accountId":"A","catalogComplete":true,"achievements":[{"id":"a","name":"First","description":"Goal","globalPercent":1.2,"unlocked":true}]});
        let parse = |v: &V| PlatformGame::parse(&serde_json::to_vec(v).unwrap());
        let g = parse(&a).unwrap();
        assert_eq!(g.entries(3, "goal").len(), 1);
        assert_eq!(g.state(), "1 / 1");
        let db = Db::open(None).unwrap();
        setup(&db).unwrap();
        put(&db, &g).unwrap();
        assert_eq!(get(&db, &g.key()).unwrap().entries(1, "").len(), 1);
        a["accountId"] = json!("B");
        put(&db, &parse(&a).unwrap()).unwrap();
        assert_eq!(games(&db, "", 4).unwrap().len(), 2);
        a["accountId"] = V::Null;
        assert!(parse(&a).is_err());
        a["accountId"] = json!("C");
        a["achievements"][0]["globalPercent"] = json!(110);
        assert!(parse(&a).is_err());
    }
    #[test]
    fn steam_only_public_metadata() {
        let g =
            acf(b"\"appid\" \"123\"\n\"name\" \"Example Game\"\n\"LastOwner\" \"sample\"").unwrap();
        assert_eq!(g.title, "Example Game");
        assert_eq!(g.game_id, "123");
        assert!(!serde_json::to_string(&g).unwrap().contains("sample"));
    }
}
#[cfg(test)]
#[test]
fn parity_audit_steam_display() {
    let g = PlatformGame::parse_at(
        include_bytes!("../qa/620.json"),
        Some(Path::new("620.json")),
    )
    .unwrap();
    let r = g.desk_rows(0, "", &[]);
    println!(
        "OBS Steam subtitle={:?}",
        r.iter().map(|r| r.subtitle.to_string()).collect::<Vec<_>>()
    );
    assert!(!r.iter().any(|r| r.subtitle.starts_with("99 ")));
}
#[cfg(test)]
#[test]
fn parity_audit_replacement() {
    let db = Db::open(None).unwrap();
    setup(&db).unwrap();
    let mut g=PlatformGame::parse(br#"{"schemaVersion":1,"platform":"GOG","accountId":"fixture","gameId":"x","title":"Sample","achievements":[{"id":"1","name":"First","description":"Goal","unlocked":true}]}"#).unwrap();
    let first = put(&db, &g).unwrap();
    g.achievements[0].unlocked = Some(false);
    let second = put(&db, &g).unwrap();
    let count: i32 = db
        .conn
        .query_row("SELECT COUNT(*) FROM platform_games_v1", [], |r| r.get(0))
        .unwrap();
    let state = get(&db, &g.key()).unwrap().achievements[0].unlocked;
    println!(
        "OBS storage: affected rows={first}+{second}, stored records={count}, last state={state:?}"
    );
    assert_eq!(state, Some(false));
    assert_eq!(count, 1);
}
