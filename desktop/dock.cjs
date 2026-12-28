const { app, ipcMain, WebContentsView, dialog, screen, clipboard } = require('electron');
const { join, basename, isAbsolute } = require('node:path');
const fs = require('node:fs');
const { spawn } = require('node:child_process');
const { pathToFileURL } = require('node:url');
const clamp = (n, min, max) => Math.max(min, Math.min(n, max));

// The web chat can change layout and select a conversation. Only the local,
// sandboxed terminal renderer owns PTY handles and can supply input.
module.exports = function dock({ win, chat, url, cwd, settings, lock, localFile, mainFrame }) {
  const localURL = pathToFileURL(localFile).href;
  const file = join(app.getPath('userData'), 'terminal-layout.json');
  const windows = process.platform === 'win32';
  const shells = [
    ...new Set(
      (windows
        ? [
            join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe'),
            process.env.ComSpec,
          ]
        : [process.env.SHELL, '/bin/zsh', '/bin/bash', '/bin/sh']
      ).filter((s) => s && isAbsolute(s) && fs.existsSync(s)),
    ),
  ];
  const bridgeName = windows ? 'rook-rterm.exe' : 'rook-rterm';
  const bridge = app.isPackaged
    ? join(process.resourcesPath, 'bin', bridgeName)
    : process.env.ROOK_RTERM || join(__dirname, 'rterm', 'target', 'release', bridgeName);
  let prefs = {};
  try {
    prefs = JSON.parse(fs.readFileSync(file, 'utf8')) || {};
  } catch {}
  const layouts = new Map(
    Array.isArray(prefs.tabs)
      ? prefs.tabs.filter(
          (x) =>
            Array.isArray(x) &&
            typeof x[0] === 'string' &&
            Array.isArray(x[1]?.list) &&
            x[1].list.length > 0 &&
            x[1].list.every((t) => t && Number.isInteger(t.shell)),
        )
      : [],
  );
  const groups = new Map();
  let generation = 0,
    current,
    active = false,
    blocked = false,
    timer,
    right,
    mode,
    drag;
  let left = 0,
    top = 62,
    light = false;
  let placement = ['auto', 'right', 'bottom'].includes(prefs.placement) ? prefs.placement : 'auto';
  let width = clamp(Number(prefs.width) || 0.45, 0.1, 0.9),
    height = clamp(Number(prefs.height) || 0.35, 0.1, 0.9);
  let font = clamp(Number(prefs.font) || 14, 10, 26);
  function save() {
    clearTimeout(timer);
    try {
      fs.writeFileSync(
        file + '.tmp',
        JSON.stringify({ placement, width, height, font, tabs: [...layouts].slice(-150) }),
        { mode: 0o600 },
      );
      fs.renameSync(file + '.tmp', file);
    } catch (e) {
      console.warn('Terminal preferences:', e.message);
    }
  }
  function remember(g) {
    layouts.delete(g.key);
    if (g.list.length) layouts.set(g.key, { list: g.list, index: g.index, visible: g.visible, max: g.max });
    clearTimeout(timer);
    timer = setTimeout(save, 300);
  }
  function geometry() {
    const z = chat.getZoomFactor(),
      [w, h] = win.getContentSize();
    const x = Math.round(left * z),
      y = Math.round(top * z);
    return { z, w, h, x, y, W: w - x, H: h - y };
  }
  function fit() {
    if (win.isDestroyed()) return;
    const { z, w, h, x, y, W, H } = geometry();
    const g = current;
    right = w / z >= (right === true ? 1256 : 1280);
    const show = !!(active && g?.visible && g.view && W > 0 && H > 0);
    mode = !show
      ? 'hidden'
      : g.max
        ? 'maximized'
        : (placement === 'right' || (placement === 'auto' && right)) && W >= 840 * z
          ? 'right'
          : 'bottom';
    const dx = mode === 'right' ? Math.round(clamp(W * width, 360 * z, W - 480 * z)) : 0;
    const dy = mode === 'bottom' ? Math.round(clamp(H * height, 160 * z, H - 280 * z)) : 0;
    if (g?.view) {
      if (show) {
        g.view.setBounds({ x: dx ? w - dx : x, y: dy ? h - dy : y, width: dx || W, height: dy || H });
        g.view.webContents.send('layout', { mode, font, light, placement });
      }
      g.view.setVisible(show && !blocked);
    }
    chat.send('dock-layout', { dx: dx / z, dy: dy / z, mode });
  }
  function stop(g, id) {
    const child = g.children.get(id);
    g.children.delete(id);
    child?.stdin.end();
  }
  function destroy(g) {
    for (const id of g.children.keys()) stop(g, id);
    if (g.view) {
      const view = g.view;
      g.view = null;
      if (!win.isDestroyed()) win.contentView.removeChildView(view);
      view.webContents.close();
    }
  }
  function open(g, focus) {
    if (!g.view) {
      const view = (g.view = new WebContentsView({ webPreferences: settings('pty') }));
      const owner = view.webContents;
      lock(owner);
      win.contentView.addChildView(view);
      owner.once('render-process-gone', () => {
        if (g.view !== view) return;
        destroy(g);
        g.visible = false;
        fit();
      });
      owner.once('did-finish-load', () => {
        if (g.view !== view) return;
        owner.send('init', {
          list: g.list,
          index: g.index,
          shells: shells.map((s) => basename(s)),
          cwd: g.cwd,
          font,
          focus: focus && g === current,
        });
        fit();
      });
      owner.loadFile(localFile);
      shortcuts(owner, g);
    }
    fit();
    if (focus && !blocked) {
      g.view.webContents.focus();
      g.view.webContents.send('command', 'focus');
    }
  }
  function toggle() {
    if (!active || !current || blocked) return;
    current.visible = !current.visible;
    remember(current);
    if (current.visible) open(current, true);
    else {
      fit();
      chat.focus();
      chat.send('dock-command', 'focus');
    }
  }
  function fromChat(event) {
    return mainFrame(event, chat) && new URL(chat.getURL()).origin === url;
  }
  function context(event, data) {
    if (!fromChat(event) || !data) return;
    const { workspace, session, adopt } = data;
    if (
      typeof workspace !== 'string' ||
      workspace.length > 4096 ||
      typeof session !== 'string' ||
      session.length > 128
    )
      return;
    active = data.active === true;
    const root = workspace || cwd;
    const key = JSON.stringify([root, session]);
    if (adopt && session && current?.key === JSON.stringify([root, '']) && !groups.has(key) && !layouts.has(key)) {
      groups.delete(current.key);
      layouts.delete(current.key);
      current.key = key;
      groups.set(key, current);
      remember(current);
    }
    if (current?.key !== key) {
      current?.view?.setVisible(false);
      drag = null;
      const saved = layouts.get(key);
      if (!groups.has(key))
        groups.set(key, {
          key,
          cwd: root,
          children: new Map(),
          list: saved?.list || [],
          index: saved?.index || 0,
          visible: saved?.visible === true,
          max: saved?.max === true,
        });
      current = groups.get(key);
    }
    if (active && current.visible && !current.view) open(current, false);
    else fit();
  }
  function bounds(event, data) {
    if (!fromChat(event) || !Number.isFinite(data?.left) || !Number.isFinite(data.top)) return;
    left = Math.max(0, data.left);
    top = Math.max(0, data.top);
    light = data.light;
    blocked = data.blocked;
    fit();
  }
  const toggleEvent = (e) => {
    if (fromChat(e)) toggle();
  };
  function start(g, id, index, home) {
    const owner = g.view.webContents;
    const file = shells[index];
    const dir = home ? app.getPath('home') : g.cwd;
    const fail = (message) => owner.send('stopped', { id, message, error: true });
    try {
      if (!file) return fail('Shell unavailable. Choose a shell.');
      if (!isAbsolute(dir) || !fs.statSync(dir, { throwIfNoEntry: false })?.isDirectory())
        return fail('Folder unavailable. Try home.');
      const args = windows && /powershell/i.test(file) ? ['-NoLogo', '-NoProfile'] : [];
      const child = spawn(bridge, [file, ...args], { cwd: dir, windowsHide: true, stdio: 'pipe' });
      g.children.set(id, child);
      const live = () => g.children.get(id) === child;
      child.once('spawn', () => {
        if (live()) owner.send('started', { id, cwd: dir });
      });
      child.stdin.on('error', () => {});
      child.pending = 0;
      child.generation = ++generation;
      for (const stream of [child.stdout, child.stderr]) {
        stream.setEncoding('utf8');
        stream.on('data', (data) => {
          if (!live()) return;
          owner.send('output', { id, data, generation: child.generation });
          child.pending += data.length;
          if (child.pending > 262144) child.stdout.pause();
        });
      }
      child.once('error', (e) => {
        if (live()) {
          stop(g, id);
          fail(e.message);
        }
      });
      child.once('close', (code) => {
        if (!live()) return;
        g.children.delete(id);
        owner.send('stopped', { id, message: 'Exited (' + code + ')', error: code !== 0 });
      });
    } catch (e) {
      fail(e.message);
    }
  }
  function place(next) {
    const g = current;
    g.max = next === 'maximized' && !g.max;
    if (['right', 'bottom', 'auto'].includes(next)) placement = next;
    remember(g);
    fit();
  }
  function pointer(action, arg) {
    const { W, H, x, y, w, h } = geometry();
    const { x: sx, y: sy } = win.getContentBounds();
    const p = screen.getCursorScreenPoint(),
      px = p.x - sx,
      py = p.y - sy;
    if (action === 'drag') {
      drag = arg;
      return;
    }
    if (action === 'cancel' || action === 'drop') {
      const target =
        drag === 'move' && px >= x && px < w && py >= y && py < h
          ? py > h - H * 0.28
            ? 'bottom'
            : px > w - W * 0.35
              ? 'right'
              : 'maximized'
          : null;
      drag = null;
      chat.send('preview', null);
      current.view?.webContents.send('preview', null);
      if (action === 'drop' && target && !(target === 'maximized' && current.max)) place(target);
      return;
    }
    if (drag === 'move') {
      const preview =
        px < x || px > w || py < y || py > h
          ? null
          : py > h - H * 0.28
            ? 'bottom'
            : px > w - W * 0.35
              ? 'right'
              : 'maximized';
      chat.send('preview', preview);
      current.view.webContents.send('preview', preview);
      return;
    }
    if (action === 'reset') {
      if (mode === 'bottom') height = 0.35;
      else width = 0.45;
    } else if (mode === 'right') width = clamp(action === 'adjust' ? width + arg : (w - px) / W, 0.1, 0.9);
    else if (mode === 'bottom') height = clamp(action === 'adjust' ? height + arg : (h - py) / H, 0.1, 0.9);
    remember(current);
    fit();
  }
  async function local(event, action, arg = {}) {
    const g = [...groups.values()].find((v) => v.view?.webContents === event.sender);
    const owner = g?.view?.webContents;
    if (!mainFrame(event, owner) || owner.getURL() !== localURL) return;
    const id = arg?.id,
      child = g.children.get(id);
    if (action === 'ack' && child && arg.generation === child.generation) {
      child.pending -= arg.length;
      if (child.pending < 131072) child.stdout.resume();
      return;
    }
    if (action === 'tabs') {
      g.list = arg.list;
      g.index = arg.index;
      remember(g);
      if (!g.list.length) {
        g.visible = false;
        g.max = false;
        destroy(g);
        if (g === current) {
          fit();
          chat.focus();
          chat.send('dock-command', 'focus');
        }
      }
      return;
    }
    if (action === 'size' && [arg.cols, arg.rows].every((n) => Number.isInteger(n) && n > 0 && n <= 1000)) {
      child?.stdin.write(JSON.stringify({ cols: arg.cols, rows: arg.rows }) + '\n');
      return;
    }
    if (action === 'start' && !child && Number.isSafeInteger(id)) return start(g, id, arg.shell, arg.home);
    if (g !== current || blocked || mode === 'hidden') return;
    if (action === 'input' && typeof arg.text === 'string' && arg.text.length <= 65536)
      child?.stdin.write(JSON.stringify({ input: arg.text }) + '\n');
    if (action === 'copy' && typeof arg === 'string') clipboard.writeText(arg);
    if (action === 'paste') owner.send('paste', { id, text: clipboard.readText() });
    if (action === 'ask' && typeof arg.content === 'string' && arg.content.trim() && arg.content.length <= 12000) {
      if (g.max) place('maximized');
      chat.send('terminal-selection', { key: g.key, ...arg });
      chat.focus();
    }
    if (action === 'hide') toggle();
    if (action === 'place') place(arg);
    if (action === 'font') {
      font = clamp(font + arg, 10, 26);
      remember(g);
      fit();
    }
    if (['drag', 'drop', 'cancel', 'adjust', 'reset'].includes(action) || (action === 'move' && drag))
      pointer(action, arg);
    if (action === 'end') {
      if (child) {
        const { response } = await dialog.showMessageBox(win, {
          type: 'warning',
          message: 'A process is still running in this terminal. Closing it will terminate the process.',
          buttons: [
            'Cancel',
            arg.then === 'close' ? 'Terminate and close' : arg.then === 'restart' ? 'Restart shell' : 'Stop shell',
          ],
          defaultId: 0,
          cancelId: 0,
        });
        if (!response || g !== current || g.children.get(id) !== child) return;
        stop(g, id);
      }
      owner.send('ended', arg);
    }
  }
  function shortcuts(contents, group) {
    contents.on('before-input-event', (event, k) => {
      if (k.type !== 'keyDown' || k.isComposing || blocked || !active || (group && group !== current)) return;
      const mac = process.platform === 'darwin',
        mod = mac ? k.meta : k.control;
      let cmd;
      if (k.control && k.code === 'Backquote') cmd = 'toggle';
      if (mod && k.code === 'KeyJ' && (mac || k.alt)) cmd = 'focus';
      if (mod && !k.shift && k.code === 'KeyB' && (mac || !group)) cmd = 'sidebar';
      if (mod && k.shift) cmd = { KeyT: 'new', KeyW: 'close', Enter: 'maximized', KeyL: 'ask' }[k.code] || cmd;
      if (mod && (mac ? k.shift : true))
        cmd =
          (mac ? { BracketRight: 'next', BracketLeft: 'prev' } : { PageDown: 'next', PageUp: 'prev' })[k.code] ||
          cmd;
      if (group && mod && (mac || k.shift)) cmd = { KeyC: 'copy', KeyV: 'paste', KeyK: 'clear' }[k.code] || cmd;
      if (!cmd) return;
      event.preventDefault();
      if (k.isAutoRepeat) return;
      if (cmd === 'sidebar') return chat.send('dock-command', 'sidebar');
      if (cmd === 'toggle') return toggle();
      if (cmd === 'focus' && group) {
        if (current.max) place('maximized');
        chat.focus();
        return chat.send('dock-command', 'focus');
      }
      if (mode === 'hidden') {
        if (!['new', 'focus', 'maximized'].includes(cmd)) return;
        const existing = current?.list.length;
        toggle();
        if (!existing && cmd === 'new') return;
      }
      if (cmd === 'maximized') return place(cmd);
      current?.view?.webContents.focus();
      current?.view?.webContents.send('command', cmd);
    });
  }
  shortcuts(chat);
  win.on('resize', fit);
  win.on('blur', () => {
    drag = null;
    if (!chat.isDestroyed()) chat.send('preview', null);
  });
  const handlers = {
    'dock-toggle': toggleEvent,
    'dock-restore': (event) => {
      if (fromChat(event) && mode === 'maximized' && current?.max) place('maximized');
    },
    'dock-bounds': bounds,
    'dock-context': context,
    'local-pty': local,
  };
  for (const [name, fn] of Object.entries(handlers)) ipcMain.on(name, fn);
  return () => {
    save();
    for (const g of groups.values()) destroy(g);
    for (const [name, fn] of Object.entries(handlers)) ipcMain.off(name, fn);
  };
};
