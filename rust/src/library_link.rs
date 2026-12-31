use crate::data::R;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

fn newest<T: Ord + Copy>(files: &[PathBuf], stamp: impl Fn(&Path) -> Option<T>) -> Option<PathBuf> {
    files
        .iter()
        .filter_map(|p| stamp(p).map(|t| (t, p)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p.clone())
}
fn modified(p: &Path) -> Option<SystemTime> {
    let m = p.symlink_metadata().ok()?;
    if !m.is_file() || m.len() == 0 || m.len() > 16777216 {
        return None;
    }
    m.modified().ok()
}
pub fn latest(files: &[PathBuf]) -> Option<PathBuf> {
    newest(files, modified)
}
fn age(seconds: u64) -> String {
    match seconds {
        0..=59 => "less than a minute ago".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} hr ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}
pub fn summary(files: &[PathBuf]) -> String {
    let Some(file) = latest(files) else {
        return "No saved library found. Refresh in Cached Artwork or choose a library file.".into();
    };
    let when = modified(&file)
        .and_then(|t| t.elapsed().ok())
        .map(|d| age(d.as_secs()))
        .unwrap_or("at an unknown time".into());
    let source = file
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or("Local");
    format!("Latest copy from {source}, saved {when}. Choose a file if you use multiple accounts.")
}
pub fn launch(key: &str) -> R<String> {
    if key == "open-xbox" {
        let root = std::env::var_os("SystemRoot").ok_or("Windows folder unavailable.")?;
        Command::new(PathBuf::from(root).join("explorer.exe"))
            .arg(r"shell:AppsFolder\Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App")
            .spawn()
            .map_err(|_| "Could not open Xbox. Open it from Start.")?;
        return Ok("Xbox launch requested. Sign-in stays in the Xbox app.".into());
    }
    let exe = std::env::current_exe().map_err(|_| "Cannot locate the installation.")?;
    let dir = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("Cannot find the outputs folder.")?
        .join("Achievement Labs - Cached Artwork");
    let app = dir.join("AchievementLabs.exe");
    if !app.is_file() {
        return Err("Keep this build beside the Achievement Labs - Cached Artwork folder.".into());
    }
    Command::new(app)
        .current_dir(dir)
        .spawn()
        .map_err(|_| "Could not start Cached Artwork.")?;
    Ok("Refresh your library in Cached Artwork, then load the latest copy here.".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newest_across_folders() {
        let files = ["old", "latest", "missing"].map(PathBuf::from);
        assert_eq!(
            newest(&files, |p| if p == Path::new("old") {
                Some(1)
            } else if p == Path::new("latest") {
                Some(7)
            } else {
                None
            }),
            Some(files[1].clone())
        );
        assert!(latest(&[]).is_none());
    }
    #[test]
    fn age_boundaries() {
        assert_eq!(age(60), "1 min ago");
        assert_eq!(age(3600), "1 hr ago");
        assert_eq!(age(86400), "1 d ago");
    }
}
