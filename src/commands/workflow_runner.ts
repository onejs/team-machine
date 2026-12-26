import { realpathSync, statSync } from 'node:fs';
import * as readline from 'node:readline';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const writeProtocol = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
const output = (value: unknown) => writeProtocol(JSON.stringify(value) + '\n');
const pending = new Map<number, (result: any) => void>();
let nextId = 0;
let start: (message: any) => void;
const ready = new Promise<any>((resolve) => { start = resolve; });
const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const standing = process.argv.includes('--standing');
const moduleWorker = process.argv.includes('--module-worker');
if (!standing && !moduleWorker) lines.on('line', (line: string) => {
  const message = JSON.parse(line);
  if (message.start) return start(message);
  const resolve = pending.get(message.id);
  if (resolve) { pending.delete(message.id); resolve(message.result); }
});
const call = (method: string, params: unknown[]) => new Promise<any>((resolve) => {
  const id = ++nextId;
  pending.set(id, resolve);
  output({ id, method, params });
});
console.log = console.info = console.debug = (...values: unknown[]) => console.error(...values);
const KIND = Symbol.for('team-machine.kind');
// bun keeps every loaded module, and a failed import, for the life of the process
let importFailed = false;
const load = (path: string) => import(pathToFileURL(realpathSync(path)).href).catch((error) => {
  importFailed = true;
  throw error;
});
// a tree file's default export is a define* object; anything else is a plain function of its input.
const invokeModule = async (spec: any) => {
  if (spec.cwd) process.chdir(spec.cwd);
  const mod = await load(spec.path);
  const value = spec.exportName ? (mod[spec.exportName] ?? mod.default?.[spec.exportName]) : (mod.default ?? mod.run);
  const input = spec.input ?? {};
  const kind = value?.[KIND];
  let result;
  if (kind) {
    const base = input.ctx ?? {};
    const ctx = { ...base, ctx: base, args: input.args ?? [], event: input.event, tm: input.tm, state: input.state, events: input.events };
    if (kind === 'rule') {
      if (typeof value.decide !== 'function') throw new Error(`rule ${spec.path} has no decide`);
      result = 'request' in input ? await value.decide(ctx, input.request) : await value.decide(ctx, input.event);
    } else if (kind === 'schedule' || kind === 'event') {
      result = await value.run(ctx, input.event);
      if (typeof result === 'string') result = { output: result };
    } else {
      throw new Error(`${spec.path} is a ${kind}, which the engine does not run`);
    }
  } else if (typeof value === 'function') {
    result = await value(input);
  } else {
    throw new Error(`script ${spec.path} does not export function ${spec.exportName ?? 'default'}`);
  }
  return result === undefined ? null : result;
};

async function durableState(directory: string) {
  const { Database } = await import('bun:sqlite');
  const db = new Database(join(directory, 'state.sqlite'));
  db.exec(`CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS receipts (key TEXT PRIMARY KEY, timestamp INTEGER NOT NULL);`);
  const read = db.query('SELECT value FROM state WHERE key = ?');
  const write = db.query('INSERT OR REPLACE INTO state VALUES (?, ?)');
  const remove = db.query('DELETE FROM state WHERE key = ?');
  const seen = db.query('SELECT 1 FROM receipts WHERE key = ?');
  const remember = db.query('INSERT INTO receipts VALUES (?, ?)');
  const prune = db.query('DELETE FROM receipts WHERE timestamp < ?');
  const pending = new Set<string>();
  return {
    get(key: string) {
      const row = read.get(key) as { value: string } | null;
      return row ? JSON.parse(row.value) : undefined;
    },
    put(key: string, value: unknown) {
      const json = JSON.stringify(value);
      if (json === undefined) throw new TypeError('script state requires a JSON value');
      write.run(key, json);
    },
    delete(key: string) { remove.run(key); },
    prune(beforeMs: number) { prune.run(beforeMs); },
    async once(key: string, effect: (key: string) => unknown) {
      if (pending.has(key) || seen.get(key)) return false;
      pending.add(key);
      try {
        await effect(key);
        remember.run(key, Date.now());
        return true;
      } finally {
        pending.delete(key);
      }
    },
  };
}

async function runStanding() {
  const input = lines[Symbol.asyncIterator]();
  const first = await input.next();
  if (first.done) throw new Error('standing script startup was closed');
  const spec = JSON.parse(first.value);
  const { createTeamMachine } = await import(pathToFileURL(spec.clientPath).href);
  const tm = createTeamMachine({ baseUrl: spec.baseUrl, token: spec.token });
  const state = await durableState(spec.stateDirectory);
  async function* events() {
    while (true) {
      const line = await input.next();
      if (line.done) return;
      yield JSON.parse(line.value);
    }
  }
  await invokeModule({ path: spec.path, input: { tm, state, events: events(), ctx: spec.ctx } });
}

// exit after 30s idle so short-lived CLI callers (like `tm run --wait`) do not
// keep an idle Bun process alive for hours while the busy daemon stays warm.
const MODULE_WORKER_IDLE_MS = 30_000;

const loaded = new Map<string, number>();
const changedAt = (file: string) => statSync(file, { throwIfNoEntry: false })?.ctimeMs ?? 0;
const stampLoaded = (since: number) => {
  for (const file of Object.keys(require.cache)) {
    if (loaded.has(file)) continue;
    const at = changedAt(file);
    // edited while it loaded: either version may be in memory
    loaded.set(file, at < since ? at : -1);
  }
};

async function runModuleWorker() {
  let idleTimer: ReturnType<typeof setTimeout> | undefined;
  const armIdle = () => {
    if (idleTimer) clearTimeout(idleTimer);
    idleTimer = setTimeout(() => process.exit(0), MODULE_WORKER_IDLE_MS);
  };
  armIdle();
  for await (const line of lines) {
    if (!line.trim()) continue;
    if (idleTimer) {
      clearTimeout(idleTimer);
      idleTimer = undefined;
    }
    // exiting unanswered makes the engine run this call in a fresh process
    for (const [file, at] of loaded) if (changedAt(file) !== at) process.exit(0);
    let id = 0;
    const startedAt = Date.now();
    try {
      const message = JSON.parse(line);
      id = message.id ?? 0;
      const result = await invokeModule(message.module);
      await new Promise((resolve) => writeProtocol(JSON.stringify({ id, done: true, result }) + '\n', resolve));
    } catch (error) {
      await new Promise((resolve) => writeProtocol(JSON.stringify({ id, done: true, error: String(error && (error as any).stack || error) }) + '\n', resolve));
    }
    if (importFailed) process.exit(0);
    stampLoaded(startedAt);
    armIdle();
  }
  if (idleTimer) clearTimeout(idleTimer);
}

let failed = false;
(async () => {
  if (standing) {
    await runStanding();
    return;
  }
  if (moduleWorker) {
    await runModuleWorker();
    return;
  }
  const { command, invocation, ctx, module: moduleSpec, batch: batchSpec } = await ready;
  if (moduleSpec !== undefined) {
    const result = await invokeModule(moduleSpec);
    await new Promise((resolve) => writeProtocol(JSON.stringify({ done: true, result }) + '\n', resolve));
    return;
  }
  if (batchSpec !== undefined) {
    const results = [];
    for (const item of batchSpec) {
      results.push(await invokeModule(item));
    }
    await new Promise((resolve) => writeProtocol(JSON.stringify({ done: true, result: results }) + '\n', resolve));
    return;
  }
  process.chdir(invocation.source.cwd);
  const host = async (method: string, params: unknown[], check: (r: any) => unknown) => {
    const r = await call(method, params);
    const error = check(r);
    if (error) throw new Error(String(error));
    return r;
  };
  const run = {
    source: invocation.source,
    run: invocation.run,
    args: invocation.args,
    log: (message: unknown) => output({ method: 'log', params: [String(message)] }),
    agent: async (prompt: unknown, opts: unknown) => (await host('agent', [String(prompt), opts || {}], (r) => !r.ok && (r.error || 'agent failed'))).output,
    sh: async (cmd: unknown) => (await host('sh', [String(cmd)], (r) => r.code !== 0 && 'sh failed (' + r.code + '): ' + cmd + (r.stderr ? '\n' + r.stderr : ''))).stdout,
    readFile: async (path: unknown) => (await host('readFile', [String(path)], (r) => !r.ok && r.error)).content,
    writeFile: async (path: unknown, content: unknown) => { await host('writeFile', [String(path), String(content)], (r) => !r.ok && r.error); },
    git: Object.freeze({ commit: async (plan: unknown) => (await host('gitCommit', [plan || {}], (r) => !r.ok && r.error)).result }),
  };
  const mod = await import(pathToFileURL(command).href);
  if (mod.default?.[KIND] !== 'script') throw new Error(`${command} does not export defineScript(...)`);
  const result = await mod.default.run(ctx, run);
  await new Promise((resolve) => writeProtocol(JSON.stringify({ done: true, result: result === undefined ? null : result }) + '\n', resolve));
})().catch(async (error) => {
  failed = true;
  if (standing) {
    console.error(error);
    return;
  }
  await new Promise((resolve) => writeProtocol(JSON.stringify({ done: true, error: String(error && error.stack || error) }) + '\n', resolve));
}).finally(() => process.exit(failed ? 1 : 0));
