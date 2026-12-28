const { ipcRenderer, contextBridge } = require('electron');
contextBridge.exposeInMainWorld('rookDesktop', {
  dictate: () => ipcRenderer.invoke('dictate'),
  sleepSettings: () => ipcRenderer.send('show-settings','memory'),
  settings: () => ipcRenderer.send('show-settings'),
  devices: () => ipcRenderer.send('show-devices'),
  toggle: () => ipcRenderer.send('dock-toggle'),
  restoreDock: () => ipcRenderer.send('dock-restore'),
  context: (data) => ipcRenderer.send('dock-context', data),
  onSelection: (fn) => ipcRenderer.on('terminal-selection', (_, data) => fn(data)),
});
ipcRenderer.on('settings-closed', () => document.querySelector('.sleep-panel')?.dispatchEvent(new Event('settings-closed')));
window.addEventListener('DOMContentLoaded', () => {
  window.addEventListener('keydown', event => {
    if ((event.metaKey || event.ctrlKey) && event.key === ',' && !event.altKey && !event.shiftKey) {
      event.preventDefault();
      ipcRenderer.send('show-settings');
    }
  });
  const view = document.querySelector('#view'),
    root = document.documentElement;
  let previous;
  function update() {
    const { left, top } = view.getBoundingClientRect();
    const light = getComputedStyle(root).getPropertyValue('--bg').trim() === '#f7f6f2';
    const blocked = !!document.querySelector('dialog[open],body.sidebar-open');
    const data = { left, top, light, blocked };
    if (previous !== JSON.stringify(data)) ipcRenderer.send('dock-bounds', data);
    previous = JSON.stringify(data);
  }
  new ResizeObserver(update).observe(view);
  new MutationObserver(update).observe(root, {
    attributes: true,
    subtree: true,
    attributeFilter: ['open', 'data-theme', 'class'],
  });
  update();
  ipcRenderer.on('dock-layout', (_, { dx, dy, mode }) => {
    root.style.setProperty('--dock-width', dx + 'px');
    root.style.setProperty('--dock-height', dy + 'px');
    view.dataset.dock = mode;
    document.querySelector('#local-terminal')?.setAttribute('aria-pressed', String(mode !== 'hidden'));
  });
  ipcRenderer.on('preview', (_, mode) => {
    view.dataset.preview = mode || '';
  });
  ipcRenderer.on('dock-command', (_, cmd) => {
    if (cmd === 'sidebar') document.querySelector('#sidebar-toggle')?.click();
    else document.querySelector('#chat-input')?.focus();
  });
});
