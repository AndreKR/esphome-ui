import type { ConfigTreeNode, DeviceMetadata, DeviceMetadataStreamEvent, DeviceSummary, EditorSchema, EditorSchemaBundle, FileContent, FileEntry, FolderIcon, JobMeta, ManagedInstallationInfo, Settings, UiUpdateResponse } from '../types/api';

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`/api${path}`, {
    headers: { 'content-type': 'application/json', ...init?.headers },
    ...init,
  });
  if (!response.ok) {
    const body = await response.json().catch(() => ({ error: response.statusText }));
    throw new Error(body.error ?? response.statusText);
  }
  if (response.status === 204) {
    return undefined as T;
  }
  return response.json() as Promise<T>;
}

function apiWebSocket(path: string) {
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return new WebSocket(`${protocol}//${window.location.host}/api${path}`);
}

export const api = {
  configTree: () => request<ConfigTreeNode>('/config-tree'),
  deviceMetadataStream: (
    paths: string[],
    onMetadata: (event: DeviceMetadataStreamEvent) => void,
    onError?: (error: Event) => void,
  ) => {
    const socket = apiWebSocket('/device-metadata/stream');
    socket.addEventListener('open', () => {
      socket.send(JSON.stringify({ paths }));
    });
    socket.addEventListener('message', (message) => {
      const event = JSON.parse(String(message.data)) as DeviceMetadataStreamEvent;
      if ('path' in event && 'metadata' in event) onMetadata(event);
    });
    if (onError) socket.addEventListener('error', onError);
    return () => socket.close();
  },
  devices: () => request<DeviceSummary[]>('/devices'),
  localComponents: () => request<FileEntry[]>('/local-components'),
  includes: () => request<FileEntry[]>('/includes'),
  readFile: (path: string) => request<FileContent>(`/files?path=${encodeURIComponent(path)}`),
  saveFile: (path: string, content: string) =>
    request<FileContent>('/files', { method: 'PUT', body: JSON.stringify({ path, content }) }),
  deleteFile: (path: string) => request<void>(`/files?path=${encodeURIComponent(path)}`, { method: 'DELETE' }),
  createDirectory: (path: string) => request<void>('/directories', { method: 'POST', body: JSON.stringify({ path }) }),
  setFolderIcon: (path: string, icon: FolderIcon) => {
    const metadataPath = path ? `${path}/.esphome-ui` : '.esphome-ui';
    return request<FileContent>('/files', { method: 'PUT', body: JSON.stringify({ path: metadataPath, content: JSON.stringify({ icon }, null, 2) }) });
  },
  settings: () => request<Settings>('/settings'),
  saveSettings: (settings: Settings) => request<Settings>('/settings', { method: 'PUT', body: JSON.stringify(settings) }),
  managedInstallation: () => request<ManagedInstallationInfo>('/managed-installation'),
  editorSchema: () => request<EditorSchema>('/editor/schema'),
  editorSchemaBundle: (name: string) => request<EditorSchemaBundle>(`/editor/schema-bundles/${encodeURIComponent(name)}`),
  jobs: () => request<JobMeta[]>('/jobs'),
  cancelJob: (id: string) => request<JobMeta>(`/jobs/${encodeURIComponent(id)}/cancel`, { method: 'POST' }),
  compile: (devicePath: string) => request<JobMeta>('/commands/compile', { method: 'POST', body: JSON.stringify({ devicePath }) }),
  ota: (devicePath: string) => request<JobMeta>('/commands/ota', { method: 'POST', body: JSON.stringify({ devicePath }) }),
  publish: (devicePath: string) => request<JobMeta>('/commands/publish', { method: 'POST', body: JSON.stringify({ devicePath }) }),
  logs: (devicePath: string, extraArgs: string[] = []) =>
    request<JobMeta>('/commands/logs', { method: 'POST', body: JSON.stringify({ devicePath, extraArgs }) }),
  installEspHome: () => request<JobMeta>('/commands/install-esphome', { method: 'POST' }),
  updateUi: () => request<UiUpdateResponse>('/ui-update', { method: 'POST' }),
  firmwareUrl: (devicePath: string, artifact: 'factory' | 'ota' = 'factory') =>
    `/api/firmware?devicePath=${encodeURIComponent(devicePath)}&artifact=${encodeURIComponent(artifact)}`,
};
