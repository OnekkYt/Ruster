// `node test.js`: runs extension.js on a small stand-in for VS Code with the real compiler from target/debug, and checks
// that the grammar knows every keyword of the lexer. build.sh runs it.
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');

const root = path.join(__dirname, '..', '..');
const exe = process.platform === 'win32' ? 'ruster.exe' : 'ruster';
const compiler = path.join(root, 'target', 'debug', exe);
const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'ruster vsc żółw ')));
const dir = path.join(base, 'my programs');
fs.mkdirSync(path.join(dir, 'windows'), { recursive: true });
const file = (name, text) => { fs.writeFileSync(path.join(dir, name), text); return path.join(dir, name); };

const marks = new Map();
const state = { open: [], trusted: true, folder: true, path: compiler, shown: [], tasks: [], editor: undefined, picked: undefined, answer: undefined };
const on = {};
const event = name => f => { on[name] = f; return { dispose() {} }; };
const commands = {};
class Uri { static file(p) { return Object.assign(new Uri(), { fsPath: p, scheme: 'file' }); } }
const vscode = {
  Uri,
  Range: class { constructor(l, c, m, d) { Object.assign(this, { start: { line: l, character: c }, end: { line: m, character: d } }); } },
  Diagnostic: class { constructor(range, message, severity) { Object.assign(this, { range, message, severity }); } },
  DiagnosticSeverity: { Error: 0, Information: 2 }, ConfigurationTarget: { Global: 1 }, TaskScope: { Global: 1 }, TaskRevealKind: { Always: 1 },
  ProcessExecution: class { constructor(process, args, options) { Object.assign(this, { process, args, options }); } },
  Task: class { constructor(definition, scope, name, source, execution) { Object.assign(this, { definition, scope, name, source, execution }); } },
  languages: { createDiagnosticCollection: () => ({ set: (u, d) => marks.set(u.fsPath, d), delete: u => marks.delete(u.fsPath), dispose() {} }) },
  commands: { registerCommand: (n, f) => { commands[n] = f; return { dispose() {} }; }, executeCommand: (...a) => { state.commands = a; } },
  tasks: { taskExecutions: [], onDidEndTask: event('end'), onDidStartTaskProcess: event('start'), executeTask: async t => { state.tasks.push(t); } },
  window: {
    get activeTextEditor() { return state.editor; },
    onDidChangeActiveTextEditor: event('active'),
    showErrorMessage: async m => { state.shown.push(m); return state.answer; },
    showInformationMessage: async m => { state.shown.push(m); },
    showOpenDialog: async () => state.picked && [Uri.file(state.picked)],
  },
  workspace: {
    get isTrusted() { return state.trusted; },
    get workspaceFolders() { return state.folder && [{ uri: Uri.file(dir) }]; },
    getWorkspaceFolder: u => u.fsPath.startsWith(dir + path.sep) ? { uri: Uri.file(dir) } : undefined,
    getConfiguration: () => ({ get: () => state.path, update: async (_, v) => { state.path = v; } }),
    onDidSaveTextDocument: event('save'), onDidGrantWorkspaceTrust: event('trust'), onDidDeleteFiles: event('delete'), onDidRenameFiles: event('rename'),
    get textDocuments() { return state.open; },
  },
};
const load = module.constructor._load;
module.constructor._load = (name, ...rest) => name === 'vscode' ? vscode : load(name, ...rest);

const doc = p => ({ fileName: p, uri: Uri.file(p), languageId: 'ruster', isDirty: false, isUntitled: false });
const mark = d => [d.severity, d.range.start.line + 1, d.range.start.character, d.range.end.character, d.message];
const save = async p => { state.shown = []; await on.save(doc(p)); return (marks.get(p) ?? []).map(mark); };
const command = async (name, p) => { state.shown = []; state.tasks = []; state.editor = { document: doc(p) }; await commands[name](); };

// The colours of one line: [text, scopes] of each piece, as VS Code finds them for this grammar.
function colours(line) {
  const g = require('./syntaxes/ruster.tmLanguage.json');
  const flat = ps => ps.flatMap(p => p.include ? flat([g.repository[p.include.slice(1)]]) : p.begin || p.match ? [p] : flat(p.patterns));
  const at = (re, i) => { const r = new RegExp(re, 'g'); r.lastIndex = i; return r.exec(line); };
  const out = [];
  const stack = [{ patterns: g.patterns }];
  const add = (text, ...names) => { if (text) out.push([text, stack.map(r => r.name).concat(names).filter(Boolean).join(' ')]); };
  for (let i = 0; ;) {
    const top = stack[stack.length - 1];
    const tries = flat(top.patterns).map(p => [at(p.begin ?? p.match, i), p]);
    if (top.end) tries.unshift([at(top.end, i), undefined]);
    const [m, rule] = tries.filter(t => t[0]).reduce((a, b) => b[0].index < a[0].index ? b : a, [{ index: line.length, 0: '' }]);
    add(line.slice(i, m.index));
    if (m.index === line.length) return out;
    i = m.index + m[0].length;
    if (!rule) { add(m[0], top.captures?.[0].name); stack.pop(); }
    else if (rule.begin) { stack.push(rule); add(m[0], rule.captures?.[0].name); }
    else add(m[0], rule.name ?? 'captures');
  }
}

async function main() {
  // f-strings: the code between the braces has the colours of code, also with quotes and braces in it
  const string = 'string.quoted.double.interpolated.ruster', code = `${string} meta.embedded.line.ruster`;
  const edge = `${code} punctuation.section.embedded.ruster`, escape = `${string} constant.character.escape.ruster`;
  assert.deepStrictEqual(colours('f"a{{b {n + 1}\\n"'), [
    ['f"', string], ['a', string], ['{{', escape], ['b ', string], ['{', edge], ['n', `${code} variable.other.ruster`], [' ', code],
    ['+', `${code} keyword.operator.arithmetic.ruster`], [' ', code], ['1', `${code} constant.numeric.integer.ruster`], ['}', edge], ['\\n', escape], ['"', string],
  ]);
  const inner = colours('print(f"{ {"}": f"{m["a"]}"} }!", x)');
  assert.deepStrictEqual(inner.filter(p => p[1] === string).map(p => p[0]), ['f"', '!', '"']);
  assert.deepStrictEqual(inner.filter(p => p[0] === 'a').map(p => p[1]), [`${code} ${code} string.quoted.double.ruster`]);
  assert.deepStrictEqual(inner[inner.length - 2], ['x', 'variable.other.ruster']);
  assert.ok(colours('if"a"').every(p => !p[1].includes('interpolated')) && colours('af"a"')[0][1] === 'variable.other.ruster');

  const grammar = JSON.stringify(require('./syntaxes/ruster.tmLanguage.json')).match(/[a-z]+/g);
  const keywords = /KEYWORDS: &\[&str\] = &\[([^\]]*)\]/.exec(fs.readFileSync(path.join(root, 'src', 'lexer.rs'), 'utf8'))[1].match(/\w+/g);
  assert.deepStrictEqual(keywords.filter(k => !grammar.includes(k)), []);

  require('./extension.js').activate({ subscriptions: [] });

  // marks: columns after characters outside the BMP, a fix of `use autofix`, an error in a module, a file that is fine again
  const a = file('zażółć.rus', 'fn main():\n    print("😀ż", cuont)\n');
  assert.deepStrictEqual(await save(a), [[0, 2, 17, 22, "unknown name 'cuont'"]]);
  file('zażółć.rus', 'use autofix\n\nfn main():\n    println("hi")\n');
  assert.deepStrictEqual(await save(a), [[2, 4, 4, 11, "fixed 'println' -> 'print'"]]);
  file('zażółć.rus', 'fn main():\n    print("hi")\n');
  assert.deepStrictEqual(await save(a), []);
  const late = file('late.rus', 'fn one() -> int:\n    return 1\n');
  assert.match((await save(late))[0][4], /^missing fn main/);
  const user = file('user.rus', 'use late\n\nfn main():\n    print(late.one())\n');
  await save(user); // now late.rus belongs to a program
  assert.strictEqual(marks.size, 0);
  const helper = file('helper.rus', 'fn twice(n: int) -> int:\n    return m * 2\n');
  file('middle.rus', 'use helper # sums\n\nfn four(n: int) -> int:\n    return helper.twice(helper.twice(n))\n');
  const game = file('game.rus', 'use middle\n\nfn main():\n    print(middle.four(1))\n');
  await save(game);
  assert.deepStrictEqual(marks.get(helper).map(mark), [[0, 2, 11, 12, "unknown name 'm'"]]);
  file('helper.rus', 'fn twice(n: int) -> int:\n    return n * 2\n');
  assert.deepStrictEqual(await save(helper), []); // not "missing fn main": game.rus uses it
  assert.strictEqual(marks.size, 0);
  assert.deepStrictEqual(await save(path.join(dir, 'gone.rus')).then(m => m[0][4].startsWith('cannot read: ')), true);

  // Run and Build work on the program of a module
  await command('ruster.run', helper);
  assert.deepStrictEqual([state.tasks[0].execution.process, state.tasks[0].execution.args, state.tasks[0].execution.options.cwd], [compiler, ['run', game], dir]);
  let saved = 0; // an unsaved module is saved before the program is built
  state.open = [{ ...doc(helper), isDirty: true, save: async () => { saved++; return true; } }];
  await command('ruster.build', game);
  assert.strictEqual(saved, 1);
  state.open = [];
  await command('ruster.build', helper);
  assert.ok(state.shown[0].startsWith('Built ') && fs.existsSync(game.replace('.rus', exe.slice(6))));
  file('zażółć.rus', 'fn main():\n    print(1 +)\n');
  await command('ruster.build', a);
  assert.match(state.shown[0], /^Not built\. zażółć\.rus, line 2: expected an expression/);

  // Which compiler: one inside the folder only if it is trusted
  state.path = `"${compiler}"`;
  await command('ruster.run', a);
  assert.strictEqual(state.tasks[0].execution.process, compiler);
  const inside = path.join(dir, 'windows', exe);
  fs.copyFileSync(compiler, inside);
  state.path = '';
  process.env.PATH = `relative${path.delimiter}${path.dirname(inside)}`;
  await command('ruster.run', a);
  assert.strictEqual(state.tasks[0].execution.process, inside);
  state.trusted = false;
  marks.clear();
  for (state.path of ['', inside]) {
    assert.deepStrictEqual([await save(a), state.shown], [[], []]);
    await command('ruster.run', a);
    assert.ok(state.tasks.length === 0 && state.shown[0].includes('Restricted Mode'));
  }
  state.path = compiler; // from the user's own settings: errors work, running does not
  assert.strictEqual((await save(a)).length, 1);

  // Only a file is open, no folder
  Object.assign(state, { trusted: true, folder: false, answer: 'Open Folder' });
  await command('ruster.run', a);
  assert.deepStrictEqual([state.tasks.length, state.commands[0], state.commands[1].fsPath, state.commands[2].filesToOpen[0].fsPath], [0, 'vscode.openFolder', dir, a]);

  // Not found, then chosen
  state.folder = true;
  state.path = path.join(dir, 'nothing', exe);
  Object.assign(state, { answer: `Choose ${exe}`, picked: compiler });
  await command('ruster.run', a);
  assert.ok(state.shown[0].includes('is not at') && state.path === compiler && state.tasks[0].execution.process === compiler);

  if (process.platform !== 'win32') { // a compiler from before `ruster check`
    Object.assign(state, { answer: undefined, path: path.join(base, 'old') });
    fs.writeFileSync(state.path, '#!/bin/sh\necho "usage: ruster build|run <file.rus>" >&2\nexit 2\n', { mode: 0o755 });
    await save(a);
    assert.match(state.shown[0], /too old/);
    await save(a);
    assert.deepStrictEqual(state.shown, []); // said once
  }
  console.log('extension tests passed');
}
main().finally(() => fs.rmSync(base, { recursive: true, force: true })).catch(e => { console.error(e); process.exit(1); });
