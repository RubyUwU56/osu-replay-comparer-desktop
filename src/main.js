const path = require('path');
const fs = require('fs');
const crypto = require('crypto');
const { spawn } = require('child_process');
const { app, BrowserWindow, ipcMain, dialog } = require('electron');

let mainWindow = null;
let activeChild = null;
let cancelRequested = false;

const projectRoot = path.resolve(__dirname, '..');

const danserDir = app.isPackaged
  ? path.join(process.resourcesPath, 'danser')
  : path.join(projectRoot, 'release-assets', 'danser');

const danserExe = path.join(danserDir, 'danser-cli.exe');
const danserVideosDir = path.join(danserDir, 'videos');

const userDataDir = app.getPath('userData');
const userDanserDir = path.join(userDataDir, 'danser');
const userSettingsDir = path.join(userDanserDir, 'settings');
const userDefaultJson = path.join(userSettingsDir, 'default.json');
const videosDir = path.resolve(path.join(userDataDir, 'videos'));
const appSettingsPath = path.join(userDataDir, 'app-settings.json');
const apiConfigPath = path.join(userDataDir, 'osu-api.json');

const selectedReplays = { A: null, B: null };

const DEFAULT_SETTINGS = {
  osuBaseDir: '',
  osuSongsDir: '',
  osuSkinsDir: '',
  osuReplaysDir: ''
};

const MOD_BITS = [
  [1, 'NF'], [2, 'EZ'], [8, 'HD'], [16, 'HR'], [32, 'SD'], [64, 'DT'],
  [128, 'RX'], [256, 'HT'], [512, 'NC'], [1024, 'FL'], [4096, 'SO'], [16384, 'PF']
];

const MODES = ['osu!', 'osu!taiko', 'osu!catch', 'osu!mania'];

function normalizeMods(mods) {
  const list = Array.isArray(mods) ? [...mods] : [];
  if (list.includes('NC')) {
    return list.filter((m) => m !== 'DT');
  }
  return list;
}

function decodeMods(mask) {
  const out = [];
  for (const [bit, label] of MOD_BITS) {
    if ((mask & bit) === bit) out.push(label);
  }
  return normalizeMods(out);
}

function resolveOsuSubdirs(baseDir, current = {}) {
  const pickIfExists = (folderName, fallback) => {
    const candidate = path.join(baseDir, folderName);
    return fs.existsSync(candidate) ? candidate : (fallback || '');
  };

  return {
    osuBaseDir: baseDir,
    osuSongsDir: pickIfExists('Songs', current.osuSongsDir),
    osuSkinsDir: pickIfExists('Skins', current.osuSkinsDir),
    osuReplaysDir: pickIfExists('Replays', current.osuReplaysDir)
  };
}

function ensureDirsAndTemplate() {
  fs.mkdirSync(userSettingsDir, { recursive: true });
  fs.mkdirSync(videosDir, { recursive: true });

  if (!fs.existsSync(userDefaultJson)) {
    const templatePath = path.join(danserDir, 'settings', 'default.json');
    if (fs.existsSync(templatePath)) {
      fs.copyFileSync(templatePath, userDefaultJson);
    }
  }
}

function loadAppSettings() {
  if (!fs.existsSync(appSettingsPath)) return { ...DEFAULT_SETTINGS };
  try {
    const parsed = JSON.parse(fs.readFileSync(appSettingsPath, 'utf8'));
    return {
      osuBaseDir: parsed.osuBaseDir || '',
      osuSongsDir: parsed.osuSongsDir || '',
      osuSkinsDir: parsed.osuSkinsDir || '',
      osuReplaysDir: parsed.osuReplaysDir || ''
    };
  } catch {
    return { ...DEFAULT_SETTINGS };
  }
}

function saveAppSettings(settings) {
  fs.writeFileSync(appSettingsPath, JSON.stringify(settings, null, 2), 'utf8');
}

function syncDanserDefaultJson(settings) {
  const targets = [userDefaultJson];
  if (!app.isPackaged) {
    const devDefaultJson = path.join(danserDir, 'settings', 'default.json');
    if (fs.existsSync(devDefaultJson)) targets.push(devDefaultJson);
  }

  for (const target of targets) {
    if (!fs.existsSync(target)) continue;
    try {
      const cfg = JSON.parse(fs.readFileSync(target, 'utf8'));
      cfg.General = cfg.General || {};
      cfg.General.OsuSongsDir = settings.osuSongsDir || '';
      cfg.General.OsuSkinsDir = settings.osuSkinsDir || '';
      cfg.General.OsuReplaysDir = settings.osuReplaysDir || '';
      cfg.Recording = cfg.Recording || {};
      cfg.Recording.OutputDir = videosDir;
      fs.writeFileSync(target, JSON.stringify(cfg, null, '\t'), 'utf8');
    } catch (_) {}
  }
}

function loadApiConfig() {
  if (!fs.existsSync(apiConfigPath)) return { clientId: '', clientSecret: '' };
  try {
    const parsed = JSON.parse(fs.readFileSync(apiConfigPath, 'utf8'));
    return {
      clientId: parsed.clientId || '',
      clientSecret: parsed.clientSecret || ''
    };
  } catch {
    return { clientId: '', clientSecret: '' };
  }
}

function saveApiConfig(cfg) {
  fs.writeFileSync(apiConfigPath, JSON.stringify(cfg, null, 2), 'utf8');
}

function readOsrString(buf, offsetRef) {
  const present = buf[offsetRef.offset++];
  if (present !== 0x0b) return '';
  let len = 0;
  let shift = 0;
  while (offsetRef.offset < buf.length) {
    const b = buf[offsetRef.offset++];
    len |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) break;
    shift += 7;
  }
  const str = buf.slice(offsetRef.offset, offsetRef.offset + len).toString('utf8');
  offsetRef.offset += len;
  return str;
}

function parseLifeBar(rawStr) {
  if (!rawStr) return [];
  const points = [];
  for (const part of rawStr.split(',')) {
    const [tStr, hpStr] = part.split('|');
    const timeMs = Number(tStr);
    const hp = Number(hpStr);
    if (Number.isFinite(timeMs) && Number.isFinite(hp)) {
      points.push({ timeMs, hp });
    }
  }
  return points;
}

function parseReplayFrames(rawStr) {
  if (!rawStr) return { frames: [], durationMs: 0 };
  const frames = [];
  let timeMs = 0;

  for (const entry of rawStr.split(',')) {
    if (!entry) continue;
    const [dtStr, xStr, yStr, keyStr] = entry.split('|');
    const dt = Number(dtStr);
    const x = Number(xStr);
    const y = Number(yStr);
    const mask = Number(keyStr) || 0;
    if (!Number.isFinite(dt) || !Number.isFinite(x) || !Number.isFinite(y)) continue;
    if (dt < 0) continue;
    timeMs += dt;
    frames.push({
      timeMs,
      x,
      y,
      keys: {
        m1: (mask & 1) !== 0,
        m2: (mask & 2) !== 0,
        k1: (mask & 4) !== 0,
        k2: (mask & 8) !== 0,
        smoke: (mask & 16) !== 0
      }
    });
  }

  return { frames, durationMs: timeMs };
}

function parseOsrFile(filePath) {
  const buf = fs.readFileSync(filePath);
  const off = { offset: 0 };

  const modeIndex = buf.readUInt8(off.offset); off.offset += 1;
  const osuVersion = buf.readInt32LE(off.offset); off.offset += 4;
  const beatmapHash = readOsrString(buf, off);
  const playerName = readOsrString(buf, off);
  const replayHash = readOsrString(buf, off);

  const count300 = buf.readUInt16LE(off.offset); off.offset += 2;
  const count100 = buf.readUInt16LE(off.offset); off.offset += 2;
  const count50 = buf.readUInt16LE(off.offset); off.offset += 2;
  const countGeki = buf.readUInt16LE(off.offset); off.offset += 2;
  const countKatu = buf.readUInt16LE(off.offset); off.offset += 2;
  const countMiss = buf.readUInt16LE(off.offset); off.offset += 2;

  const totalScore = buf.readInt32LE(off.offset); off.offset += 4;
  const maxCombo = buf.readUInt16LE(off.offset); off.offset += 2;
  const perfect = buf.readUInt8(off.offset) === 1; off.offset += 1;
  const modsBitmask = buf.readInt32LE(off.offset); off.offset += 4;

  const lifeBarRaw = readOsrString(buf, off);
  const timestampTicks = buf.readBigInt64LE(off.offset); off.offset += 8;
  const compressedLength = buf.readInt32LE(off.offset); off.offset += 4;

  let frames = [];
  let durationMs = 0;
  if (compressedLength > 0 && off.offset + compressedLength <= buf.length) {
    try {
      const lzma = require('lzma');
      const slice = buf.slice(off.offset, off.offset + compressedLength);
      const decompressed = lzma.decompress(slice);
      const rawText = Buffer.isBuffer(decompressed)
        ? decompressed.toString('utf8')
        : String(decompressed || '');
      const parsedFrames = parseReplayFrames(rawText);
      frames = parsedFrames.frames;
      durationMs = parsedFrames.durationMs;
    } catch (_) {}
    off.offset += compressedLength;
  }

  let onlineScoreId = '—';
  if (off.offset + 8 <= buf.length) {
    onlineScoreId = buf.readBigInt64LE(off.offset).toString();
  }

  const epochMs = Number((timestampTicks - 621355968000000000n) / 10000n);
  const timestampIso = Number.isFinite(epochMs) && epochMs > 0
    ? new Date(epochMs).toISOString()
    : '—';

  return {
    filePath,
    fileName: path.basename(filePath),
    modeIndex,
    mode: MODES[modeIndex] || `Mode ${modeIndex}`,
    osuVersion,
    beatmapHash,
    playerName,
    replayHash,
    hits: { count300, count100, count50, countMiss, countGeki, countKatu },
    totalScore,
    maxCombo,
    perfect,
    modsBitmask,
    mods: decodeMods(modsBitmask),
    lifeBar: parseLifeBar(lifeBarRaw),
    frames,
    frameCount: frames.length,
    durationMs,
    compressedLength,
    seed: '—',
    timestampTicks: timestampTicks.toString(),
    timestampIso,
    onlineScoreId
  };
}

function listSkinDirs() {
  const settings = loadAppSettings();
  const candidates = [
    settings.osuSkinsDir,
    path.join(danserDir, 'Skins')
  ].filter((p) => p && fs.existsSync(p));

  const set = new Set(['default']);
  for (const dir of candidates) {
    try {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        if (entry.isDirectory()) set.add(entry.name);
      }
    } catch (_) {}
  }

  return { skins: Array.from(set), dirs: candidates };
}

function sendProgress(payload) {
  if (mainWindow && !mainWindow.isDestroyed()) {
    mainWindow.webContents.send('danser-progress', payload);
  }
}

function snapshotMp4s(dirs) {
  const map = new Map();
  for (const dir of dirs) {
    if (!dir || !fs.existsSync(dir)) continue;
    for (const name of fs.readdirSync(dir)) {
      if (!name.toLowerCase().endsWith('.mp4')) continue;
      const full = path.join(dir, name);
      try {
        const st = fs.statSync(full);
        map.set(full, `${st.size}:${st.mtimeMs}`);
      } catch (_) {}
    }
  }
  return map;
}

function findProducedMp4(beforeMap, dirs, fallbackPath, destDir) {
  const candidates = [];
  for (const dir of dirs) {
    if (!dir || !fs.existsSync(dir)) continue;
    for (const name of fs.readdirSync(dir)) {
      if (!name.toLowerCase().endsWith('.mp4')) continue;
      const full = path.join(dir, name);
      try {
        const st = fs.statSync(full);
        const sig = `${st.size}:${st.mtimeMs}`;
        if (beforeMap.get(full) !== sig && st.size > 0) {
          candidates.push({ full, mtimeMs: st.mtimeMs });
        }
      } catch (_) {}
    }
  }

  candidates.sort((a, b) => b.mtimeMs - a.mtimeMs);
  let chosen = candidates[0]?.full || null;

  if (!chosen && fallbackPath && fs.existsSync(fallbackPath) && fs.statSync(fallbackPath).size > 0) {
    chosen = fallbackPath;
  }
  if (!chosen) return null;

  const resolvedChosen = path.resolve(chosen);
  const resolvedDestDir = path.resolve(destDir);
  if (path.dirname(resolvedChosen) !== resolvedDestDir) {
    const target = path.join(destDir, path.basename(chosen));
    try {
      fs.copyFileSync(chosen, target);
      return target;
    } catch (_) {
      return chosen;
    }
  }
  return chosen;
}

function getCacheVideoPath(replayPath, skin) {
  const hash = crypto
    .createHash('sha1')
    .update(`${replayPath}|${skin}`)
    .digest('hex')
    .slice(0, 12);
  return path.join(videosDir, `compare-${hash}.mp4`);
}

function extractErrorSummary(lines, fallbackLine) {
  const hit = [...lines].reverse().find((l) =>
    /(panic:|fatal|error:|failed|cannot|no such file|syntax is incorrect)/i.test(l)
  );
  return hit || fallbackLine || '';
}

function runDanserRender(slot, replayPath, skin, force) {
  const outFile = getCacheVideoPath(replayPath, skin);
  if (!force && fs.existsSync(outFile) && fs.statSync(outFile).size > 0) {
    sendProgress({ slot, state: 'done', line: 'Loaded from cache', slotPercent: 100, hasPercent: true });
    return Promise.resolve({ ok: true, videoPath: outFile, cached: true });
  }

  if (!fs.existsSync(danserExe)) {
    return Promise.resolve({ ok: false, error: `danser-cli.exe not found at: ${danserExe}` });
  }

  syncDanserDefaultJson(loadAppSettings());

  cancelRequested = false;
  const watchDirs = [videosDir, danserVideosDir];
  const beforeMp4s = snapshotMp4s(watchDirs);

  // Kein -out übergeben: danser-go 0.12.1 nutzt Recording.OutputDir aus default.json
  // und erzeugt bei -out mit Windows-Laufwerksbuchstaben einen ungültigen Pfad (videos\C:).
  const args = ['-replay', replayPath, '-record'];
  if (fs.existsSync(userDefaultJson)) {
    args.push('-settings', 'default');
  }
  if (skin && skin !== 'default') {
    args.push('-skin', skin);
  }

  return new Promise((resolve) => {
    const child = spawn(danserExe, args, { cwd: danserDir, windowsHide: true });
    activeChild = child;

    let lastLine = '';
    const recentLines = [];

    const handleChunk = (chunk) => {
      const text = chunk.toString();
      for (const rawLine of text.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line) continue;
        lastLine = line;
        recentLines.push(line);
        if (recentLines.length > 40) recentLines.shift();

        const m = line.match(/(\d{1,3}(?:\.\d+)?)\s*%/);
        const hasPercent = Boolean(m);
        const slotPercent = hasPercent ? Number(m[1]) : 0;
        sendProgress({ slot, state: 'running', line, slotPercent, hasPercent });
      }
    };

    child.stdout.on('data', handleChunk);
    child.stderr.on('data', handleChunk);

    child.on('error', (err) => {
      activeChild = null;
      sendProgress({ slot, state: 'error', line: err.message, slotPercent: 0, hasPercent: false });
      resolve({ ok: false, error: err.message });
    });

    child.on('close', (code) => {
      activeChild = null;
      if (cancelRequested) {
        sendProgress({ slot, state: 'cancelled', line: 'Cancelled', slotPercent: 0, hasPercent: false });
        resolve({ ok: false, error: 'Render cancelled.' });
        return;
      }
      if (code === 0) {
        const videoPath = findProducedMp4(beforeMp4s, watchDirs, outFile, videosDir);
        if (!videoPath) {
          const detail = extractErrorSummary(recentLines, lastLine);
          const errMsg = `danser finished with code 0, but no .mp4 file was produced${detail ? `: ${detail}` : ''}.`;
          sendProgress({ slot, state: 'error', line: errMsg, slotPercent: 0, hasPercent: false });
          resolve({ ok: false, error: errMsg });
          return;
        }
        sendProgress({ slot, state: 'done', line: `Finished: ${path.basename(videoPath)}`, slotPercent: 100, hasPercent: true });
        resolve({ ok: true, videoPath, cached: false });
      } else {
        const detail = extractErrorSummary(recentLines, lastLine);
        const errMsg = `danser-cli.exe exited with code ${code}${detail ? `: ${detail}` : ''}`;
        sendProgress({ slot, state: 'error', line: errMsg, slotPercent: 0, hasPercent: false });
        resolve({ ok: false, error: errMsg });
      }
    });
  });
}

function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1360,
    height: 860,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false
    }
  });
  mainWindow.loadFile(path.join(__dirname, 'app.html'));
}

ipcMain.handle('get-danser-status', () => ({
  found: fs.existsSync(danserExe),
  exists: fs.existsSync(danserExe),
  path: danserExe,
  danserExe,
  danserDir,
  videosDir,
  settings: loadAppSettings()
}));

ipcMain.handle('pick-folder', async (_event, key = 'osuBaseDir') => {
  const owner = mainWindow && !mainWindow.isDestroyed() ? mainWindow : undefined;
  const res = await dialog.showOpenDialog(owner, {
    title: 'Select osu! folder',
    properties: ['openDirectory']
  });
  if (res.canceled || !res.filePaths[0]) return loadAppSettings();

  const chosen = res.filePaths[0];
  const current = loadAppSettings();
  const next = key === 'osuBaseDir'
    ? { ...current, ...resolveOsuSubdirs(chosen, current) }
    : { ...current, [key]: chosen };

  saveAppSettings(next);
  syncDanserDefaultJson(next);
  return next;
});

ipcMain.handle('list-skins', () => listSkinDirs());

ipcMain.handle('pick-and-parse', async (_event, slot) => {
  const settings = loadAppSettings();
  const owner = mainWindow && !mainWindow.isDestroyed() ? mainWindow : undefined;
  const res = await dialog.showOpenDialog(owner, {
    title: `Select Replay ${slot} (.osr)`,
    defaultPath: settings.osuReplaysDir || undefined,
    filters: [{ name: 'osu! Replay', extensions: ['osr'] }],
    properties: ['openFile']
  });
  if (res.canceled || !res.filePaths[0]) return null;
  const filePath = res.filePaths[0];
  selectedReplays[slot] = filePath;
  return parseOsrFile(filePath);
});

ipcMain.handle('pick-avatar', async (_event, slot) => {
  const owner = mainWindow && !mainWindow.isDestroyed() ? mainWindow : undefined;
  const res = await dialog.showOpenDialog(owner, {
    title: `Select Avatar for Player ${slot}`,
    filters: [{ name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'webp'] }],
    properties: ['openFile']
  });
  if (res.canceled || !res.filePaths[0]) return null;
  return res.filePaths[0];
});

ipcMain.handle('get-osu-api-config', () => {
  const cfg = loadApiConfig();
  return { clientId: cfg.clientId, hasSecret: Boolean(cfg.clientSecret) };
});

ipcMain.handle('save-osu-api-config', (_event, { clientId, clientSecret }) => {
  const prev = loadApiConfig();
  const next = {
    clientId: (clientId || '').trim(),
    clientSecret: clientSecret ? clientSecret.trim() : prev.clientSecret
  };
  saveApiConfig(next);
  return { clientId: next.clientId, hasSecret: Boolean(next.clientSecret) };
});

ipcMain.handle('fetch-osu-profile', async (_event, username) => {
  const cfg = loadApiConfig();
  if (!cfg.clientId || !cfg.clientSecret) {
    return { ok: false, error: 'osu! API keys are not configured.' };
  }
  try {
    const tokenRes = await fetch('https://osu.ppy.sh/oauth/token', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        client_id: cfg.clientId,
        client_secret: cfg.clientSecret,
        grant_type: 'client_credentials',
        scope: 'public'
      })
    });
    if (!tokenRes.ok) return { ok: false, error: `Token HTTP ${tokenRes.status}` };
    const tokenJson = await tokenRes.json();

    const userRes = await fetch(`https://osu.ppy.sh/api/v2/users/${encodeURIComponent(username)}/osu`, {
      headers: { Authorization: `Bearer ${tokenJson.access_token}` }
    });
    if (!userRes.ok) return { ok: false, error: `User HTTP ${userRes.status}` };
    const u = await userRes.json();

    return {
      ok: true,
      profile: {
        username: u.username,
        avatarUrl: u.avatar_url,
        countryCode: u.country_code,
        globalRank: u.statistics?.global_rank ?? null,
        countryRank: u.statistics?.country_rank ?? null,
        pp: u.statistics?.pp ?? null
      }
    };
  } catch (err) {
    return { ok: false, error: err.message || String(err) };
  }
});

ipcMain.handle('render-slot', async (_event, { slot, force, skin }) => {
  const replayPath = selectedReplays[slot];
  if (!replayPath) return { ok: false, error: `No replay selected for Player ${slot}.` };
  return runDanserRender(slot, replayPath, skin, force);
});

ipcMain.handle('render-queue', async (_event, { force, skinA, skinB }) => {
  const resA = await runDanserRender('A', selectedReplays.A, skinA, force);
  if (!resA.ok) return { ok: false, error: resA.error, videoA: resA.videoPath || null, videoB: null };
  if (cancelRequested) return { ok: false, error: 'Render cancelled.', videoA: resA.videoPath, videoB: null };

  const resB = await runDanserRender('B', selectedReplays.B, skinB, force);
  if (!resB.ok) return { ok: false, error: resB.error, videoA: resA.videoPath, videoB: resB.videoPath || null };

  return { ok: true, videoA: resA.videoPath, videoB: resB.videoPath };
});

ipcMain.handle('cancel-render', () => {
  cancelRequested = true;
  if (activeChild && !activeChild.killed) {
    activeChild.kill();
  }
  return { ok: true };
});

app.whenReady().then(() => {
  ensureDirsAndTemplate();
  syncDanserDefaultJson(loadAppSettings());
  createWindow();
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') app.quit();
});