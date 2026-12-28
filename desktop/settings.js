'use strict';
const $ = selector => document.querySelector(selector);
const element = (tag,text) => {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  return node;
};
const changes = new Map(), editor = $('textarea');
const autoFields = new Map();
let model, raw = false, original = '', section = window.settingsAPI.section || 'agent', busy = false;
const key = field => JSON.stringify(field.path);
const nameOf = field => field.path.join('.');
const valueOf = field => changes.has(key(field)) ? changes.get(key(field)).value : field.value;
const modified = () => raw ? editor.value !== original : changes.size > 0;
function status(message, error = false) {
  $('#status').textContent = message;
  $('#status').classList.toggle('error',error);
}
function controls() {
  const dirty = modified();
  $('#save').disabled = busy || !dirty;
  $('#reload').disabled = busy;
  $('#advanced').disabled = busy || dirty || !model;
  $('#advanced').title = dirty ? 'Save or reload before switching editors' : '';
  $('main').inert = editor.disabled = busy;
  window.settingsAPI.dirty(dirty);
}
function change(field,value) {
  if (value !== null && !field.secret && String(field.value) === value) changes.delete(key(field));
  else changes.set(key(field),{path:field.path,value});
  controls();
  status(modified() ? changes.size + ' unsaved changes' : 'No pending changes');
}
function row(field) {
  const article = element('article'), path = nameOf(field);
  const labels = {'memory.sleep_mode':'Automatic sleep','memory.sleep_model':'Sleep model','memory.sleep_days':'Review after (days)'};
  const title = element('strong',labels[path] || path);
  title.title = (labels[path] ? path + ' · ' : '') + (field.explicit ? 'Saved in config.toml' : 'Default');
  article.append(title);
  const auto = autoFields.get(path);
  const value = valueOf(field);
  const reset = changes.get(key(field))?.value === null;
  let choices = field.choices;
  if (path === 'memory.sleep_model') {
    const aliases = model.fields.filter(f=>f.path[0]==='models' && f.path.length>2).map(f=>f.path[1]);
    if (aliases.length) choices = ['',...aliases];
  }
  const input = element(choices.length ? 'select' : 'input');
  input.setAttribute('aria-label',path);
  if (choices.length) {
    for (const choice of new Set([...choices,value])) {
      const label = path === 'memory.sleep_mode' ? {never:'Never',idle:'When idle',always:'Always'}[choice]
        : path === 'memory.sleep_model' && !choice ? 'Use chat model' : choice;
      if (choice != null) input.add(new Option(label || 'Default',choice));
    }
  } else {
    input.type = field.secret ? 'password' : field.kind === 'boolean' ? 'checkbox'
      : field.kind === 'string' ? 'text' : 'number';
    input.autocomplete = 'off';
    if (path === 'memory.sleep_model') input.placeholder = 'Use chat model';
    if (field.secret) input.placeholder = field.explicit ? '••••••••' : 'Unset';
    if (field.kind === 'number') input.step = 'any';
  }
  if (input.type === 'checkbox') input.checked = String(value) === 'true';
  else input.value = value ?? '';
  input.oninput = () => change(field,input.type === 'checkbox' ? String(input.checked) : input.value);
  article.append(input);
  input.disabled = reset;
  if (auto) {
    const label = element('label'), toggle = element('input');
    toggle.type = 'checkbox';
    toggle.checked = String(valueOf(auto)) === 'true';
    toggle.setAttribute('aria-label','Auto ' + path);
    input.disabled ||= toggle.checked;
    toggle.onchange = () => {
      input.disabled = toggle.checked || reset;
      change(auto,String(toggle.checked));
      if (!input.disabled) input.focus();
    };
    label.append(toggle,'Auto');
    article.append(label);
  }
  if (field.explicit && field.path.length > 1 && !field.path.some(k => /^\d+$/.test(k))) {
    const button = element('button',reset ? 'Undo reset' : 'Reset');
    button.onclick = () => {
      if (reset) { changes.delete(key(field)); controls(); status('Reset cancelled'); }
      else change(field,null);
      article.replaceWith(row(field));
    };
    article.append(button);
  }
  article.append(element('p',reset ? 'Will reset on save' : [field.help,auto?.help].filter(Boolean).join(' ')));
  return article;
}
function render() {
  if (!model) return;
  const search = $('#search').value.trim().toLowerCase();
  const nav = $('nav'), panel = $('#fields');
  nav.replaceChildren();
  panel.replaceChildren();
  const groups = new Set(model.fields.map(field => field.path[0]));
  for (const group of groups) {
    const button = element('button',group.replaceAll('_',' '));
    if (!search && group === section) button.className = 'active';
    button.onclick = () => { section = group; $('#search').value = ''; render(); panel.scrollTop = 0; };
    nav.append(button);
  }
  const visible = model.fields.filter(field => {
    if ([...autoFields.values()].includes(field)) return false;
    const auto = autoFields.get(nameOf(field));
    return search ? [nameOf(field),field.help,auto && 'auto '+auto.help].join(' ').toLowerCase().includes(search)
      : field.path[0] === section;
  });
  visible.sort((a,b) => Number(autoFields.has(nameOf(b))) - Number(autoFields.has(nameOf(a))));
  if (!search && section === 'memory') {
    const order = ['memory.sleep_mode','memory.sleep_model','memory.sleep_days'];
    const rank = field => (order.indexOf(nameOf(field))+1) || 4;
    visible.sort((a,b)=>rank(a)-rank(b));
    nav.querySelector('.active')?.scrollIntoView({block:'nearest'});
  }
  for (const field of visible) panel.append(row(field));
  if (!visible.length) panel.append(element('p','No matching fields. Use Edit config.toml for custom entries.'));
}
async function load(save = false, reveal = raw) {
  if (busy) return;
  busy = true;
  controls();
  status(save ? 'Saving…' : 'Loading…');
  try {
    const draft = {reveal};
    if (save) {
      draft.revision = model.revision;
      if (raw) draft.toml = editor.value;
      else draft.changes = [...changes.values()];
    }
    const result = await window.settingsAPI.form(draft);
    if (result.error) throw Error(result.error);
    changes.clear();
    raw = reveal;
    $('main').hidden = $('#search').hidden = raw;
    $('#raw').hidden = !raw;
    $('#advanced').textContent = raw ? 'Back to fields' : 'Edit config.toml';
    original = editor.value = result.toml ?? '';
    if (raw) model.revision = result.revision;
    else {
      model = result;
      autoFields.clear();
      for (const field of model.fields) {
        if (['agent.auto_max_steps','agent.auto_max_output_tokens'].includes(nameOf(field)))
          autoFields.set(nameOf(field).replace('.auto_','.'),field);
      }
      $('#file').textContent = model.file;
      render();
    }
    status(save ? 'Saved. New requests use updated limits.' : 'Local settings');
  } catch (error) { status(error.message,true); }
  finally { busy = false; controls(); }
}
$('#close-settings').onclick = () => window.settingsAPI.close();
document.addEventListener('keydown', event => {
  if (event.defaultPrevented || event.isComposing || event.repeat) return;
  if (event.key === 'Escape' || ((event.metaKey || event.ctrlKey) && event.code === 'KeyW')) {
    event.preventDefault();
    window.settingsAPI.close();
  }
});
$('#search').oninput = () => { render(); $('#fields').scrollTop = 0; };
$('#advanced').onclick = () => {
  if (raw || confirm('Show the full local config file? This may reveal credentials.')) load(false,!raw);
};
editor.oninput = () => { controls(); status(modified() ? 'Unsaved changes' : 'No pending changes'); };
$('#save').onclick = () => load(true);
$('#reload').onclick = () => { if (!modified() || confirm('Discard changes and reload?')) load(); };
load();
