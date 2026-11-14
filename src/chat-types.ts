export interface ChatProfile { id: string; name: string; description: string; systemPrompt: string }
export type ProviderId = 'ollama' | 'llamacpp';
export interface InferenceConfig { contextTokens: number; maxTokens: number; vramReserveMiB: number; gpuLayers: number | null }
export interface LocalProvider { id: ProviderId; name: string; endpoint: string; description: string; capabilities: { streaming: boolean; cancellation: boolean; modelInventory: boolean; requestContext: boolean; serverContext: boolean; requestGpuOffload: boolean } }
export interface ConversationSummary { id: string; title: string; profileId: string; provider: ProviderId; model: string; config: InferenceConfig; createdAt: number; updatedAt: number }
export interface ChatMessage { id: string; role: 'user' | 'assistant'; content: string; status: 'complete' | 'generating' | 'cancelled' | 'failed' | 'interrupted'; createdAt: number; error?: string | null }
export interface Conversation extends ConversationSummary { messages: ChatMessage[]; omittedMessages?: number }
export interface ChatBoot { profiles: ChatProfile[]; providers: LocalProvider[]; conversations: ConversationSummary[]; databasePath: string; contextPolicy: string }
export interface ChatModels { provider: ProviderId; status: string; models: {name: string; size: number | null; contextTokens: number | null; quantization: string | null}[]; error: string | null; observedAt: number }
export interface ChatEvent { conversationId: string; messageId: string; type: 'started' | 'delta' | 'finished'; delta?: string; message?: ChatMessage; status?: string; omittedMessages?: number }
