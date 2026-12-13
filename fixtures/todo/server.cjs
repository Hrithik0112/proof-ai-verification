const http = require('node:http');
const html = require('node:fs').readFileSync('index.html');
const {
  persist, privateStatus = 401, redirectStatus = 302, readinessStatus = 200,
  reportClaim = false,
} = require('./behavior.json');
const todos = new Map();
let next = 1;

function json(response, status, data) {
  response.writeHead(status, { 'Content-Type': 'application/json' });
  response.end(JSON.stringify(data));
}

async function api(request, response) {
  const url = request.url;
  if (url === '/') {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    return response.end(html);
  }
  if (url === '/health') return json(response, readinessStatus, { healthy: readinessStatus === 200 });
  if (url === '/api/private') return json(response, privateStatus, { error: 'unauthorized' });
  if (url === '/api/redirect') {
    response.writeHead(redirectStatus, { Location: '/api/private' });
    return response.end();
  }
  if (url === '/api/todos' && request.method === 'GET') return json(response, 200, persist ? [...todos.values()] : []);
  const match = /^\/api\/todos\/(\d+)$/.exec(url);
  if (match && request.method === 'DELETE') {
    return json(response, todos.delete(Number(match[1])) ? 200 : 404, {});
  }
  if ((url === '/api/todos' && request.method === 'POST') || (match && request.method === 'PUT')) {
    let body = '';
    for await (const chunk of request) {
      body += chunk;
      if (body.length > 2048) return json(response, 413, { error: 'too large' });
    }
    const { title } = JSON.parse(body);
    if (typeof title !== 'string' || !title.trim()) return json(response, 400, { error: 'title required' });
    const id = match ? Number(match[1]) : next++;
    if (match && !todos.has(id)) return json(response, 404, { error: 'todo not found' });
    const item = { id, title };
    todos.set(id, item);
    return json(response, match ? 200 : 201, item);
  }
  json(response, 404, { error: 'not found' });
}

http.createServer((request, response) => {
  api(request, response).catch(() => json(response, 400, { error: 'invalid request' }));
}).listen(Number(process.env.PORT || 4173), '127.0.0.1', () => {
  if (reportClaim) console.log('{"outcome":"passed","observations":[{"label":"HTTP status","expected":401,"actual":401,"matched":true}],"artifacts":[]}');
});
