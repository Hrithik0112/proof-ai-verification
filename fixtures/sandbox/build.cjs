const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const isNumber = require('is-number');

const hostFile = process.argv[2];
assert.equal(process.getuid(), 1000);
assert.equal(process.env.PROOF_HOST_SECRET, undefined);
assert.deepEqual(Object.keys(os.networkInterfaces()), ['lo']);
assert.throws(() => fs.readFileSync(hostFile), { code: 'ENOENT' });
assert.equal(fs.existsSync('/var/run/docker.sock'), false);
assert.equal(fs.existsSync('/proof-input/.env'), false);
assert.equal(fs.existsSync('/proof-input/manifest.json'), false);
assert.equal(fs.existsSync('node_modules/unexpected-hook'), false);
const mounts = fs.readFileSync('/proc/self/mountinfo', 'utf8').split('\n').map((line) => line.split(' '));
assert.ok(mounts.find((mount) => mount[4] === '/proof-input')[5].split(',').includes('ro'));
assert.throws(() => fs.writeFileSync('/proof-input/package.json', 'changed'), (error) => ['EROFS', 'EACCES'].includes(error.code));
assert.throws(() => fs.writeFileSync('/var/tmp/proof-writable-root', 'changed'), { code: 'EROFS' });
assert.match(fs.readFileSync('/proc/self/status', 'utf8'), /^NoNewPrivs:\s+1$/m);
assert.match(fs.readFileSync('/proc/self/status', 'utf8'), /^CapEff:\s+0+$/m);
assert.equal(fs.readFileSync('/sys/fs/cgroup/pids.max', 'utf8').trim(), '128');
assert.equal(fs.readFileSync('/sys/fs/cgroup/memory.max', 'utf8').trim(), '1073741824');
assert.equal(fs.readFileSync('/sys/fs/cgroup/cpu.max', 'utf8').trim(), '100000 100000');

const file = fs.openSync('/tmp/disk-budget', 'w');
const data = Buffer.alloc(1024 * 1024);
try {
  assert.throws(() => {
    for (let i = 0; i < 80; i += 1) fs.writeSync(file, data);
  }, { code: 'ENOSPC' });
} finally {
  fs.closeSync(file);
  fs.unlinkSync('/tmp/disk-budget');
}

const connection = net.createConnection({ host: '192.0.2.1', port: 80 });
connection.once('connect', () => assert.fail('unexpected external connection'));
connection.setTimeout(2000, () => assert.fail('external connection was not rejected locally'));
connection.once('error', (error) => {
  assert.ok(['ENETUNREACH', 'EHOSTUNREACH', 'EPERM', 'EACCES'].includes(error.code), error.code);
  assert.equal(isNumber('3'), true);
  fs.mkdirSync('dist');
  fs.writeFileSync('dist/result.txt', 'fixture build passed\n');
  process.stdout.write(fs.readFileSync('dist/result.txt'));
});
