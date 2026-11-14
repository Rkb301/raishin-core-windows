import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type { Boot, GitStatus, Observation, Project, Receipt, ScanResult, Snapshot } from './types';
import ConversationCore from './ConversationCore';

type Page = 'Core' | 'Overview' | 'Projects' | 'Models' | 'Activity' | 'Settings';
const pages: Page[] = ['Core', 'Overview', 'Projects', 'Models', 'Activity', 'Settings'];
const subtitles: Record<Page, string> = {
  Core: 'Aster & Lyra. A conversation that stays with you.',
  Overview: 'Your machine. Observed, not assumed.', Projects: 'A workspace begins with your permission.',
  Models: 'Local intelligence, with its actual state in view.', Activity: 'Every action leaves an honest receipt.',
  Settings: 'Your Core. Your boundaries.',
};
export const bytes = (value: number) => `${(value / 1024 ** 3).toFixed(1)} GiB`;
const stamp = (value: number) => new Date(value).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
const failure = (error: unknown) => error instanceof Error ? error.message : String(error);
export const isStale = (observedAt: number, now: number) => now - observedAt > 20_000;
const samePath = (a: string, b: string) => a.replace(/\\/g, '/').replace(/\/$/, '').toLowerCase() === b.replace(/\\/g, '/').replace(/\/$/, '').toLowerCase();

function Mark({ small = false }: { small?: boolean }) {
  return <svg className={small ? 'mark small' : 'mark'} viewBox="0 0 40 48" fill="none" aria-hidden="true"><path d="M23 2 5 27h13l-3 19 20-28H22l1-16Z" fill="currentColor" /><path d="M31 3h6M3 40h6" stroke="currentColor" strokeWidth="2" /></svg>;
}
function Icon({ name }: { name: Page }) {
  const paths: Record<Page, ReactNode> = {
    Core: <><path d="M4 4h16v12H9l-5 4V4Z" /><path d="m13 6-4 5h4l-2 4 5-6h-4l1-3Z" /></>,
    Overview: <><rect x="3" y="3" width="7" height="7" rx="1" /><rect x="14" y="3" width="7" height="7" rx="1" /><rect x="3" y="14" width="7" height="7" rx="1" /><rect x="14" y="14" width="7" height="7" rx="1" /></>,
    Projects: <path d="M3 6h7l2 3h9v11H3V6Zm0 4h18" />,
    Models: <><rect x="6" y="6" width="12" height="12" rx="2" /><path d="M9 2v4m6-4v4M9 18v4m6-4v4M2 9h4m-4 6h4m12-6h4m-4 6h4M10 10h4v4h-4z" /></>,
    Activity: <path d="M3 12h4l3-7 4 14 3-7h4" />,
    Settings: <><path d="M4 7h16M4 17h16" /><circle cx="9" cy="7" r="3" /><circle cx="15" cy="17" r="3" /></>,
  };
  return <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{paths[name]}</svg>;
}
function Badge({ children, tone = '' }: { children: ReactNode; tone?: string }) { return <span className={`badge ${tone}`}>{children}</span>; }
function StateBadge<T>({ observation, now, enabled }: { observation?: Observation<T>; now: number; enabled: boolean }) {
  const state = observation ? isStale(observation.observedAt, now) ? 'stale' : observation.status : enabled ? 'pending' : 'disabled';
  return <Badge tone={state === 'ready' ? 'good' : state === 'stale' ? 'warning' : state === 'malformed' ? 'error' : ''}>{state}</Badge>;
}
function Evidence<T>({ observation, now }: { observation?: Observation<T>; now: number }) {
  if (!observation) return <div className="evidence">Awaiting an observation</div>;
  const stale = isStale(observation.observedAt, now);
  return <div className="evidence"><span className={`state-dot ${stale ? 'warning' : observation.status === 'ready' ? 'ready' : observation.status === 'malformed' ? 'error' : ''}`} /><span>{stale ? 'STALE' : observation.status.toUpperCase()} · {stamp(observation.observedAt)}</span><span className="source">{observation.source}</span></div>;
}
function Empty({ title, children }: { title: string; children: ReactNode }) { return <div className="empty"><span className="empty-symbol" aria-hidden="true">／</span><h3>{title}</h3><p>{children}</p></div>; }
function Meter({ value, label }: { value: number; label: string }) { return <div className="meter" role="meter" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(value)}><span style={{ width: `${Math.min(100, Math.max(0, value))}%` }} /></div>; }

export default function App() {
  const [page, setPage] = useState<Page>('Overview');
  const [coreVisited, setCoreVisited] = useState(false);
  const [coreGenerating, setCoreGenerating] = useState(false);
  const [boot, setBoot] = useState<Boot | null>(null);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [noticeTone, setNoticeTone] = useState('success');
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [now, setNow] = useState(Date.now());
  const [path, setPath] = useState('');
  const [scan, setScan] = useState<ScanResult | null>(null);
  const [scanning, setScanning] = useState(false);
  const [git, setGit] = useState<Record<string, GitStatus>>({});
  const [gitErrors, setGitErrors] = useState<Record<string, string>>({});
  const [grantProject, setGrantProject] = useState<Project | null>(null);
  const polling = useRef(false);
  const readyReported = useRef(false);
  const observing = useRef(false);
  const modal = useRef<HTMLDialogElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);

  const loadBoot = useCallback(async () => { try { setBoot(await invoke<Boot>('get_boot')); setError(''); } catch (err) { setError(failure(err)); } }, []);
  useEffect(() => { void loadBoot(); }, [loadBoot]);
  useEffect(() => {
    if (!boot || readyReported.current) return;
    let secondFrame = 0;
    const firstFrame = requestAnimationFrame(() => {
      secondFrame = requestAnimationFrame(() => {
        if (readyReported.current) return;
        readyReported.current = true;
        void invoke<number>('ui_ready').catch(() => undefined);
      });
    });
    return () => { cancelAnimationFrame(firstFrame); cancelAnimationFrame(secondFrame); };
  }, [boot]);
  const refresh = useCallback(async () => {
    if (polling.current) return;
    polling.current = true; setRefreshing(true);
    try { const result = await invoke<Snapshot>('collect_snapshot'); if (observing.current) setSnapshot(result); }
    catch (err) { setError(`Observation failed. Retained readings age into stale state. ${failure(err)}`); }
    finally { polling.current = false; setRefreshing(false); }
  }, []);
  useEffect(() => {
    observing.current = !!boot?.settings.observationEnabled;
    if (!observing.current) { setSnapshot(null); return; }
    void refresh();
    const interval = window.setInterval(() => { if (!document.hidden) void refresh(); }, 5000);
    const visible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener('visibilitychange', visible);
    return () => { clearInterval(interval); document.removeEventListener('visibilitychange', visible); };
  }, [boot?.settings.observationEnabled, boot?.settings.modelFilesEnabled, refresh]);
  useEffect(() => { const interval = setInterval(() => setNow(Date.now()), 1000); return () => clearInterval(interval); }, []);
  useEffect(() => { if (grantProject) modal.current?.showModal(); else modal.current?.close(); }, [grantProject]);

  const act = async (task: () => Promise<void>) => { setBusy(true); setError(''); setNotice(''); setNoticeTone('success'); try { await task(); } catch (err) { setError(failure(err)); } finally { setBusy(false); } };
  const preferences = (observationEnabled: boolean, modelFilesEnabled: boolean) => act(async () => { setBoot(await invoke<Boot>('set_preferences', { observationEnabled, modelFilesEnabled })); setNotice('Preferences saved on this machine.'); });
  const checkGit = useCallback(async (id: string) => {
    try { const status = await invoke<GitStatus>('project_status', { id }); setGit(previous => ({ ...previous, [id]: status })); setGitErrors(previous => ({ ...previous, [id]: '' })); }
    catch (err) { setGitErrors(previous => ({ ...previous, [id]: failure(err) })); }
  }, []);
  useEffect(() => { if (page === 'Projects') boot?.settings.projects.forEach(project => { void checkGit(project.id); }); }, [page, boot?.settings.projects, checkGit]);
  const register = (projectPath: string) => act(async () => { setBoot(await invoke<Boot>('register_project', { path: projectPath })); setNotice('Folder registered. Launch access remains a separate grant.'); });
  const grant = (project: Project, enabled: boolean) => act(async () => { setBoot(await invoke<Boot>('set_launch_grant', { id: project.id, enabled })); setGrantProject(null); setNotice(enabled ? 'VS Code launch grant saved for this workspace.' : 'Launch grant revoked.'); });
  const launch = (project: Project) => act(async () => { const receipt = await invoke<Receipt>('launch_project', { id: project.id }); setBoot(previous => previous ? { ...previous, receipts: [receipt, ...previous.receipts.filter(item => item.id !== receipt.id)] } : previous); setNoticeTone(receipt.outcome === 'started' ? 'success' : receipt.outcome === 'failed' ? 'error' : 'warning'); setNotice(`${receipt.outcome}: ${receipt.detail}`); });
  const startScan = async () => {
    setScanning(true); setError(''); setScan(null);
    try { setScan(await invoke<ScanResult>('scan_projects', { path })); } catch (err) { setError(failure(err)); } finally { setScanning(false); }
  };
  const navigate = (next: Page) => { if (next === 'Core') setCoreVisited(true); setPage(next); requestAnimationFrame(() => heading.current?.focus()); };
  const system = snapshot?.system.data;
  const gpu = snapshot?.gpu.data;
  const ollama = snapshot?.ollama;
  const enabled = !!boot?.settings.observationEnabled;
  const known = boot?.settings.projects.find(project => samePath(project.path, boot.knownWorkspace));

  return <div className="app-shell">
    <a className="skip-link" href="#content">Skip to content</a>
    <aside className="sidebar" aria-label="Application navigation">
      <div className="brand"><Mark /><div>RAISHIN<span>CORE / 01</span></div></div>
      <div className="nav-caption">PERSONAL SYSTEMS</div>
      <nav>{pages.map((item, index) => <button key={item} className={`nav-item ${page === item ? 'selected' : ''}`} aria-current={page === item ? 'page' : undefined} onClick={() => navigate(item)}><Icon name={item} /><span>{item}</span><span className="nav-number" aria-hidden="true">0{index + 1}</span></button>)}</nav>
      <div className="sidebar-footer"><div className="local-indicator"><span className="state-dot" />LOCAL FIRST</div><p>Authority stays with you.</p><div className="version">REALITY CONSOLE <span>v0.1</span></div></div>
    </aside>
    <div className="workspace">
      <header className="topbar"><span className="breadcrumb">operator’S CORE <span>/</span> {page.toUpperCase()}</span><div className="topbar-right"><span>WINDOWS / LOCAL</span><span className="topbar-separator" /><span className="scope-label">MISSION 03</span></div></header>
      <main id="content" className={page === 'Core' ? 'core-page' : undefined}>
        <div className="page-heading"><div><div className="eyebrow">{page === 'Core' ? 'VOICE OF THE CORE' : 'REALITY CONSOLE'} <span>↗</span></div><h1 ref={heading} tabIndex={-1}>{page === 'Overview' ? 'In touch with your machine.' : page === 'Core' ? 'A little closer.' : page}</h1><p>{subtitles[page]}</p></div>{(page === 'Overview' || page === 'Models') && <button className="button secondary" onClick={() => void refresh()} disabled={!enabled || refreshing}>{refreshing ? 'Observing…' : '↻ Refresh'}</button>}</div>
        {coreGenerating && page !== 'Core' && <div className="banner" role="status"><span>A local conversation request is active.</span><button className="button secondary" onClick={() => navigate('Core')}>Return to Core / Stop</button></div>}
        {coreVisited && <ConversationCore hidden={page !== 'Core'} onGenerationChange={setCoreGenerating} />}
        {error && <div className="banner error" role="alert"><strong>Needs attention</strong><span>{error}</span>{!boot && <button className="button secondary" onClick={() => void loadBoot()}>Retry connection</button>}</div>}
        {boot?.recoveryNotice && <div className="banner warning" role="status"><strong>Settings recovery</strong><span>{boot.recoveryNotice}</span></div>}
        {notice && <div className={`banner ${noticeTone}`} role="status"><span>{notice}</span><button className="icon-button" aria-label="Dismiss notification" onClick={() => setNotice('')}>×</button></div>}
        {!boot && !error && <Empty title="Connecting to your Core">Reading the native host and local settings…</Empty>}
        {boot && !enabled && (page === 'Overview' || page === 'Models') && <section className="consent panel"><div className="consent-mark"><Mark /></div><div><div className="eyebrow">YOUR FIRST CONNECTION</div><h2>Let reality in.</h2><p>Allow read-only Windows CPU, memory, volume and NVIDIA observations, plus Ollama metadata at <code>127.0.0.1:11434</code>. No model starts or generation requests.</p><p className="muted">You can turn observation off at any time in Settings.</p><button className="button primary" disabled={busy} onClick={() => void preferences(true, boot.settings.modelFilesEnabled)}>Enable local observations <span>↗</span></button></div></section>}
        {boot && page === 'Overview' && <>
          <div className="section-heading"><h2>Machine pulse</h2><span>{enabled ? 'SAMPLED EVERY 5 SECONDS' : 'OBSERVATION DISABLED'}</span></div>
          <div className="metric-grid">
            <section className="panel metric"><div className="card-label">01 / PROCESSOR<StateBadge observation={snapshot?.system} now={now} enabled={enabled} /></div><div className="metric-value">{system ? system.cpuPercent.toFixed(1) : '—'}<small>{system ? '%' : ''}</small></div><p className="metric-name">{system?.cpuName ?? 'CPU observation unavailable'}</p>{system && <Meter value={system.cpuPercent} label="CPU utilization" />}<Evidence observation={snapshot?.system} now={now} /></section>
            <section className="panel metric"><div className="card-label">02 / MEMORY<span className="subtle">SYSTEM RAM</span></div><div className="metric-value">{system ? (system.ramUsed / 1024 ** 3).toFixed(1) : '—'}<small>{system ? 'GiB' : ''}</small></div><p className="metric-name">{system ? `of ${bytes(system.ramTotal)} usable memory` : 'Memory observation unavailable'}</p>{system && <Meter value={system.ramUsed / system.ramTotal * 100} label="Memory utilization" />}<Evidence observation={snapshot?.system} now={now} /></section>
            <section className="panel metric"><div className="card-label">03 / GRAPHICS<StateBadge observation={snapshot?.gpu} now={now} enabled={enabled} /></div><div className="metric-value">{gpu ? gpu.utilization.toFixed(0) : '—'}<small>{gpu ? '%' : ''}</small></div><p className="metric-name">{gpu?.name ?? 'NVIDIA observation unavailable'}</p>{gpu ? <p className="detail-line">VRAM {bytes(gpu.used)} / {bytes(gpu.total)}</p> : <p className="detail-line">{snapshot?.gpu.error ?? 'Read-only GPU metadata'}</p>}<Evidence observation={snapshot?.gpu} now={now} /></section>
          </div>
          {snapshot?.system.error && <div className="inline-error">System: {snapshot.system.error}</div>}
          <div className="overview-grid"><section className="panel storage-panel"><div className="panel-title"><h2>Windows volumes</h2><StateBadge observation={snapshot?.storage} now={now} enabled={enabled} /></div>{snapshot?.storage.data ? snapshot.storage.data.map(volume => <div className="volume" key={volume.mount}><div className="volume-icon" aria-hidden="true">▤</div><div className="volume-body"><div className="volume-line"><strong>{volume.mount}</strong><span>{bytes(volume.available)} free <span className="muted">/ {bytes(volume.total)}</span></span></div><Meter value={(volume.total - volume.available) / volume.total * 100} label={`${volume.mount} storage used`} /></div></div>) : <p className="empty-copy">{snapshot?.storage.error ?? 'Volume readings will appear after observation.'}</p>}{snapshot?.storage.data && snapshot.storage.error && <p className="inline-error" role="status">{snapshot.storage.error}</p>}<Evidence observation={snapshot?.storage} now={now} /><p className="footnote">Mounted Windows volume metadata only. No Linux partition access.</p></section>
          <section className="panel provider-panel"><div className="panel-title"><h2>Local intelligence</h2><StateBadge observation={ollama} now={now} enabled={enabled} /></div><div className="provider-name"><Icon name="Models" /><div><h3>Ollama</h3><code>127.0.0.1:11434</code></div></div><p>{ollama?.status === 'ready' ? `${ollama.data?.models.length ?? 0} model entries reported by the API.` : ollama?.error ?? 'Waiting for an authorized metadata observation.'}</p><p className="muted small-copy">Availability is separate from installation. Metadata never proves a model is loaded.</p><button className="text-button" onClick={() => navigate('Models')}>Inspect model metadata <span>→</span></button><Evidence observation={ollama} now={now} /></section></div>
          <section className="workspace-strip"><div className="strip-emblem"><Mark small /></div><div><h2>Your next move</h2><p>{known ? 'Your Core workspace is registered. Review its Git state and launch permission.' : 'Register a workspace to bring project state into your Core.'}</p></div><button className="button secondary" onClick={() => navigate('Projects')}>Open Projects <span>→</span></button></section>
          <p className="os-line">{system?.os ?? 'OS identity awaiting observation'}<span>READ-ONLY OBSERVATIONS · EXPLICIT ACTIONS</span></p>
        </>}
        {boot && page === 'Projects' && <>
          <section className="panel register-panel"><div className="panel-title"><h2>Bring a workspace into view</h2><Badge>EXPLICIT SCOPE</Badge></div><p className="muted">Enter a local folder to register it, or approve a bounded discovery scan beneath that root. Discovery reads project markers; it never runs project scripts.</p><label htmlFor="project-path">Folder path</label><div className="input-row"><input id="project-path" value={path} onChange={event => setPath(event.target.value)} placeholder={boot.knownWorkspace} spellCheck={false} autoComplete="off" /><button className="button primary" disabled={!path.trim() || busy || scanning} onClick={() => void register(path)}>Register folder</button><button className="button secondary" disabled={!path.trim() || busy || scanning} onClick={() => void startScan()}>Approve scan</button>{scanning && <button className="button danger" onClick={() => void invoke('cancel_scan').catch(err => setError(failure(err)))}>Cancel scan</button>}</div><button className="text-button" onClick={() => setPath(boot.knownWorkspace)}>Use Raishin Core workspace <span>↗</span></button>
          </section>
          {scanning && <div className="banner" role="status">Scanning approved root with bounded depth and directory count…</div>}
          {scan && <section className="panel scan-results"><div className="panel-title"><h2>Discovery results</h2><Badge>{scan.cancelled ? 'CANCELLED' : scan.partial ? 'PARTIAL' : 'COMPLETE'}</Badge></div><p className="muted">{scan.visited} directories visited · {scan.projects.length} candidates. Nothing is registered automatically.</p>{scan.errors.map((item, index) => <p className="inline-error" key={index}>{item}</p>)}{scan.projects.map(project => <div className="candidate" key={project.id}><div><strong>{project.name}</strong><code>{project.path}</code></div><button className="button secondary" disabled={busy || boot.settings.projects.some(item => samePath(item.path, project.path))} onClick={() => void register(project.path)}>{boot.settings.projects.some(item => samePath(item.path, project.path)) ? 'Registered' : 'Register'}</button></div>)}{!scan.projects.length && <p>No project markers found within the scan limits.</p>}</section>}
          <div className="section-heading"><h2>Approved workspaces</h2><span>{boot.settings.projects.length} REGISTERED</span></div>
          {!boot.settings.projects.length && <section className="panel"><Empty title="No projects registered yet">Choose the Raishin Core folder above to begin. Registration grants read-only project metadata access; editor launches need a separate grant.</Empty></section>}
          <div className="project-list">{boot.settings.projects.map(project => {
            const status = git[project.id]; const granted = boot.settings.launchGrants.includes(project.id); const launchable = samePath(project.path, boot.knownWorkspace);
            return <section className="panel project-card" key={project.id}><div className="project-card-top"><div className="project-heading"><span className="project-avatar" aria-hidden="true">{project.name.substring(0, 2).toUpperCase()}</span><div><h3>{project.name}</h3><code className="project-path">{project.path}</code></div></div><Badge tone={granted ? 'good' : ''}>{granted ? 'LAUNCH GRANTED' : 'READ ONLY'}</Badge></div><div className="marker-row">{project.markers.map(marker => <span key={marker}>{marker}</span>)}</div><div className="git-state"><div><span className="label">GIT STATE</span><strong>{status ? status.status === 'ready' ? `${status.branch ?? status.headState} · ${status.headState}` : status.status : gitErrors[project.id] ? 'unavailable' : 'Reading…'}</strong></div>{status?.status === 'ready' && <><div><span className="label">CHANGES</span><strong>{status.dirty} total <small> / {status.staged} staged / {status.unstaged} unstaged / {status.untracked} untracked</small></strong></div><div><span className="label">LOCAL UPSTREAM</span><strong>{status.ahead === null ? 'No comparison' : `↑ ${status.ahead}  ↓ ${status.behind}`}</strong></div></>}</div>{(status?.error || gitErrors[project.id]) && <p className="inline-error">{gitErrors[project.id] || status?.error}</p>}{status && <div className="evidence">{isStale(status.observedAt, now) ? 'STALE' : status.status.toUpperCase()} · {stamp(status.observedAt)} · {status.source}</div>}<div className="project-actions"><button className="button secondary" disabled={busy} onClick={() => void checkGit(project.id)}>Refresh Git</button>{launchable && (granted ? <><button className="button primary" disabled={busy} onClick={() => void launch(project)}>Launch VS Code <span>↗</span></button><button className="text-button danger-text" disabled={busy} onClick={() => void grant(project, false)}>Revoke grant</button></> : <button className="button primary" disabled={busy} onClick={() => setGrantProject(project)}>Review launch permission</button>)}{!launchable && <span className="small-copy muted">v0.1 launches only the known Core workspace.</span>}<button className="text-button remove-button" disabled={busy} onClick={() => void act(async () => { setBoot(await invoke<Boot>('remove_project', { id: project.id })); setNotice('Registration removed. Project files were not changed.'); })}>Remove registration</button></div></section>;
          })}</div>
        </>}
        {boot && page === 'Models' && <>
          <section className="panel model-provider"><div className="panel-title"><div className="provider-name"><Icon name="Models" /><div><h2>Ollama</h2><code>http://127.0.0.1:11434</code></div></div><StateBadge observation={ollama} now={now} enabled={enabled} /></div><div className="provider-facts"><div><span className="label">INSTALLATION</span><strong>{ollama?.data ? ollama.data.installed ? 'Discovered' : 'Not discovered' : 'Unobserved'}</strong></div><div><span className="label">VERSION</span><strong>{ollama?.data?.version ?? 'Unavailable'}</strong></div><div><span className="label">MODEL METADATA SOURCE</span><strong>{ollama?.data?.modelSource ?? 'Unobserved'}</strong></div></div>{ollama?.error && <p className="inline-error" data-state={ollama.status}>{ollama.error}</p>}<Evidence observation={ollama} now={now} /></section>
          <div className="section-heading"><h2>Discovered model metadata</h2><span>NO INFERENCE OR MODEL CONTROL</span></div>
          {!!ollama?.data?.models.length ? <section className="panel model-table"><table><thead><tr><th>Model</th><th>Size</th><th>Evidence</th><th>Loaded state</th></tr></thead><tbody>{ollama.data.models.map((model, index) => <tr key={`${model.name}-${index}`}><td><span className="model-glyph" aria-hidden="true">◇</span><strong>{model.name}</strong></td><td>{bytes(model.size)}</td><td><Badge>{model.source === 'manifest' ? 'ON-DISK MANIFEST' : 'OLLAMA API'}</Badge></td><td className="muted">Not observed</td></tr>)}</tbody></table></section> : <section className="panel"><Empty title={ollama?.status === 'ready' ? 'No models reported' : 'No model metadata available'}>{ollama?.status === 'ready' ? 'The local API returned an empty model list.' : 'The provider may be offline. You can separately allow local manifest metadata below; this does not start Ollama.'}</Empty></section>}
          <section className="panel permission-row"><div><h3>Read local model manifests</h3><p>Allow metadata discovery in Ollama’s known model directory when the API is unavailable. Model weights are not opened. On-disk entries do not prove inference readiness.</p></div><button className={`button ${boot.settings.modelFilesEnabled ? 'secondary' : 'primary'}`} disabled={busy} onClick={() => void preferences(enabled, !boot.settings.modelFilesEnabled)}>{boot.settings.modelFilesEnabled ? 'Disable manifest discovery' : 'Allow manifest discovery'}</button></section>
        </>}
        {boot && page === 'Activity' && <><div className="section-heading"><h2>Action receipts</h2><span>{boot.receipts.length} RETAINED LOCALLY</span></div>{!boot.receipts.length ? <section className="panel"><Empty title="Nothing has been launched">When you request an editor launch, its actual started, denied or failed result appears here. Process creation does not mean the editor is ready.</Empty></section> : <div className="receipts">{boot.receipts.map(receipt => <section className="panel receipt" key={receipt.id}><div className={`receipt-icon ${receipt.outcome === 'started' ? 'good' : receipt.outcome === 'failed' ? 'error' : ''}`} aria-hidden="true">{receipt.outcome === 'started' ? '↗' : '!'}</div><div className="receipt-body"><div className="receipt-heading"><h3>{receipt.action}</h3><Badge tone={receipt.outcome === 'started' ? 'good' : receipt.outcome === 'failed' ? 'error' : 'warning'}>{receipt.outcome}</Badge><time dateTime={new Date(receipt.observedAt).toISOString()}>{new Date(receipt.observedAt).toLocaleString()}</time></div><p>{receipt.detail}</p><code>PROJECT {receipt.projectId} · RECEIPT {receipt.id}</code></div></section>)}</div>}<p className="footnote">Bounded action history is stored on this Windows account. No cloud destination.</p></>}
        {boot && page === 'Settings' && <>
          <section className="panel settings-section"><div className="panel-title"><h2>Observation permissions</h2><Badge>REVOCABLE</Badge></div><div className="setting-row"><div><h3>Local system and provider observations</h3><p>Windows CPU, RAM, mounted volume and NVIDIA metadata. Ollama metadata at the fixed loopback endpoint. Read-only sampling while this window is visible.</p></div><button className={`toggle ${enabled ? 'on' : ''}`} role="switch" aria-label="Local system and provider observations" aria-checked={enabled} disabled={busy} onClick={() => void preferences(!enabled, boot.settings.modelFilesEnabled)}><span /></button></div><div className="setting-row"><div><h3>Local Ollama manifest discovery</h3><p>Read known manifest metadata if the local API is unavailable. This permission never grants model lifecycle control.</p></div><button className={`toggle ${boot.settings.modelFilesEnabled ? 'on' : ''}`} role="switch" aria-label="Local Ollama manifest discovery" aria-checked={boot.settings.modelFilesEnabled} disabled={busy} onClick={() => void preferences(enabled, !boot.settings.modelFilesEnabled)}><span /></button></div></section>
          <section className="panel settings-section"><div className="panel-title"><h2>Launch grants</h2><Badge>{boot.settings.launchGrants.length} ACTIVE</Badge></div><p className="muted">A grant authorizes the fixed VS Code profile for one registered workspace. Each launch still requires a click. Native checks apply every time.</p><div className="profile-details"><span className="label">VERIFIED PROFILE EXECUTABLE</span><code>{boot.vscodePath || 'VS Code executable unavailable'}</code><span className="label">FIXED ARGUMENT TEMPLATE</span><code>--new-window {'<approved project path>'}</code></div>{boot.settings.projects.filter(project => boot.settings.launchGrants.includes(project.id)).map(project => <div className="setting-row" key={project.id}><div><h3>{project.name}</h3><code>{project.path}</code></div><button className="button danger" disabled={busy} onClick={() => void grant(project, false)}>Revoke grant</button></div>)}{!boot.settings.launchGrants.length && <p>No active launch grants. Review a registered workspace in Projects.</p>}</section>
          <section className="panel settings-section"><div className="panel-title"><h2>Local state</h2><span className="subtle">SCHEMA {boot.settings.schemaVersion}</span></div><p>Settings and bounded action receipts stay in your Windows user profile. Writes are atomic; recovery is surfaced when a saved configuration is damaged.</p><code className="state-path">{boot.statePath}</code><div className="trust-note"><Mark small /><p>UI requests are checked by the native host. No arbitrary commands, public listener, background service, or model-generated actions.</p></div></section>
        </>}
        <footer className="main-footer"><span>RAISHIN CORE <span className="footer-bolt">ϟ</span> BUILT AROUND REALITY</span><span>LOCAL AUTHORITY / operator</span></footer>
      </main>
    </div>
    <dialog ref={modal} onCancel={() => setGrantProject(null)} aria-labelledby="grant-title"><div className="dialog-eyebrow"><Mark small /> EXPLICIT PERMISSION</div><h2 id="grant-title">Authorize this workspace launch?</h2><p>Allow Raishin Core to start the known VS Code executable with this registered workspace, when you click Launch.</p><div className="profile-details"><span className="label">EXECUTABLE</span><code>{boot?.vscodePath || 'Unavailable'}</code><span className="label">FIXED ARGUMENTS</span><code>--new-window</code><code>{grantProject?.path}</code></div><div className="banner warning">VS Code may activate extensions or previously approved workspace automation. Workspace Trust remains in effect. Raishin does not invoke project tasks.</div><p className="small-copy muted">The native host rechecks the executable, workspace and folder-open task configuration. You can revoke this grant in Settings.</p><div className="dialog-actions"><button className="button secondary" autoFocus onClick={() => setGrantProject(null)}>Cancel</button><button className="button primary" disabled={busy || !boot?.vscodePath} onClick={() => grantProject && void grant(grantProject, true)}>Authorize VS Code launch</button></div></dialog>
  </div>;
}
