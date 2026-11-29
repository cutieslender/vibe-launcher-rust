//! Connexion Microsoft → Xbox Live → XSTS → Minecraft (même chaîne que `ms-login` de main.js).
use anyhow::{anyhow, bail, Result};
use md5::{Digest, Md5};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{http::request_json, secure};

/// Client ID du launcher officiel (repris tel quel de l'ancienne version).
pub const MS_CLIENT_ID: &str = "00000000402b5328";
pub const REDIRECT_URI: &str = "https://login.live.com/oauth20_desktop.srf";
const TOKEN_URL: &str = "https://login.live.com/oauth20_token.srf";
const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";
const PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";

fn default_props() -> String {
    "{}".into()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Account {
    pub access_token: String,
    #[serde(default)]
    pub client_token: String,
    pub uuid: String,
    pub name: String,
    #[serde(default = "default_props")]
    pub user_properties: String,
    /// Nouveau : permet de se reconnecter sans rouvrir la fenêtre Microsoft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl Account {
    /// Vue envoyée à l'interface : sans le refresh token.
    pub fn public_json(&self) -> Value {
        json!({
            "access_token": self.access_token,
            "client_token": self.client_token,
            "uuid": self.uuid,
            "name": self.name,
            "user_properties": self.user_properties,
        })
    }
}

pub fn auth_url() -> String {
    format!(
        "https://login.live.com/oauth20_authorize.srf?client_id={}&response_type=code&redirect_uri={}&scope={}&display=touch&prompt=select_account",
        MS_CLIENT_ID,
        urlenc(REDIRECT_URI),
        urlenc(SCOPE)
    )
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Extrait `code` (ou l'erreur) de l'URL de redirection.
pub fn parse_redirect(url: &str) -> Option<Result<String, String>> {
    if !url.starts_with(REDIRECT_URI) {
        return None;
    }
    let query = url.split_once('?').map(|x| x.1).unwrap_or("");
    let mut code = None;
    let mut err = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let v = v.replace('+', " ");
            match k {
                "code" => code = Some(v),
                "error_description" => err = Some(v),
                _ => {}
            }
        }
    }
    Some(match code {
        Some(c) => Ok(c),
        None => Err(err.unwrap_or_else(|| "Connexion annulée".into())),
    })
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    s.chars().take(300).collect()
}

pub async fn login_with_code(c: &Client, code: &str) -> Result<Account> {
    let ms = request_json(c.post(TOKEN_URL).form(&[
        ("client_id", MS_CLIENT_ID),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", REDIRECT_URI),
    ]))
    .await?;
    chain(c, &ms).await
}

pub async fn refresh(c: &Client, refresh_token: &str) -> Result<Account> {
    let ms = request_json(c.post(TOKEN_URL).form(&[
        ("client_id", MS_CLIENT_ID),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
        ("redirect_uri", REDIRECT_URI),
        ("scope", SCOPE),
    ]))
    .await?;
    chain(c, &ms).await
}

async fn chain(c: &Client, ms: &Value) -> Result<Account> {
    let ms_access = ms["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("Token MS invalide : {}", short(ms)))?;
    let refresh_token = ms["refresh_token"].as_str().map(String::from);

    // Xbox Live
    let xbl = request_json(
        c.post("https://user.auth.xboxlive.com/user/authenticate")
            .header("Accept", "application/json")
            .json(&json!({
                "Properties": { "AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("t={ms_access}") },
                "RelyingParty": "http://auth.xboxlive.com",
                "TokenType": "JWT"
            })),
    )
    .await?;
    let xbl_token = xbl["Token"]
        .as_str()
        .ok_or_else(|| anyhow!("Xbox Live échoué : {}", short(&xbl)))?;
    let user_hash = xbl["DisplayClaims"]["xui"][0]["uhs"]
        .as_str()
        .ok_or_else(|| anyhow!("Xbox Live : user hash manquant"))?;

    // XSTS
    let xsts = request_json(
        c.post("https://xsts.auth.xboxlive.com/xsts/authorize")
            .header("Accept", "application/json")
            .json(&json!({
                "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl_token] },
                "RelyingParty": "rp://api.minecraftservices.com/",
                "TokenType": "JWT"
            })),
    )
    .await?;
    if let Some(x) = xsts.get("XErr") {
        let code = x.as_u64().unwrap_or(0);
        bail!(match code {
            2148916233 => "Pas de compte Xbox associé".to_string(),
            2148916235 => "Xbox non dispo dans ce pays".to_string(),
            2148916238 => "Compte mineur".to_string(),
            _ => format!("Erreur XSTS : {code}"),
        });
    }
    let xsts_token = xsts["Token"]
        .as_str()
        .ok_or_else(|| anyhow!("XSTS échoué : {}", short(&xsts)))?;

    // Token Minecraft
    let mc = request_json(
        c.post("https://api.minecraftservices.com/authentication/login_with_xbox")
            .json(&json!({ "identityToken": format!("XBL3.0 x={user_hash};{xsts_token}") })),
    )
    .await?;
    let mc_token = mc["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("Token Minecraft invalide : {}", short(&mc)))?;

    // Profil
    let profile = request_json(c.get(PROFILE_URL).bearer_auth(mc_token)).await?;
    let (id, name) = match (profile["id"].as_str(), profile["name"].as_str()) {
        (Some(i), Some(n)) => (i.to_string(), n.to_string()),
        _ => bail!("Profil introuvable — as-tu acheté Minecraft ?"),
    };

    Ok(Account {
        access_token: mc_token.to_string(),
        client_token: id.clone(),
        uuid: id,
        name,
        user_properties: "{}".into(),
        refresh_token,
    })
}

/// Vérifie le token ; sinon tente un refresh. `Ok(None)` = déjà valide.
pub async fn ensure_valid(c: &Client, acc: &Account) -> Result<Option<Account>> {
    let ok = c
        .get(PROFILE_URL)
        .bearer_auth(&acc.access_token)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(true); // hors-ligne : on ne bloque pas le lancement
    if ok {
        return Ok(None);
    }
    match &acc.refresh_token {
        Some(rt) => Ok(Some(refresh(c, rt).await?)),
        None => bail!("Session expirée, reconnecte-toi à Microsoft"),
    }
}

const ACCOUNT_KEY: &str = "ms-account";

pub fn load_saved() -> Option<Account> {
    serde_json::from_str(&secure::load(ACCOUNT_KEY)?).ok()
}

/// Chiffre le compte (trousseau du système) ; repli en clair 0600 si indisponible.
pub fn save(acc: &Account) -> Result<()> {
    secure::save(ACCOUNT_KEY, &serde_json::to_string(acc)?)?;
    Ok(())
}

pub fn delete_saved() {
    secure::delete(ACCOUNT_KEY);
}

/// UUID « OfflinePlayer » (v3), identique à celui de Minecraft/Bukkit.
pub fn offline_uuid(username: &str) -> String {
    let mut h = Md5::new();
    h.update(format!("OfflinePlayer:{username}").as_bytes());
    let mut b: [u8; 16] = h.finalize().into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &x[0..8], &x[8..12], &x[12..16], &x[16..20], &x[20..32])
}

pub fn offline_account(username: &str) -> Account {
    let uuid = offline_uuid(username);
    Account {
        access_token: uuid.clone(),
        client_token: uuid.clone(),
        uuid,
        name: username.to_string(),
        user_properties: "{}".into(),
        refresh_token: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_connu() {
        assert_eq!(offline_uuid("Notch"), "b50ad385-829d-3141-a216-7e7d7539ba7f");
    }

    #[test]
    fn redirect() {
        assert_eq!(
            parse_redirect("https://login.live.com/oauth20_desktop.srf?code=M.R3_abc&lc=1036"),
            Some(Ok("M.R3_abc".into()))
        );
        assert!(matches!(
            parse_redirect("https://login.live.com/oauth20_desktop.srf?error=access_denied&error_description=refus+utilisateur"),
            Some(Err(e)) if e == "refus utilisateur"
        ));
        assert_eq!(parse_redirect("https://example.com/"), None);
    }

    #[test]
    fn ancien_fichier_compte() {
        let a: Account = serde_json::from_str(
            r#"{"access_token":"a","client_token":"u","uuid":"u","name":"N","user_properties":"{}"}"#,
        )
        .unwrap();
        assert!(a.refresh_token.is_none());
    }
}
