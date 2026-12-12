const assert = require('node:assert/strict');
const html = require('node:fs').readFileSync('index.html', 'utf8');
assert.match(html, /id="todo-input"/);
assert.match(html, /id="todos"/);
console.log('Existing todo tests passed');
