export type EntryKind = 'file' | 'directory';

export interface FileEntry {
  name: string;
  path: string;
  kind: EntryKind;
  size?: number;
  modified?: string;
}

export interface DeviceSummary {
  name: string;
  path: string;
  size: number;
  modified?: string;
}

export type ConfigFileKind = 'folder' | 'deviceYaml' | 'includeYaml' | 'secrets' | 'other';
export type DeviceOnlineStatus = 'unknown' | 'online' | 'offline';
export type DeviceMetadataSource = 'espHome' | 'configurationError' | 'unavailable';
export type FolderIcon = 'folder' | 'components' | 'includes';

export interface DeviceMetadata {
  name?: string | null;
  platform?: string | null;
  esphomeVersion?: string | null;
  metadataSource: DeviceMetadataSource;
  online: DeviceOnlineStatus;
  updateAvailable?: boolean | null;
}

export interface DeviceMetadataStreamEvent {
  path: string;
  metadata: DeviceMetadata;
}

export interface ConfigTreeNode {
  name: string;
  path: string;
  kind: EntryKind;
  fileKind: ConfigFileKind;
  folderIcon?: FolderIcon | null;
  size?: number;
  modified?: string;
  device?: DeviceMetadata | null;
  children: ConfigTreeNode[];
}

export interface FileContent {
  path: string;
  content: string;
}

export type InvocationSettings =
  | { type: 'localBinary'; executable: string }
  | { type: 'managedInstallation' }
  | { type: 'pythonModule'; python: string }
  | { type: 'docker'; image: string; extraArgs: string[] }
  | { type: 'custom'; commandTemplate: string };

export interface Settings {
  invocation: InvocationSettings;
  projectDir?: string | null;
}

export interface ManagedInstallationInfo {
  status: 'notInstalled' | 'incomplete' | 'installed';
  version?: string | null;
  installDir: string;
  executablePath: string;
  installDirExists: boolean;
  executableExists: boolean;
}

export interface UiUpdateResponse {
  version: string;
}

export type EditorSchemaValueKind = 'block' | 'boolean' | 'enum' | 'string';

export interface EditorSchemaField {
  key: string;
  description: string;
  valueKind: EditorSchemaValueKind;
  values: string[];
}

export interface EditorSchemaComponent {
  key: string;
  description: string;
  children: EditorSchemaField[];
}

export interface EditorSchema {
  generatedBy: string;
  components: EditorSchemaComponent[];
}

export type EditorSchemaBundle = Record<string, unknown>;

export type JobKind = 'compile' | 'ota' | 'publish' | 'logs' | 'install';
export type JobStatus = 'running' | 'succeeded' | 'failed' | 'canceled';
export type OutputStream = 'stdout' | 'stderr' | 'system';

export interface JobMeta {
  id: string;
  kind: JobKind;
  devicePath: string;
  status: JobStatus;
  startedAt: string;
  finishedAt?: string | null;
  exitCode?: number | null;
}

export interface JobEvent {
  sequence: number;
  timestamp: string;
  stream: OutputStream;
  line: string;
}
