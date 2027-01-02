import test from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { Session, buildArgs, isRecord, query } from '../src/index.js';

const fake = fileURLToPath(new URL('./fake-agent.mjs', import.meta.url));
const fakeSession = (extra = {}) => new Session({ binary: process.execPath, argv: [fake], ...extra });

test('buildArgs requests the control channel and claude schema', () => {
  const args = buildArgs({ prompt: '--help', askTimeoutSecs: 5, model: 'fast', extraArgs: ['--no-session'] });
  assert.equal(args[0], '-p');
  assert.deepEqual(args.slice(-3), ['--no-session', '--', '--help']);
  for (const flag of ['--input-format', '--stream-json-control', '--stream-json-schema', '--stream-json-ask-timeout', '--model']) {
    assert.ok(args.includes(flag), flag);
  }
});

test('query rejects blank prompts before starting the subprocess', async () => {
  for (const prompt of ['', ' \n\t']) {
    const records = query({ prompt, options: { binary: './missing-mini-agent-test-binary' } });
    await assert.rejects(records.next(), /prompt must not be blank/);
  }
});

test('query preserves a binary launch failure', async () => {
  const records = query({ prompt: 'hello', options: { binary: './missing-mini-agent-test-binary' } });
  await assert.rejects(records.next(), { code: 'ENOENT' });
});

test('query reports a premature exit after yielding preceding records', async () => {
  const records = query({ prompt: 'hello', options: {
    binary: process.execPath,
    argv: ['-e', `console.log(JSON.stringify({ type: 'system' })); process.exitCode = 13;`],
  } });
  assert.deepEqual(await records.next(), { value: { type: 'system' }, done: false });
  await assert.rejects(records.next(), /before sending a result \(exit code 13\)/);
});

test('query yields an application error result from a nonzero exit', async () => {
  const result = { type: 'result', is_error: true, result: 'provider error' };
  const records = query({ prompt: 'hello', options: {
    binary: process.execPath,
    argv: ['-e', `console.log(${JSON.stringify(JSON.stringify(result))}); process.exitCode = 1;`],
  } });
  assert.deepEqual(await records.next(), { value: result, done: false });
  assert.equal((await records.next()).done, true);
});

test('one turn with a permission ask answered by callback', async () => {
  const seen = [];
  const session = fakeSession({
    canUseTool: (name, input) => { seen.push([name, input]); return { behavior: 'allow' }; },
  });
  session.send('run ls');
  const records = [];
  for await (const record of session.turn()) records.push(record);
  await session.close();
  assert.deepEqual(seen, [['shell', { command: 'ls' }]]);
  assert.ok(records.every(isRecord));
  assert.equal(records.at(-1).type, 'result');
  assert.equal(records.at(-1).result, 'allowed');
  assert.ok(!records.some((r) => r.type === 'control_request'));
});

test('no callback denies; interrupt ends a waiting turn; error acks reject', async () => {
  const session = fakeSession();
  session.send('run ls');
  const first = [];
  for await (const record of session.turn()) first.push(record);
  assert.equal(first.at(-1).result, 'denied');
  session.send('wait');
  assert.deepEqual(await session.interrupt(), {});
  const second = [];
  for await (const record of session.turn()) second.push(record);
  assert.equal(second.at(-1).result, 'interrupted');
  assert.deepEqual(await session.initialize(), { protocol: 'mini-agent-control/1' });
  await assert.rejects(session.setModel('x'), /unknown/);
  await session.close();
});

test('requests fail once the process has exited', async () => {
  const session = fakeSession();
  await session.close();
  await assert.rejects(session.interrupt());
  assert.equal(await session.next(), undefined);
});

test('a failed input write rejects control without closing the output stream', async () => {
  const session = new Session({
    binary: process.execPath,
    argv: ['-e', `
      require('node:fs').closeSync(0);
      console.log(JSON.stringify({ type: 'input_closed' }));
      setTimeout(() => console.log(JSON.stringify({ type: 'still_running' })), 20);
      setInterval(() => {}, 1000);
    `],
  });
  let timer;
  try {
    assert.deepEqual(await session.next(), { type: 'input_closed' });
    const deadline = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('test timed out')), 1000);
    });
    await assert.rejects(Promise.race([session.initialize(), deadline]), /stdin write failed/);
    await assert.rejects(Promise.race([session.initialize(), deadline]), /not running/);
    assert.deepEqual(await session.next(), { type: 'still_running' });
  } finally {
    clearTimeout(timer);
    session.child.kill();
    await session.close();
  }
});

test('drains buffered batches in arrival order, even when new records arrive mid-batch', { timeout: 5000 }, async () => {
  const session = fakeSession();
  try {
    session.send('burst first');
    await session.initialize();
    assert.deepEqual(await session.next(), { type: 'chunk', label: 'burst first', index: 0 });
    session.send('burst second');
    await session.initialize();
    await session.close();
    for (const [label, start] of [['burst first', 1], ['burst second', 0]]) {
      for (let index = start; index < 2500; index++) {
        assert.deepEqual(await session.next(), { type: 'chunk', label, index });
      }
    }
    assert.equal(await session.next(), undefined);
  } finally {
    await session.close();
  }
});

test('malformed stdout records do not interrupt delivery or EOF', { timeout: 5000 }, async () => {
  const records = [
    null,
    { type: 1 },
    { type: 'control_response', response: { request_id: [] } },
    { type: 'control_request', request_id: 'bad', request: 'bad' },
    { type: 'control_request', request: { subtype: 'can_use_tool' } },
    { type: 'future_record', extra: true },
    { type: 'result', result: 'ok' },
  ];
  const stdout = records.map((record) => JSON.stringify(record)).join('\n') + '\n';
  const session = new Session({
    binary: process.execPath,
    argv: ['-e', `process.stdout.write(${JSON.stringify(stdout)})`],
  });
  try {
    const received = [];
    for await (const record of session.messages()) received.push(record);
    assert.deepEqual(received, records.slice(-2));
  } finally {
    await session.close();
  }
});
