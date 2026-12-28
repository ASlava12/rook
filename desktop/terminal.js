const { send, on } = window.localShell;
const $ = (s) => document.querySelector(s);
const tabs = [],
  menu = $('#menu'),
  area = $('#console'),
  split = $('#split');
let current,
  serial = 0,
  shells,
  root,
  font = 14,
  light = false,
  frame,
  fallback,
  drag,
  dragged;
const mac = navigator.platform.includes('Mac');
const mod = mac ? '⌘' : 'Ctrl + ';
const keys = {
  new: mod + 'Shift T',
  close: mod + 'Shift W',
  maximized: mod + 'Shift Enter',
  ask: mod + 'Shift L',
  copy: mac ? '⌘C' : 'Ctrl Shift C',
  clear: mac ? '⌘K' : 'Ctrl Shift K',
};
const theme = () =>
  light
    ? { background: '#fafaf7', foreground: '#222822', cursor: '#356e55', selectionBackground: '#84b89566' }
    : { background: '#101113', foreground: '#e4e6df', cursor: '#90eab0', selectionBackground: '#84b89555' };
const persist = () =>
  send('tabs', {
    list: tabs.map((t) => ({ title: t.title, shell: t.shell, home: t.home, stopped: !t.running && !t.starting })),
    index: tabs.indexOf(current),
  });
const label = (t) => shells[t.shell] + '  ' + t.cwd;
function status() {
  if (!current) return;
  const t = current,
    term = t.term;
  $('#where').textContent = t.message || 'Connected · ' + label(t);
  $('#where').title = $('#where').textContent;
  $('#size').textContent = term.cols + ' × ' + term.rows;
  $('#retry').hidden = t.running || t.starting;
  $('#home').hidden = !t.error;
  $('#ask').hidden = $('#share').hidden = !term.hasSelection();
  for (const item of tabs) {
    item.button.className =
      'tab' +
      (item === t ? ' selected' : '') +
      (item.error ? ' error' : item.unread ? ' unread' : item.running || item.starting ? '' : ' off');
    item.name.textContent =
      (item.title || shells[item.shell] + '  ' + (item.cwd.split(/[\\/]/).filter(Boolean).at(-1) || item.cwd)) +
      (item.running || item.starting ? '' : ' · ' + item.message);
    item.name.title = label(item);
  }
}
function resize() {
  if (frame) return;
  // A hidden Chromium view may suspend animation frames entirely.
  function sync() {
    cancelAnimationFrame(frame);
    frame = null;
    clearTimeout(fallback);
    if (!current || !area.clientHeight) return;
    const { term, fit, running, id } = current;
    fit.fit();
    if (running) send('size', { id, cols: term.cols, rows: term.rows });
    status();
  }
  frame = requestAnimationFrame(sync);
  fallback = setTimeout(sync, 80);
}
new ResizeObserver(resize).observe(area);
function select(t, focus = true) {
  if (current) current.node.hidden = true;
  current = t;
  t.node.hidden = false;
  t.unread = false;
  status();
  resize();
  persist();
  t.button.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  if (focus) t.term.focus();
}
function launch(t) {
  t.starting = true;
  t.error = false;
  t.message = 'Starting…';
  send('start', { id: t.id, shell: t.shell, home: t.home });
}
function create({ title = '', shell = 0, stopped = false, home = false } = {}, activate = true) {
  const node = document.createElement('div');
  node.className = 'screen';
  node.hidden = true;
  area.append(node);
  const term = new Terminal({
    cursorBlink: true,
    fontSize: font,
    lineHeight: 1.25,
    scrollback: 10000,
    fontFamily: '"SF Mono","JetBrains Mono","Cascadia Mono","Fira Code",Menlo,Consolas,monospace',
    theme: theme(),
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(node);
  const button = document.createElement('div'),
    name = document.createElement('button'),
    close = document.createElement('button');
  button.draggable = true;
  name.className = 'label';
  close.textContent = '×';
  close.title = 'Close terminal · ' + keys.close;
  button.append(name, close);
  $('#tabs').append(button);
  const t = {
    node,
    term,
    fit,
    button,
    name,
    id: ++serial,
    title: typeof title === 'string' ? title.slice(0, 64) : '',
    shell: shells[shell] ? shell : 0,
    home: !!home,
    cwd: root,
    message: 'Stopped',
    running: false,
  };
  tabs.push(t);
  name.onclick = () => select(t);
  close.onclick = () => {
    select(t);
    command('close');
  };
  button.oncontextmenu = (e) => {
    e.preventDefault();
    select(t);
    showMenu(e);
  };
  button.ondragstart = (e) => {
    dragged = t;
    e.dataTransfer.setData('text/plain', 'terminal');
  };
  button.ondragover = (e) => {
    if (dragged) e.preventDefault();
  };
  button.ondragend = () => {
    dragged = null;
  };
  button.ondrop = (e) => {
    if (!dragged || dragged === t) return;
    e.preventDefault();
    const index = tabs.indexOf(t);
    tabs.splice(tabs.indexOf(dragged), 1);
    tabs.splice(index, 0, dragged);
    $('#tabs').replaceChildren(...tabs.map((x) => x.button));
    persist();
  };
  node.oncontextmenu = (e) => {
    e.preventDefault();
    showMenu(e);
  };
  term.onSelectionChange(() => {
    if (t === current) status();
  });
  term.onData((data) => {
    if (!t.running || current !== t) return;
    for (let i = 0; i < data.length; i += 32768) send('input', { id: t.id, text: data.slice(i, i + 32768) });
  });
  if (!stopped) launch(t);
  if (activate) select(t);
}
on('init', (data) => {
  shells = data.shells;
  root = data.cwd;
  font = data.font;
  $('#shells').add(new Option('New with shell…', ''));
  shells.forEach((s, i) => $('#shells').add(new Option(s, String(i))));
  for (const t of data.list.length ? data.list : [{}]) create(t || {}, false);
  select(tabs[data.index] || tabs[0], data.focus);
});
on('preview', (mode) => {
  document.body.dataset.preview = mode || '';
});
on('layout', (data) => {
  const body = document.body;
  if (body.dataset.mode !== data.mode) {
    body.dataset.mode = data.mode;
    body.classList.remove('show');
    void body.offsetWidth;
    body.classList.add('show');
    split.setAttribute('aria-orientation', data.mode === 'right' ? 'vertical' : 'horizontal');
    $('[data-cmd=maximized]').textContent = data.mode === 'maximized' ? '❐' : '□';
  }
  for (const b of document.querySelectorAll('header [data-cmd]'))
    b.classList.toggle('active', b.dataset.cmd === data.mode);
  if (light !== data.light || font !== data.font) {
    light = data.light;
    font = data.font;
    body.classList.toggle('light', light);
    for (const t of tabs) {
      t.term.options.theme = theme();
      t.term.options.fontSize = font;
    }
    resize();
  }
});
for (const event of ['started', 'output', 'stopped', 'ended', 'paste'])
  on(event, (data) => {
    const t = tabs.find((x) => x.id === data.id);
    if (!t) return;
    if (event === 'output') {
      if (t !== current && !t.unread) {
        t.unread = true;
        status();
      }
      t.term.write(data.data, () =>
        send('ack', { id: t.id, length: data.data.length, generation: data.generation }),
      );
      return;
    }
    if (event === 'paste') {
      if (t === current) t.term.paste(data.text);
      return;
    }
    t.starting = false;
    t.running = event === 'started';
    t.message = data.message || '';
    t.error = data.error;
    if (t.running) {
      t.cwd = data.cwd;
      send('size', { id: t.id, cols: t.term.cols, rows: t.term.rows });
      resize();
    }
    if (event === 'ended') {
      if (data.then === 'close') {
        const index = tabs.indexOf(t);
        tabs.splice(index, 1);
        t.term.dispose();
        t.node.remove();
        t.button.remove();
        if (tabs.length) select(tabs[Math.min(index, tabs.length - 1)]);
        else {
          current = null;
          persist();
        }
        return;
      }
      t.message = 'Stopped';
      if (data.then === 'restart') {
        t.home = data.home || t.home;
        t.term.reset();
        launch(t);
      }
    }
    status();
    persist();
  });
function showMenu(e) {
  menu.hidden = false;
  menu.style.left = e ? Math.max(4, Math.min(innerWidth - menu.offsetWidth - 5, e.clientX)) + 'px' : '';
  menu.style.top = e ? Math.max(4, Math.min(innerHeight - menu.offsetHeight - 5, e.clientY)) + 'px' : '';
  menu.querySelector('[data-cmd=ask]').disabled = !current.term.hasSelection();
}
function command(cmd) {
  const t = current;
  if (!t) return;
  const { term, id } = t,
    selected = term.getSelection();
  if (cmd === 'more') {
    if (menu.hidden) return showMenu();
    menu.hidden = true;
    return;
  }
  menu.hidden = true;
  if (cmd === 'new') return create();
  if (cmd === 'duplicate') return create({ shell: t.shell, home: t.home });
  if (cmd === 'next' || cmd === 'prev')
    return select(tabs[(tabs.indexOf(t) + (cmd === 'next' ? 1 : -1) + tabs.length) % tabs.length]);
  if (cmd === 'rename') {
    const d = $('#rename'),
      input = d.querySelector('input');
    input.value = t.title || label(t);
    d.returnValue = '';
    d.onclose = () => {
      if (d.returnValue === 'save') {
        t.title = input.value.trim().slice(0, 64);
        status();
        persist();
      }
      term.focus();
    };
    d.showModal();
    input.select();
    return;
  }
  if (cmd === 'ask') {
    if (selected.length > 12000) return alert('Select at most 12,000 characters.');
    if (selected.trim()) send('ask', { id, shell: shells[t.shell], cwd: t.cwd, content: selected });
    return;
  }
  if (cmd === 'all') term.selectAll();
  if (cmd === 'clear') term.clear();
  if (cmd === 'copy' && selected) send('copy', selected);
  if (cmd === 'paste') send('paste', { id });
  if (['close', 'restart', 'stop', 'home'].includes(cmd))
    return send('end', { id, then: cmd === 'home' ? 'restart' : cmd, home: cmd === 'home' });
  if (['right', 'bottom', 'maximized', 'auto'].includes(cmd)) send('place', cmd);
  if (cmd === 'hide' || cmd === 'reset') send(cmd);
  if (cmd === 'larger' || cmd === 'smaller') send('font', cmd === 'larger' ? 1 : -1);
  term.focus();
}
on('command', command);
for (const [cmd, text] of Object.entries({
  new: 'New terminal',
  duplicate: 'Duplicate terminal',
  rename: 'Rename terminal',
  ask: 'Ask Rook ↗',
  clear: 'Clear terminal',
  copy: 'Copy selection',
  all: 'Select all',
  right: 'Move to right',
  bottom: 'Move to bottom',
  auto: 'Auto dock',
  reset: 'Reset panel size',
  larger: 'Larger font',
  smaller: 'Smaller font',
  restart: 'Restart shell',
  stop: 'Stop shell',
  close: 'Close terminal',
})) {
  if (['ask', 'right', 'restart'].includes(cmd)) menu.append(document.createElement('hr'));
  const b = document.createElement('button');
  b.textContent = text;
  b.dataset.cmd = cmd;
  b.title = text;
  menu.append(b);
}
for (const b of document.querySelectorAll('[data-cmd]')) {
  if (keys[b.dataset.cmd]) b.title += ' · ' + keys[b.dataset.cmd];
  b.onmousedown = (e) => e.preventDefault();
  b.onclick = () => command(b.dataset.cmd);
}
$('#shells').onchange = (e) => {
  menu.hidden = true;
  create({ shell: Number(e.target.value) });
  e.target.value = '';
};
$('#tabs').onwheel = (e) => {
  $('#tabs').scrollLeft += e.deltaY;
};
document.addEventListener('pointerdown', (e) => {
  if (!menu.contains(e.target) && e.target.dataset.cmd !== 'more') menu.hidden = true;
});
function finish(cancel) {
  if (!drag) return;
  if (drag.frame) {
    cancelAnimationFrame(drag.frame);
    if (!cancel) send('move');
  }
  const { node, id } = drag;
  drag = null;
  node.classList.remove('drag');
  if (node.hasPointerCapture(id)) node.releasePointerCapture(id);
  send(cancel ? 'cancel' : 'drop');
}
for (const node of [split, $('#grip')]) {
  node.onpointerdown = (e) => {
    if (e.button) return;
    e.preventDefault();
    drag = { node, id: e.pointerId, x: e.screenX, y: e.screenY };
    node.setPointerCapture(e.pointerId);
    node.classList.add('drag');
  };
  node.onpointermove = (e) => {
    if (!drag || drag.node !== node) return;
    if (!drag.started) {
      if (Math.hypot(e.screenX - drag.x, e.screenY - drag.y) < 3) return;
      drag.started = true;
      send('drag', node === split ? 'split' : 'move');
    }
    if (!drag.frame)
      drag.frame = requestAnimationFrame(() => {
        if (drag) {
          drag.frame = null;
          send('move');
        }
      });
  };
  node.onpointerup = () => finish(false);
  node.onpointercancel = () => finish(true);
}
split.ondblclick = () => send('reset');
split.onkeydown = (e) => {
  if (e.key.startsWith('Arrow')) {
    e.preventDefault();
    send('adjust', ['ArrowLeft', 'ArrowUp'].includes(e.key) ? 0.025 : -0.025);
  }
};
window.addEventListener('blur', () => {
  document.body.dataset.preview = '';
  finish(true);
});
window.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    menu.hidden = true;
    finish(true);
  }
});
