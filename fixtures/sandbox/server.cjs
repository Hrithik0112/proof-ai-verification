const http = require('node:http');

http.createServer((request, response) => {
  response.writeHead(request.url === '/health' ? 200 : 404);
  response.end();
}).listen(4173, '127.0.0.1', () => {
  console.log('fixture server listening');
});
