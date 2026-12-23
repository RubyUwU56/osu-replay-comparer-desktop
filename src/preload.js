const { contextBridge, ipcRenderer } = require('electron');

const replayApi = {
  getDanserStatus: () => ipcRenderer.invoke('get-danser-status'),
  pickFolder: (key = 'osuBaseDir') => ipcRenderer.invoke('pick-folder', key),
  listSkins: () => ipcRenderer.invoke('list-skins'),
  pickAndParse: (slot) => ipcRenderer.invoke('pick-and-parse', slot),
  pickAvatar: (slot) => ipcRenderer.invoke('pick-avatar', slot),
  getOsuApiConfig: () => ipcRenderer.invoke('get-osu-api-config'),
  saveOsuApiConfig: (cfg) => ipcRenderer.invoke('save-osu-api-config', cfg),
  fetchOsuProfile: (username) => ipcRenderer.invoke('fetch-osu-profile', username),
  renderSlot: (slot, force = false, skin = 'default') =>
    ipcRenderer.invoke('render-slot', { slot, force, skin }),
  renderQueue: (force = false, skinA = 'default', skinB = 'default') =>
    ipcRenderer.invoke('render-queue', { force, skinA, skinB }),
  cancelRender: () => ipcRenderer.invoke('cancel-render'),
  onDanserProgress: (callback) => {
    const listener = (_event, payload) => callback(payload);
    ipcRenderer.on('danser-progress', listener);
    return () => ipcRenderer.removeListener('danser-progress', listener);
  }
};

contextBridge.exposeInMainWorld('replayApi', replayApi);
contextBridge.exposeInMainWorld('api', replayApi);