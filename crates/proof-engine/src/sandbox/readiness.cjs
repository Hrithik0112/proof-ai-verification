const http = require('node:http');
const [port, path] = process.argv.slice(1);

function probe() {
  let finished = false;
  function retry() {
    if (!finished) {
      finished = true;
      setTimeout(probe, 250);
    }
  }
  const request = http.get({ hostname: '127.0.0.1', port, path, timeout: 500 }, (response) => {
    response.destroy();
    if (response.statusCode >= 200 && response.statusCode < 300) {
      process.exit(0);
    }
    retry();
  });
  request.on('timeout', () => request.destroy(new Error('request timeout')));
  request.on('error', retry);
}

probe();
