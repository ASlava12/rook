const ALLOWED_MODULE_KEYS = ['id', 'title', 'description', 'template', 'fields'];
const ALLOWED_FIELD_KEYS = ['key', 'label'];
const ID_PATTERN = /^[a-z][a-z0-9-]{0,47}$/;
const FIELD_KEY_PATTERN = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;
const PLACEHOLDER_PATTERN = /\{\{([^{}]*)\}\}/g;

function fail(message) {
  throw new Error('validateModule: ' + message);
}

function isPlainObject(value) {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function assertExactKeys(value, allowed, context) {
  const own = Object.keys(value);
  for (const name of own) {
    if (!allowed.includes(name)) fail(context + ' has unknown key "' + name + '"');
  }
  for (const name of allowed) {
    if (!Object.prototype.hasOwnProperty.call(value, name)) fail(context + ' is missing key "' + name + '"');
  }
}

function readText(value, name, min, max) {
  if (typeof value !== 'string') fail(name + ' must be a string');
  if (value.length < min || value.length > max) {
    fail(name + ' length must be between ' + min + ' and ' + max);
  }
  if (value.trim().length === 0) fail(name + ' must not be blank');
  if (/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/.test(value)) {
    fail(name + ' must not contain control characters');
  }
  return value;
}

export function validateModule(raw) {
  if (!isPlainObject(raw)) fail('module must be a plain object');
  const pipeline = Object.hasOwn(raw,'steps');
  assertExactKeys(raw, pipeline ? ['id','title','description','steps'] : ALLOWED_MODULE_KEYS, 'module');

  const id = readText(raw.id, 'id', 1, 48);
  if (!ID_PATTERN.test(id)) {
    fail('id must start with a lowercase ASCII letter and contain only lowercase letters, digits or dashes');
  }

  const title = readText(raw.title, 'title', 1, 48);
  const description = readText(raw.description, 'description', 1, 180);
  if (pipeline) {
    if (!Array.isArray(raw.steps) || !raw.steps.length || raw.steps.length > 8)
      fail('choose one to eight local steps');
    const steps = Array.from(raw.steps,step=>{
      if (!['lines','json','sort','lowercase','uppercase','json-array','extract-ids'].includes(step))
        fail('unsupported local step');
      return step;
    });
    return {id,title,description,steps};
  }
  const template = readText(raw.template, 'template', 1, 5000);

  if (!Array.isArray(raw.fields)) fail('fields must be an array');
  if (raw.fields.length < 1 || raw.fields.length > 6) fail('fields must contain between 1 and 6 entries');

  const fields = [];
  const declared = new Set();

  for (let i = 0; i < raw.fields.length; i += 1) {
    const entry = raw.fields[i];
    const context = 'fields[' + i + ']';
    if (!isPlainObject(entry)) fail(context + ' must be a plain object');
    assertExactKeys(entry, ALLOWED_FIELD_KEYS, context);

    const key = readText(entry.key, context + '.key', 1, 60);
    if (!FIELD_KEY_PATTERN.test(key)) {
      fail(context + '.key must be lower snake_case ASCII (letters, digits, single underscores)');
    }
    if (declared.has(key)) fail('duplicate field key "' + key + '"');
    declared.add(key);

    const label = readText(entry.label, context + '.label', 1, 60);
    fields.push({ key: key, label: label });
  }

  const used = new Set();
  const withoutPlaceholders = template.replace(PLACEHOLDER_PATTERN, function (match, inner) {
    if (inner.length === 0) fail('template contains an empty placeholder');
    if (inner !== inner.trim() || /\s/.test(inner)) {
      fail('placeholder "' + match + '" must not contain spaces');
    }
    if (!FIELD_KEY_PATTERN.test(inner)) {
      fail('placeholder "' + match + '" is not a valid field key');
    }
    if (!declared.has(inner)) fail('template references unknown placeholder "' + inner + '"');
    used.add(inner);
    return '';
  });

  if (/[{}]/.test(withoutPlaceholders)) {
    fail('template contains malformed or unbalanced braces; use {{key}} exactly');
  }

  for (const key of declared) {
    if (!used.has(key)) fail('field "' + key + '" is declared but never used in template');
  }

  return {
    id, title, description, template, fields
  };
}
