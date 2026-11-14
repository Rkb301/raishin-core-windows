export type Availability = 'ready' | 'offline' | 'unavailable' | 'malformed' | 'disabled';
export interface Observation<T> { status: Availability; source: string; observedAt: number; data: T | null; error: string | null }
export interface SystemInfo { os: string; cpuName: string; cpuPercent: number; ramUsed: number; ramTotal: number }
export interface GpuInfo { name: string; total: number; used: number; utilization: number }
export interface Volume { mount: string; total: number; available: number }
export interface Model { name: string; size: number; source: 'api' | 'manifest' }
export interface ProviderInfo { installed: boolean; version: string | null; models: Model[]; modelSource: string }
export interface Snapshot { observedAt: number; system: Observation<SystemInfo>; gpu: Observation<GpuInfo>; storage: Observation<Volume[]>; ollama: Observation<ProviderInfo> }
export interface Project { id: string; name: string; path: string; markers: string[] }
export interface Settings { schemaVersion: number; observationEnabled: boolean; modelFilesEnabled: boolean; projects: Project[]; launchGrants: string[] }
export interface Receipt { id: string; action: string; projectId: string; observedAt: number; outcome: string; detail: string }
export interface Boot { settings: Settings; receipts: Receipt[]; recoveryNotice: string | null; vscodePath: string; statePath: string; knownWorkspace: string }
export interface GitStatus { status: string; branch: string | null; headState: string; dirty: number; staged: number; unstaged: number; untracked: number; ahead: number | null; behind: number | null; source: string; observedAt: number; error: string | null }
export interface ScanResult { projects: Project[]; visited: number; partial: boolean; cancelled: boolean; errors: string[] }
