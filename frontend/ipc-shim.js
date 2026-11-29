/*
 * ipc-shim.js — fait croire à l'ancien index.html (Electron) qu'il parle encore à ipcRenderer.
 *
 * À charger EN PREMIER dans index.html, avant tout autre <script> :
 *     <script src="ipc-shim.js"></script>
 *
 * Ce qui marche tel quel : tout ce qui est `send` / `invoke` / `on`, ainsi que les
 * `sendSync('load-…')` des réglages (servers, stats, theme, wallpaper, lang, challenges,
 * minegame, mods-state, profiles) : leurs données sont injectées par Rust avant le chargement.
 *
 * Les `sendSync` qui lisent le disque (list-worlds, list-resourcepacks, delete-*, read-log,
 * list-crashes, cleaner-*) ne peuvent pas exister dans un navigateur : le index.html fourni
 * a déjà été converti en `await ipcRenderer.invoke(...)`.
 */
(function () {
  const T = window.__TAURI__;
  if (!T) { console.error('[ipc-shim] window.__TAURI__ introuvable (withGlobalTauri ?)'); return; }
  const invoke = T.core.invoke;
  const pre = window.__VIBE_PRELOAD || { stores: {}, account: null, minecraftDir: null };
  const stores = pre.stores || {};
  const listeners = {};

  const save = (name, value) => { stores[name] = value; return invoke('store_save', { name, value }); };
  const unwrap = (name, key) => (stores[name] == null ? null : stores[name][key] ?? null);

  // ---- évènements Rust -> page ------------------------------------------
  ['launch-log', 'launch-progress', 'launch-started', 'launch-close', 'launch-error', 'notify'].forEach((ch) => {
    T.event.listen(ch, (e) => (listeners[ch] || []).forEach((fn) => fn({}, e.payload)));
  });

  // ---- canaux asynchrones (invoke) --------------------------------------
  const asyncChannels = {
    'get-minecraft-dir': () => invoke('get_minecraft_dir'),
    'browse-directory': () => invoke('browse_directory'),
    'save-settings': (s) => save('settings', s).then(() => true),
    'load-settings': () => invoke('store_load', { name: 'settings' }),
    'ms-login': () => invoke('ms_login'),
    'ms-logout': () => invoke('ms_logout'),
    'ms-get-account': () => invoke('ms_get_account'),
    'list-worlds': (gameDir) => invoke('list_worlds', { gameDir }),
    'list-resourcepacks': (gameDir) => invoke('list_resourcepacks', { gameDir }),
    'delete-resourcepack': ({ gameDir, name }) => invoke('delete_resourcepack', { gameDir, name }),
    'delete-world': ({ gameDir, worldName }) => invoke('delete_world', { gameDir, worldName }),
    'read-log': (gameDir) => invoke('read_log', { gameDir }),
    'list-crashes': (gameDir) => invoke('list_crashes', { gameDir }),
    'cleaner-scan': (targets) => invoke('cleaner_scan', { targets }),
    'cleaner-delete': (files) => invoke('cleaner_delete', { files }),
    'ping-server': ({ host, port }) => invoke('ping_server', { host, port }),
    'list-screenshots': (dir) => invoke('list_screenshots', { dir }),
    'ensure-dir': (dir) => invoke('ensure_dir', { dir }),
    'fetch-audio': (url) => invoke('fetch_audio', { url }),
  };
  // save-<x>-async / load-<x>-async (API window.vibe.*)
  ['settings', 'servers', 'stats', 'theme', 'wallpaper', 'lang', 'profiles', 'mods-state', 'minegame', 'challenges'].forEach((k) => {
    asyncChannels['save-' + k + '-async'] = (v) => save(k, v).then(() => true);
    asyncChannels['load-' + k + '-async'] = () => invoke('store_load', { name: k });
  });

  // ---- canaux « send » (sans réponse) -----------------------------------
  const plainStores = { 'servers': 'servers', 'stats': 'stats', 'challenges': 'challenges', 'minegame': 'minegame', 'mods-state': 'mods-state', 'profiles': 'profiles' };
  const sendChannels = {
    'window-minimize': () => invoke('window_minimize'),
    'window-maximize': () => invoke('window_maximize'),
    'window-close': () => invoke('window_close'),
    'save-theme': (theme) => save('theme', { theme }),
    'save-wallpaper': (wp) => save('wallpaper', { wp }),
    'save-lang': (lang) => save('lang', { lang }),
    'backup-single-world': ({ gameDir, worldName }) => invoke('backup_single_world', { gameDir, worldName }),
    'backup-world': (gameDir) => invoke('backup_world', { gameDir }),
    'open-path': (path) => invoke('open_path', { path }),
    'open-url': (url) => invoke('open_url', { url }),
    'open-chess-window': () => invoke('open_chess_window'),
    'chess-modal-show': () => invoke('chess_modal_show'),
    'chess-modal-hide': () => invoke('chess_modal_hide'),
    'download-skin': (url) => invoke('download_skin', { url }),
    'launch-minecraft': (req) => invoke('launch_minecraft', { req }).catch((e) => {
      (listeners['launch-error'] || []).forEach((fn) => fn({}, String(e)));
    }),
  };
  Object.entries(plainStores).forEach(([ch, name]) => { sendChannels['save-' + ch] = (data) => save(name, data); });

  // ---- canaux synchrones (sendSync) : servis depuis les données préchargées
  const syncChannels = {
    'load-servers': () => stores['servers'] ?? null,
    'load-stats': () => stores['stats'] ?? null,
    'load-challenges': () => stores['challenges'] ?? null,
    'load-minegame': () => stores['minegame'] ?? null,
    'load-mods-state': () => stores['mods-state'] ?? null,
    'load-profiles': () => unwrap('profiles', 'profiles'),
    'load-theme': () => unwrap('theme', 'theme'),
    'load-wallpaper': () => unwrap('wallpaper', 'wp'),
    'load-lang': () => unwrap('lang', 'lang'),
    'ms-get-account-sync': () => pre.account,
  };

  const ipcRenderer = {
    invoke(ch, ...a) {
      const f = asyncChannels[ch];
      if (!f) return Promise.reject(new Error('[ipc-shim] invoke inconnu : ' + ch));
      return Promise.resolve(f(...a));
    },
    send(ch, ...a) {
      const f = sendChannels[ch];
      if (!f) return console.warn('[ipc-shim] send inconnu : ' + ch);
      f(...a);
    },
    sendSync(ch, ...a) {
      if (ch in syncChannels) return syncChannels[ch](...a);
      throw new Error("[ipc-shim] sendSync('" + ch + "') n'est plus possible : utilise `await ipcRenderer.invoke('" + ch + "', …)`.");
    },
    on(ch, fn) { (listeners[ch] = listeners[ch] || []).push(fn); return ipcRenderer; },
    once(ch, fn) { const w = (...x) => { ipcRenderer.removeListener(ch, w); fn(...x); }; return ipcRenderer.on(ch, w); },
    removeListener(ch, fn) { listeners[ch] = (listeners[ch] || []).filter((f) => f !== fn); return ipcRenderer; },
    removeAllListeners(ch) { delete listeners[ch]; return ipcRenderer; },
  };

  const shell = {
    openExternal: (url) => invoke('open_url', { url }),
    openPath: (path) => invoke('open_path', { path }),
  };

  // Petits équivalents de `path` et `os` (la page s'en sert pour des chemins du nettoyeur).
  const SEP = (navigator.platform || '').toLowerCase().startsWith('win') ? '\\' : '/';
  const nodePath = {
    sep: SEP,
    join: (...p) => p.filter(Boolean).join(SEP).replace(/[\\/]+/g, SEP),
    basename: (p) => String(p).split(/[\\/]/).filter(Boolean).pop() || '',
    dirname: (p) => String(p).replace(/[\\/][^\\/]*$/, ''),
  };
  const nodeOs = { homedir: () => pre.homeDir || '' };

  // `const { ipcRenderer } = require('electron')` continue de fonctionner.
  window.require = function (name) {
    if (name === 'electron') return { ipcRenderer, shell };
    if (name === 'path') return nodePath;
    if (name === 'os') return nodeOs;
    throw new Error("[ipc-shim] require('" + name + "') indisponible : la page n'a plus accès à Node. Passe par ipcRenderer.invoke(…).");
  };

  // API window.vibe (ancien preload.js)
  const plat = (navigator.platform || '').toLowerCase();
  window.vibe = {
    window: {
      minimize: () => ipcRenderer.send('window-minimize'),
      maximize: () => ipcRenderer.send('window-maximize'),
      close: () => ipcRenderer.send('window-close'),
    },
    auth: {
      login: () => ipcRenderer.invoke('ms-login'),
      logout: () => ipcRenderer.invoke('ms-logout'),
      getAccount: () => ipcRenderer.invoke('ms-get-account'),
    },
    settings: {
      save: (s) => ipcRenderer.invoke('save-settings-async', s),
      load: () => ipcRenderer.invoke('load-settings-async'),
      getMinecraftDir: () => ipcRenderer.invoke('get-minecraft-dir'),
      browseDirectory: () => ipcRenderer.invoke('browse-directory'),
    },
    launch: { start: (o) => ipcRenderer.send('launch-minecraft', o) },
    themes: { save: (t) => ipcRenderer.invoke('save-theme-async', t), load: () => ipcRenderer.invoke('load-theme-async') },
    wallpaper: { save: (w) => ipcRenderer.invoke('save-wallpaper-async', w), load: () => ipcRenderer.invoke('load-wallpaper-async') },
    lang: { save: (l) => ipcRenderer.invoke('save-lang-async', l), load: () => ipcRenderer.invoke('load-lang-async') },
    utils: {
      openPath: (p) => ipcRenderer.send('open-path', p),
      openUrl: (u) => ipcRenderer.send('open-url', u),
      openChessWindow: () => ipcRenderer.send('open-chess-window'),
    },
    platform: plat.startsWith('win') ? 'win32' : plat.startsWith('mac') ? 'darwin' : 'linux',
  };
  // `-webkit-app-region: drag` (Electron) n'existe pas dans Tauri : on déplace la fenêtre à la main
  // quand on clique sur une zone vide de #titlebar (fonctionne sous Windows, Linux et macOS).
  document.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || !e.target.closest) return;
    if (!e.target.closest('#titlebar')) return;
    if (e.target.closest('button, a, input, select, textarea, .window-controls, [onclick]')) return;
    if (e.detail === 2) { invoke('window_maximize'); return; }
    try { T.window.getCurrentWindow().startDragging(); } catch (err) { console.warn('[ipc-shim] drag', err); }
  }, true);
})();
