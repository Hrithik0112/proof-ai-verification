const fs = require('node:fs/promises');
const http = require('node:http');
const { isDeepStrictEqual } = require('node:util');

const action = JSON.parse(process.argv[1]);
const observations = [];
const artifacts = [];
const origin = `http://127.0.0.1:${action.port}`;
let problem = null;

function observe(label, expected, actual, matched = isDeepStrictEqual(expected, actual)) {
  observations.push({ label, expected, actual, matched });
  return matched;
}

function atPointer(value, pointer) {
  if (pointer === '') return { found: true, value };
  for (const piece of pointer.slice(1).split('/')) {
    const key = piece.replace(/~1/g, '/').replace(/~0/g, '~');
    if (value === null || typeof value !== 'object'
        || (Array.isArray(value) && !/^(0|[1-9]\d*)$/.test(key)) || !Object.hasOwn(value, key)) {
      return { found: false };
    }
    value = value[key];
  }
  return { found: true, value };
}

async function verifyHttp() {
  const response = await new Promise((resolve, reject) => {
    const request = http.request({ hostname: '127.0.0.1', port: action.port, path: action.path,
      method: action.method.toUpperCase(), agent: false }, resolve);
    request.on('error', reject);
    request.setTimeout(4000, () => request.destroy(new Error('HTTP request timed out')));
    request.end();
  });
  const shouldRead = observe('HTTP status', action.expected_status, response.statusCode)
    && action.json_assertions?.length;
  if (!shouldRead) {
    response.destroy();
    return;
  }
  let size = 0;
  const chunks = [];
  for await (const chunk of response) {
    size += chunk.length;
    if (size > 65536) throw new Error('HTTP JSON body exceeds 64 KiB');
    chunks.push(chunk);
  }
  let body;
  try {
    body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
  } catch {
    observe('HTTP body format', 'JSON', 'invalid JSON');
    return;
  }
  for (const item of action.json_assertions) {
    const actual = atPointer(body, item.pointer);
    const expected = { found: true, value: item.equals };
    const matched = isDeepStrictEqual(expected, actual);
    const bounded = JSON.stringify(actual).length <= 4096 ? actual : { found: true, omitted: 'Value exceeds the evidence limit' };
    observe(`JSON pointer ${item.pointer || '/'}`, expected, bounded, matched);
  }
}

async function retain(kind, path, maxBytes) {
  const stat = await fs.stat(path);
  if (stat.size === 0 || stat.size > maxBytes) throw new Error(`${kind} exceeds the evidence limit or is empty`);
  artifacts.push({ kind, base64: (await fs.readFile(path)).toString('base64') });
}

async function verifyBrowser() {
  await fs.mkdir(process.env.HOME, { recursive: true });
  const { chromium, errors } = require('playwright-core');
  const browser = await chromium.launch({ headless: true, chromiumSandbox: false, timeout: 12000 });
  const context = await browser.newContext({ serviceWorkers: 'block', acceptDownloads: false,
    viewport: { width: 960, height: 640 } });
  try {
    await context.route('**/*', route => new URL(route.request().url()).origin === origin
      ? route.continue() : route.abort());
    await context.routeWebSocket('**/*', socket => new URL(socket.url()).origin === `ws://127.0.0.1:${action.port}`
      ? socket.connectToServer() : socket.close());
    await context.tracing.start({ screenshots: false, snapshots: false, sources: false });
    const page = await context.newPage();
    page.setDefaultTimeout(4000);
    page.setDefaultNavigationTimeout(6000);
    const trace = './proof-trace.zip';
    const screenshot = './proof-screenshot.png';
    async function capture() {
      await page.screenshot({ path: screenshot, timeout: 3000, animations: 'disabled' });
      await retain('screenshot', screenshot, 512 * 1024);
    }

    try {
      for (const step of action.steps) {
        switch (step.type) {
          case 'navigate':
          case 'reload': {
            const response = step.type === 'navigate'
              ? await page.goto(origin + step.path, { waitUntil: 'domcontentloaded' })
              : await page.reload({ waitUntil: 'domcontentloaded' });
            if (new URL(page.url()).origin !== origin || !response || response.status() >= 400) {
              throw new Error('Navigation did not reach a page on the approved loopback origin');
            }
            break;
          }
          case 'fill':
          case 'click': {
            const control = page.locator(`css=${step.selector}`);
            try {
              if (step.type === 'fill') await control.fill(step.value);
              else await control.click();
            } catch (error) {
              if (!(error instanceof errors.TimeoutError) || page.isClosed() || !browser.isConnected()) throw error;
              observe(`${step.type} ${step.selector}`, 'actionable control', 'control did not become actionable');
            }
            break;
          }
          case 'assert_visible':
          case 'assert_absent': {
            const visible = step.type === 'assert_visible';
            const literal = new RegExp(step.text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
            const locator = page.locator(`css=${step.selector}`).filter({ hasText: literal, visible: true }).first();
            try {
              await locator.waitFor({ state: visible ? 'visible' : 'hidden' });
              observe(`${step.type} ${step.selector}`, { visible, text: step.text }, { visible, text: step.text });
            } catch (error) {
              if (!(error instanceof errors.TimeoutError) || page.isClosed() || !browser.isConnected()) throw error;
              observe(`${step.type} ${step.selector}`, { visible, text: step.text }, { visible: !visible, text: step.text });
            }
            break;
          }
          case 'screenshot':
            if (!artifacts.some(artifact => artifact.kind === 'screenshot')) await capture();
            break;
          default:
            throw new Error('Unsupported browser step');
        }
        if (observations.some(item => !item.matched)) break;
      }
    } finally {
      try { await capture(); } catch (error) { problem = error.message; }
      try {
        await context.tracing.stop({ path: trace });
        await retain('trace', trace, 2 * 1024 * 1024);
      } catch (error) { problem = error.message; }
    }
  } finally {
    await browser.close();
  }
}

(async () => {
  try {
    if (action.type === 'http') await verifyHttp();
    else if (action.type === 'browser') await verifyBrowser();
    else throw new Error('Unsupported verification action');
  } catch (error) {
    problem = error.message;
  }
  const outcome = observations.some(item => !item.matched) ? 'failed'
    : problem || !observations.length ? 'error' : 'passed';
  process.stdout.write(JSON.stringify({ outcome, message: problem?.slice(0, 1024) ?? null, observations, artifacts }));
})().catch(() => { process.exitCode = 2; });
