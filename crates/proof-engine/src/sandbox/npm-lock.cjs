const fs = require('node:fs');

function read(file) {
  return JSON.parse(fs.readFileSync(file, 'utf8'));
}

function verifySpecs(entry) {
  for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
    for (const spec of Object.values(entry[section] || {})) {
      if (typeof spec !== 'string' || !/^[a-z\d .~^*<>=|+-]*$/i.test(spec)) {
        throw new Error('Dependency fetch supports registry versions and tags only');
      }
    }
  }
}

const project = read('package.json');
const lock = read('package-lock.json');
if (![2, 3].includes(lock.lockfileVersion) || !lock.packages?.[''] || project.workspaces || project.overrides) {
  throw new Error('Dependency fetch requires an npm v2/v3 lockfile without workspaces or overrides');
}
verifySpecs(project);

for (const [name, entry] of Object.entries(lock.packages)) {
  verifySpecs(entry);
  if (name === '') continue;
  if (!name.startsWith('node_modules/') || entry.link || entry.workspaces || entry.overrides) {
    throw new Error('Dependency fetch supports registry packages only');
  }
  if (entry.inBundle && !entry.resolved) continue;
  if (typeof entry.resolved !== 'string' || !/^https:\/\/registry\.npmjs\.org\//.test(entry.resolved)) {
    throw new Error('Dependency tarballs must come from https://registry.npmjs.org/');
  }
  const url = new URL(entry.resolved);
  if (url.origin !== 'https://registry.npmjs.org' || url.search || url.hash || !url.pathname.endsWith('.tgz')) {
    throw new Error('Expected a public npm registry tarball URL');
  }
  if (typeof entry.integrity !== 'string' || !/^sha(1|256|384|512)-[a-z\d+/]+=*$/i.test(entry.integrity)) {
    throw new Error('Dependency tarballs require an integrity hash in the lockfile');
  }
}

// npm ci consumes the packages map. Avoid accepting legacy duplicate resolution data.
delete lock.dependencies;
fs.writeFileSync('package-lock.json', JSON.stringify(lock));
