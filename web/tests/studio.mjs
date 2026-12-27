import test from 'node:test';
import assert from 'node:assert/strict';
import { validateModule } from '../dist/module-schema.js';
import { expandWorkflow, workflows, transform, runSteps } from '../dist/studio.js';

const mod = (o = {}) => ({ id: 'brief', title: 'Title', description: 'Desc', template: 'Topic: {{topic}}', fields: [{ key: 'topic', label: 'Topic' }], ...o });
const many = (n) => ({ fields: Array.from({ length: n }, (_, i) => ({ key: 'k' + i, label: 'L' + i })), template: Array.from({ length: n }, (_, i) => `{{k${i}}}`).join(' ') });

test('validateModule returns fresh checked data', () => {
  const input = mod(), out = validateModule(input);
  assert.deepEqual(out, input);
  assert.notEqual(out, input);
  assert.notEqual(out.fields, input.fields);
  assert.notEqual(out.fields[0], input.fields[0]);
  out.fields[0].label = 'changed';
  out.title = 'changed';
  assert.equal(input.fields[0].label, 'Topic');
  assert.equal(input.title, 'Title');
});

test('validateModule rejects invalid modules', () => {
  const bad = [
    mod({ extra: 1 }),
    mod({ fields: [{ key: 'topic', label: 'Topic', extra: 1 }] }),
    mod({ fields: [{ key: 'topic', label: 'A' }, { key: 'topic', label: 'B' }] }),
    mod({ fields: [{ key: 'topic', label: 'T' }, { key: 'unused', label: 'U' }] }),
    mod({ template: '{{topic}} {{nope}}' }),
    mod({ template: '{{topic}' }),
    mod({ template: '{{ topic }}' }),
    mod({ template: '{{}}' }),
    mod({ id: 'Bad Id!' }),
    mod({ id: '' }),
    mod({ title: '   ' }),
    mod(many(7)),
    mod({ template: 'x'.repeat(5001) + '{{topic}}' }),
  ];
  for (const m of bad) assert.throws(() => validateModule(m), undefined, JSON.stringify(m).slice(0, 80));
  assert.deepEqual(validateModule(mod(many(6))), mod(many(6)));
});

test('expandWorkflow substitutes literally in one pass', () => {
  assert.equal(expandWorkflow(mod(), new Map([['topic','AI']])), 'Topic: AI');
  const m = mod({ template: 'A {{a}} B {{b}} C {{a}}', fields: [{ key: 'a', label: 'A' }, { key: 'b', label: 'B' }] });
  assert.equal(expandWorkflow(m, new Map([['a','{{b}}'],['b','Z']])), 'A {{b}} B Z C {{b}}');
  assert.equal(expandWorkflow(mod(), new Map([['topic','  spaced  ']])), 'Topic:   spaced  ');
});

test('workflows registry exposes brief', () => {
  assert.ok(Array.isArray(workflows) && workflows.length > 0);
  assert.ok(workflows.some((w) => w.id === 'brief'));
});

test('transform lines trims, drops empties, dedups in order', () => {
  assert.equal(transform('lines', ' b \n a\n\nb\n \na \nc'), 'b\na\nc');
  assert.throws(()=>transform('lines','\n \n'));
});

test('transform json prettifies and rejects invalid JSON', () => {
  assert.equal(transform('json', '{"a":1,"b":[1,2]}'), JSON.stringify({ a: 1, b: [1, 2] }, null, 2));
  assert.throws(() => transform('json', '{'));
  assert.throws(() => transform('json', ''));
});

test('local steps are bounded and cannot request command execution',()=>{
  const module={id:'extract-ids',title:'IDs',description:'Clean',steps:['extract-ids','lines','json-array']};
  const {steps}=validateModule(module);
  assert.deepEqual(JSON.parse(runSteps(steps,'id 009 id 3 id 009')),['009','3']);
  for (const bad of [[],['command'],['lines',null],Array(9).fill('sort')])
    assert.throws(()=>validateModule({...module,steps:bad}));
  assert.throws(()=>runSteps(steps,'no IDs'));
  assert.throws(()=>runSteps(steps,'1'.repeat(500001)));
  assert.throws(()=>validateModule({...module,template:'extra'}));
});
