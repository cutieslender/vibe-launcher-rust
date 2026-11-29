//! Installation de Fabric et Forge (même logique que main.js).
use anyhow::{anyhow, bail, Result};
use reqwest::Client;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::{events::Events, http};

pub const FORGE_VERSIONS: &[(&str, &str)] = &[
    ("1.8.9", "1.8.9-11.15.1.2318-1.8.9"),
    ("1.9.4", "1.9.4-12.17.0.2317-1.9.4"),
    ("1.10.2", "1.10.2-12.18.3.2511"),
    ("1.11.2", "1.11.2-13.20.1.2588"),
    ("1.12.2", "1.12.2-14.23.5.2860"),
    ("1.14.4", "1.14.4-28.2.26"),
    ("1.15.2", "1.15.2-31.2.57"),
];

const OLD_FORGE: &[&str] = &["1.8.9", "1.9.4", "1.10.2", "1.11.2", "1.12.2"];
const FABRIC_LOADER_META: &str = "https://meta.fabricmc.net/v2/versions/loader";

static FABRIC_CACHE: Mutex<Option<String>> = Mutex::new(None);

pub fn forge_version(mc: &str) -> Option<&'static str> {
    FORGE_VERSIONS.iter().find(|(k, _)| *k == mc).map(|(_, v)| *v)
}

// ---------------------------------------------------------------- Fabric

pub async fn fabric_loader_version(c: &Client) -> Result<String> {
    if let Some(v) = FABRIC_CACHE.lock().unwrap().clone() {
        return Ok(v);
    }
    let list = http::get_json(c, FABRIC_LOADER_META).await?;
    let arr = list
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| anyhow!("Méta Fabric indisponible (loader)"))?;
    let pick = arr
        .iter()
        .find(|e| e["stable"].as_bool().unwrap_or(false) && e["version"].is_string())
        .unwrap_or(&arr[0]);
    let ver = pick["version"].as_str().ok_or_else(|| anyhow!("Version Fabric Loader introuvable"))?.to_string();
    *FABRIC_CACHE.lock().unwrap() = Some(ver.clone());
    Ok(ver)
}

pub fn find_fabric_version(game_root: &Path, mc: &str, loader: &str) -> Option<String> {
    let id = format!("fabric-loader-{loader}-{mc}");
    game_root.join("versions").join(&id).exists().then_some(id)
}

fn remove_other_fabric_profiles(game_root: &Path, mc: &str, keep_loader: &str, ev: &dyn Events) {
    let root = game_root.join("versions");
    let Ok(rd) = fs::read_dir(&root) else { return };
    let keep = format!("fabric-loader-{keep_loader}-{mc}");
    for e in rd.flatten() {
        let d = e.file_name().to_string_lossy().into_owned();
        if d.starts_with("fabric-loader-") && d.ends_with(&format!("-{mc}")) && d != keep {
            if fs::remove_dir_all(root.join(&d)).is_ok() {
                ev.log(&format!("🗑 Ancien profil Fabric retiré : {d}"));
            }
        }
    }
}

pub async fn install_fabric(c: &Client, game_root: &Path, mc: &str, ev: &dyn Events) -> Result<String> {
    let loader = fabric_loader_version(c).await?;
    remove_other_fabric_profiles(game_root, mc, &loader, ev);

    let id = format!("fabric-loader-{loader}-{mc}");
    let dir = game_root.join("versions").join(&id);
    fs::create_dir_all(&dir)?;

    ev.log(&format!("⬇ Téléchargement profil Fabric {mc} (loader {loader})..."));
    let url = format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{loader}/profile/json");
    let profile_path = dir.join(format!("{id}.json"));
    http::download(c, &url, &profile_path, None, None).await?;

    let profile: serde_json::Value = serde_json::from_str(&fs::read_to_string(&profile_path)?)?;
    let pid = profile["id"].as_str().ok_or_else(|| anyhow!("Profil Fabric invalide"))?;
    ev.log(&format!("✓ Profil Fabric valide : {pid}"));

    // Ne PAS créer de .jar : Fabric Loader doit retrouver le vrai jar vanilla.
    let jar = dir.join(format!("{id}.jar"));
    if let Ok(meta) = fs::metadata(&jar) {
        if meta.len() < 1000 {
            let _ = fs::remove_file(&jar);
            ev.log("🗑 Ancien jar Fabric vide supprimé");
        }
    }
    ev.log(&format!("✓ Fabric {mc} installé"));
    Ok(id)
}

// ----------------------------------------------------------------- Forge

pub fn find_forge_version(game_root: &Path, mc: &str) -> Option<String> {
    let mut names: Vec<String> = fs::read_dir(game_root.join("versions"))
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.into_iter().find(|d| d.to_lowercase().contains("forge") && d.contains(mc))
}

pub fn is_forge_complete(game_root: &Path, mc: &str) -> bool {
    let Some(fv) = forge_version(mc) else { return false };
    let dir = game_root.join("libraries/net/minecraftforge/forge").join(fv);
    dir.join(format!("forge-{fv}-client.jar")).exists() || dir.join(format!("forge-{fv}-universal.jar")).exists()
}

pub fn remove_forge_dir(game_root: &Path, version_id: &str) {
    let _ = fs::remove_dir_all(game_root.join("versions").join(version_id));
}

/// L'installeur Forge exige un `launcher_profiles.json` dans le dossier cible.
fn ensure_launcher_profiles(game_root: &Path) -> Result<()> {
    let p = game_root.join("launcher_profiles.json");
    if !p.exists() {
        fs::create_dir_all(game_root)?;
        fs::write(&p, r#"{"profiles":{},"selectedProfile":null,"clientToken":"vibelauncher","launcherVersion":{"name":"VibeLauncher","format":21}}"#)?;
    }
    Ok(())
}

pub async fn install_forge(c: &Client, game_root: &Path, mc: &str, java: &Path, ev: &dyn Events) -> Result<()> {
    let fv = forge_version(mc).ok_or_else(|| anyhow!("Forge non supporté pour {mc}"))?;
    let url = format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{fv}/forge-{fv}-installer.jar");
    let installer: PathBuf = std::env::temp_dir().join(format!("forge-installer-{mc}.jar"));

    ev.log(&format!("⬇ Téléchargement installer Forge {mc}..."));
    http::download(c, &url, &installer, None, None).await?;
    if fs::metadata(&installer)?.len() < 10_000 {
        let _ = fs::remove_file(&installer);
        bail!("Installer Forge corrompu");
    }
    ensure_launcher_profiles(game_root)?;

    ev.log(&format!("⚙ Installation Forge {mc}... (2-3 min)"));
    let old = OLD_FORGE.contains(&mc);
    let mut cmd = Command::new(java);
    if old {
        // Vieux Forge : installeur graphique uniquement.
        cmd.args(["-Djava.net.preferIPv4Stack=true", "-jar"]).arg(&installer);
        ev.log("⚠ Une fenetre va s ouvrir - clique sur \"Install client\" puis OK");
    } else {
        cmd.arg("-jar").arg(&installer).arg("--installClient").arg(game_root);
    }
    cmd.current_dir(game_root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let result = async {
        let mut child = cmd.spawn().map_err(|e| anyhow!("Erreur java : {e}"))?;
        let out = BufReader::new(child.stdout.take().unwrap());
        let err = BufReader::new(child.stderr.take().unwrap());
        let pump = async {
            let (mut o, mut e) = (out.lines(), err.lines());
            loop {
                tokio::select! {
                    l = o.next_line() => match l { Ok(Some(l)) => { if !l.trim().is_empty() { ev.log(l.trim()); } } _ => break },
                    l = e.next_line() => match l { Ok(Some(l)) => { if !l.trim().is_empty() { ev.log(l.trim()); } } _ => break },
                }
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(300), async {
            pump.await;
            child.wait().await
        })
        .await;
        match waited {
            Err(_) => {
                let _ = child.kill().await;
                bail!("Forge timeout 5min")
            }
            Ok(Err(e)) => bail!("Erreur java : {e}"),
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => bail!("Forge installer code {}", status.code().unwrap_or(-1)),
        }
    }
    .await;

    let _ = fs::remove_file(&installer);
    if result.is_ok() {
        ev.log(&format!("✓ Forge {mc} installé !"));
    }
    result
}
