import type { ChatModels, InferenceConfig, LocalProvider, ProviderId } from './chat-types';

export const defaultInference: InferenceConfig = { contextTokens: 8192, maxTokens: 1024, vramReserveMiB: 1536, gpuLayers: null };

export default function LocalProviderChoice({ providers, provider, model, models, config, busy, probing, onProvider, onModel, onConfig, onProbe }: {
  providers: LocalProvider[]; provider: ProviderId; model: string; models: ChatModels | null;
  config: InferenceConfig; busy: boolean; probing: boolean;
  onProvider: (id: ProviderId) => void; onModel: (name: string) => void;
  onConfig: (config: InferenceConfig) => void; onProbe: () => void;
}) {
  const engine = providers.find(item => item.id === provider);
  const result = models?.provider === provider ? models : null;
  const selected = result?.models.find(item => item.name === model);
  return <section className="provider-choice" aria-label="Local provider selection">
    <div className="provider-choice-heading">
      <div className="engine-picker"><label htmlFor="chat-provider">Local engine</label><select id="chat-provider" value={provider} disabled={busy || probing} onChange={event => onProvider(event.target.value as ProviderId)}>
        {providers.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select></div>
      <button className="button secondary" disabled={busy || probing || !engine} onClick={onProbe}>{probing ? 'Checking API…' : result ? 'Refresh models' : `Connect to local ${engine?.name ?? 'provider'}`}</button>
    </div>
    <p className="muted">Checks your existing local server. Core never starts providers or downloads models.</p>
    {result && <><p className={`provider-result ${result.status === 'ready' ? 'good' : ''}`} role="status">{result.status.toUpperCase()} · API checked {new Date(result.observedAt).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}{result.error ? ` · ${result.error}` : ''}</p>
      {result.status === 'ready' && (result.models.length ? <><label htmlFor="chat-model">Available local model</label><select id="chat-model" value={model} disabled={busy || probing} onChange={event => onModel(event.target.value)}>
        <option value="">Choose a local model…</option>{result.models.map(item => <option key={item.name} value={item.name}>{item.name}{item.size === null ? '' : ` · ${(item.size / 1024 ** 3).toFixed(1)} GiB on disk`}</option>)}
      </select><p className="model-distinction">{engine?.capabilities.modelInventory ? 'Available through the API' : 'Model instance advertised by the server'}; selection does not start generation.</p></> : <p>No available model returned by this provider. Nothing was downloaded.</p>)}</>}
    <details className="inference-details"><summary>Local inference details</summary>
      <p>{engine?.description}</p><code>{engine?.endpoint}</code>
      <div className="inference-fields">
        {engine?.capabilities.requestGpuOffload && <label>GPU offload<select aria-label="GPU offload" value={config.gpuLayers ?? 'auto'} disabled={busy} onChange={event => onConfig({ ...config, gpuLayers: event.target.value === 'auto' ? null : Number(event.target.value) })}><option value="auto">Provider automatic</option><option value="0">CPU only</option>{[16, 20, 24, 32, 48].map(value => <option key={value} value={value}>{value} layers requested</option>)}</select></label>}
        <label>Context budget<select aria-label="Context budget" value={config.contextTokens} disabled={busy} onChange={event => onConfig({ ...config, contextTokens: Number(event.target.value) })}>{[4096, 8192, 12288, 16384].map(value => <option key={value} value={value}>{value.toLocaleString()} tokens</option>)}</select></label>
        <label>Reply limit<select aria-label="Reply limit" value={config.maxTokens} disabled={busy} onChange={event => onConfig({ ...config, maxTokens: Number(event.target.value) })}>{[128, 256, 512, 1024, 2048].map(value => <option key={value} value={value}>{value.toLocaleString()} tokens</option>)}</select></label>
        <label>GPU free-memory reserve<select aria-label="GPU free-memory reserve" value={config.vramReserveMiB} disabled={busy} onChange={event => onConfig({ ...config, vramReserveMiB: Number(event.target.value) })}>{[1024, 1536, 2048].map(value => <option key={value} value={value}>{(value / 1024).toFixed(1)} GiB</option>)}</select></label>
      </div>
      <p>{engine?.capabilities.serverContext ? 'Server context is configured manually; Core rejects a request budget larger than the reported server context.' : 'Core requests this context budget from the provider.'} Saved history is separate from this budget.</p>
      <p>The native host checks GPU headroom before and during requests. A breached reserve or failed probe ends the request. This is a monitored guard, not a hard GPU allocation limit; it does not unload models. Configure a smaller or hybrid server setup if needed.</p>
      {selected && <p>Reported quantization: {selected.quantization ?? 'not reported'} · context capacity: {selected.contextTokens?.toLocaleString() ?? 'not reported'}. Disk size is not runtime VRAM use.</p>}
    </details>
  </section>;
}
