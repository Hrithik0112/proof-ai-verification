import { Channel, invoke } from '@tauri-apps/api/core';
import { ArrowDownToLine, ArrowLeft, ArrowRight, Check, ChevronsUpDown, ChevronRight, CircleHelp, ClipboardList, Database, FileText, FolderGit2, Gauge, History, KeyRound, ListChecks, LoaderCircle, Play, Plus, Settings2, ShieldCheck, Sparkles, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import type { Criterion, Draft, Mode, Page, Preview, Project, Report, Requirements, RunLine, RunRequest, Settings, Summary, Update } from './types';
import { RunPage, VerdictPill } from './RunPage';
import { CardTitle, Modal, Title } from './ui';
import { VerificationRelay } from './VerificationRelay';

const proofMark = new URL('../src-tauri/icons/icon.png', import.meta.url).href;
const EXAMPLE_SPEC = '# Todo reliability\n\n- A todo remains visible after the page reloads.\n- An unauthenticated request to the private API is denied.\n';
const steps = [
  { page: 'requirements', title: 'Requirements', Icon: FileText },
  { page: 'plan', title: 'Plan review', Icon: ListChecks },
  { page: 'run', title: 'Run & evidence', Icon: Gauge },
] as const;

function errorMessage(error: unknown) { return error instanceof Error ? error.message : String(error); }
function displayPath(path: string) { return path.replace(/^\/Users\/[^/]+/, '~'); }

export function App() {
  const [page, setPage] = useState<Page>('requirements');
  const [project, setProject] = useState<Project | null>(null);
  const [spec, setSpec] = useState('');
  const [requirements, setRequirements] = useState<Requirements | null>(null);
  const [requirementsApproved, setRequirementsApproved] = useState(false);
  const [mode, setMode] = useState<Mode>('pre_implementation');
  const [draftText, setDraftText] = useState('');
  const [planDigest, setPlanDigest] = useState('');
  const [fetch, setFetch] = useState(false);
  const [preview, setPreview] = useState<{ kind: 'requirements' | 'plan'; value: Preview } | null>(null);
  const [history, setHistory] = useState<Summary[] | null>(null);
  const [report, setReport] = useState<Report | null>(null);
  const [lines, setLines] = useState<RunLine[]>([]);
  const [runLabel, setRunLabel] = useState('');
  const [running, setRunning] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ text: string; error: boolean } | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [key, setKey] = useState('');

  useEffect(() => {
    if (page === 'history') invoke<Summary[]>('history').then(setHistory).catch(error => setNotice({ text: errorMessage(error), error: true }));
    if (page === 'settings') invoke<Settings>('settings').then(setSettings).catch(error => setNotice({ text: errorMessage(error), error: true }));
  }, [page]);

  async function perform(task: () => Promise<void>) {
    setNotice(null);
    setBusy(true);
    try { await task(); } catch (error) { setNotice({ text: errorMessage(error), error: true }); }
    finally { setBusy(false); }
  }

  function go(next: Page) { setNotice(null); setPage(next); }
  function editSpec(next: string) { setSpec(next); updateRequirements(null); }
  function updateRequirements(next: Requirements | null) {
    setRequirements(next); setRequirementsApproved(false); setDraftText(''); setPlanDigest('');
  }
  function editDraft(next: string) { setDraftText(next); setPlanDigest(''); }

  function chooseProject() {
    return perform(async () => {
      const next = await invoke<Project | null>('pick_project');
      if (next) { setProject(next); editDraft(''); setReport(null); setPage('requirements'); }
    });
  }

  function extractLocal() {
    return perform(async () => updateRequirements(await invoke<Requirements>('criteria_from_spec', { spec })));
  }

  function reviewSharing(kind: 'requirements' | 'plan') {
    return perform(async () => {
      const value = kind === 'requirements'
        ? await invoke<Preview>('extraction_preview', { spec })
        : await invoke<Preview>('plan_preview', { requirements, mode });
      setPreview({ kind, value });
    });
  }

  function sendPreview() {
    if (!preview) return;
    const { kind, value } = preview;
    setPreview(null);
    return perform(async () => {
      if (kind === 'requirements') updateRequirements(await invoke<Requirements>('extract_requirements', { spec, digest: value.sha256 }));
      else editDraft(JSON.stringify(await invoke<Draft>('draft_plan', { requirements, mode, digest: value.sha256 }), null, 2));
    });
  }

  async function openReport(runId: number) {
    setReport(await invoke<Report>('report', { runId }));
  }

  async function start(request: RunRequest, label: string) {
    setNotice(null); setReport(null); setLines([]); setRunning(true); setRunLabel(label); setPage('run');
    const updates = new Channel<Update>();
    updates.onmessage = update => {
      if (update.type === 'finished') {
        setRunning(false);
        void openReport(update.report.run_id).catch(error => setNotice({ text: errorMessage(error), error: true }));
      } else if (update.type === 'error') {
        setNotice({ text: update.message, error: true }); setRunning(false);
      } else {
        const event = update.event;
        if (event.type === 'preparing') setRunLabel('Preparing source snapshot');
        if (event.type === 'started') setRunLabel(`Run ${event.run_id}`);
        if ('check_id' in event) {
          setLines(lines => {
            const line = lines.find(line => line.id === event.check_id)
              ?? { id: event.check_id, state: 'running' as const, stdout: '', stderr: '', truncated: false };
            const next: RunLine = event.type === 'logs' ? { ...line, stdout: event.stdout, stderr: event.stderr, truncated: event.truncated }
              : { ...line, state: event.type === 'check_finished' ? event.verdict : 'running' };
            return lines.some(item => item.id === line.id) ? lines.map(item => item.id === line.id ? next : item) : [...lines, next];
          });
        }
      }
    };
    try { await invoke('start_run', { request, updates }); }
    catch (error) { setRunning(false); setNotice({ text: errorMessage(error), error: true }); }
  }

  function startApproved() { return start({ kind: 'plan', draft: JSON.parse(draftText) as Draft, fetch }, 'Starting verification'); }

  return <div className="shell">
    <header className="appbar">
      <div className="brand"><img className="brand-mark" src={proofMark} alt="" width={34} height={34}/><span>Proof</span></div>
      <button className="project-picker" onClick={chooseProject} disabled={busy || running}
        aria-label={project ? 'Change repository' : 'Choose repository'} title={project?.path}>
        <span className="project-icon"><FolderGit2 size={16}/></span>
        <span className="project-label"><strong>{project?.name ?? 'Choose repo'}</strong>{project && <small>{displayPath(project.path)}</small>}</span>
        <ChevronsUpDown size={14}/>
      </button>
      <div className="app-status">
        {running ? <button className="pill working" onClick={() => go('run')}><span className="pulse"/> Run in progress</button>
          : <span className="local-status"><span className="status-dot"/>Local workspace</span>}
      </div>
    </header>
    <aside className="sidebar">
      <nav aria-label="Workspace">
        <div className="nav-label">Verification</div>
        {steps.map(({ page: item, title, Icon }) => <button key={item} className={page === item ? 'nav active' : 'nav'} onClick={() => go(item)} aria-current={page === item ? 'page' : undefined}>
          <Icon size={17}/>{title}{item === 'requirements' && requirementsApproved && <Check size={14} className="nav-end" aria-label="Approved"/>}
          {item === 'plan' && planDigest && <Check size={14} className="nav-end" aria-label="Approved"/>}
          {item === 'run' && running && <span className="pulse nav-end" aria-label="Running"/>}
        </button>)}
        <div className="nav-section"/>
        <button className={`nav ${page === 'history' ? 'active' : ''}`} onClick={() => go('history')} aria-current={page === 'history' ? 'page' : undefined}><History size={17}/> Run history</button>
        <button className={`nav ${page === 'settings' ? 'active' : ''}`} onClick={() => go('settings')} aria-current={page === 'settings' ? 'page' : undefined}><Settings2 size={17}/> Settings</button>
      </nav>
    </aside>
    <main className="main">
      <div className="body">
        {notice && <div className={`notice ${notice.error ? 'error' : ''}`} role={notice.error ? 'alert' : 'status'}>{notice.text}<button className="icon-button" aria-label="Dismiss message" onClick={() => setNotice(null)}><X size={16}/></button></div>}
        {page === 'requirements' && <>
          <section className="requirements-hero" aria-labelledby="requirements-heading">
            <div className="hero-copy">
              <h1 id="requirements-heading">Define requirements</h1>
              <p>Describe the behaviors Proof should verify in your repository.</p>
              <button className="button hero-button" onClick={() => start({ kind: 'demo' }, 'Starting fixture demo')} disabled={running || busy}>
                <Play size={15}/>Run demo
              </button>
            </div>
            <VerificationRelay/>
          </section>
          <div className="columns requirements-grid">
            <section className="card editor-card">
              <CardTitle icon={<FileText size={17}/>} title="Specification"
                action={!spec.trim() && <button className="button ghost compact" disabled={busy} onClick={() => editSpec(EXAMPLE_SPEC)}>Use example</button>}/>
              <label className="sr-only" htmlFor="specification">Specification</label>
              <textarea id="specification" className="spec" value={spec} disabled={busy}
                placeholder={'Write one behavior per line.\n\n- A todo stays visible after reload.\n- A signed-out user cannot open a private page.'}
                onChange={event => editSpec(event.target.value)} spellCheck={false}/>
              <div className="card-footer"><span className="editor-format">Markdown</span>
                <div className="button-row"><button className="button secondary" onClick={() => reviewSharing('requirements')} disabled={busy || !spec.trim()}><Sparkles size={15}/>Extract with OpenAI</button>
                  <button className="button primary" onClick={extractLocal} disabled={busy || !spec.trim()}><ClipboardList size={15}/>Use checklist</button></div></div>
            </section>
            <section className="card review-card">
              <CardTitle icon={<ListChecks size={17}/>} title="Acceptance criteria"
                detail={requirements ? `${requirements.criteria.length} ${requirements.criteria.length === 1 ? 'criterion' : 'criteria'}` : undefined}/>
              {requirements ? <>
                <div className="criteria-list">{requirements.criteria.map((item, index) => <CriterionEditor key={item.id} item={item} disabled={busy} change={criterion => updateRequirements({ criteria: requirements.criteria.map((old, position) => position === index ? criterion : old) })}/>)}</div>
                <div className="card-footer end"><button className="button primary" disabled={busy} onClick={() => perform(async () => { await invoke('approve_requirements', { requirements }); setRequirementsApproved(true); setPage('plan'); })}>Approve criteria<ArrowRight size={16}/></button></div>
              </> : <div className="empty criteria-empty">
                <div className="empty-mark"><ListChecks size={23}/></div>
                <h3>No criteria yet</h3>
                <p>Create a checklist from your specification, then review what each check needs to prove.</p>
              </div>}
            </section>
          </div>
        </>}
        {page === 'plan' && <>
          <Title title="Plan review" description="Review the checks and approve the exact plan that will run." action={<button className="button secondary" onClick={() => go('requirements')}><ArrowLeft size={16}/>Requirements</button>}/>
          {!requirementsApproved || !project ? <section className="card empty wide"><div className="empty-mark"><FolderGit2 size={22}/></div><h3>{!project ? 'Choose a repository' : 'Approve acceptance criteria'}</h3><p>A plan connects approved criteria to a selected Git repository.</p><button className="button primary" disabled={busy || running} onClick={!project ? chooseProject : () => go('requirements')}>{!project ? 'Choose repository' : 'Review criteria'}</button></section> : <>
            <div className="toolbar plan-toolbar"><label>Planning mode<select value={mode} disabled={busy || running} onChange={event => { setMode(event.target.value as Mode); editDraft(''); }}><option value="pre_implementation">Pre-implementation</option><option value="retrospective">Retrospective</option></select></label>
              <div className="button-row"><button className="button secondary" disabled={busy || running} onClick={() => reviewSharing('plan')}><Sparkles size={16}/>Draft with OpenAI</button>
                <button className="button primary" disabled={busy || running} onClick={() => perform(async () => editDraft(JSON.stringify(await invoke<Draft>('plan_template', { requirements, mode }), null, 2)))}><Plus size={16}/>Create draft</button></div></div>
            {draftText ? <PlanEditor text={draftText} onChange={editDraft} digest={planDigest} fetch={fetch} setFetch={value => { setFetch(value); setPlanDigest(''); }} busy={busy || running}
              approve={() => perform(async () => setPlanDigest(await invoke<string>('approve_plan', { draft: JSON.parse(draftText), fetch })))} run={startApproved}/> : <section className="card empty wide"><div className="empty-mark"><ListChecks size={22}/></div><h3>No plan drafted</h3><p>Create an editable draft or ask OpenAI to propose checks.</p></section>}
          </>}
        </>}
        {page === 'run' && <RunPage report={report} lines={lines} label={runLabel} running={running} busy={busy} goPlan={() => go('plan')}
          cancel={() => perform(async () => { await invoke('cancel_run'); setRunLabel('Stopping verification'); })}
          rerun={id => start({ kind: 'rerun', run_id: id }, `Rerunning ${id}`)} onError={text => setNotice({ text, error: true })}/>}
        {page === 'history' && <>
          <Title title="Run history" description="Inspect previous runs and replay their archived source."/>
          <section className="card history-card">
            <CardTitle icon={<History size={17}/>} title="Recent runs" detail={history ? `${history.length} ${history.length === 1 ? 'run' : 'runs'}` : undefined}/>
            {history === null ? <div className="loading inset" role="status"><LoaderCircle className="spin" size={17}/> Loading runs</div>
              : history.length ? <table><thead><tr><th>Run</th><th>Project</th><th>Verdict</th><th>Started</th><th><span className="sr-only">Open report</span></th></tr></thead>
              <tbody>{history.map(run => <tr key={run.run_id}><td className="mono">#{run.run_id}</td><td>{run.project === 'built-in fixtures' ? 'Fixture demo' : run.project.split('/').at(-1)}</td><td><VerdictPill value={run.verdict}/>{run.evidence_intact === false && <small className="muted"> Evidence integrity error</small>}</td><td>{new Date(run.started_at_ms).toLocaleString()}</td><td><button className="icon-button" aria-label={`Open run ${run.run_id}`} onClick={() => perform(async () => { await openReport(run.run_id); setPage('run'); })}><ChevronRight size={18}/></button></td></tr>)}</tbody></table>
              : <div className="empty"><div className="empty-mark"><History size={22}/></div><h3>No runs yet</h3><p>Completed and interrupted runs appear here.</p></div>}
          </section>
        </>}
        {page === 'settings' && <>
          <Title title="Settings" description="Manage the local runner, provider credential, and evidence store."/>
          {!settings ? <div className="loading"><LoaderCircle className="spin" size={19}/> Checking local settings</div> : <div className="settings-stack">
            <section className="card"><CardTitle icon={<KeyRound size={17}/>} title="OpenAI" detail={settings.provider_configured ? 'Keychain configured' : 'No stored key'}/><div className="settings-content">
              <p>Proof stores the API key in macOS Keychain. Provider requests require your review.</p><form className="button-row" onSubmit={event => { event.preventDefault(); void perform(async () => { await invoke('save_provider_key', { key }); setKey(''); setSettings({ ...settings, provider_configured: true }); setNotice({ text: 'API key saved in Keychain', error: false }); }); }}>
                <label className="sr-only" htmlFor="api-key">OpenAI API key</label><input type="password" autoComplete="off" id="api-key" placeholder="OpenAI API key" value={key} onChange={event => setKey(event.target.value)}/><button className="button primary" disabled={busy || !key}>Save key</button></form>
            </div></section>
            <section className="card"><CardTitle icon={<ShieldCheck size={17}/>} title="Docker sandbox" detail={settings.docker.version ? `Docker ${settings.docker.version}` : 'Unavailable'}/><div className="settings-content">
              <div className="status-list"><div>Node runner <strong>{settings.docker.runner_ready ? 'Ready' : 'Image required'}</strong></div><div>Playwright sidecar <strong>{settings.docker.browser_ready ? 'Ready' : 'Image required'}</strong></div></div>
              {settings.docker.error && <p className="muted">Start Docker Desktop to prepare the pinned images. {settings.docker.error}</p>}
              <div className="button-row"><button className="button secondary" disabled={busy} onClick={() => perform(async () => setSettings(await invoke<Settings>('settings')))}>Refresh status</button><button className="button primary" disabled={busy || running || !settings.docker.version} onClick={() => perform(async () => { const docker = await invoke<Settings['docker']>('prepare_docker'); setSettings({ ...settings, docker }); })}><ArrowDownToLine size={16}/>{busy ? 'Preparing…' : 'Prepare images'}</button></div>
            </div></section>
            <section className="card store-card"><CardTitle icon={<Database size={17}/>} title="Evidence store"/><div className="settings-content"><code>{displayPath(settings.store_directory)}</code></div></section>
          </div>}
        </>}
      </div>
    </main>
    {preview && <Modal title="Review OpenAI request" close={() => setPreview(null)}><p>This exact request will be sent to <code>{preview.value.endpoint}</code>.</p><pre>{JSON.stringify(preview.value.request, null, 2)}</pre><p className="muted mono digest">{preview.value.sha256}</p><div className="button-row end"><button className="button secondary" onClick={() => setPreview(null)}>Cancel</button><button className="button primary" onClick={sendPreview}><ShieldCheck size={16}/>Approve and send</button></div></Modal>}
  </div>;
}

function CriterionEditor({ item, disabled, change }: { item: Criterion; disabled: boolean; change: (item: Criterion) => void }) {
  return <div className="criterion"><div className="criterion-header"><code>{item.id}</code><label><input type="checkbox" checked={item.required} disabled={disabled} onChange={event => change({ ...item, required: event.target.checked })}/>Required</label></div>
    <textarea aria-label={`Statement for ${item.id}`} value={item.statement} disabled={disabled} onChange={event => change({ ...item, statement: event.target.value })}/>
    {item.ambiguity && <p className="muted"><CircleHelp size={14}/>{item.ambiguity}</p>}
  </div>;
}

function PlanEditor({ text, onChange, digest, fetch, setFetch, busy, approve, run }: { text: string; onChange: (text: string) => void; digest: string; fetch: boolean; setFetch: (value: boolean) => void; busy: boolean; approve: () => void; run: () => void }) {
  let draft: Draft | undefined;
  try {
    const value: unknown = JSON.parse(text);
    if (value && typeof value === 'object' && !Array.isArray(value)) draft = value as Draft;
  } catch { /* leave the editor available */ }
  const checks = Array.isArray(draft?.checks) ? draft.checks.filter(item => item && typeof item.id === 'string' && typeof item.action?.type === 'string') : [];
  const gaps = Array.isArray(draft?.unverified) ? draft.unverified.filter(item => item && typeof item.criterion_id === 'string' && typeof item.reason === 'string') : [];
  return <div className="columns plan-grid">
    <section className="card editor-card"><CardTitle icon={<FileText size={17}/>} title="Plan" detail="JSON"/>
      <textarea className="spec plan-json" aria-label="Plan JSON" value={text} onChange={event => onChange(event.target.value)} spellCheck={false} disabled={busy}/></section>
    <section className="card review-card"><CardTitle icon={<ListChecks size={17}/>} title="Approval" detail={digest ? 'Approved' : 'Review pending'}/><div className="plan-review">
      {draft ? <><h3>Checks</h3><div className="plan-checks">{checks.length ? checks.map((check, index) => <div key={`${check.id}-${index}`}><strong>{check.id}</strong><span>{check.action.type.replaceAll('_', ' ')}</span></div>) : <p className="muted">No executable checks in this draft</p>}</div>
        <h3>Unverified criteria</h3>{gaps.length ? <ul className="plan-gaps">{gaps.map((item, index) => <li key={index}><code>{item.criterion_id}</code> {item.reason}</li>)}</ul> : <p className="muted">No gaps listed</p>}</> : <p className="muted">Fix the JSON to review this plan.</p>}
      <label className="fetch-option"><input type="checkbox" checked={fetch} disabled={busy} onChange={event => setFetch(event.target.checked)}/><span>Allow public npm dependency fetching</span></label>
      {digest && <p className="digest" title={digest}><Check size={14}/> {digest}</p>}</div>
      <div className="card-footer end"><button className="button secondary" disabled={busy || !draft} onClick={approve}>Approve plan</button><button className="button primary" disabled={busy || !digest} onClick={run}><Play size={16}/>Run verification</button></div>
    </section>
  </div>;
}
