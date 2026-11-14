import { Channel, invoke } from '@tauri-apps/api/core';
import { memo, useCallback, useEffect, useRef, useState } from 'react';
import type { ChatBoot, ChatEvent, ChatModels, Conversation, ConversationSummary, ProviderId } from './chat-types';
import LocalProviderChoice, { defaultInference } from './LocalProviderChoice';
import './conversation.css';

const failure = (error: unknown) => error instanceof Error ? error.message : String(error);
const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

// A deliberately small text format: paragraphs and fenced code only. React escapes
// every byte; HTML, links, images and model-suggested actions stay inert text.
export function MessageContent({ content }: { content: string }) {
  const [copied, setCopied] = useState<number | null>(null);
  const [copyError, setCopyError] = useState('');
  const parts = content.split(/(^```[^\n]*\n[\s\S]*?(?:\n```(?:\n|$)|$))/m);
  return <div className="message-content">{parts.map((part, index) => {
    if (!part) return null;
    if (!part.startsWith('```')) return <p key={index}>{part}</p>;
    const newline = part.indexOf('\n');
    const language = part.slice(3, newline).trim().slice(0, 40) || 'code';
    const code = part.slice(newline + 1).replace(/\n```\n?$/, '');
    return <div className="code-fragment" key={index}><div><span>{language}</span><button type="button" className="text-button" onClick={() => {
      setCopyError('');
      void navigator.clipboard.writeText(code).then(() => setCopied(index)).catch(() => setCopyError('Clipboard unavailable. Select the code to copy it.'));
    }}>{copied === index ? 'Copied' : 'Copy code'}</button></div><pre><code>{code}</code></pre></div>;
  })}{copyError && <p className="inline-error" role="status">{copyError}</p>}</div>;
}

function ConversationCore({ hidden, onGenerationChange }: { hidden: boolean; onGenerationChange?: (active: boolean) => void }) {
  const [boot, setBoot] = useState<ChatBoot | null>(null);
  const [models, setModels] = useState<ChatModels | null>(null);
  const [profileId, setProfileId] = useState('aster');
  const [model, setModel] = useState('');
  const [provider, setProvider] = useState<ProviderId>('ollama');
  const [config, setConfig] = useState(defaultInference);
  const [active, setActive] = useState<Conversation | null>(null);
  const [draft, setDraft] = useState('');
  const draftBytes = new TextEncoder().encode(draft).length;
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [probing, setProbing] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [streamStatus, setStreamStatus] = useState('');
  const [rename, setRename] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [visibleCount, setVisibleCount] = useState(60);
  const modal = useRef<HTMLDialogElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  const transcript = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const inFlight = useRef(false);
  const activeId = useRef<string | null>(null);
  const renameTrigger = useRef<HTMLButtonElement>(null);
  const deleteTrigger = useRef<HTMLButtonElement>(null);

  const load = useCallback(async () => {
    try { setBoot(await invoke<ChatBoot>('chat_boot')); setError(''); }
    catch (err) { setError(failure(err)); }
  }, []);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => { onGenerationChange?.(generating); }, [generating, onGenerationChange]);
  useEffect(() => { if (confirmDelete || rename !== null) modal.current?.showModal(); else modal.current?.close(); }, [confirmDelete, rename !== null]);
  useEffect(() => {
    if (!hidden && follow.current && transcript.current) transcript.current.scrollTop = transcript.current.scrollHeight;
  }, [active?.messages, hidden]);
  const remember = (conversation: ConversationSummary) => setBoot(previous => previous ? {
    ...previous, conversations: [conversation, ...previous.conversations.filter(item => item.id !== conversation.id)],
  } : previous);
  const select = (conversation: Conversation) => {
    activeId.current = conversation.id; setActive(conversation); setDraft(''); setStreamStatus(''); setVisibleCount(60); follow.current = true;
  };
  const run = async (action: () => Promise<void>) => {
    if (inFlight.current) return;
    inFlight.current = true; setBusy(true); setError('');
    try { await action(); } catch (err) { setError(failure(err)); }
    finally { inFlight.current = false; setBusy(false); }
  };
  const probe = async () => {
    if (probing) return;
    setProbing(true); setError('');
    try {
      const result = await invoke<ChatModels>('chat_models', { provider }); setModels(result);
      setModel(previous => result.models.some(item => item.name === previous) ? previous : '');
    } catch (err) { setError(failure(err)); setModels(null); }
    finally { setProbing(false); }
  };
  const create = () => run(async () => {
    const conversation = await invoke<Conversation>('chat_create', { profileId, model, provider, config });
    select(conversation); remember(conversation);
  });
  const open = (id: string) => run(async () => select(await invoke<Conversation>('chat_open', { id })));
  const send = async () => {
    if (!active || !draft.trim() || draftBytes > 3000 || inFlight.current || generating) return;
    const id = active.id, content = draft;
    inFlight.current = true; setGenerating(true); setStopping(false); setError(''); setStreamStatus('Waiting for provider · first token pending');
    follow.current = true;
    let started = false;
    const onEvent = new Channel<ChatEvent>(event => {
      if (event.conversationId !== activeId.current) return;
      if (event.type === 'started') {
        started = true; setDraft('');
        setActive(previous => previous ? { ...previous, omittedMessages: event.omittedMessages, messages: [
          ...previous.messages,
          { id: `pending-user-${event.messageId}`, role: 'user', content, status: 'complete', createdAt: Date.now() },
          event.message ?? { id: event.messageId, role: 'assistant', content: '', status: 'generating', createdAt: Date.now() },
        ] } : previous);
      }
      if (event.type === 'delta') {
        setStreamStatus('Receiving real provider stream');
        setActive(previous => previous ? { ...previous, messages: previous.messages.map(message => message.id === event.messageId ? { ...message, content: message.content + (event.delta ?? '') } : message) } : previous);
      }
      if (event.type === 'finished') {
        setStreamStatus(event.status === 'complete' ? 'Response saved locally' : `Response ${event.status ?? 'ended'}`);
        if (event.message) setActive(previous => previous ? { ...previous, messages: previous.messages.map(message => message.id === event.messageId ? event.message! : message) } : previous);
      }
    });
    try {
      const result = await invoke<Conversation>('chat_send', { id, content, onEvent });
      setActive(result); remember(result); setDraft('');
      const last = result.messages.at(-1);
      setStreamStatus(last?.status === 'complete' ? 'Response saved locally' : `Response ${last?.status ?? 'ended'}`);
    } catch (err) {
      setError(failure(err)); setStreamStatus('Generation ended with an error');
      // If persistence succeeded but transport/IPC failed, re-read authoritative
      // state. Never invent completion or discard the user's unsent input.
      if (started) {
        try { const saved = await invoke<Conversation>('chat_open', { id }); setActive(saved); remember(saved); }
        catch { /* Original error remains visible; retry via conversation list. */ }
      }
    } finally { inFlight.current = false; setGenerating(false); setStopping(false); composer.current?.focus(); }
  };
  const stop = async () => {
    if (!active || stopping) return;
    setStopping(true); setStreamStatus('Stopping provider request…');
    try { await invoke('chat_cancel', { id: active.id }); }
    catch (err) { setError(failure(err)); setStopping(false); }
  };
  const closeModal = () => {
    const trigger = confirmDelete ? deleteTrigger.current : renameTrigger.current;
    setConfirmDelete(false); setRename(null); requestAnimationFrame(() => trigger?.focus());
  };
  const selectedProfile = boot?.profiles.find(profile => profile.id === (active?.profileId ?? profileId));
  const selectedProvider = boot?.providers.find(item => item.id === (active?.provider ?? provider));
  const disabled = busy || generating;
  return <section hidden={hidden} className="conversation-core" data-profile={active?.profileId ?? profileId} aria-label="Conversational Core">
    {error && !confirmDelete && rename === null && <div className="banner error" role="alert"><strong>Conversation needs attention</strong><span>{error}</span>{!boot && <button className="button secondary" onClick={() => void load()}>Retry history</button>}</div>}
    {!boot ? !error && <p role="status">Opening local conversation history…</p> : <div className="conversation-layout">
      <aside className="conversation-library" aria-label="Conversation history">
        <div className="library-heading"><span className="eyebrow">YOUR CONVERSATIONS</span><span className="label">LOCAL</span></div>
        <button className="button secondary new-conversation" disabled={disabled} onClick={() => { activeId.current = null; setActive(null); setError(''); setDraft(''); setStreamStatus(''); }}>＋ New conversation</button>
        <div className="conversation-list">{boot.conversations.length ? boot.conversations.map(item => <button key={item.id} disabled={disabled} className={`conversation-item ${active?.id === item.id ? 'selected' : ''}`} aria-current={active?.id === item.id ? 'true' : undefined} onClick={() => void open(item.id)}>
          <span className={`identity-label identity-${item.profileId}`}>{item.profileId === 'lyra' ? 'LYRA / 02' : 'ASTER / 01'}</span><strong>{item.title}</strong><span>{item.model}</span><time dateTime={new Date(item.updatedAt).toISOString()}>{new Date(item.updatedAt).toLocaleDateString()}</time>
        </button>) : <p className="history-empty">A thought, a question, a beginning.<br />Your conversations will stay here.</p>}</div>
        <p className="storage-note">Stored on this Windows account.<br />No cloud sync. Not encrypted.</p>
      </aside>
      <div className="conversation-stage panel">
        {!active ? <div className="conversation-welcome">
          <div className="eyebrow">A VOICE WITHIN YOUR CORE</div><h2>Where shall we begin, operator?</h2><p className="muted">Choose your partner in thought.<br />Same Core. Two perspectives. Your conversation.</p>
          <div className="profile-options" role="group" aria-label="Conversation profile">{boot.profiles.map(profile => <button key={profile.id} className={`profile-option identity-${profile.id} ${profileId === profile.id ? 'selected' : ''}`} aria-label={`Choose ${profile.name}`} aria-pressed={profileId === profile.id} disabled={busy} onClick={() => setProfileId(profile.id)}>
            <span className="profile-sigil" aria-hidden="true">{profile.id === 'aster' ? '✧' : 'ϟ'}</span><span><strong>{profile.name}</strong><small>{profile.description}</small></span>
          </button>)}</div>
          <LocalProviderChoice providers={boot.providers} provider={provider} model={model} models={models} config={config} busy={busy} probing={probing}
            onProvider={id => { setProvider(id); setModel(''); setModels(null); setConfig(previous => ({ ...previous, gpuLayers: null })); setError(''); }} onModel={setModel} onConfig={setConfig} onProbe={() => void probe()} />
          <button className="button identity-primary" disabled={busy || probing || !model || models?.provider !== provider || models?.status !== 'ready'} onClick={() => void create()}>{busy ? 'Creating…' : `Begin with ${selectedProfile?.name ?? 'Aster'}`} <span aria-hidden="true">↗</span></button>
          <p className="conversation-boundary">Conversation only. Neither profile can act on your machine.</p>
        </div> : <>
          <header className="conversation-header"><div className="conversation-heading"><span className="active-profile-mark" aria-hidden="true">{active.profileId === 'aster' ? '✧' : 'ϟ'}</span><div><span className="identity-label">{selectedProfile?.name ?? active.profileId} · {selectedProvider?.name ?? active.provider} / LOCAL</span><h2>{active.title}</h2><p>{active.model} <span>· {generating ? 'active request' : 'selected model'}</span></p></div></div><div className="conversation-tools"><button ref={renameTrigger} className="text-button" disabled={disabled} onClick={() => setRename(active.title)}>Rename</button><button ref={deleteTrigger} className="text-button danger-text" disabled={disabled} onClick={() => setConfirmDelete(true)}>Delete</button></div></header>
          <div className="transcript" ref={transcript} role="region" aria-label="Conversation messages" tabIndex={0} onScroll={() => { const node = transcript.current; if (node) follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 100; }}>
            {active.messages.length > visibleCount && <button className="text-button" onClick={() => { follow.current = false; setVisibleCount(value => value + 60); }}>Show earlier saved messages</button>}
            {!active.messages.length && <div className="conversation-empty"><span className="profile-sigil" aria-hidden="true">{active.profileId === 'aster' ? '✧' : 'ϟ'}</span><h3>{selectedProfile?.name} is your chosen voice.</h3><p>Send your first thought. A response starts only when you send.</p></div>}
            {active.messages.slice(-visibleCount).map(message => <article className={`chat-message role-${message.role}`} key={message.id} aria-label={`${message.role === 'user' ? 'operator' : selectedProfile?.name} message`}>
              <div className="message-meta"><strong>{message.role === 'user' ? 'operator' : selectedProfile?.name.toUpperCase()}</strong><time dateTime={new Date(message.createdAt).toISOString()}>{time(message.createdAt)}</time>{message.status !== 'complete' && <span className={`badge ${message.status === 'failed' ? 'error' : message.status === 'cancelled' || message.status === 'interrupted' ? 'warning' : ''}`}>{message.status}</span>}</div>
              {message.content ? <MessageContent content={message.content} /> : <p className="message-placeholder">{message.status === 'generating' ? 'Awaiting provider content…' : 'No response content received.'}</p>}
              {message.error && <p className="inline-error">{message.error}</p>}
            </article>)}
          </div>
          <div className="context-note"><span>Saved history ≠ model context</span><details><summary>Context policy{active.omittedMessages ? ` · ${active.omittedMessages} messages omitted` : ''}</summary><p>{boot.contextPolicy}</p><p>Selected budget: {active.config.contextTokens.toLocaleString()} context tokens · {active.config.maxTokens.toLocaleString()} reply tokens · {(active.config.vramReserveMiB / 1024).toFixed(1)} GiB free GPU reserve. Provider: {selectedProvider?.name ?? active.provider}.</p><p>Older stored messages stay in your history. Partial or failed replies are not evidence of a completed answer.</p></details></div>
          <form className="conversation-composer" onSubmit={event => { event.preventDefault(); void send(); }}>
            <label htmlFor="chat-draft">Message {selectedProfile?.name}</label><textarea id="chat-draft" ref={composer} value={draft} disabled={disabled} maxLength={6000} placeholder={`What's on your mind, operator?`} onChange={event => setDraft(event.target.value)} onKeyDown={event => { if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') { event.preventDefault(); void send(); } }} />
            <div className="composer-actions"><div><span role="status" className="stream-status">{draftBytes > 3000 ? 'Message exceeds the 3,000 UTF-8 byte limit. Shorten it to send.' : streamStatus || 'Send explicitly contacts your selected local model.'}</span><small>{draftBytes.toLocaleString()} / 3,000 bytes · Ctrl+Enter to send · replies cannot execute actions</small></div>{generating ? <button type="button" className="button danger" disabled={stopping} onClick={() => void stop()}>{stopping ? 'Stopping…' : 'Stop generation'}</button> : <button type="submit" className="button identity-primary" disabled={busy || !draft.trim() || draftBytes > 3000}>Send <span aria-hidden="true">↗</span></button>}</div>
          </form>
        </>}
      </div>
    </div>}
    <dialog ref={modal} className="conversation-dialog" onCancel={closeModal} aria-labelledby="conversation-dialog-title">
      <div className="eyebrow">LOCAL CONVERSATION</div><h2 id="conversation-dialog-title">{confirmDelete ? 'Delete this conversation?' : 'Rename conversation'}</h2>
      {confirmDelete ? <p>Delete “{active?.title}” and its saved messages from the local database? This cannot be undone. No model or project is changed.</p> : <><label htmlFor="conversation-title">Title</label><input id="conversation-title" value={rename ?? ''} maxLength={100} onChange={event => setRename(event.target.value)} /></>}
      {error && (confirmDelete || rename !== null) && <p className="banner error" role="alert">{error}</p>}
      <div className="dialog-actions"><button autoFocus className="button secondary" disabled={busy} onClick={closeModal}>Cancel</button><button className={`button ${confirmDelete ? 'danger' : 'primary'}`} disabled={busy || (!confirmDelete && !rename?.trim())} onClick={() => void run(async () => {
        if (!active) return;
        if (confirmDelete) { await invoke('chat_delete', { id: active.id, confirmed: true }); setBoot(previous => previous ? { ...previous, conversations: previous.conversations.filter(item => item.id !== active.id) } : previous); activeId.current = null; setActive(null); setConfirmDelete(false); }
        else { const updated = await invoke<ConversationSummary>('chat_rename', { id: active.id, title: rename }); setActive(previous => previous ? { ...previous, ...updated } : previous); remember(updated); closeModal(); }
      })}>{confirmDelete ? 'Delete conversation' : 'Save title'}</button></div>
    </dialog>
  </section>;
}

export default memo(ConversationCore);
