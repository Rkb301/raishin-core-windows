import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { invoke } from '@tauri-apps/api/core';
import App, { bytes, isStale } from './App';
import type { Boot, Snapshot } from './types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const ipc = vi.mocked(invoke);
const initial: Boot = {
  settings: { schemaVersion: 1, observationEnabled: false, modelFilesEnabled: false, projects: [], launchGrants: [] },
  receipts: [], recoveryNotice: null, vscodePath: 'C:\\Apps\\Code.exe', statePath: 'C:\\Local\\RaishinCore', knownWorkspace: 'C:\\operator Projects\\雷神 Core',
};
const observed = <T,>(data: T | null, status: 'ready' | 'offline' = 'ready') => ({ status, source: 'fixture adapter', observedAt: Date.now(), data, error: status === 'offline' ? 'Connection refused' : null });
const fixture: Snapshot = {
  observedAt: Date.now(),
  system: observed({ os: 'Windows fixture', cpuName: 'Fixture CPU', cpuPercent: 12.5, ramUsed: 8 * 1024 ** 3, ramTotal: 32 * 1024 ** 3 }),
  gpu: observed({ name: 'Fixture GPU', used: 2 * 1024 ** 3, total: 8 * 1024 ** 3, utilization: 4 }),
  storage: observed([{ mount: 'C:', total: 512 * 1024 ** 3, available: 100 * 1024 ** 3 }]),
  ollama: observed({ installed: true, version: null, models: [{ name: 'fixture-model:1b', size: 1024 ** 3, source: 'manifest' as const }], modelSource: 'local manifests' }, 'offline'),
};

beforeEach(() => {
  ipc.mockReset();
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
  ipc.mockImplementation(async (command) => {
    if (command === 'ui_ready') return 0;
      if (command === 'get_boot') return structuredClone(initial);
    if (command === 'collect_snapshot') return structuredClone(fixture);
    throw new Error(`Unexpected IPC: ${command}`);
  });
});
afterEach(cleanup);

describe('Reality Console trust presentation', () => {
  it('does not observe before explicit opt-in and submits exact preferences', async () => {
    const user = userEvent.setup();
    ipc.mockImplementation(async (command, args) => {
      if (command === 'ui_ready') return 0;
      if (command === 'get_boot') return structuredClone(initial);
      if (command === 'set_preferences') return { ...initial, settings: { ...initial.settings, ...(args as object) } };
      if (command === 'collect_snapshot') return structuredClone(fixture);
      throw Error(command);
    });
    render(<App />);
    const enable = await screen.findByRole('button', { name: /Enable local observations/ });
    expect(ipc.mock.calls.some(call => call[0] === 'collect_snapshot')).toBe(false);
    await user.click(enable);
    expect(ipc).toHaveBeenCalledWith('set_preferences', { observationEnabled: true, modelFilesEnabled: false });
    await screen.findByText('Fixture CPU');
    expect(screen.getByText('12.5')).toBeTruthy();
  });

  it('surfaces failed native boot without inventing telemetry and supports retry', async () => {
    ipc.mockRejectedValueOnce('Native settings unavailable');
    render(<App />);
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('Native settings unavailable'));
    expect(screen.queryByText('Fixture CPU')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Retry connection' }));
    await screen.findByRole('button', { name: /Enable local observations/ });
  });

  it('keeps offline manifest metadata distinct from loaded models', async () => {
    ipc.mockImplementation(async command => command === 'ui_ready' ? 0 : command === 'get_boot' ? { ...initial, settings: { ...initial.settings, observationEnabled: true, modelFilesEnabled: true } } : fixture);
    render(<App />);
    await screen.findByText('Fixture CPU');
    await userEvent.click(screen.getByRole('button', { name: /^Models$/ }));
    await screen.findByText('fixture-model:1b');
    expect(screen.getByText('ON-DISK MANIFEST')).toBeTruthy();
    expect(screen.getByText('Not observed')).toBeTruthy();
    expect(screen.getByText('offline')).toBeTruthy();
    expect(screen.getByText('Connection refused')).toBeTruthy();
  });

  it('registers the explicit Unicode path without granting launch authority', async () => {
    ipc.mockImplementation(async (command, args) => {
      if (command === 'ui_ready') return 0;
      if (command === 'get_boot') return structuredClone(initial);
      if (command === 'register_project') return { ...initial, settings: { ...initial.settings, projects: [{ id: 'p1', name: '雷神 Core', path: (args as { path: string }).path, markers: ['Cargo.toml'] }] } };
      if (command === 'project_status') return { status: 'ready', branch: null, headState: 'unborn', dirty: 0, staged: 0, unstaged: 0, untracked: 0, ahead: null, behind: null, observedAt: Date.now(), source: 'fixture Git', error: null };
      throw Error(command);
    });
    render(<App />);
    await screen.findByRole('button', { name: /Enable local observations/ });
    await userEvent.click(screen.getByRole('button', { name: /^Projects$/ }));
    await userEvent.type(screen.getByLabelText('Folder path'), initial.knownWorkspace);
    await userEvent.click(screen.getByRole('button', { name: 'Register folder' }));
    await screen.findByRole('button', { name: 'Review launch permission' });
    expect(ipc).toHaveBeenCalledWith('register_project', { path: initial.knownWorkspace });
    expect(ipc.mock.calls.some(call => call[0] === 'set_launch_grant' || call[0] === 'launch_project')).toBe(false);
    await waitFor(() => expect(screen.getByText('unborn · unborn')).toBeTruthy());
  });

  it('surfaces recovered settings and requires modal authorization before a launch grant', async () => {
    const project = { id: 'p1', name: 'Raishin Core', path: initial.knownWorkspace, markers: [] };
    ipc.mockImplementation(async (command, args) => {
      if (command === 'ui_ready') return 0;
      if (command === 'get_boot') return { ...initial, recoveryNotice: 'Recovered last-good settings; corrupt original preserved.', settings: { ...initial.settings, projects: [project] } };
      if (command === 'project_status') return { status: 'unavailable', branch: null, headState: '', dirty: 0, staged: 0, unstaged: 0, untracked: 0, ahead: null, behind: null, observedAt: Date.now(), source: 'fixture Git', error: 'Ownership error' };
      if (command === 'set_launch_grant') return { ...initial, settings: { ...initial.settings, projects: [project], launchGrants: (args as { enabled: boolean }).enabled ? ['p1'] : [] } };
      throw Error(command);
    });
    render(<App />);
    await screen.findByText('Recovered last-good settings; corrupt original preserved.');
    await userEvent.click(screen.getByRole('button', { name: /^Projects$/ }));
    await userEvent.click(await screen.findByRole('button', { name: 'Review launch permission' }));
    expect(await screen.findByRole('dialog')).toBeTruthy();
    expect(ipc.mock.calls.some(call => call[0] === 'set_launch_grant')).toBe(false);
    await userEvent.click(screen.getByRole('button', { name: 'Authorize VS Code launch' }));
    await screen.findByRole('button', { name: /Launch VS Code/ });
    expect(ipc).toHaveBeenCalledWith('set_launch_grant', { id: 'p1', enabled: true });
    await userEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
    await screen.findByRole('button', { name: 'Review launch permission' });
    expect(ipc).toHaveBeenCalledWith('set_launch_grant', { id: 'p1', enabled: false });
  });

  it('shows stale data and malformed GPU errors without reporting healthy status', async () => {
    const stale = structuredClone(fixture);
    stale.system.observedAt = Date.now() - 60_000;
    stale.gpu = { status: 'malformed', source: 'fixture GPU parser', observedAt: Date.now(), data: null, error: 'Unexpected GPU response' };
    ipc.mockImplementation(async command => command === 'ui_ready' ? 0 : command === 'get_boot' ? { ...initial, settings: { ...initial.settings, observationEnabled: true } } : stale);
    render(<App />);
    await screen.findByText('Fixture CPU');
    expect(screen.getByText('stale')).toBeTruthy();
    expect(screen.getByText('malformed')).toBeTruthy();
    expect(screen.getByText('Unexpected GPU response')).toBeTruthy();
    expect(screen.queryByText('Fixture GPU')).toBeNull();
  });

  it('retains a denied launch receipt without claiming the editor started', async () => {
    const project = { id: 'p1', name: 'Raishin Core', path: initial.knownWorkspace, markers: [] };
    ipc.mockImplementation(async command => {
      if (command === 'ui_ready') return 0;
      if (command === 'get_boot') return { ...initial, settings: { ...initial.settings, projects: [project], launchGrants: ['p1'] } };
      if (command === 'project_status') return { status: 'unavailable', observedAt: Date.now(), source: 'fixture Git', error: 'No Git' };
      if (command === 'launch_project') return { id: 'receipt-denied', projectId: 'p1', action: 'Open workspace in VS Code', observedAt: Date.now(), outcome: 'denied', detail: 'Grant was revoked before native validation.' };
      throw Error(command);
    });
    render(<App />);
    await screen.findByRole('button', { name: /Enable local observations/ });
    await userEvent.click(screen.getByRole('button', { name: /^Projects$/ }));
    await userEvent.click(await screen.findByRole('button', { name: /Launch VS Code/ }));
    const receiptNotice = await screen.findByText('denied: Grant was revoked before native validation.');
    expect(receiptNotice.parentElement?.className).toContain('warning');
    await userEvent.click(screen.getByRole('button', { name: /^Activity$/ }));
    await screen.findByText('Grant was revoked before native validation.');
    expect(screen.getByText('denied')).toBeTruthy();
    expect(screen.queryByText('started')).toBeNull();
  });
  it('retains accessible volume capacities while surfacing a partial collector failure', async () => {
    const partial = structuredClone(fixture);
    partial.storage.status = 'unavailable';
    partial.storage.error = 'D: unavailable; E: unavailable. C: metadata retained.';
    ipc.mockImplementation(async command => command === 'ui_ready' ? 0 : command === 'get_boot' ? { ...initial, settings: { ...initial.settings, observationEnabled: true } } : partial);
    render(<App />);
    await screen.findByText('Fixture CPU');
    expect(screen.getByText('C:')).toBeTruthy();
    expect(screen.getByText('100.0 GiB free')).toBeTruthy();
    expect(screen.getByText('D: unavailable; E: unavailable. C: metadata retained.')).toBeTruthy();
    expect(screen.getByText('unavailable')).toBeTruthy();
  });
  it('marks retained observations stale after the specified freshness bound', () => {
    expect(isStale(1000, 21000)).toBe(false);
    expect(isStale(1000, 21001)).toBe(true);
    expect(bytes(32 * 1024 ** 3)).toBe('32.0 GiB');
  });
});
