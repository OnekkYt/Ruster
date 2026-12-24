// The Ruster extension: Run, Build, and the errors of `ruster check` as underlines. Plain JavaScript, no build step.
const vscode = require('vscode');
const cp = require('child_process');
const fs = require('fs');
const path = require('path');

const EXE = process.platform === 'win32' ? 'ruster.exe' : 'ruster';
const CHOOSE = `Choose ${EXE}`;

let diagnostics;
const produced = new Map(); // program -> files its last check put marks on
const latest = new Map(); // program -> number of its newest check: older ones that end later are ignored
let checks = 0;
const pids = new Map(); // running task -> process id of its ruster
let told = ''; // the last problem reported while checking, so that saving does not repeat it

const isFile = p => { try { return fs.statSync(p).isFile(); } catch { return false; } };
const readText = p => { try { return fs.readFileSync(p, 'utf8').replace(/^\uFEFF/, ''); } catch { return ''; } };
const isRuster = doc => doc.languageId === 'ruster' && doc.uri.scheme === 'file';

function setting() {
  // Explorer's "Copy as path" puts quotes around it.
  return vscode.workspace.getConfiguration('ruster').get('path', '').trim().replace(/^"(.*)"$/, '$1');
}

/** Full path of the compiler for `file`, or undefined. In an untrusted workspace never one from inside it. */
function findCompiler(file) {
  const trusted = vscode.workspace.isTrusted;
  const allowed = p => path.isAbsolute(p) && isFile(p) && (trusted || !vscode.workspace.getWorkspaceFolder(vscode.Uri.file(p)));
  if (setting()) return allowed(setting()) ? setting() : undefined;
  const dirs = [];
  if (trusted) {
    for (const f of vscode.workspace.workspaceFolders ?? []) {
      if (f.uri.scheme === 'file') dirs.push(f.uri.fsPath, path.join(f.uri.fsPath, 'windows'), path.join(f.uri.fsPath, 'linux'));
    }
    dirs.push(path.dirname(file));
  }
  // Looked up here and not by the system, because Windows would try the current folder first.
  dirs.push(...(process.env.PATH ?? '').split(path.delimiter).map(d => d.replace(/^"(.*)"$/, '$1')));
  return dirs.filter(path.isAbsolute).map(d => path.join(d, EXE)).find(allowed);
}

/** Tells `message` with a button to choose the compiler; the path chosen, if one was. */
async function askForCompiler(message) {
  if (await vscode.window.showErrorMessage(message, CHOOSE) !== CHOOSE) return;
  const picked = await vscode.window.showOpenDialog({
    title: CHOOSE,
    openLabel: 'Use this compiler',
    filters: process.platform === 'win32' ? { 'Ruster compiler': ['exe'] } : undefined,
  });
  if (!picked) return;
  await vscode.workspace.getConfiguration('ruster').update('path', picked[0].fsPath, vscode.ConfigurationTarget.Global);
  told = '';
  return picked[0].fsPath;
}

function notFound() {
  return setting()
    ? `The Ruster compiler is not at "${setting()}" (setting ruster.path).`
    : `The Ruster compiler (${EXE}) was not found. Put it into the folder of your program, or choose where it is.`;
}

/** The program `file` belongs to: itself if it has a main, else a file next to it that uses it, directly or not. */
function programOf(file) {
  const main = /^fn\s+main\s*\(/m;
  if (main.test(readText(file))) return file;
  const dir = path.dirname(file);
  let names = [];
  try { names = fs.readdirSync(dir).filter(n => /\.rus$/i.test(n)); } catch { /* the check will say what is wrong */ }
  const others = names.map(n => ({ file: path.join(dir, n), text: readText(path.join(dir, n)) }));
  const seen = [file];
  for (const module of seen) { // grows while it is gone through
    const uses = new RegExp(`^use\\s+${path.parse(module).name.replace(/\W/g, '\\$&')}\\s*(?:#.*)?$`, 'm');
    for (const o of others) {
      if (seen.includes(o.file) || !uses.test(o.text)) continue;
      if (main.test(o.text)) return o.file;
      seen.push(o.file);
    }
  }
  return file;
}

/** The messages of the compiler about `program`, as [file, diagnostic] pairs; at least one error if `failed`. */
function parse(stderr, program, failed) {
  const marks = [];
  const texts = new Map();
  const add = (file, line, col, text, severity) => {
    if (!texts.has(file)) texts.set(file, readText(file).split('\n'));
    const chars = [...(texts.get(file)[line - 1] ?? '')];
    // Columns count characters, VS Code counts UTF-16 units.
    const start = chars.slice(0, col - 1).join('').length;
    const word = /^(?:\w+|"(?:[^"\\]|\\.)*"|\S)/u.exec(chars.slice(col - 1).join('')) ?? [''];
    const mark = new vscode.Diagnostic(new vscode.Range(line - 1, start, line - 1, start + word[0].length), text, severity);
    mark.source = 'ruster';
    marks.push([file, mark]);
  };
  for (const l of stderr.split(/\r?\n/)) {
    const m = /^(.+?):(\d+):(\d+): (?:error: (.*)|(fixed '.*))$/.exec(l);
    if (m) add(m[1], +m[2], +m[3], m[4] ?? m[5], m[4] === undefined ? vscode.DiagnosticSeverity.Information : vscode.DiagnosticSeverity.Error);
  }
  if (failed && !marks.some(([, d]) => d.severity === vscode.DiagnosticSeverity.Error)) {
    add(program, 1, 1, stderr.trim().replace(`${program}: `, '') || 'the compiler failed without a message', vscode.DiagnosticSeverity.Error);
  }
  return marks;
}

/** Runs `ruster <command> <program>` and shows what it says as marks: { code, stderr, marks }. */
function compile(exe, command, program, saved) {
  const n = ++checks;
  latest.set(program, n);
  return new Promise(resolve => {
    cp.execFile(exe, [command, program], { cwd: path.dirname(exe), windowsHide: true, timeout: 60000, maxBuffer: 1 << 26 }, (e, _, stderr) => {
      const code = e ? e.code : 0; // the exit code, a text such as 'EACCES' if it did not start, null if it was stopped
      if (code !== 0 && code !== 1) return resolve({ code, stderr: stderr || String(e.message), marks: [] });
      const marks = parse(stderr, program, code === 1 && command === 'check');
      if (latest.get(program) === n) {
        // Marks of a module from the time when no program used it yet.
        for (const [other, files] of [...produced]) {
          if (other === program || programOf(other) === other) continue;
          for (const f of files) diagnostics.delete(vscode.Uri.file(f));
          produced.delete(other);
        }
        for (const f of [...(produced.get(program) ?? []), saved]) diagnostics.delete(vscode.Uri.file(f));
        const files = [...new Set(marks.map(([f]) => f))];
        for (const f of files) diagnostics.set(vscode.Uri.file(f), marks.filter(([g]) => g === f).map(([, d]) => d));
        produced.set(program, files);
      }
      resolve({ code, stderr, marks });
    });
  });
}

async function check(doc) {
  if (!isRuster(doc) || doc.isDirty) return;
  const exe = findCompiler(doc.fileName);
  let problem = '';
  if (exe) {
    const r = await compile(exe, 'check', programOf(doc.fileName), doc.fileName);
    if (r.code === 2 && r.stderr.startsWith('usage:')) {
      problem = `${exe} is too old to look for errors while you write. Run and Build still work. Choose a newer ${EXE}.`;
    } else if (r.code !== 0 && r.code !== 1) {
      problem = `${exe} could not check the file: ${r.stderr.trim().split('\n')[0]}`;
    }
  } else if (vscode.workspace.isTrusted) { // else VS Code shows its Restricted Mode bar
    problem = notFound();
  }
  if (problem && problem !== told) {
    told = problem;
    if (await askForCompiler(problem)) await check(doc);
  }
}

/** Saves the file in front (or `uri`) and finds what Run and Build need: { exe, program }, or undefined if told why not. */
async function prepare(uri) {
  let doc = uri instanceof vscode.Uri ? await vscode.workspace.openTextDocument(uri) : vscode.window.activeTextEditor?.document;
  if (doc?.languageId === 'ruster' && (doc.isDirty || doc.isUntitled)) {
    const untitled = doc.isUntitled;
    if (!await doc.save()) return;
    if (untitled) doc = vscode.window.activeTextEditor?.document; // Save As opened the new file
  }
  // Its modules too: the compiler reads the files, not the editors.
  await Promise.all(vscode.workspace.textDocuments.filter(d => isRuster(d) && d.isDirty).map(d => d.save()));
  if (!doc || !isRuster(doc)) {
    vscode.window.showErrorMessage('Open a .rus file first.');
    return;
  }
  if (!vscode.workspace.workspaceFolders?.length) {
    // Without a folder VS Code starts no terminal outside the home folder, and has nothing to trust.
    const open = 'Open Folder';
    const answer = await vscode.window.showErrorMessage('To run or build a program, its folder must be open in VS Code. Open it, then press Run again.', open);
    if (answer === open) vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(path.dirname(doc.fileName)), { forceReuseWindow: true, filesToOpen: [doc.uri] });
    return;
  }
  if (!vscode.workspace.isTrusted) {
    const manage = 'Manage Workspace Trust';
    const answer = await vscode.window.showErrorMessage('This folder is in Restricted Mode, so its programs are not run or built. Trust the folder first.', manage);
    if (answer === manage) vscode.commands.executeCommand('workbench.trust.manage');
    return;
  }
  const exe = findCompiler(doc.fileName) ?? await askForCompiler(notFound());
  return exe && { exe, program: programOf(doc.fileName) };
}

/** Stops the run of the same program that is still going, and waits until it is gone. */
async function stop(program) {
  const old = vscode.tasks.taskExecutions.find(e => e.task.definition.type === 'ruster' && e.task.definition.file === program);
  if (!old) return;
  await new Promise(resolve => {
    const end = vscode.tasks.onDidEndTask(e => { if (e.execution === old) done(); });
    const timer = setTimeout(() => done(), 3000);
    const done = () => { clearTimeout(timer); end.dispose(); resolve(); };
    if (process.platform !== 'win32' || !pids.has(old)) return old.terminate();
    // A window program is not part of the terminal, so it would stay open: end ruster.exe together with what it started.
    const taskkill = path.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'taskkill.exe');
    cp.execFile(taskkill, ['/PID', String(pids.get(old)), '/T', '/F'], { windowsHide: true }, () => old.terminate());
  });
}

async function run(uri) {
  const p = await prepare(uri);
  if (!p) return;
  await stop(p.program);
  // A ProcessExecution gets the arguments as they are: no shell, so no quoting.
  const task = new vscode.Task(
    { type: 'ruster', file: p.program },
    vscode.workspace.getWorkspaceFolder(vscode.Uri.file(p.program)) ?? vscode.TaskScope.Global,
    path.basename(p.program), 'Ruster',
    new vscode.ProcessExecution(p.exe, ['run', p.program], { cwd: path.dirname(p.program) }),
    [],
  );
  task.presentationOptions = { reveal: vscode.TaskRevealKind.Always, focus: true, clear: true, showReuseMessage: false };
  return vscode.tasks.executeTask(task);
}

async function build(uri) {
  const p = await prepare(uri);
  if (!p) return;
  const r = await compile(p.exe, 'build', p.program, p.program);
  if (r.code === 0) {
    const out = p.program.replace(/\.rus$/i, process.platform === 'win32' ? '.exe' : '');
    vscode.window.showInformationMessage(`Built ${out}`);
    return;
  }
  const error = r.marks.find(([, d]) => d.severity === vscode.DiagnosticSeverity.Error);
  const text = error ? `${path.basename(error[0])}, line ${error[1].range.start.line + 1}: ${error[1].message}` : r.stderr.trim();
  if (await vscode.window.showErrorMessage(`Not built. ${text}`, ...(error ? ['Show'] : [])) === 'Show') {
    vscode.window.showTextDocument(vscode.Uri.file(error[0]), { selection: error[1].range });
  }
}

exports.activate = context => {
  diagnostics = vscode.languages.createDiagnosticCollection('ruster');
  context.subscriptions.push(
    diagnostics,
    vscode.commands.registerCommand('ruster.run', run),
    vscode.commands.registerCommand('ruster.build', build),
    vscode.workspace.onDidSaveTextDocument(check),
    vscode.window.onDidChangeActiveTextEditor(e => e && check(e.document)),
    vscode.workspace.onDidGrantWorkspaceTrust(() => vscode.window.activeTextEditor && check(vscode.window.activeTextEditor.document)),
    vscode.workspace.onDidDeleteFiles(e => e.files.forEach(f => diagnostics.delete(f))),
    vscode.workspace.onDidRenameFiles(e => e.files.forEach(f => diagnostics.delete(f.oldUri))),
    vscode.tasks.onDidStartTaskProcess(e => e.execution.task.definition.type === 'ruster' && pids.set(e.execution, e.processId)),
    vscode.tasks.onDidEndTask(e => pids.delete(e.execution)),
  );
  if (vscode.window.activeTextEditor) check(vscode.window.activeTextEditor.document);
};
