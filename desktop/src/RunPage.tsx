import { invoke } from '@tauri-apps/api/core';
import { ArrowDownToLine, Check, ChevronRight, Clock3, FileCheck2, FileCode2, FlaskConical, Gauge, Image, Layers3, LoaderCircle, Minus, RotateCcw, Square, Terminal, TriangleAlert, X } from 'lucide-react';
import { useState } from 'react';
import type { Artifact, Check as CheckResult, Report, RunLine, Verdict } from './types';
import { CardTitle, Modal, Title } from './ui';

const verdicts = {
  passed: { text: 'Passed', Icon: Check }, failed: { text: 'Failed', Icon: X },
  blocked: { text: 'Blocked', Icon: TriangleAlert }, inconclusive: { text: 'Inconclusive', Icon: Minus },
  skipped: { text: 'Skipped', Icon: Minus }, running: { text: 'Running', Icon: LoaderCircle },
};

export function VerdictPill({ value }: { value: Verdict | 'running' }) {
  const { text, Icon } = verdicts[value] ?? verdicts.inconclusive;
  return <span className={`verdict ${value}`}><Icon size={13} className={value === 'running' ? 'spin' : undefined}/>{text}</span>;
}

interface Props {
  report: Report | null;
  lines: RunLine[];
  label: string;
  running: boolean;
  busy: boolean;
  cancel: () => void;
  goPlan: () => void;
  rerun: (id: number) => void;
  onError: (text: string) => void;
}

export function RunPage({ report, lines, label, running, busy, cancel, goPlan, rerun, onError }: Props) {
  const [selection, select] = useState('');
  const [tab, setTab] = useState<'logs' | 'observations' | 'artifacts'>('logs');
  const [photo, setPhoto] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const sandbox = report?.kind === 'sandbox' && report.result;
  const checks = report?.result?.checks ?? [];
  const checkNames = checks.length ? checks.map(item => ({ id: item.check_id, state: item.verdict, duration: item.duration_ms }))
    : sandbox ? [{ id: 'sandbox', state: report.verdict, duration: 0 }]
    : lines.map(item => ({ id: item.id, state: item.state, duration: 0 }));
  const firstFailure = report ? checkNames.find(item => item.state === 'failed')?.id : undefined;
  const selected = checkNames.some(item => item.id === selection) ? selection : firstFailure ?? checkNames[0]?.id;
  const check = checks.find(item => item.check_id === selected);
  const live = lines.find(item => item.id === selected);
  const artifacts = report?.evidence.filter(item => item.check_id === selected) ?? [];
  const checkCount = checks.length || checkNames.length;

  function handleError(error: unknown) { onError(error instanceof Error ? error.message : String(error)); }
  async function viewArtifact(artifact: Artifact) {
    if (!report) return;
    setOpening(true);
    try {
      if (artifact.kind === 'screenshot') setPhoto(await invoke<string>('screenshot', { runId: report.run_id, digest: artifact.sha256 }));
      if (artifact.kind === 'trace') await invoke('export_trace', { runId: report.run_id, digest: artifact.sha256 });
    } catch (error) { handleError(error); }
    finally { setOpening(false); }
  }

  return <>
    <Title title={report ? `Run #${report.run_id}` : 'Run & evidence'}
      description={report ? `${report.project === 'built-in fixtures' ? 'Fixture demo' : report.project.split('/').at(-1)} · ${new Date(report.started_at_ms).toLocaleString()}` : 'Follow verification progress and inspect the evidence for each check.'}
      action={running ? <button className="button secondary" disabled={busy} onClick={cancel}><Square size={15}/>Cancel run</button>
        : report ? <div className="button-row"><button className="button secondary" disabled={busy || opening} onClick={() => void invoke('export_report', { runId: report.run_id }).catch(handleError)}><ArrowDownToLine size={16}/>Export JSON</button>
          <button className="button primary" disabled={busy || !report.replayable} onClick={() => rerun(report.run_id)}><RotateCcw size={16}/>Rerun</button></div> : undefined}/>
    {!running && !report ? <section className="card empty wide"><div className="empty-mark"><FlaskConical size={24}/></div><h3>No report selected</h3><p>Run an approved plan or open a previous run from history.</p><button className="button primary" onClick={goPlan}>Go to plan review<ChevronRight size={16}/></button></section> : <>
      <section className="run-metrics">
        <div className="metric"><Gauge size={18}/><span>Verdict</span><VerdictPill value={report?.verdict ?? 'running'}/></div>
        <div className="metric"><Layers3 size={18}/><span>Checks</span><strong>{checkCount || '—'}</strong></div>
        <div className="metric"><FileCheck2 size={18}/><span>Evidence</span><strong>{report ? report.evidence_intact ? 'Verified' : 'Integrity error' : 'Collecting'}</strong></div>
        <div className="metric source"><FileCode2 size={18}/><span>Source digest</span><strong className="mono" title={report?.source_sha256 ?? undefined}>{report?.source_sha256?.slice(0, 12) ?? '—'}</strong></div>
      </section>
      {running && <div className="loading live" role="status"><LoaderCircle size={17} className="spin"/>{label}</div>}
      <div className="columns run-grid">
        <section className="card check-list"><CardTitle icon={<Clock3 size={17}/>} title="Timeline"/>
          {checkNames.length ? checkNames.map(item => <button key={item.id} className={item.id === selected ? 'check-row selected' : 'check-row'} aria-pressed={item.id === selected} onClick={() => select(item.id)}><span><strong>{item.id}</strong>{item.duration > 0 && <small>{item.duration} ms</small>}</span><VerdictPill value={item.state}/></button>)
            : <p className="empty-small muted">Waiting for the first check.</p>}
        </section>
        <section className="card evidence-card"><CardTitle icon={<Terminal size={17}/>} title="Evidence" detail={selected}/>
          <div className="tabs" aria-label="Evidence views">{(['logs', 'observations', 'artifacts'] as const).map(item => <button key={item} className={tab === item ? 'tab active' : 'tab'} aria-pressed={tab === item} onClick={() => setTab(item)}>{item}</button>)}</div>
          {tab === 'logs' && <LogView check={check} live={live} sandbox={sandbox || null}/>}
          {tab === 'observations' && <div className="evidence-body">{check?.evidence.some(item => item.observations?.length) ? check.evidence.flatMap(item => item.observations ?? []).map((item, index) => <div className="assertion" key={index}><div><strong>{item.label}</strong><VerdictPill value={item.matched ? 'passed' : 'failed'}/></div><p><span>Expected</span><code>{JSON.stringify(item.expected)}</code></p><p><span>Actual</span><code>{JSON.stringify(item.actual)}</code></p></div>) : <p className="muted">No assertion observations for this check.</p>}</div>}
          {tab === 'artifacts' && <div className="evidence-body artifact-list">{artifacts.length ? artifacts.map((item, index) => <div key={`${item.sha256}-${index}`} className="artifact"><span>{item.kind === 'screenshot' ? <Image size={17}/> : <FileCode2 size={17}/>}</span><div><strong>{item.kind.replaceAll('_', ' ')}</strong><small>{Math.ceil(item.bytes / 1024)} KiB · {item.verified ? 'Verified' : 'Integrity error'}</small></div>
            {['screenshot', 'trace'].includes(item.kind) && <button className="button compact secondary" disabled={!item.verified || opening} onClick={() => viewArtifact(item)}>{item.kind === 'screenshot' ? 'View' : 'Save trace'}</button>}</div>) : <p className="muted">No artifacts for this check.</p>}</div>}
        </section>
      </div>
      {report?.result?.criteria?.length ? <section className="card coverage"><CardTitle icon={<Layers3 size={17}/>} title="Requirement coverage"/>
        {report.result.criteria.map(criterion => <div key={criterion.criterion_id} className="coverage-row"><code>{criterion.criterion_id}</code><span>{[criterion.check_ids.join(', '), criterion.reason].filter(Boolean).join(' · ')}</span><VerdictPill value={criterion.verdict}/></div>)}</section> : null}
    </>}
    {photo && <Modal title="Browser screenshot" close={() => setPhoto(null)}><img className="screenshot" src={`data:image/png;base64,${photo}`} alt="Browser screenshot captured by the verifier"/></Modal>}
  </>;
}

function LogView({ check, live, sandbox }: { check?: CheckResult; live?: RunLine; sandbox: Report['result'] }) {
  const stdout = check?.evidence.find(item => item.type === 'stdout');
  const stderr = check?.evidence.find(item => item.type === 'stderr');
  const out = stdout?.text ?? sandbox?.stdout?.text ?? live?.stdout ?? '';
  const err = stderr?.text ?? sandbox?.stderr?.text ?? live?.stderr ?? '';
  return <div className="evidence-body log-view">
    {check?.reason && <div className="check-reason"><strong>{check.reason.code.replaceAll('_', ' ')}</strong>{check.reason.message && <p>{check.reason.message}</p>}</div>}
    {out && <><div className="stream-label">stdout</div><pre>{out}</pre></>}
    {err && <><div className="stream-label">stderr</div><pre>{err}</pre></>}
    {!out && !err && <p className="muted">No process output for this check.</p>}
    {(stdout?.truncated || stderr?.truncated || live?.truncated) && <p className="muted">Output truncated to the evidence limit.</p>}
  </div>;
}
