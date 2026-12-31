// Verify the embedded demo sources, shipped modules and a fresh compiler export.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const vm = require('node:vm');
const {execFileSync} = require('node:child_process');
const {WASI} = require('node:wasi');
const root = path.resolve(__dirname, '..');
const playground = path.join(root, 'playground');
const nova = path.join(root, 'target', 'release', process.platform === 'win32' ? 'nova.exe' : 'nova');
const context = {window: {}};
vm.runInNewContext(fs.readFileSync(path.join(playground, 'demos.js'), 'utf8'), context);
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'nova-demo-'));
function runWasm(file) {
  const output = path.join(temp, 'stdout');
  const fd = fs.openSync(output, 'w');
  try {
    const wasi = new WASI({version:'preview1', stdout:fd, returnOnExit:true});
    const mod = new WebAssembly.Module(fs.readFileSync(file));
    const instance = new WebAssembly.Instance(mod, wasi.getImportObject());
    assert.equal(wasi.start(instance), 0);
  } finally {
    fs.closeSync(fd);
  }
  return fs.readFileSync(output);
}
try {
  assert.ok(context.window.NOVA_DEMOS.length);
  for (const demo of context.window.NOVA_DEMOS) {
    const source = path.join(playground, 'demos', demo.file);
    const built = path.join(temp, 'fresh.wasm');
    assert.equal(fs.readFileSync(source, 'utf8').replaceAll('\r\n','\n'), demo.source);
    const expected = execFileSync(nova, ['run',source]);
    execFileSync(nova, ['wasm',source,'-o',built]);
    assert.deepEqual(runWasm(path.join(playground,demo.wasm)), expected);
    assert.deepEqual(runWasm(built), expected);
    console.log('PASS',demo.id);
  }
} finally {
  for (const name of ['stdout','fresh.wasm']) fs.rmSync(path.join(temp,name), {force:true});
  fs.rmdirSync(temp);
}
