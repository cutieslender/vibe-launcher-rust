# VibeLauncher v2 — version Rust (Tauri)

Port de `src/main/main.js` + `src/renderer/index.html` (Electron) vers Rust + Tauri v2.

```
core/        logique du launcher, sans interface : lancement, Java, Forge/Fabric, compte Microsoft,
             Discord RPC, stockage chiffré, mondes/packs/logs/nettoyeur   (cargo test -p vibelauncher-core)
src-tauri/   fenêtre, commandes (= anciens ipcMain), Chess.com, connexion Microsoft
frontend/    index.html (déjà adapté), ipc-shim.js, assets/, background.png
mods/        mods par version (1.9.4 → 1.21.11), repris de ton zip. ⚠ Il n'y a PAS de mods\1.8.9\ dans ton zip
```

## Obtenir l'installeur Windows

### Sans rien installer : GitHub compile pour toi (recommandé)
1. Crée un dépôt GitHub (privé, par exemple `VibeLauncher-rs`).
2. Rien à copier : les mods de ton zip sont déjà dans `mods\` (voir la note sur la 1.8.9 plus bas).
3. Dans PowerShell, depuis `vibelauncher-rs` :
   ```
   git init -b main
   git add .
   git commit -m "VibeLauncher Rust"
   git remote add origin https://github.com/TON_COMPTE/VibeLauncher-rs.git
   git push -u origin main
   ```
4. Sur GitHub, onglet **Actions** → « Build Windows » (il démarre tout seul, ~10-15 min).
5. Quand c'est vert, ouvre l'exécution → **Artifacts** → `VibeLauncher-Windows` : tu y trouves `VibeLauncher_2.1.0_x64-setup.exe`.

Si l'étape « Tests du cœur » échoue, copie le journal rouge : c'est le code spécifique à Windows que je n'ai pas pu compiler moi-même.

### Linux
Le workflow « Build Linux » produit un `.deb` et un AppImage (onglet Actions → Artifacts → `VibeLauncher-Linux`).
- `.deb` : `sudo apt install ./VibeLauncher_*.deb`
- AppImage : `chmod +x VibeLauncher_*.AppImage && ./VibeLauncher_*.AppImage`
Java est téléchargé automatiquement ; le compte Microsoft est stocké dans un fichier 0600 (pas de trousseau sous Linux).

### macOS (Intel et Apple Silicon)
Le workflow « Build macOS » produit un `.dmg` universel (artifact `VibeLauncher-macOS`).
L'app n'est pas signée par Apple : à la première ouverture, clic droit sur VibeLauncher → **Ouvrir** → Ouvrir.
Si macOS dit « endommagée » : `xattr -cr /Applications/VibeLauncher.app` dans le Terminal.
Apple Silicon : pour Minecraft avant la 1.19 (Forge 1.8.9 → 1.15.2, Fabric 1.16.5 → 1.18.2), le launcher télécharge un Java x64
qui tourne via Rosetta 2 (`softwareupdate --install-rosetta` s'il n'est pas installé). Le compte est stocké dans le Keychain.

### Sur ton PC (si tu désactives Smart App Control)
Rust + Build Tools Visual Studio (C++), puis `cd src-tauri` et `npx @tauri-apps/cli@2 build --bundles nsis`
(ou `cargo install tauri-cli --version "^2"` puis `cargo tauri build`).
⚠ Erreur 4551 « stratégie de contrôle d'application » = Smart App Control : il bloque toute compilation Rust.

## Discord
- Lien des boutons du statut : `core/src/rpc.rs` → `DISCORD_INVITE` (déjà réglé sur discord.gg/qhUXNTRTwG).
- Application Discord (images, nom) : `DEFAULT_CLIENT_ID` dans le même fichier, ou variable d'environnement `DISCORD_RPC_CLIENT_ID`.
- Page « Crédits » : une seule carte Discord, Femboy Blåhaj 🦈 (ID du widget `1069316301656445039`, dans `initDiscordWidgets()` de `frontend/index.html`). Le widget doit être activé dans Paramètres du serveur → Widget.

## Ce qui a changé par rapport à Electron
- `minecraft-launcher-core` remplacé par `core/src/launch.rs` (JSON `inheritsFrom`, règles OS, natives, assets legacy, log4j, `launchwrapper` sans URL).
- Compte Microsoft chiffré (AES-256-GCM, clé dans le Gestionnaire d'identification Windows / Keychain macOS ; Linux : fichier 0600). Le refresh token est gardé : plus besoin de se reconnecter chaque jour. **Il faudra se reconnecter une fois** : l'ancien `ms-account.enc` d'Electron n'est pas lisible depuis Rust.
- Java : téléchargement Adoptium aussi sous Linux/macOS, SHA-256 vérifié.
- Discord RPC : réessaie tout seul si Discord démarre après le launcher ; l'heure de début est maintenant en secondes (l'ancienne version envoyait des millisecondes).
- Sécurité : noms de mondes/mods/packs validés, le nettoyeur ne supprime que ce que le dernier scan a trouvé, plus de `nodeIntegration`.
- Page : `fs`, `net` et `sendSync` (disque) remplacés par des commandes Rust ; `<webview>` de la carte → `<iframe>`.
- Deux bugs de l'original corrigés dans `index.html` : `t()` masqué dans `applyTheme`, et `initWheel()` jamais définie (stub).
- Musique Lo-Fi : les morceaux sont téléchargés par Rust (Tauri applique le CORS, pas Electron) et mis en cache dans `<données>/music-cache`.
- Un seul lancement à la fois.

## Pas repris
- `chess-view-show/hide` (Chess.com intégré dans la fenêtre) : la page ne l'appelle pas. `open-chess-window` et la variante modale sont là.
- `webSecurity: false` / `webviewTag` : n'existent pas dans Tauri.

## Limites connues
- Non testé contre Mojang / Microsoft / Forge / Discord (accès réseau impossible depuis mon environnement) ni compilé sous Windows : le code compile sous Linux, 20 tests unitaires passent, et la page se charge sans erreur dans un faux navigateur.
- Client ID Microsoft = celui du launcher officiel (comme avant) ; peut être bloqué un jour.

## ⚠ Mods de la 1.8.9
Ton zip ne contient pas `mods\1.8.9\`, alors que la page cite pour cette version OptiFine (L5/L7), BetterFps 1.4.1 et VibeMod.
Si tu les as sur ton PC, ajoute-les dans `mods\1.8.9\` **avant** le `git add .` ; sinon la 1.8.9 se lancera sans eux (un message « Mod introuvable » apparaît dans les logs).
Rappel : le fichier `ferritecore-6_1_1-fabric.jar` (1.20.6) n'est référencé nulle part dans la page, donc il n'est jamais copié.
