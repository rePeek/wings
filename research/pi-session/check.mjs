// Synthetic inputs only. Does not read user sessions, launch Pi, or call a model.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createHash } from 'node:crypto';

const root = resolve(process.argv[2] ?? '');
const pkg = JSON.parse(readFileSync(resolve(root, 'package.json'), 'utf8'));
assert.equal(pkg.name, '@earendil-works/pi-coding-agent');
assert.equal(pkg.version, '1.6.0', 'This oracle is pinned to Pi 1.6.0');
for (const [file, expected] of Object.entries({
  'session-manager.js': '2628f797997ea3a133573ff8f36a050cdc1d74d2d346b856f328e5e7da42aba1',
  'messages.js': '8688b3f6eb28865f779cac998bd4754d1a4f08703200dfe0dd5a799aa0d42ef6',
})) {
  const hash = createHash('sha256').update(readFileSync(resolve(root, 'dist/core', file))).digest('hex');
  assert.equal(hash, expected, `${file} changed; review the oracle baseline`);
}
const { SessionManager, buildSessionContext: context, buildContextEntries } =
  await import(pathToFileURL(resolve(root, 'dist/core/session-manager.js')));
const { convertToLlm } = await import(pathToFileURL(resolve(root, 'dist/core/messages.js')));
const timestamp = '2026-01-01T00:00:00.000Z';
const entry = (id, parentId, type, data = {}) => ({ id, parentId, timestamp, type, ...data });
const message = (id, parentId, role, content, extra = {}) =>
  entry(id, parentId, 'message', { message: { role, content, timestamp: 1767225600000, ...extra } });
let passed = 0;
function check(name, run) { run(); passed++; console.log(`ok ${passed} - ${name}`); }
const user = message('user', null, 'user', [{ type: 'text', text: 'synthetic' }]);
const assistant = message('assistant', 'user', 'assistant', [
  { type: 'thinking', thinking: 'synthetic reasoning', thinkingSignature: 'opaque-signature' },
  { type: 'toolCall', id: 'call-1', name: 'read', arguments: { path: '/synthetic/file' } },
], { provider: 'synthetic', model: 'model-a', api: 'synthetic-api', stopReason: 'toolUse', usage: { input: 1, output: 2 }, unknown: { preserved: true } });
const result = message('result', 'assistant', 'toolResult', [{ type: 'text', text: 'synthetic result' }], { toolCallId: 'call-1', toolName: 'read', isError: false });

check('structured messages, signatures and tool-call identity survive projection', () => {
  assert.deepEqual(context([user, assistant, result]).messages, [user.message, assistant.message, result.message]);
});
check('branch selection and explicit empty head differ from default last entry', () => {
  const alternate = message('alternate', 'user', 'user', 'other branch');
  const entries = [user, assistant, result, alternate];
  assert.deepEqual(context(entries, 'result').messages, [user.message, assistant.message, result.message]);
  assert.deepEqual(context(entries, null).messages, []);
  assert.deepEqual(context(entries).messages, [user.message, alternate.message]);
});
check('model/thinking settings use full path, including assistant attribution', () => {
  const model = entry('model', null, 'model_change', { provider: 'synthetic', modelId: 'older' });
  const thinking = entry('thinking', 'model', 'thinking_level_change', { thinkingLevel: 'high' });
  const answer = { ...assistant, parentId: 'thinking' };
  assert.deepEqual(context([model, thinking, answer]).model, { provider: 'synthetic', modelId: 'model-a' });
  assert.equal(context([model, thinking, answer]).thinkingLevel, 'high');
});
check('latest compaction supplies checkpoint before retained entries', () => {
  const system = message('system', null, 'system', 'old system');
  const first = { ...user, parentId: 'system' };
  const compaction = entry('compact', 'user', 'compaction', { summary: 'summary', firstKeptEntryId: 'user', tokensBefore: 10, systemMessage: { role: 'system', content: 'checkpoint' } });
  const messages = context([system, first, compaction]).messages;
  assert.deepEqual(messages.map(m => m.role), ['system', 'compactionSummary', 'user']);
  assert.equal(messages[0].content, 'checkpoint');
});
check('context edit replaces content only; latest edit wins; omission is null', () => {
  const edit = entry('edit', 'result', 'context_edit', { targetId: 'assistant', replacement: { content: 'replacement' } });
  const edited = context([user, assistant, result, edit]).messages[1];
  assert.deepEqual(edited.content, [{ type: 'text', text: 'replacement' }]);
  assert.equal(edited.unknown.preserved, true);
  const omit = entry('omit', 'edit', 'context_edit', { targetId: 'assistant', replacement: null });
  assert.deepEqual(context([user, assistant, result, edit, omit]).messages, [user.message, result.message]);
});
check('an edit outside retained compaction entries does not apply', () => {
  const edit = entry('edit', 'user', 'context_edit', { targetId: 'user', replacement: null });
  const kept = message('kept', 'edit', 'user', 'kept');
  const compact = entry('compact', 'kept', 'compaction', { summary: 'summary', firstKeptEntryId: 'kept', tokensBefore: 10 });
  assert.deepEqual(buildContextEntries([user, edit, kept, compact]).map(e => e.id), ['compact', 'kept']);
});
check('branch summary and custom messages are projected but metadata is not', () => {
  const branch = entry('branch', 'user', 'branch_summary', { fromId: 'abandoned', summary: 'branch summary' });
  const custom = entry('custom-message', 'branch', 'custom_message', { customType: 'synthetic', content: 'custom', display: false, details: { x: 1 } });
  const metadata = entry('metadata', 'custom-message', 'custom', { customType: 'state', data: { opaque: true } });
  const messages = context([user, branch, custom, metadata]).messages;
  assert.deepEqual(messages.map(m => m.role), ['user', 'branchSummary', 'custom']);
  assert.equal(messages[2].timestamp, Date.parse(timestamp));
  assert.equal(convertToLlm(messages)[2].role, 'user');
});
check('Agent context is not final provider messages: excluded shell output is filtered later', () => {
  const shell = message('shell', 'user', 'bashExecution', undefined, { command: 'echo synthetic', output: 'synthetic', excludeFromContext: true });
  const agent = context([user, shell]).messages;
  assert.equal(agent.length, 2);
  assert.equal(convertToLlm(agent).length, 1);
});
check('inMemory restores original entries and can select an earlier head without disk', () => {
  const header = { type: 'session', version: 3, id: 'synthetic-session', cwd: '/synthetic', timestamp, extra: 'preserved' };
  const unknown = entry('unknown', 'result', 'future_entry', { opaque: { nested: [1, 2] } });
  const entries = [user, assistant, result, unknown];
  const manager = SessionManager.inMemory('/synthetic', undefined, structuredClone([header, ...entries]));
  assert.equal(manager.isPersisted(), false);
  assert.equal(manager.getSessionFile(), undefined);
  assert.deepEqual(manager.getEntries(), entries);
  assert.deepEqual(manager.getHeader(), header);
  manager.branch('result');
  assert.deepEqual(manager.buildSessionContext(), context(entries, 'result'));
});
check('unknown head falls back to last entry in Pi: Wings must validate separately', () => {
  assert.deepEqual(context([user], 'missing'), context([user]));
});
console.log(`${passed} synthetic oracle checks passed; no Wings import/export implementation tested`);
