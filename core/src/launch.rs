//! Lancement de Minecraft : remplace `minecraft-launcher-core` + la partie « LANCEMENT PRINCIPAL » de main.js.
//!
//! Étapes : mods → Java → loader (Fabric/Forge) → JSON de version (avec `inheritsFrom`)
//! → client.jar, bibliothèques, natives, assets, log4j → ligne de commande → processus Java.
use anyhow::{anyhow, bail, Result};
use futures_util::{stream, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::{auth, events::{Events, LaunchInfo}, http, java, loaders, paths};

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const LAUNCHER_NAME: &str = "VibeLauncher";
const LAUNCHER_VERSION: &str = "2.1.0";

// ------------------------------------------------------------------ requête

fn default_ram() -> f64 {
    4.0
}

fn de_ram<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<f64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum R {
        F(f64),
        S(String),
    }
    Ok(match R::deserialize(d)? {
        R::F(f) => f,
        R::S(s) => s.trim().trim_end_matches(['G', 'g']).parse().unwrap_or(4.0),
    })
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ModSpec {
    pub file: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub alt_files: Option<Vec<String>>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LaunchRequest {
    #[serde(default)]
    pub username: String,
    pub version: String,
    pub game_dir: String,
    #[serde(default = "default_ram", deserialize_with = "de_ram")]
    pub ram: f64,
    #[serde(default)]
    pub mods: Vec<ModSpec>,
    #[serde(default)]
    pub loader_type: Option<String>,
    #[serde(default)]
    pub no_lag: Option<bool>,
}

pub struct Ctx {
    /// Dossier contenant `mods/<version>/*.jar` fournis avec le launcher.
    pub mods_root: PathBuf,
    pub client: Client,
    pub events: Arc<dyn Events>,
}

// -------------------------------------------------------- règles & variables

fn os_key() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "osx",
        _ => "linux",
    }
}

fn arch_key() -> &'static str {
    match std::env::consts::ARCH {
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => "x64",
    }
}

fn arch_bits() -> &'static str {
    if cfg!(target_pointer_width = "64") { "64" } else { "32" }
}

fn rule_matches(r: &Value) -> bool {
    // Aucune « feature » optionnelle (démo, résolution perso...) n'est activée.
    if r.get("features").is_some() {
        return false;
    }
    if let Some(os) = r.get("os") {
        if let Some(n) = os["name"].as_str() {
            if n != os_key() {
                return false;
            }
        }
        if let Some(a) = os["arch"].as_str() {
            if a != arch_key() {
                return false;
            }
        }
    }
    true
}

pub fn rule_allows(rules: &Value) -> bool {
    let Some(arr) = rules.as_array().filter(|a| !a.is_empty()) else { return true };
    let mut allowed = false;
    for r in arr {
        if rule_matches(r) {
            allowed = r["action"].as_str().unwrap_or("allow") == "allow";
        }
    }
    allowed
}

pub fn subst(s: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) => {
                match vars.get(&after[..end]) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&rest[start..start + 2 + end + 1]),
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn collect_args(v: Option<&Value>, vars: &HashMap<String, String>) -> Vec<String> {
    let mut out = vec![];
    for a in v.and_then(|x| x.as_array()).into_iter().flatten() {
        match a {
            Value::String(s) => out.push(subst(s, vars)),
            Value::Object(o) => {
                if !rule_allows(o.get("rules").unwrap_or(&Value::Null)) {
                    continue;
                }
                match o.get("value") {
                    Some(Value::String(s)) => out.push(subst(s, vars)),
                    Some(Value::Array(vs)) => out.extend(vs.iter().filter_map(|x| x.as_str()).map(|s| subst(s, vars))),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

// ------------------------------------------------------- JSON de version

/// Fusionne un profil enfant (Fabric/Forge) dans son parent (`inheritsFrom`).
pub fn merge_versions(parent: Value, child: &Value) -> Value {
    let mut out = parent;
    let (Some(o), Some(c)) = (out.as_object_mut(), child.as_object()) else { return child.clone() };
    for (k, v) in c {
        match k.as_str() {
            "libraries" => {
                let mut libs = v.as_array().cloned().unwrap_or_default();
                libs.extend(o.get("libraries").and_then(|x| x.as_array()).cloned().unwrap_or_default());
                o.insert(k.clone(), Value::Array(libs));
            }
            "arguments" => {
                let mut args = o.get("arguments").cloned().unwrap_or_else(|| json!({}));
                for part in ["game", "jvm"] {
                    let mut merged = args.get(part).and_then(|x| x.as_array()).cloned().unwrap_or_default();
                    merged.extend(v.get(part).and_then(|x| x.as_array()).cloned().unwrap_or_default());
                    if !merged.is_empty() {
                        args[part] = Value::Array(merged);
                    }
                }
                o.insert(k.clone(), args);
            }
            _ => {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    if c.contains_key("minecraftArguments") && !c.contains_key("arguments") {
        o.remove("arguments");
    }
    out
}

pub struct Resolved {
    pub json: Value,
    /// Identifiant dont on prend le `.jar` client (version vanilla pour Fabric/Forge).
    pub jar_id: String,
}

async fn read_or_fetch_version(c: &Client, root: &Path, id: &str) -> Result<Value> {
    let p = root.join("versions").join(paths::safe_name(id)?).join(format!("{id}.json"));
    if !p.is_file() {
        let manifest = http::get_json(c, MANIFEST_URL).await?;
        let entry = manifest["versions"]
            .as_array()
            .and_then(|a| a.iter().find(|v| v["id"].as_str() == Some(id)))
            .ok_or_else(|| anyhow!("Version Minecraft introuvable : {id}"))?;
        let url = entry["url"].as_str().ok_or_else(|| anyhow!("URL de version manquante pour {id}"))?;
        http::download(c, url, &p, entry["sha1"].as_str(), None).await?;
    }
    Ok(serde_json::from_str(&fs::read_to_string(&p)?)?)
}

pub async fn resolve_version(c: &Client, root: &Path, launch_id: &str) -> Result<Resolved> {
    let mut chain: Vec<Value> = vec![];
    let mut id = launch_id.to_string();
    loop {
        let v = read_or_fetch_version(c, root, &id).await?;
        let parent = v["inheritsFrom"].as_str().map(String::from);
        chain.push(v);
        match parent {
            Some(p) => id = p,
            None => break,
        }
        if chain.len() > 5 {
            bail!("inheritsFrom trop profond (boucle ?)");
        }
    }
    let mut it = chain.into_iter().rev();
    let mut merged = it.next().unwrap();
    let mut jar_id = merged["id"].as_str().unwrap_or(launch_id).to_string();
    for child in it {
        merged = merge_versions(merged, &child);
        if let Some(j) = child["jar"].as_str() {
            jar_id = j.to_string();
        }
    }
    merged["id"] = Value::String(launch_id.to_string());
    Ok(Resolved { json: merged, jar_id })
}

// -------------------------------------------------------------- bibliothèques

pub fn maven_path(name: &str) -> Option<String> {
    let (coords, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let p: Vec<&str> = coords.split(':').collect();
    if p.len() < 3 {
        return None;
    }
    let (g, a, v) = (p[0], p[1], p[2]);
    let file = match p.get(3) {
        Some(cls) => format!("{a}-{v}-{cls}.{ext}"),
        None => format!("{a}-{v}.{ext}"),
    };
    Some(format!("{}/{a}/{v}/{file}", g.replace('.', "/")))
}

fn dedupe_key(name: &str) -> String {
    let p: Vec<&str> = name.split('@').next().unwrap_or(name).split(':').collect();
    match (p.get(0), p.get(1), p.get(3)) {
        (Some(g), Some(a), Some(c)) => format!("{g}:{a}:{c}"),
        (Some(g), Some(a), None) => format!("{g}:{a}"),
        _ => name.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct Lib {
    pub path: String,
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub classpath: bool,
    pub native: bool,
    pub excludes: Vec<String>,
}

fn art_fields(a: &Value) -> Option<(String, Option<String>, Option<String>)> {
    let path = a["path"].as_str()?.to_string();
    let url = a["url"].as_str().filter(|u| !u.is_empty()).map(String::from);
    Some((path, url, a["sha1"].as_str().map(String::from)))
}

pub fn collect_libs(merged: &Value) -> Vec<Lib> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = vec![];
    for lib in merged["libraries"].as_array().into_iter().flatten() {
        if !rule_allows(&lib["rules"]) {
            continue;
        }
        let Some(name) = lib["name"].as_str() else { continue };
        let key = dedupe_key(name);
        let mut base = lib["url"].as_str().unwrap_or("https://libraries.minecraft.net/").to_string();
        if !base.ends_with('/') {
            base.push('/');
        }
        let dl = &lib["downloads"];
        let native_cls = lib["natives"][os_key()].as_str().map(|s| s.replace("${arch}", arch_bits()));

        // jar « classique » dans le classpath
        if seen.insert(key.clone()) {
            if let Some((path, url, sha1)) = dl.get("artifact").filter(|a| a.is_object()).and_then(art_fields) {
                out.push(Lib { path, url, sha1, classpath: true, native: false, excludes: vec![] });
            } else if lib.get("natives").is_none() {
                if let Some(path) = maven_path(name) {
                    out.push(Lib { url: Some(format!("{base}{path}")), path, sha1: None, classpath: true, native: false, excludes: vec![] });
                }
            }
        }
        // anciens natives (classifiers) à extraire
        if let Some(cls) = native_cls {
            if seen.insert(format!("{key}#natives")) {
                let excludes: Vec<String> = lib["extract"]["exclude"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_else(|| vec!["META-INF/".into()]);
                let entry = if let Some((path, url, sha1)) = dl["classifiers"].get(&cls).and_then(art_fields) {
                    Some((path, url, sha1))
                } else {
                    maven_path(&format!("{name}:{cls}")).map(|p| (p.clone(), Some(format!("{base}{p}")), None))
                };
                if let Some((path, url, sha1)) = entry {
                    out.push(Lib { path, url, sha1, classpath: false, native: true, excludes });
                }
            }
        }
    }
    out
}

async fn ensure_libs(ctx: &Ctx, root: &Path, libs: &[Lib]) -> Result<()> {
    let total = libs.len().max(1);
    let done = AtomicUsize::new(0);
    let ev = &*ctx.events;
    let results: Vec<Result<()>> = stream::iter(libs.to_vec())
        .map(|l: Lib| {
            let done = &done;
            async move {
                let dest = root.join("libraries").join(&l.path);
                let r = if http::is_valid(&dest, l.sha1.as_deref()) {
                    Ok(())
                } else {
                    match &l.url {
                        Some(u) => http::download(&ctx.client, u, &dest, l.sha1.as_deref(), None).await,
                        None if dest.is_file() => Ok(()), // posée par l'installeur Forge
                        None => Err(anyhow!("Bibliothèque manquante (sans URL) : {}", l.path)),
                    }
                };
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                ev.progress((n * 100 / total) as u32, 100, &format!("Bibliothèques {n}/{total}"));
                r.map_err(|e| anyhow!("{} : {e}", l.path))
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;
    let errs: Vec<String> = results.into_iter().filter_map(|r| r.err()).map(|e| e.to_string()).collect();
    if !errs.is_empty() {
        bail!("{} bibliothèque(s) impossible(s) à obtenir :\n{}", errs.len(), errs.join("\n"));
    }
    Ok(())
}

fn extract_natives(root: &Path, libs: &[Lib], dir: &Path) -> Result<usize> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;
    let mut n = 0;
    for l in libs.iter().filter(|l| l.native) {
        let mut z = zip::ZipArchive::new(fs::File::open(root.join("libraries").join(&l.path))?)?;
        for i in 0..z.len() {
            let mut e = z.by_index(i)?;
            if e.is_dir() {
                continue;
            }
            let Some(rel) = e.enclosed_name() else { continue };
            let s = rel.to_string_lossy().replace('\\', "/");
            if l.excludes.iter().any(|x| s.starts_with(x.as_str())) {
                continue;
            }
            let out = dir.join(&rel);
            if let Some(p) = out.parent() {
                fs::create_dir_all(p)?;
            }
            std::io::copy(&mut e, &mut fs::File::create(out)?)?;
            n += 1;
        }
    }
    Ok(n)
}

// ------------------------------------------------------------------- assets

struct Assets {
    root: PathBuf,
    index_id: String,
    game_assets: PathBuf,
}

async fn ensure_assets(ctx: &Ctx, root: &Path, merged: &Value, game_directory: &Path) -> Result<Assets> {
    let ev = &*ctx.events;
    let idx_meta = &merged["assetIndex"];
    let id = idx_meta["id"].as_str().or_else(|| merged["assets"].as_str()).ok_or_else(|| anyhow!("Index d'assets introuvable dans le JSON de version"))?.to_string();
    let assets_root = root.join("assets");
    let idx_path = assets_root.join("indexes").join(format!("{id}.json"));
    if let Some(url) = idx_meta["url"].as_str() {
        if !http::is_valid(&idx_path, idx_meta["sha1"].as_str()) {
            http::download(&ctx.client, url, &idx_path, idx_meta["sha1"].as_str(), None).await?;
        }
    } else if !idx_path.is_file() {
        bail!("Index d'assets « {id} » absent et sans URL");
    }
    let idx: Value = serde_json::from_str(&fs::read_to_string(&idx_path)?)?;
    let objects = idx["objects"].as_object().cloned().unwrap_or_default();

    let mut todo: Vec<(String, u64)> = vec![];
    let mut seen = HashSet::new();
    for obj in objects.values() {
        let Some(h) = obj["hash"].as_str() else { continue };
        let size = obj["size"].as_u64().unwrap_or(0);
        let p = assets_root.join("objects").join(&h[..2]).join(h);
        let ok = fs::metadata(&p).map(|m| m.len() == size).unwrap_or(false);
        if !ok && seen.insert(h.to_string()) {
            todo.push((h.to_string(), size));
        }
    }
    if !todo.is_empty() {
        ev.log(&format!("⬇ {} asset(s) à télécharger...", todo.len()));
        let total = todo.len();
        let done = AtomicUsize::new(0);
        let last = AtomicUsize::new(usize::MAX);
        let results: Vec<Result<()>> = stream::iter(todo)
            .map(|(h, _)| {
                let (done, last, assets_root) = (&done, &last, &assets_root);
                async move {
                    let url = format!("https://resources.download.minecraft.net/{}/{}", &h[..2], h);
                    let dest = assets_root.join("objects").join(&h[..2]).join(&h);
                    let r = http::download(&ctx.client, &url, &dest, Some(&h), None).await;
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let pct = n * 100 / total;
                    if last.swap(pct, Ordering::Relaxed) != pct {
                        ev.progress(pct as u32, 100, &format!("Assets {n}/{total}"));
                    }
                    r
                }
            })
            .buffer_unordered(16)
            .collect()
            .await;
        let failed = results.iter().filter(|r| r.is_err()).count();
        if failed > 0 {
            ev.log(&format!("⚠ {failed} asset(s) non téléchargés (sons/langues possiblement manquants)"));
        }
    }

    // Anciens index (≤ 1.7) : copie des objets vers leur chemin « humain ».
    let is_virtual = idx["virtual"].as_bool() == Some(true);
    let map_res = idx["map_to_resources"].as_bool() == Some(true);
    let mut game_assets = assets_root.clone();
    if is_virtual || map_res {
        let target_root = if map_res { game_directory.join("resources") } else { assets_root.join("virtual").join(&id) };
        for (name, obj) in &objects {
            let Some(h) = obj["hash"].as_str() else { continue };
            if name.split('/').any(|p| p == ".." || p.is_empty()) {
                continue;
            }
            let src = assets_root.join("objects").join(&h[..2]).join(h);
            let dst = target_root.join(name);
            if src.is_file() && !dst.is_file() {
                if let Some(p) = dst.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::copy(&src, &dst)?;
            }
        }
        game_assets = target_root;
    }
    Ok(Assets { root: assets_root, index_id: id, game_assets })
}

async fn ensure_logging(ctx: &Ctx, root: &Path, merged: &Value) -> Option<String> {
    let c = &merged["logging"]["client"];
    let arg = c["argument"].as_str()?;
    let f = c["file"].as_object()?;
    let id = f.get("id")?.as_str()?;
    let url = f.get("url")?.as_str()?;
    let dest = root.join("assets").join("log_configs").join(paths::safe_name(id).ok()?);
    let sha1 = f.get("sha1").and_then(|s| s.as_str());
    if !http::is_valid(&dest, sha1) {
        http::download(&ctx.client, url, &dest, sha1, None).await.ok()?;
    }
    Some(arg.replace("${path}", &dest.to_string_lossy()))
}

// --------------------------------------------------------------------- mods

fn prepare_mods(ctx: &Ctx, req: &LaunchRequest, game_directory: &Path) -> Result<()> {
    let ev = &*ctx.events;
    let mods_dir = game_directory.join("mods");
    fs::create_dir_all(&mods_dir)?;
    for e in fs::read_dir(&mods_dir)?.flatten() {
        if e.file_type().map(|t| !t.is_dir()).unwrap_or(false) {
            let _ = fs::remove_file(e.path());
        }
    }
    let src_dir = ctx.mods_root.join(&req.version);
    let mut copied = 0;
    if src_dir.is_dir() {
        for m in req.mods.iter().filter(|m| m.enabled) {
            let file = paths::safe_name(&m.file)?;
            let primary = src_dir.join(file);
            let src = if primary.is_file() {
                Some(primary)
            } else {
                m.alt_files
                    .iter()
                    .flatten()
                    .filter_map(|n| paths::safe_child(&src_dir, n).ok())
                    .find(|p| p.is_file())
            };
            match src {
                Some(s) => {
                    fs::copy(&s, mods_dir.join(file))?;
                    copied += 1;
                    if s.file_name().map(|n| n.to_string_lossy() != file).unwrap_or(false) {
                        ev.log(&format!("✓ Mod {file} ← {}", s.file_name().unwrap().to_string_lossy()));
                    }
                }
                None => ev.log(&format!("⚠ Mod introuvable : {file}")),
            }
        }
    }
    ev.log(&format!("✓ {copied} mod(s) copié(s)"));
    Ok(())
}

// ---------------------------------------------------------------- lancement

pub fn jvm_extra_args(java_major: u32, no_lag: bool) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    if java_major != 8 {
        for m in ["java.nio", "sun.nio.ch", "java.lang", "java.lang.reflect", "java.io", "java.util"] {
            a.push("--add-opens".into());
            a.push(format!("java.base/{m}=ALL-UNNAMED"));
        }
    }
    a.push("-Dfml.ignoreInvalidMinecraftCertificates=true".into());
    a.push("-Dfml.ignorePatchDiscrepancies=true".into());
    if no_lag {
        for f in [
            "-XX:+UseG1GC",
            "-XX:+UnlockExperimentalVMOptions",
            "-XX:MaxGCPauseMillis=50",
            "-XX:+ParallelRefProcEnabled",
            "-XX:+UseStringDeduplication",
            "-Dfml.readTimeout=180",
        ] {
            a.push(f.into());
        }
    }
    a
}

/// Fait tout, de la copie des mods à la fin du jeu. Les erreurs partent dans `events.error`.
pub async fn run(req: LaunchRequest, ctx: Arc<Ctx>) {
    if let Err(e) = run_inner(&req, &ctx).await {
        ctx.events.log(&format!("❌ Erreur : {e:#}"));
        ctx.events.error(&format!("{e:#}"));
    }
}

async fn run_inner(req: &LaunchRequest, ctx: &Ctx) -> Result<()> {
    let ev = &*ctx.events;
    let c = &ctx.client;
    paths::safe_name(&req.version)?;
    let root = PathBuf::from(&req.game_dir);
    let game_directory = root.join("vibelauncher").join(&req.version);

    // 1. Mods
    prepare_mods(ctx, req, &game_directory)?;

    // 2. Java
    let java_path = java::get_java_for_version(c, &req.version, ev).await?;
    ev.log(&format!("☕ Java : {}", java_path.display()));

    // 3. Loader
    let launch_id = match req.loader_type.as_deref() {
        Some("vanilla") => req.version.clone(),
        Some("fabric") => {
            let loader = loaders::fabric_loader_version(c).await?;
            ev.log(&format!("✓ Fabric Loader stable : {loader}"));
            match loaders::find_fabric_version(&root, &req.version, &loader) {
                Some(v) => {
                    ev.log(&format!("✓ Fabric : {v}"));
                    v
                }
                None => {
                    ev.log(&format!("🔧 Installation Fabric {}...", req.version));
                    loaders::install_fabric(c, &root, &req.version, ev).await?
                }
            }
        }
        _ => {
            let found = loaders::find_forge_version(&root, &req.version);
            let complete = loaders::is_forge_complete(&root, &req.version);
            match found {
                Some(v) if complete => {
                    ev.log(&format!("✓ Forge : {v}"));
                    v
                }
                other => {
                    match other {
                        Some(bad) => {
                            ev.log(&format!("⚠ Forge {} incomplet, réinstallation...", req.version));
                            loaders::remove_forge_dir(&root, &bad);
                        }
                        None => ev.log(&format!("🔧 Installation Forge {}...", req.version)),
                    }
                    loaders::install_forge(c, &root, &req.version, &java_path, ev).await?;
                    loaders::find_forge_version(&root, &req.version)
                        .ok_or_else(|| anyhow!("Forge installé mais version introuvable"))?
                }
            }
        }
    };
    ev.log(&format!("▶ Lancement {launch_id}..."));
    ev.started();

    // 4. Compte
    let mut account = auth::load_saved().filter(|a| !a.access_token.is_empty() && !a.access_token.starts_with("offline_"));
    if let Some(acc) = account.clone() {
        match auth::ensure_valid(c, &acc).await {
            Ok(Some(fresh)) => {
                ev.log("✓ Session Microsoft renouvelée");
                let _ = auth::save(&fresh);
                account = Some(fresh);
            }
            Ok(None) => {}
            Err(e) => ev.log(&format!("⚠ {e} — lancement avec l'ancienne session")),
        }
    }
    let (account, user_type) = match account {
        Some(a) => {
            ev.log(&format!("✓ Compte Microsoft : {}", a.name));
            (a, "msa")
        }
        None => {
            ev.log(&format!("⚠ Mode hors ligne : {}", req.username));
            if req.username.trim().is_empty() {
                bail!("Pseudo vide : entre un pseudo ou connecte-toi à Microsoft");
            }
            (auth::offline_account(&req.username), "legacy")
        }
    };

    let info = LaunchInfo { version: req.version.clone(), loader_type: req.loader_type.clone(), player: account.name.clone() };
    ev.launching(&info);

    // 5. Fichiers du jeu
    let resolved = resolve_version(c, &root, &launch_id).await?;
    let merged = &resolved.json;

    let is_fabric_or_vanilla = matches!(req.loader_type.as_deref(), Some("fabric") | Some("vanilla"));
    if !is_fabric_or_vanilla {
        // Un jar nommé comme le profil Forge est un reste d'installation raté : on le retire.
        let bad = root.join("versions").join(&launch_id).join(format!("{launch_id}.jar"));
        if launch_id != req.version && bad.is_file() {
            let _ = fs::remove_file(&bad);
        }
    }
    let jar_id = if is_fabric_or_vanilla { paths::safe_name(&resolved.jar_id)? } else { paths::safe_name(&req.version)? };
    let client_jar = root.join("versions").join(jar_id).join(format!("{jar_id}.jar"));
    let dl = &merged["downloads"]["client"];
    if !http::is_valid(&client_jar, dl["sha1"].as_str()) {
        let url = dl["url"].as_str().ok_or_else(|| anyhow!("client.jar de {jar_id} absent et sans URL"))?;
        ev.log(&format!("⬇ Téléchargement du client {jar_id}..."));
        http::download(c, url, &client_jar, dl["sha1"].as_str(), None).await?;
    }

    let libs = collect_libs(merged);
    ev.log(&format!("📚 {} bibliothèques...", libs.iter().filter(|l| l.classpath).count()));
    ensure_libs(ctx, &root, &libs).await?;

    let natives_dir = root.join("versions").join(&launch_id).join("natives");
    let n = {
        let (r, l, d) = (root.clone(), libs.clone(), natives_dir.clone());
        tokio::task::spawn_blocking(move || extract_natives(&r, &l, &d)).await??
    };
    if n > 0 {
        ev.log(&format!("✓ {n} fichier(s) natif(s) extraits"));
    }

    let assets = ensure_assets(ctx, &root, merged, &game_directory).await?;
    let log_arg = ensure_logging(ctx, &root, merged).await;

    // 6. Ligne de commande
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut cp: Vec<String> = vec![];
    let mut seen = HashSet::new();
    for l in libs.iter().filter(|l| l.classpath) {
        let p = root.join("libraries").join(&l.path).to_string_lossy().into_owned();
        if seen.insert(p.clone()) {
            cp.push(p);
        }
    }
    cp.push(client_jar.to_string_lossy().into_owned());
    let classpath = cp.join(sep);

    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut vars: HashMap<String, String> = HashMap::new();
    for (k, v) in [
        ("auth_player_name", account.name.clone()),
        ("version_name", launch_id.clone()),
        ("game_directory", s(&game_directory)),
        ("assets_root", s(&assets.root)),
        ("assets_index_name", assets.index_id.clone()),
        ("game_assets", s(&assets.game_assets)),
        ("auth_uuid", account.uuid.clone()),
        ("auth_access_token", account.access_token.clone()),
        ("auth_session", format!("token:{}:{}", account.access_token, account.uuid)),
        ("user_properties", "{}".into()),
        ("user_type", user_type.into()),
        ("clientid", String::new()),
        ("auth_xuid", String::new()),
        ("version_type", merged["type"].as_str().unwrap_or("release").into()),
        ("natives_directory", s(&natives_dir)),
        ("launcher_name", LAUNCHER_NAME.into()),
        ("launcher_version", LAUNCHER_VERSION.into()),
        ("classpath", classpath.clone()),
        ("classpath_separator", sep.into()),
        ("library_directory", s(&root.join("libraries"))),
    ] {
        vars.insert(k.into(), v);
    }

    let (mut jvm, game) = match merged.get("arguments").filter(|a| a.is_object()) {
        Some(a) => (collect_args(a.get("jvm"), &vars), collect_args(a.get("game"), &vars)),
        None => (
            vec![],
            merged["minecraftArguments"].as_str().unwrap_or("").split_whitespace().map(|t| subst(t, &vars)).collect(),
        ),
    };
    if jvm.is_empty() {
        jvm = vec![subst("-Djava.library.path=${natives_directory}", &vars), "-cp".into(), classpath.clone()];
    }
    if !jvm.iter().any(|a| a == "-cp" || a == "-classpath") && !jvm.iter().any(|a| a.contains(&classpath)) {
        jvm.extend(["-cp".into(), classpath.clone()]);
    }
    if let Some(l) = log_arg {
        jvm.push(l);
    }

    let major = java::required_java(&req.version);
    let no_lag = req.no_lag != Some(false);
    if no_lag {
        ev.log("⚡ Mode No-Lag : JVM (G1GC, pauses courtes, FML readTimeout)");
    }
    let main_class = merged["mainClass"].as_str().ok_or_else(|| anyhow!("mainClass manquante"))?;

    let mut args: Vec<String> = vec![format!("-Xmx{}M", (req.ram * 1024.0).round() as u64), "-Xms512M".into()];
    args.extend(jvm_extra_args(major, no_lag));
    args.extend(jvm);
    args.push(main_class.to_string());
    args.extend(game);

    // 7. Processus (cwd = dossier racine, comme minecraft-launcher-core)
    fs::create_dir_all(&game_directory)?;
    let java_home = java_path.parent().and_then(|p| p.parent()).map(|p| p.to_path_buf());
    let mut cmd = Command::new(&java_path);
    cmd.args(&args).current_dir(&root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(h) = java_home {
        cmd.env("JAVA_HOME", h);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd.spawn().map_err(|e| anyhow!("Impossible de lancer Java ({}) : {e}", java_path.display()))?;

    ev.playing(&info);
    let mut pumps = vec![];
    if let Some(o) = child.stdout.take() {
        pumps.push(tokio::spawn(pump(o, ctx.events.clone())));
    }
    if let Some(e) = child.stderr.take() {
        pumps.push(tokio::spawn(pump(e, ctx.events.clone())));
    }
    let status = child.wait().await?;
    for p in pumps {
        let _ = p.await;
    }
    let code = status.code().unwrap_or(-1);
    if code == 0 {
        ev.log("✓ Minecraft fermé proprement");
    } else {
        ev.log(&format!("❌ Minecraft fermé avec erreur (code {code})"));
    }
    ev.closed(code);
    Ok(())
}

async fn pump<R: tokio::io::AsyncRead + Unpin>(r: R, ev: Arc<dyn Events>) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if !l.trim().is_empty() {
            ev.log(&l);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> HashMap<String, String> {
        HashMap::from([("a".to_string(), "X".to_string()), ("b".to_string(), "Y".to_string())])
    }

    #[test]
    fn substitution() {
        assert_eq!(subst("--k ${a}/${b} ${inconnu}", &vars()), "--k X/Y ${inconnu}");
        assert_eq!(subst("fin ${a", &vars()), "fin ${a");
    }

    #[test]
    fn chemin_maven() {
        assert_eq!(
            maven_path("net.minecraft:launchwrapper:1.12").unwrap(),
            "net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar"
        );
        assert_eq!(
            maven_path("org.lwjgl.lwjgl:lwjgl-platform:2.9.4:natives-windows").unwrap(),
            "org/lwjgl/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-windows.jar"
        );
    }

    #[test]
    fn regles() {
        let autre = if os_key() == "windows" { "linux" } else { "windows" };
        let ici = json!([{"action":"allow"},{"action":"disallow","os":{"name":autre}}]);
        assert!(rule_allows(&ici));
        let pas_ici = json!([{"action":"allow","os":{"name":autre}}]);
        assert!(!rule_allows(&pas_ici));
        assert!(!rule_allows(&json!([{"action":"allow","features":{"is_demo_user":true}}])));
        assert!(rule_allows(&Value::Null));
    }

    #[test]
    fn arguments_modernes() {
        let a = json!(["--u","${a}",{"rules":[{"action":"allow","features":{"has_custom_resolution":true}}],"value":["--width","1"]},{"value":["-x","${b}"]}]);
        assert_eq!(collect_args(Some(&a), &vars()), vec!["--u", "X", "-x", "Y"]);
    }

    #[test]
    fn fusion_fabric_et_forge_ancien() {
        let vanilla = json!({"id":"1.21","mainClass":"A","libraries":[{"name":"g:a:1"}],"arguments":{"game":["--g"],"jvm":["-j"]},"downloads":{"client":{"url":"u"}}});
        let fabric = json!({"id":"fabric","inheritsFrom":"1.21","mainClass":"B","libraries":[{"name":"f:l:1"}],"arguments":{"game":[],"jvm":["-DF"]}});
        let m = merge_versions(vanilla, &fabric);
        assert_eq!(m["mainClass"], "B");
        assert_eq!(m["libraries"][0]["name"], "f:l:1");
        assert_eq!(m["arguments"]["jvm"], json!(["-j", "-DF"]));
        assert_eq!(m["downloads"]["client"]["url"], "u");

        let v18 = json!({"id":"1.8.9","mainClass":"A","libraries":[],"arguments":{"game":["x"]},"minecraftArguments":"old"});
        let forge = json!({"id":"f","mainClass":"net.minecraft.launchwrapper.Launch","minecraftArguments":"--tweakClass t","libraries":[]});
        let m = merge_versions(v18, &forge);
        assert!(m.get("arguments").is_none());
        assert_eq!(m["minecraftArguments"], "--tweakClass t");
    }

    #[test]
    fn libs_launchwrapper_sans_downloads() {
        // Cas du bug 1.8.9 Forge : launchwrapper n'a ni `downloads` ni `url`.
        let v = json!({"libraries":[
            {"name":"net.minecraft:launchwrapper:1.12"},
            {"name":"net.minecraftforge:forge:1.8.9-11.15.1.2318-1.8.9","url":"https://files.minecraftforge.net/maven/"},
            {"name":"a:b:1","downloads":{"artifact":{"path":"a/b/1/b-1.jar","url":"https://x/b.jar","sha1":"abc"}}},
            {"name":"a:b:2","downloads":{"artifact":{"path":"a/b/2/b-2.jar","url":"https://x/b2.jar"}}}
        ]});
        let l = collect_libs(&v);
        assert_eq!(l.len(), 3, "a:b doit être dédoublonné (premier gagne)");
        assert_eq!(l[0].url.as_deref(), Some("https://libraries.minecraft.net/net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar"));
        assert_eq!(l[1].url.as_deref(), Some("https://files.minecraftforge.net/maven/net/minecraftforge/forge/1.8.9-11.15.1.2318-1.8.9/forge-1.8.9-11.15.1.2318-1.8.9.jar"));
        assert_eq!(l[2].path, "a/b/1/b-1.jar");
    }

    #[test]
    fn natives_anciens() {
        let key = os_key();
        let v = json!({"libraries":[{"name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.4",
            "natives":{key:"natives-x"},
            "downloads":{"classifiers":{"natives-x":{"path":"p/n.jar","url":"https://x/n.jar","sha1":"1"}}}}]});
        let l = collect_libs(&v);
        assert_eq!(l.len(), 1);
        assert!(l[0].native && !l[0].classpath);
        assert_eq!(l[0].excludes, vec!["META-INF/"]);
    }

    #[test]
    fn requete_depuis_le_front() {
        let r: LaunchRequest = serde_json::from_str(
            r#"{"username":"Steve","version":"1.8.9","gameDir":"/tmp/mc","ram":"4","loaderType":"forge","noLag":true,
                "mods":[{"file":"a.jar","enabled":true,"altFiles":["b.jar"]},{"file":"c.jar"}]}"#,
        )
        .unwrap();
        assert_eq!(r.ram, 4.0);
        assert_eq!(r.mods[0].alt_files.as_deref().unwrap(), ["b.jar"]);
        assert!(!r.mods[1].enabled);
    }

    #[test]
    fn jvm_java8_sans_add_opens() {
        assert!(!jvm_extra_args(8, true).contains(&"--add-opens".to_string()));
        assert!(jvm_extra_args(21, false).contains(&"--add-opens".to_string()));
    }
}
