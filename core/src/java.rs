//! Détection / installation automatique de Java (Adoptium), multiplateforme.
use anyhow::{anyhow, bail, Result};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::{events::Events, http, paths};

/// Java requis par version de MC (table de l'ancien main.js).
pub fn required_java(mc: &str) -> u32 {
    match mc {
        "1.8.9" | "1.9.4" | "1.10.2" | "1.11.2" | "1.12.2" | "1.14.4" | "1.15.2" => 8,
        _ => 21,
    }
}

pub fn java_dir() -> PathBuf {
    paths::user_data_dir().join("java")
}

fn exe() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

fn java_in(dir: &Path) -> Option<PathBuf> {
    for rel in [Path::new("bin"), Path::new("Contents/Home/bin")] {
        let p = dir.join(rel).join(exe());
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Cherche `bin/java` dans `dir` ou jusqu'à 3 sous-dossiers (jdk-21.0.x-jre/, Contents/Home...).
pub fn find_java_in_dir(dir: &Path) -> Option<PathBuf> {
    fn go(dir: &Path, depth: u32) -> Option<PathBuf> {
        if let Some(p) = java_in(dir) {
            return Some(p);
        }
        if depth == 0 {
            return None;
        }
        let mut subs: Vec<_> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        subs.sort();
        subs.into_iter().find_map(|s| go(&s, depth - 1))
    }
    go(dir, 3)
}

fn jre_dir(major: u32, x64: bool) -> PathBuf {
    java_dir().join(if x64 { format!("jre-{major}-x64") } else { format!("jre-{major}") })
}

pub fn find_local_java(major: u32, x64: bool) -> Option<PathBuf> {
    find_java_in_dir(&jre_dir(major, x64))
}

fn before_1_19(mc: &str) -> bool {
    mc.split('.').nth(1).and_then(|m| m.parse::<u32>().ok()).map(|m| m < 19).unwrap_or(false)
}

/// Mac Apple Silicon : LWJGL 2 et LWJGL 3 avant Minecraft 1.19 n'ont pas de natives arm64.
/// Il faut alors un Java x64, exécuté via Rosetta 2.
pub fn needs_x64_java(mc: &str) -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64")) && before_1_19(mc)
}

fn matches_install_name(major: u32, entry: &str) -> bool {
    let e = entry.to_lowercase();
    if major == 8 {
        e.starts_with("jdk1.8") || e.starts_with("jre1.8") || e.starts_with("jdk-8.") || e.contains("-8-") || e.starts_with("java-8")
    } else {
        e == format!("jdk-{major}")
            || e.starts_with(&format!("jdk-{major}."))
            || e.starts_with(&format!("jdk-{major}-"))
            || e.contains(&format!("-{major}-"))
            || e.starts_with(&format!("java-{major}-"))
    }
}

/// Java déjà installé sur le système (dossiers usuels Windows / Linux).
pub fn find_system_java(major: u32) -> Option<PathBuf> {
    let roots: &[&str] = if cfg!(windows) {
        &[
            "C:\\Program Files\\Eclipse Adoptium",
            "C:\\Program Files\\Java",
            "C:\\Program Files\\Microsoft",
            "C:\\Program Files\\BellSoft",
            "C:\\Program Files\\Amazon Corretto",
        ]
    } else if cfg!(target_os = "linux") {
        &["/usr/lib/jvm"]
    } else {
        &[]
    };
    for root in roots {
        let Ok(rd) = fs::read_dir(root) else { continue };
        let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names.reverse();
        for n in names {
            if matches_install_name(major, &n) {
                if let Some(j) = java_in(&Path::new(root).join(&n)) {
                    return Some(j);
                }
            }
        }
    }
    None
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "mac",
        _ => "linux",
    }
}

fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        _ => "aarch64",
    }
}

fn extract(archive: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let name = archive.to_string_lossy().to_lowercase();
    if name.ends_with(".zip") {
        let f = fs::File::open(archive)?;
        zip::ZipArchive::new(f)?.extract(dest)?;
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let f = fs::File::open(archive)?;
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
        ar.set_preserve_permissions(true);
        ar.unpack(dest)?;
    } else {
        bail!("Format d'archive Java inconnu : {name}");
    }
    Ok(())
}

fn sha256_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

pub async fn install_java(c: &Client, major: u32, x64: bool, ev: &dyn Events) -> Result<PathBuf> {
    let dest = jre_dir(major, x64);
    if let Some(existing) = find_java_in_dir(&dest) {
        ev.log(&format!("✓ Java {major} déjà installé"));
        return Ok(existing);
    }
    fs::create_dir_all(&dest)?;

    ev.log(&format!("🔍 Recherche Java {major} sur Adoptium..."));
    let api = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?image_type=jre&os={}&architecture={}&vendor=eclipse",
        os_name(),
        if x64 { "x64" } else { arch_name() }
    );
    let info = http::get_json(c, &api).await?;
    let pkg = info
        .get(0)
        .and_then(|a| a.get("binary"))
        .and_then(|b| b.get("package"))
        .ok_or_else(|| anyhow!("Java {major} introuvable sur Adoptium"))?;
    let link = pkg["link"].as_str().ok_or_else(|| anyhow!("Lien Java manquant"))?;
    let file_name = pkg["name"].as_str().ok_or_else(|| anyhow!("Nom d'archive Java manquant"))?;
    let size_mb = pkg["size"].as_u64().unwrap_or(0) / 1024 / 1024;
    let checksum = pkg["checksum"].as_str().map(String::from);
    let archive = java_dir().join(paths::safe_name(file_name)?);

    ev.log(&format!("⬇ Téléchargement Java {major} ({size_mb} MB)..."));
    ev.progress(0, 100, &format!("Java {major}"));
    let cb = |pct: u32| ev.progress(pct, 100, &format!("Java {major} - {pct}%"));
    http::download(c, link, &archive, None, Some(&cb)).await?;

    if let Some(expected) = checksum {
        let a = archive.clone();
        let got = tokio::task::spawn_blocking(move || sha256_file(&a)).await??;
        if !got.eq_ignore_ascii_case(&expected) {
            let _ = fs::remove_file(&archive);
            bail!("Checksum SHA-256 de Java {major} incorrect");
        }
    }

    ev.log(&format!("📦 Extraction Java {major}..."));
    ev.progress(95, 100, &format!("Extraction Java {major}"));
    let (a, d) = (archive.clone(), dest.clone());
    tokio::task::spawn_blocking(move || extract(&a, &d)).await??;
    let _ = fs::remove_file(&archive);

    let java = find_java_in_dir(&dest).ok_or_else(|| anyhow!("Java {major} extrait mais l'exécutable est introuvable"))?;
    ev.progress(100, 100, &format!("Java {major} installé !"));
    ev.log(&format!("✓ Java {major} installé : {}", java.display()));
    Ok(java)
}

/// 1. Java local du launcher → 2. Java 8 système → 3. téléchargement Adoptium.
pub async fn get_java_for_version(c: &Client, mc: &str, ev: &dyn Events) -> Result<PathBuf> {
    let major = required_java(mc);
    let x64 = needs_x64_java(mc);
    ev.log(&format!("☕ Java {major}{} requis pour MC {mc}", if x64 { " (x64, via Rosetta)" } else { "" }));
    if let Some(p) = find_local_java(major, x64) {
        ev.log(&format!("✓ Java {major} local : {}", p.display()));
        return Ok(p);
    }
    if major == 8 && !x64 {
        if let Some(p) = find_system_java(8) {
            ev.log(&format!("✓ Java 8 système : {}", p.display()));
            return Ok(p);
        }
    }
    ev.log(&format!("⚙ Téléchargement Java {major} automatique..."));
    install_java(c, major, x64, ev).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_java() {
        assert_eq!(required_java("1.8.9"), 8);
        assert_eq!(required_java("1.12.2"), 8);
        assert_eq!(required_java("1.16.5"), 21);
        assert_eq!(required_java("1.21.11"), 21);
    }

    #[test]
    fn avant_1_19() {
        assert!(before_1_19("1.8.9") && before_1_19("1.12.2") && before_1_19("1.18.2"));
        assert!(!before_1_19("1.19.4") && !before_1_19("1.21.11"));
    }

    #[test]
    fn noms_installs() {
        assert!(matches_install_name(8, "jdk1.8.0_392"));
        assert!(matches_install_name(8, "java-8-openjdk-amd64"));
        assert!(!matches_install_name(8, "java-18-openjdk-amd64"));
        assert!(matches_install_name(21, "jdk-21.0.2.13-hotspot"));
        assert!(!matches_install_name(21, "jdk-211"));
    }
}
