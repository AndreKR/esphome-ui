import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FileText, ListChecks, Settings as SettingsIcon } from 'lucide-react';
import { ConfigTree } from './components/ConfigTree';
import { EditorPane } from './components/EditorPane';
import { JobConsole } from './components/JobConsole';
import { SettingsDialog } from './components/SettingsDialog';
import { api } from './lib/api';
import type { ConfigTreeNode, DeviceMetadata, FolderIcon, JobMeta, ManagedInstallationInfo, Settings } from './types/api';

const defaultSettings: Settings = { invocation: { type: 'localBinary', executable: 'esphome' }, projectDir: null };
export function App() {
  const [configTree, setConfigTree] = useState<ConfigTreeNode>();
  const [jobs, setJobs] = useState<JobMeta[]>([]);
  const [settings, setSettings] = useState<Settings>(defaultSettings);
  const [managedInstallation, setManagedInstallation] = useState<ManagedInstallationInfo>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [jobsOpen, setJobsOpen] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string>();
  const [content, setContent] = useState('');
  const [savedContent, setSavedContent] = useState('');
  const [deviceMetadataByPath, setDeviceMetadataByPath] = useState<Record<string, DeviceMetadata>>({});
  const [metadataReloadToken, setMetadataReloadToken] = useState(0);
  const [saving, setSaving] = useState(false);
  const [selectedJobId, setSelectedJobId] = useState<string>();
  const [error, setError] = useState<string>();
  const [updatingUi, setUpdatingUi] = useState(false);
  const [updateStatus, setUpdateStatus] = useState<string>();
  const internalHashChange = useRef(false);
  const deviceMetadataByPathRef = useRef<Record<string, DeviceMetadata>>({});
  const metadataRefreshJobIds = useRef(new Set<string>());

  const dirty = content !== savedContent;
  const devicePathKey = useMemo(() => (configTree ? collectDevicePaths(configTree).join('\0') : ''), [configTree]);
  const enrichedConfigTree = useMemo(() => (configTree ? mergeDeviceMetadata(configTree, deviceMetadataByPath) : undefined), [configTree, deviceMetadataByPath]);
  const selectedNode = useMemo(() => (enrichedConfigTree && selectedPath ? findNode(enrichedConfigTree, selectedPath) : undefined), [enrichedConfigTree, selectedPath]);
  const selectedDevice = useMemo(() => {
    if (!selectedNode) return undefined;
    return selectedNode;
  }, [selectedNode]);
  const selectedDeviceMetadataLoading =
    selectedPath !== undefined &&
    selectedNode?.fileKind === 'deviceYaml' &&
    !Object.prototype.hasOwnProperty.call(deviceMetadataByPath, selectedPath);
  const runningJobCount = jobs.filter((job) => job.status === 'running').length;

  const loadJobs = useCallback(async () => {
    try {
      const nextJobs = await api.jobs();
      setJobs(nextJobs);
      setSelectedJobId((current) => current ?? nextJobs[0]?.id);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, []);

  const mergeDeviceMetadataEntry = useCallback((path: string, metadata: DeviceMetadata) => {
    setDeviceMetadataByPath((current) => {
      const next = { ...current, [path]: metadata };
      deviceMetadataByPathRef.current = next;
      return next;
    });
  }, []);

  const loadShell = useCallback(async () => {
    try {
      const [nextTree, nextJobs, nextSettings, nextManagedInstallation] = await Promise.all([
        api.configTree(),
        api.jobs(),
        api.settings(),
        api.managedInstallation(),
      ]);
      setConfigTree(nextTree);
      setJobs(nextJobs);
      setSettings(nextSettings);
      setManagedInstallation(nextManagedInstallation);
      setSelectedJobId((current) => current ?? nextJobs[0]?.id);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, []);

  const refreshShell = useCallback(async () => {
    setDeviceMetadataByPath({});
    deviceMetadataByPathRef.current = {};
    setMetadataReloadToken((current) => current + 1);
    await loadShell();
  }, [loadShell]);

  const loadFile = useCallback(async (path: string) => {
    try {
      const file = await api.readFile(path);
      setSelectedPath(file.path);
      setContent(file.content);
      setSavedContent(file.content);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, []);

  const clearSelection = useCallback(() => {
    setSelectedPath(undefined);
    setContent('');
    setSavedContent('');
  }, []);

  const selectFile = useCallback(
    async (path: string, hashMode: 'push' | 'replace' = 'push') => {
      try {
        await loadFile(path);
        internalHashChange.current = true;
        setFileHash(path, hashMode);
      } finally {
        window.setTimeout(() => {
          internalHashChange.current = false;
        }, 0);
      }
    },
    [loadFile],
  );

  const requestFileSelection = useCallback(
    async (path: string) => {
      if (path === selectedPath) return;
      if (dirty && !window.confirm('Discard unsaved changes?')) return;
      await selectFile(path);
    },
    [dirty, selectFile, selectedPath],
  );

  const closeSelectedFile = useCallback(() => {
    if (!selectedPath) return;
    if (dirty && !window.confirm('Discard unsaved changes?')) return;
    clearSelection();
    setFileHash(undefined, 'push');
  }, [clearSelection, dirty, selectedPath]);

  useEffect(() => {
    void loadShell();
  }, [loadShell]);

  useEffect(() => {
    const path = parseFileHash();
    if (path) {
      void selectFile(path, 'replace');
    }
  }, [selectFile]);

  useEffect(() => {
    deviceMetadataByPathRef.current = deviceMetadataByPath;
  }, [deviceMetadataByPath]);

  useEffect(() => {
    if (!devicePathKey) return;
    const paths = devicePathKey.split('\0');
    return api.deviceMetadataStream(paths, ({ path, metadata }) => {
      mergeDeviceMetadataEntry(path, metadata);
    }, () => {
      setError('Device metadata stream disconnected. Refresh to retry device names and LAN status.');
    });
  }, [devicePathKey, mergeDeviceMetadataEntry, metadataReloadToken]);

  useEffect(() => {
    const handleHashChange = () => {
      if (internalHashChange.current) return;
      const nextPath = parseFileHash();
      if (nextPath === selectedPath) return;
      if (dirty && !window.confirm('Discard unsaved changes?')) {
        internalHashChange.current = true;
        setFileHash(selectedPath, 'replace');
        window.setTimeout(() => {
          internalHashChange.current = false;
        }, 0);
        return;
      }
      if (nextPath) {
        void selectFile(nextPath, 'replace');
      } else {
        clearSelection();
      }
    };
    window.addEventListener('hashchange', handleHashChange);
    return () => window.removeEventListener('hashchange', handleHashChange);
  }, [clearSelection, dirty, selectFile, selectedPath]);

  useEffect(() => {
    if (runningJobCount === 0) return;
    const timer = window.setInterval(() => {
      void loadJobs();
    }, 2500);
    return () => window.clearInterval(timer);
  }, [loadJobs, runningJobCount]);

  useEffect(() => {
    let refreshMetadata = false;
    for (const job of jobs) {
      if (job.status !== 'running' && metadataRefreshJobIds.current.delete(job.id)) {
        refreshMetadata = true;
      }
    }
    if (refreshMetadata) {
      setMetadataReloadToken((current) => current + 1);
      void loadShell();
    }
  }, [jobs, loadShell]);

  const saveCurrentFile = async () => {
    if (!selectedPath) return undefined;
    setSaving(true);
    try {
      const file = await api.saveFile(selectedPath, content);
      setSavedContent(file.content);
      await loadShell();
      setMetadataReloadToken((current) => current + 1);
      return file.path;
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      return undefined;
    } finally {
      setSaving(false);
    }
  };

  const saveFile = async () => {
    await saveCurrentFile();
  };

  const createDevice = async () => {
    if (dirty && !window.confirm('Discard unsaved changes?')) return;
    const name = window.prompt('Device file name', 'new-device.yaml');
    if (!name) return;
    const path = name.endsWith('.yaml') || name.endsWith('.yml') ? name : `${name}.yaml`;
    const starter = `esphome:\n  name: ${name.replace(/\.(yaml|yml)$/i, '')}\n\nlogger:\n\napi:\n\nota:\n\nwifi:\n  ssid: !secret wifi_ssid\n  password: !secret wifi_password\n`;
    await api.saveFile(path, starter);
    await refreshShell();
    await selectFile(path);
  };

  const deleteConfigPath = async (path: string) => {
    if (!window.confirm(`Delete ${path}?`)) return;
    await api.deleteFile(path);
    if (selectedPath === path) {
      clearSelection();
      setFileHash(undefined, 'replace');
    }
    await refreshShell();
  };

  const duplicateConfigFile = async (path: string) => {
    const file = await api.readFile(path);
    const nextPath = duplicatePath(path);
    await api.saveFile(nextPath, file.content);
    await refreshShell();
    await selectFile(nextPath);
  };

  const changeFolderIcon = async (path: string, icon: FolderIcon) => {
    await api.setFolderIcon(path, icon);
    await loadShell();
  };

  const startJob = async (kind: 'compile' | 'ota' | 'publish' | 'logs') => {
    if (!selectedPath) return;
    let devicePath = selectedPath;
    if (kind !== 'logs') {
      const savedPath = await saveCurrentFile();
      if (!savedPath) return;
      devicePath = savedPath;
    }
    if (kind === 'logs') {
      const runningLogJob = jobs.find((job) => job.kind === 'logs' && job.devicePath === selectedPath && job.status === 'running');
      if (runningLogJob) {
        setSelectedJobId(runningLogJob.id);
        setJobsOpen(true);
        return;
      }
    }
    try {
      const job = kind === 'compile' ? await api.compile(devicePath) : kind === 'ota' ? await api.ota(devicePath) : kind === 'publish' ? await api.publish(devicePath) : await api.logs(devicePath);
      if (kind !== 'logs') metadataRefreshJobIds.current.add(job.id);
      setSelectedJobId(job.id);
      setJobsOpen(true);
      await loadJobs();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };

  const downloadFirmware = async (artifact: 'factory' | 'ota') => {
    const savedPath = await saveCurrentFile();
    if (!savedPath) return;
    const link = document.createElement('a');
    link.href = api.firmwareUrl(savedPath, artifact);
    link.rel = 'noreferrer';
    document.body.append(link);
    link.click();
    link.remove();
  };

  const cancelJob = async (id: string) => {
    await api.cancelJob(id);
    await loadJobs();
  };

  const saveSettings = async () => {
    const next = await api.saveSettings(settings);
    setSettings(next);
    setSettingsOpen(false);
    await refreshShell();
  };

  const installEspHome = async () => {
    const next = await api.saveSettings(settings);
    setSettings(next);
    const job = await api.installEspHome();
    metadataRefreshJobIds.current.add(job.id);
    setSelectedJobId(job.id);
    setJobsOpen(true);
    setSettingsOpen(false);
    await refreshShell();
  };

  const updateUi = async () => {
    setUpdatingUi(true);
    setUpdateStatus('Downloading the latest release...');
    try {
      const update = await api.updateUi();
      setUpdateStatus(`Restarting with ${update.version}...`);
    } catch (cause) {
      setUpdatingUi(false);
      setUpdateStatus(cause instanceof Error ? cause.message : String(cause));
    }
  };

  return (
    <main className="flex h-screen min-h-0 flex-col overflow-hidden bg-slate-50 text-slate-950">
      <header className="flex h-14 shrink-0 items-center justify-between border-b border-slate-200 bg-white px-4">
        <div>
          <h1 className="text-base font-semibold">ESPHome UI</h1>
        </div>
        <div className="flex items-center gap-2">
          <button className="relative rounded p-2 text-slate-700 hover:bg-slate-100" onClick={() => setJobsOpen(true)} title="Running tasks">
            <ListChecks size={18} />
            {runningJobCount > 0 && (
              <span className="absolute -right-1 -top-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-teal-700 px-1 text-[10px] font-semibold text-white">
                {runningJobCount}
              </span>
            )}
          </button>
          <button className="rounded p-2 text-slate-700 hover:bg-slate-100" onClick={() => setSettingsOpen(true)} title="Settings">
            <SettingsIcon size={18} />
          </button>
        </div>
      </header>
      {error && (
        <button className="border-b border-rose-200 bg-rose-50 px-4 py-2 text-left text-sm text-rose-800" onClick={() => setError(undefined)}>
          {error}
        </button>
      )}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        <ConfigTree
          tree={enrichedConfigTree}
          selected={selectedPath}
          selectedDevice={selectedDevice}
          selectedDeviceMetadataLoading={selectedDeviceMetadataLoading}
          onSelect={(path) => void requestFileSelection(path)}
          onCreate={createDevice}
          onDelete={(path) => void deleteConfigPath(path)}
          onDuplicate={(path) => void duplicateConfigFile(path)}
          onChangeFolderIcon={(path, icon) => void changeFolderIcon(path, icon)}
          onRefresh={refreshShell}
        />
        <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
          {selectedPath ? (
            <>
              <EditorPane
                path={selectedPath}
                value={content}
                dirty={dirty}
                saving={saving}
                onChange={setContent}
                onSave={saveFile}
                onCompile={() => void startJob('compile')}
                onOta={() => void startJob('ota')}
                onPublish={() => void startJob('publish')}
                onDownloadFirmware={(artifact) => void downloadFirmware(artifact)}
                onLogs={() => void startJob('logs')}
                onCloseFile={closeSelectedFile}
              />
            </>
          ) : (
            <EmptyWorkspace />
          )}
        </div>
      </div>
      <JobConsole
        open={jobsOpen}
        jobs={jobs}
        selectedJobId={selectedJobId}
        onSelect={setSelectedJobId}
        onCancelJob={(id) => void cancelJob(id)}
        onClose={() => setJobsOpen(false)}
        onRefreshJobs={loadJobs}
      />
      <SettingsDialog
        open={settingsOpen}
        settings={settings}
        managedInstallation={managedInstallation}
        onChange={setSettings}
        onSave={() => void saveSettings()}
        onInstallEspHome={() => void installEspHome()}
        onUpdateUi={() => void updateUi()}
        updateStatus={updateStatus}
        updatingUi={updatingUi}
        onClose={() => setSettingsOpen(false)}
      />
    </main>
  );
}

function EmptyWorkspace() {
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center bg-slate-50 text-slate-500">
      <div className="flex flex-col items-center gap-3 text-sm">
        <FileText size={32} className="text-slate-300" />
        <p>Select a file from the config tree.</p>
      </div>
    </div>
  );
}

function findNode(node: ConfigTreeNode, path: string): ConfigTreeNode | undefined {
  if (node.path === path) return node;
  for (const child of node.children) {
    const found = findNode(child, path);
    if (found) return found;
  }
  return undefined;
}

function collectDevicePaths(node: ConfigTreeNode): string[] {
  const paths = node.fileKind === 'deviceYaml' ? [node.path] : [];
  for (const child of node.children) {
    paths.push(...collectDevicePaths(child));
  }
  return paths;
}

function mergeDeviceMetadata(node: ConfigTreeNode, metadataByPath: Record<string, DeviceMetadata>): ConfigTreeNode {
  const metadata = metadataByPath[node.path];
  return {
    ...node,
    device: metadata ?? node.device,
    children: node.children.map((child) => mergeDeviceMetadata(child, metadataByPath)),
  };
}

function duplicatePath(path: string) {
  const slash = path.lastIndexOf('/');
  const directory = slash >= 0 ? `${path.slice(0, slash + 1)}` : '';
  const file = slash >= 0 ? path.slice(slash + 1) : path;
  const dot = file.lastIndexOf('.');
  const base = dot >= 0 ? file.slice(0, dot) : file;
  const extension = dot >= 0 ? file.slice(dot) : '';
  return `${directory}${base}.copy${extension}`;
}

function parseFileHash() {
  const hash = window.location.hash;
  if (!hash.startsWith('#/file/')) return undefined;
  const encoded = hash.slice('#/file/'.length);
  if (!encoded) return undefined;
  try {
    return decodeURIComponent(encoded);
  } catch {
    return undefined;
  }
}

function setFileHash(path: string | undefined, mode: 'push' | 'replace') {
  const nextHash = path ? `#/file/${encodeURIComponent(path)}` : '#/';
  const nextUrl = `${window.location.pathname}${window.location.search}${nextHash}`;
  if (mode === 'replace') {
    window.history.replaceState(null, '', nextUrl);
  } else {
    window.history.pushState(null, '', nextUrl);
  }
}
