//! Mondes, resource packs, crashs, nettoyeur : les petits utilitaires fichiers de main.js.
use anyhow::Result;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

use crate::paths;

pub fn dir_size(dir: &Path) -> u64 {
    WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

fn fmt_time(t: SystemTime, with_time: bool) -> String {
    let dt: DateTime<Local> = t.into();
    if with_time { dt.format("%d/%m/%Y %H:%M:%S").to_string() } else { dt.format("%d/%m/%Y").to_string() }
}

#[derive(Serialize)]
pub struct World {
    pub name: String,
    pub modified: String,
    pub size: String,
}

pub fn list_worlds(game_dir: &Path) -> Vec<World> {
    let saves = game_dir.join("saves");
    let Ok(rd) = fs::read_dir(&saves) else { return vec![] };
    rd.flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            match e.metadata().and_then(|m| m.modified()) {
                Ok(t) => World { name, modified: fmt_time(t, false), size: format_size(dir_size(&e.path())) },
                Err(_) => World { name, modified: "—".into(), size: "—".into() },
            }
        })
        .collect()
}

#[derive(Serialize)]
pub struct ResourcePack {
    pub name: String,
    pub size: String,
    #[serde(rename = "isZip")]
    pub is_zip: bool,
}

pub fn list_resourcepacks(game_dir: &Path) -> Vec<ResourcePack> {
    let Ok(rd) = fs::read_dir(game_dir.join("resourcepacks")) else { return vec![] };
    rd.flatten()
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            let size = if md.is_dir() { dir_size(&e.path()) } else { md.len() };
            Some(ResourcePack { is_zip: name.ends_with(".zip"), name, size: format_size(size) })
        })
        .collect()
}

#[derive(Serialize)]
pub struct Crash {
    pub name: String,
    pub date: String,
}

pub fn list_crashes(game_dir: &Path) -> Vec<Crash> {
    let Ok(rd) = fs::read_dir(game_dir.join("crash-reports")) else { return vec![] };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".txt"))
        .collect();
    names.sort();
    names.reverse();
    names
        .into_iter()
        .take(20)
        .filter_map(|name| {
            let t = fs::metadata(game_dir.join("crash-reports").join(&name)).ok()?.modified().ok()?;
            Some(Crash { date: fmt_time(t, true), name })
        })
        .collect()
}

pub fn read_log(game_dir: &Path) -> Option<String> {
    let bytes = fs::read(game_dir.join("logs").join("latest.log")).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    for e in WalkDir::new(src) {
        let e = e?;
        let rel = e.path().strip_prefix(src)?;
        let target = dst.join(rel);
        if e.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if e.file_type().is_file() {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn backups_dir() -> Result<PathBuf> {
    let d = paths::user_data_dir().join("backups");
    fs::create_dir_all(&d)?;
    Ok(d)
}

pub fn backup_world(game_dir: &Path, world: &str) -> Result<PathBuf> {
    let src = game_dir.join("saves").join(paths::safe_name(world)?);
    let dest = backups_dir()?.join(format!("{world}_{}", now_ms()));
    copy_dir(&src, &dest)?;
    Ok(dest)
}

pub fn backup_all_worlds(game_dir: &Path) -> Result<PathBuf> {
    let dest = backups_dir()?.join(format!("all_worlds_{}", now_ms()));
    copy_dir(&game_dir.join("saves"), &dest)?;
    Ok(dest)
}

pub fn delete_world(game_dir: &Path, world: &str) -> Result<()> {
    Ok(fs::remove_dir_all(game_dir.join("saves").join(paths::safe_name(world)?))?)
}

pub fn delete_resourcepack(game_dir: &Path, name: &str) -> Result<()> {
    let p = game_dir.join("resourcepacks").join(paths::safe_name(name)?);
    if p.is_dir() { Ok(fs::remove_dir_all(p)?) } else { Ok(fs::remove_file(p)?) }
}

// ------------------------------------------------------------ Nettoyeur

#[derive(Deserialize)]
pub struct CleanTarget {
    pub id: String,
    #[serde(rename = "dirPath")]
    pub dir_path: String,
    pub ext: Vec<String>,
}

#[derive(Serialize, Default)]
pub struct CleanResult {
    pub files: Vec<String>,
    #[serde(rename = "totalSize")]
    pub total_size: u64,
}

pub fn cleaner_scan(targets: &[CleanTarget]) -> BTreeMap<String, CleanResult> {
    let mut out = BTreeMap::new();
    for t in targets {
        let mut r = CleanResult::default();
        for e in WalkDir::new(&t.dir_path).into_iter().flatten() {
            if !e.file_type().is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy();
            if t.ext.iter().any(|x| name.ends_with(x.as_str())) {
                if let Ok(md) = e.metadata() {
                    r.total_size += md.len();
                    r.files.push(e.path().to_string_lossy().into_owned());
                }
            }
        }
        out.insert(t.id.clone(), r);
    }
    out
}

// ------------------------------------------------- réseau / captures

/// Latence de connexion TCP en ms (`None` si injoignable en 3 s) — remplace `net.Socket` de la page.
pub async fn ping(host: &str, port: u16) -> Option<u64> {
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    let start = std::time::Instant::now();
    let c = tokio::time::timeout(std::time::Duration::from_secs(3), tokio::net::TcpStream::connect((host, port))).await;
    match c {
        Ok(Ok(_)) => Some(start.elapsed().as_millis() as u64),
        _ => None,
    }
}

/// Chemins (séparateurs `/`) des images d'un dossier de captures.
pub fn list_screenshots(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.ends_with(".png") || n.ends_with(".jpg") || n.ends_with(".jpeg")
        })
        .map(|e| e.path().to_string_lossy().replace('\\', "/"))
        .collect();
    v.sort();
    v
}

pub fn ensure_dir(dir: &Path) -> bool {
    fs::create_dir_all(dir).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailles() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn traversal_refuse() {
        assert!(delete_world(Path::new("/tmp"), "../etc").is_err());
        assert!(delete_resourcepack(Path::new("/tmp"), "a/b").is_err());
    }
}
