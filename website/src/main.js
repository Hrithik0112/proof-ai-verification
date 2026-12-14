import '@fontsource-variable/manrope/wght.css';
import { relay } from '@lucasmarkes/hairline';
import fixture from './fixture-report.json';
import './styles.css';

const art = document.getElementById('pipeline-art');
const figure = relay(art, { theme: 'dark', intensity: 0.72 });
if (import.meta.hot) import.meta.hot.dispose(() => figure.destroy());

const checks = document.querySelector('.report-checks');
const output = document.getElementById('check-output');
const stream = document.getElementById('stream-name');
const exitStatus = document.getElementById('exit-status');
const reason = document.getElementById('check-reason');

function selectCheck(check, button) {
  for (const option of checks.children) {
    option.setAttribute('aria-pressed', String(option === button));
  }
  const log = check.evidence.find(item => item.text && item.type === 'stderr')
    ?? check.evidence.find(item => item.text && item.type === 'stdout');
  const status = check.evidence.find(item => item.type === 'exit_status');
  stream.textContent = log?.type ?? 'Output';
  output.textContent = log?.text.trimEnd() ?? 'No output captured';
  exitStatus.textContent = Number.isInteger(status?.code) ? 'Exit ' + status.code : 'Exit unavailable';
  reason.textContent = check.reason?.code === 'non_zero_exit' ? 'Non-zero exit' : 'Process exited successfully';
}

for (const check of fixture.checks) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'check-option';
  const label = document.createElement('span');
  label.textContent = check.check_id;
  const verdict = document.createElement('span');
  verdict.className = 'check-verdict ' + check.verdict;
  verdict.textContent = check.verdict === 'passed' ? 'Passed' : 'Failed';
  button.append(label, verdict);
  button.setAttribute('aria-pressed', 'false');
  checks.append(button);
  button.addEventListener('click', () => selectCheck(check, button));
  if (check.verdict === 'failed') selectCheck(check, button);
}

const clone = [
  'git clone https://github.com/Hrithik0112/proof-ai-verification.git',
  'cd proof-ai-verification',
];
const quickstarts = {
  cli: {
    commands: [...clone, 'cargo build --locked -p proof-cli', './target/debug/proof run --plan proof.toml'],
    note: 'The demo has one intentional failure and exits with code 1.',
  },
  mac: {
    commands: [
      ...clone,
      'npm ci --prefix desktop',
      'npm --prefix desktop run tauri -- build --bundles app -- --locked',
      'open desktop/src-tauri/target/release/bundle/macos/Proof.app',
    ],
    note: 'Requires Node.js 22 and the Xcode Command Line Tools. Open Proof and select Run demo.',
  },
};

const platforms = document.querySelectorAll('[data-platform]');
const commands = document.getElementById('commands');
const setupNote = document.getElementById('setup-note');
const copyStatus = document.getElementById('copy-status');

function showQuickstart(button) {
  const selected = quickstarts[button.dataset.platform];
  for (const platform of platforms) platform.setAttribute('aria-pressed', String(platform === button));
  commands.textContent = selected.commands.join('\n');
  setupNote.textContent = selected.note;
  copyStatus.textContent = '';
}

for (const platform of platforms) platform.addEventListener('click', () => showQuickstart(platform));
showQuickstart(platforms[0]);

document.querySelector('.copy-button').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(commands.textContent);
    copyStatus.textContent = 'Commands copied';
  } catch {
    const selection = window.getSelection();
    const range = document.createRange();
    range.selectNodeContents(commands);
    selection.removeAllRanges();
    selection.addRange(range);
    copyStatus.textContent = 'Commands selected. Press Ctrl+C or Command+C.';
  }
});
