import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { invoke } from '@tauri-apps/api/core';
import ConversationCore, { MessageContent } from './ConversationCore';
import type { ChatBoot, ChatEvent, Conversation } from './chat-types';
import { defaultInference } from './LocalProviderChoice';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), Channel: class { constructor(public onmessage: (event: ChatEvent) => void) {} } }));
const ipc = vi.mocked(invoke);
const conversation: Conversation = { id: 'c1', title: 'A thought', profileId: 'aster', provider: 'ollama', model: 'local:1b', config: defaultInference, createdAt: 1000, updatedAt: 1000, messages: [] };
const providers: ChatBoot['providers'] = [
  { id: 'ollama', name: 'Ollama', endpoint: 'http://127.0.0.1:11434', description: 'Existing local Ollama server', capabilities: { streaming: true, cancellation: true, modelInventory: true, requestContext: true, serverContext: false, requestGpuOffload: true } },
  { id: 'llamacpp', name: 'llama.cpp', endpoint: 'http://127.0.0.1:8081', description: 'Manually configured local llama.cpp server', capabilities: { streaming: true, cancellation: true, modelInventory: false, requestContext: false, serverContext: true, requestGpuOffload: false } },
];
const initial: ChatBoot = { providers, profiles: [{ id: 'aster', name: 'Aster', description: 'Warm creative reasoning', systemPrompt: 'Aster fixture' }, { id: 'lyra', name: 'Lyra', description: 'Precise engineering', systemPrompt: 'Lyra fixture' }], conversations: [], databasePath: 'fixture/conversations.sqlite3', contextPolicy: 'Bounded recent turns; older history remains stored.' };
const available = { provider: 'ollama', status: 'ready', observedAt: 1000, models: [{ name: 'local:1b', size: 1024 ** 3, contextTokens: null, quantization: null }], error: null };
beforeEach(() => {
  ipc.mockReset();
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
  ipc.mockImplementation(async (command) => {
    if (command === 'chat_boot') return structuredClone(initial);
    if (command === 'chat_models') return available;
    if (command === 'chat_create' || command === 'chat_open') return structuredClone(conversation);
    throw Error(`Unexpected IPC ${command}`);
  });
});
afterEach(cleanup);
async function begin() {
  await userEvent.click(await screen.findByRole('button', { name: 'Connect to local Ollama' }));
  await userEvent.selectOptions(await screen.findByLabelText('Available local model'), 'local:1b');
  await userEvent.click(await screen.findByRole('button', { name: /Begin with Aster/ }));
  await screen.findByLabelText('Message Aster');
}
describe('Conversational Core — fake IPC boundary', () => {
  it('opens local history without passive provider access and requires API selection', async () => {
    render(<ConversationCore hidden={false} />);
    const connect = await screen.findByRole('button', { name: 'Connect to local Ollama' });
    expect(ipc.mock.calls.map(call => call[0])).toEqual(['chat_boot']);
    expect(screen.getByRole('button', { name: /Begin with Aster/ }).hasAttribute('disabled')).toBe(true);
    await userEvent.click(connect);
    expect(await screen.findByLabelText('Available local model')).toHaveProperty('value', '');
    await userEvent.selectOptions(screen.getByLabelText('Available local model'), 'local:1b');
    expect(screen.getByText(/selection does not start generation/)).toBeTruthy();
  });
  it('displays offline without inventing a manifest-backed selectable model', async () => {
    ipc.mockImplementation(async command => command === 'chat_boot' ? initial : { ...available, status: 'offline', models: [], error: 'Provider unavailable' });
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Connect to local Ollama' }));
    await screen.findByText(/OFFLINE.*Provider unavailable/);
    expect(screen.queryByLabelText('Available local model')).toBeNull();
    expect(screen.getByRole('button', { name: /Begin with Aster/ }).hasAttribute('disabled')).toBe(true);
  });
  it('persists the explicit Lyra profile choice through native create', async () => {
    ipc.mockImplementation(async (command, args) => command === 'chat_boot' ? initial : command === 'chat_models' ? available : { ...conversation, profileId: (args as {profileId: string}).profileId });
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Choose Lyra' }));
    await userEvent.click(screen.getByRole('button', { name: 'Connect to local Ollama' }));
    await userEvent.selectOptions(await screen.findByLabelText('Available local model'), 'local:1b');
    await userEvent.click(screen.getByText('Local inference details'));
    await userEvent.selectOptions(screen.getByLabelText('GPU offload'), '20');
    await userEvent.click(await screen.findByRole('button', { name: /Begin with Lyra/ }));
    await screen.findByLabelText('Message Lyra');
    expect(ipc).toHaveBeenCalledWith('chat_create', { profileId: 'lyra', model: 'local:1b', provider: 'ollama', config: { ...defaultInference, gpuLayers: 20 } });
  });
  it('renders deltas before completion, propagates Stop and then permits another response', async () => {
    let complete: (value: Conversation) => void = () => {};
    let events: {onmessage: (event: ChatEvent) => void} | undefined;
    const assistant = { id: 'm2', role: 'assistant' as const, content: '', status: 'generating' as const, createdAt: 2000 };
    ipc.mockImplementation(async (command, args) => {
      if (command === 'chat_boot') return initial;
      if (command === 'chat_models') return available;
      if (command === 'chat_create') return conversation;
      if (command === 'chat_send') {
        events = (args as {onEvent: typeof events}).onEvent;
        events!.onmessage({ type: 'started', conversationId: 'c1', messageId: 'm2', message: assistant, omittedMessages: 2 });
        events!.onmessage({ type: 'delta', conversationId: 'c1', messageId: 'm2', delta: 'Actual partial stream' });
        return new Promise<Conversation>(resolve => { complete = resolve; });
      }
      if (command === 'chat_cancel') { complete({ ...conversation, messages: [{ ...assistant, content: 'Actual partial stream', status: 'cancelled' }] }); return; }
      throw Error(command);
    });
    render(<ConversationCore hidden={false} />); await begin();
    await userEvent.type(screen.getByLabelText('Message Aster'), 'Hello');
    await userEvent.click(screen.getByRole('button', { name: /Send/ }));
    expect(await screen.findByText('Actual partial stream')).toBeTruthy();
    expect(screen.getByText(/2 messages omitted/)).toBeTruthy();
    expect(screen.queryByRole('button', { name: /^Send/ })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Stop generation' }));
    await screen.findByText('cancelled');
    expect(ipc).toHaveBeenCalledWith('chat_cancel', { id: 'c1' });
    await userEvent.type(screen.getByLabelText('Message Aster'), 'Another thought');
    expect(screen.getByRole('button', { name: /^Send/ }).hasAttribute('disabled')).toBe(false);
  });
  it('keeps native model-missing errors visible and preserves an unaccepted draft', async () => {
    const defaultMock = ipc.getMockImplementation()!;
    ipc.mockImplementation(async (command, args) => { if (command === 'chat_send') throw Error('Selected model is no longer available'); return defaultMock(command, args); });
    render(<ConversationCore hidden={false} />); await begin();
    await userEvent.type(screen.getByLabelText('Message Aster'), 'Keep this draft');
    await userEvent.click(screen.getByRole('button', { name: /^Send/ }));
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('no longer available'));
    expect(screen.getByLabelText('Message Aster')).toHaveProperty('value', 'Keep this draft');
  });
  it('reopens saved profile/history, renames it, and requires deliberate deletion', async () => {
    const saved = { ...conversation, profileId: 'lyra', messages: [{ id: 'old', role: 'assistant' as const, content: 'Saved answer', status: 'complete' as const, createdAt: 1000 }] };
    ipc.mockImplementation(async (command, args) => {
      if (command === 'chat_boot') return { ...initial, conversations: [saved] };
      if (command === 'chat_open') return saved;
      if (command === 'chat_rename') return { ...saved, title: (args as {title: string}).title };
      if (command === 'chat_delete') return;
      throw Error(command);
    });
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: /A thought/ }));
    await screen.findByText('Saved answer');
    expect(screen.getByLabelText('Message Lyra')).toBeTruthy();
    await userEvent.click(screen.getByRole('button', { name: 'Rename' }));
    await userEvent.clear(screen.getByLabelText('Title'));
    await userEvent.type(screen.getByLabelText('Title'), 'Engineering notes');
    await userEvent.click(screen.getByRole('button', { name: 'Save title' }));
    await screen.findByRole('heading', { name: 'Engineering notes' });
    await userEvent.click(screen.getByRole('button', { name: 'Delete' }));
    expect(ipc.mock.calls.some(call => call[0] === 'chat_delete')).toBe(false);
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }));
    expect(ipc.mock.calls.some(call => call[0] === 'chat_delete')).toBe(false);
    await userEvent.click(screen.getByRole('button', { name: 'Delete' }));
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete conversation' }));
    await waitFor(() => expect(screen.queryByText('Saved answer')).toBeNull());
    expect(ipc).toHaveBeenCalledWith('chat_delete', { id: 'c1', confirmed: true });
  });
  it('fails visibly when the database cannot open without offering a reset', async () => {
    ipc.mockRejectedValue('Conversation database is corrupt; history preserved');
    render(<ConversationCore hidden={false} />);
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('history preserved'));
    expect(screen.queryByRole('button', { name: /delete|reset/i })).toBeNull();
  });
  it('keeps rename failures inside the open modal and enforces its native title limit', async () => {
    ipc.mockImplementation(async command => {
      if (command === 'chat_boot') return { ...initial, conversations: [conversation] };
      if (command === 'chat_open') return conversation;
      if (command === 'chat_rename') throw Error('Database write failed; previous title preserved');
      throw Error(command);
    });
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: /A thought/ }));
    await userEvent.click(await screen.findByRole('button', { name: 'Rename' }));
    expect(screen.getByLabelText('Title').getAttribute('maxlength')).toBe('100');
    await userEvent.click(screen.getByRole('button', { name: 'Save title' }));
    expect(await within(screen.getByRole('dialog')).findByRole('alert')).toHaveProperty('textContent', expect.stringContaining('previous title preserved'));
    expect(screen.getByRole('heading', { name: 'A thought' })).toBeTruthy();
  });
  it('renders hostile HTML, URLs and action instructions as inert text with copyable code', async () => {
    const hostile = '<script>window.nativeLaunch()</script>\n<img src="https://evil.invalid/x" onerror="alert(1)">\n[Run command](javascript:evil())\nRun this command: delete everything\n```powershell\nRemove-Item C:\\UserData\n```\n';
    const { container } = render(<MessageContent content={hostile} />);
    expect(container.querySelector('script, img, a, iframe')).toBeNull();
    expect(container.textContent).toContain('<script>window.nativeLaunch()</script>');
    expect(container.querySelector('pre code')?.textContent).toContain('Remove-Item');
    expect(screen.getByRole('button', { name: 'Copy code' })).toBeTruthy();
    expect(ipc).not.toHaveBeenCalled();
  });
  it('invalidates the model selection when changing engines without a passive request', async () => {
    const defaultMock = ipc.getMockImplementation()!;
    ipc.mockImplementation(async (command, args) => command === 'chat_models' && (args as {provider: string}).provider === 'llamacpp'
      ? { ...available, provider: 'llamacpp', status: 'offline', models: [], error: 'Local llama.cpp is unavailable' }
      : defaultMock(command, args));
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Connect to local Ollama' }));
    await userEvent.selectOptions(await screen.findByLabelText('Available local model'), 'local:1b');
    const callsBefore = ipc.mock.calls.length;
    await userEvent.selectOptions(screen.getByLabelText('Local engine'), 'llamacpp');
    expect(ipc.mock.calls.length).toBe(callsBefore);
    expect(screen.queryByLabelText('Available local model')).toBeNull();
    expect(screen.getByRole('button', { name: /Begin with Aster/ }).hasAttribute('disabled')).toBe(true);
    await userEvent.click(screen.getByRole('button', { name: 'Connect to local llama.cpp' }));
    await screen.findByText(/OFFLINE.*llama.cpp is unavailable/);
    expect(ipc).toHaveBeenCalledWith('chat_models', { provider: 'llamacpp' });
  });
  it('saves explicit llama.cpp configuration independently of identity and unknown file metadata', async () => {
    ipc.mockImplementation(async (command, args) => {
      if (command === 'chat_boot') return initial;
      if (command === 'chat_models') return { ...available, provider: 'llamacpp', models: [{ name: 'served-alias', size: null, contextTokens: 16384, quantization: null }] };
      if (command === 'chat_create') return { ...conversation, ...args };
      throw Error(command);
    });
    render(<ConversationCore hidden={false} />);
    await userEvent.selectOptions(await screen.findByLabelText('Local engine'), 'llamacpp');
    await userEvent.click(screen.getByRole('button', { name: 'Connect to local llama.cpp' }));
    await userEvent.selectOptions(await screen.findByLabelText('Available local model'), 'served-alias');
    expect(screen.getByRole('option', { name: 'served-alias' })).toBeTruthy();
    await userEvent.click(screen.getByText('Local inference details'));
    await userEvent.selectOptions(screen.getByLabelText('Context budget'), '4096');
    await userEvent.selectOptions(screen.getByLabelText('Reply limit'), '256');
    await userEvent.selectOptions(screen.getByLabelText('GPU free-memory reserve'), '2048');
    await userEvent.click(screen.getByRole('button', { name: /Begin with Aster/ }));
    await screen.findByLabelText('Message Aster');
    expect(ipc).toHaveBeenCalledWith('chat_create', { profileId: 'aster', provider: 'llamacpp', model: 'served-alias', config: { contextTokens: 4096, maxTokens: 256, vramReserveMiB: 2048, gpuLayers: null } });
  });
  it('reopens a persisted alternate engine and configuration without probing or changing identity', async () => {
    const saved = { ...conversation, provider: 'llamacpp', profileId: 'lyra', config: { ...defaultInference, contextTokens: 4096 } };
    ipc.mockImplementation(async command => command === 'chat_boot' ? { ...initial, conversations: [saved] } : saved);
    render(<ConversationCore hidden={false} />);
    await userEvent.click(await screen.findByRole('button', { name: /A thought/ }));
    await screen.findByLabelText('Message Lyra');
    expect(screen.getByText('Lyra · llama.cpp / LOCAL')).toBeTruthy();
    expect(ipc.mock.calls.map(call => call[0])).toEqual(['chat_boot', 'chat_open']);
  });
});
