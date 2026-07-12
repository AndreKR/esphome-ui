import { CheckCircle2, CircleAlert, Download, X } from 'lucide-react';
import type { InvocationSettings, ManagedInstallationInfo, Settings } from '../types/api';

interface Props {
  open: boolean;
  settings: Settings;
  managedInstallation?: ManagedInstallationInfo;
  onChange: (settings: Settings) => void;
  onSave: () => void;
  onInstallEspHome: () => void;
  onUpdateUi: () => void;
  updateStatus?: string;
  updatingUi: boolean;
  onClose: () => void;
}

export function SettingsDialog({ open, settings, managedInstallation, onChange, onSave, onInstallEspHome, onUpdateUi, updateStatus, updatingUi, onClose }: Props) {
  if (!open) return null;
  const invocation = settings.invocation;
  const setInvocation = (next: InvocationSettings) => onChange({ ...settings, invocation: next });

  return (
    <div className="fixed inset-0 z-20 flex items-center justify-center bg-slate-950/40 p-4">
      <div className="w-full max-w-2xl rounded bg-white shadow-xl">
        <div className="flex items-center justify-between border-b border-slate-200 px-5 py-4">
          <h2 className="text-base font-semibold text-slate-950">Settings</h2>
          <button className="rounded p-2 text-slate-600 hover:bg-slate-100" onClick={onClose} title="Close">
            <X size={18} />
          </button>
        </div>
        <div className="space-y-4 p-5">
          <label className="block text-sm font-medium text-slate-700">
            Config directory
            <input
              className="mt-1 w-full rounded border border-slate-300 px-3 py-2 text-sm"
              value={settings.projectDir ?? ''}
              onChange={(event) => onChange({ ...settings, projectDir: event.target.value })}
              placeholder="Defaults to backend data directory"
            />
          </label>
          <label className="block text-sm font-medium text-slate-700">
            Invocation
            <select
              className="mt-1 w-full rounded border border-slate-300 px-3 py-2 text-sm"
              value={invocation.type}
              onChange={(event) => {
                const type = event.target.value;
                if (type === 'localBinary') setInvocation({ type, executable: 'esphome' });
                if (type === 'managedInstallation') setInvocation({ type });
                if (type === 'pythonModule') setInvocation({ type, python: 'python' });
                if (type === 'docker') setInvocation({ type, image: 'ghcr.io/esphome/esphome', extraArgs: [] });
                if (type === 'custom') setInvocation({ type, commandTemplate: 'esphome {args} {config}' });
              }}
            >
              <option value="localBinary">Local executable</option>
              <option value="managedInstallation">Managed installation</option>
              <option value="pythonModule">Python module</option>
              <option value="docker">Docker</option>
              <option value="custom">Custom template</option>
            </select>
          </label>
          {invocation.type === 'managedInstallation' && (
            <ManagedInstallationPanel info={managedInstallation} onInstallEspHome={onInstallEspHome} />
          )}
          {invocation.type === 'localBinary' && (
            <TextInput label="Executable" value={invocation.executable} onChange={(executable) => setInvocation({ ...invocation, executable })} />
          )}
          {invocation.type === 'pythonModule' && (
            <TextInput label="Python executable" value={invocation.python} onChange={(python) => setInvocation({ ...invocation, python })} />
          )}
          {invocation.type === 'docker' && (
            <>
              <TextInput label="Docker image" value={invocation.image} onChange={(image) => setInvocation({ ...invocation, image })} />
              <TextInput label="Extra Docker args" value={invocation.extraArgs.join(' ')} onChange={(value) => setInvocation({ ...invocation, extraArgs: value.split(' ').filter(Boolean) })} />
            </>
          )}
          {invocation.type === 'custom' && (
            <TextInput label="Command template" value={invocation.commandTemplate} onChange={(commandTemplate) => setInvocation({ ...invocation, commandTemplate })} />
          )}
          <div className="border-t border-slate-200 pt-4">
            <div className="flex items-center justify-between gap-3">
              <div>
                <p className="text-sm font-medium text-slate-800">ESPHome UI</p>
                {updateStatus && <p className="mt-1 text-sm text-slate-600">{updateStatus}</p>}
              </div>
              <button
                className="flex shrink-0 items-center gap-2 rounded border border-slate-300 bg-white px-3 py-2 text-sm font-medium text-slate-700 hover:bg-slate-50 disabled:cursor-wait disabled:opacity-60"
                onClick={onUpdateUi}
                disabled={updatingUi}
              >
                <Download size={16} />
                {updatingUi ? 'Updating...' : 'Update UI'}
              </button>
            </div>
          </div>
        </div>
        <div className="flex justify-end gap-2 border-t border-slate-200 px-5 py-4">
          <button className="rounded border border-slate-300 px-4 py-2 text-sm text-slate-700 hover:bg-slate-50" onClick={onClose}>Cancel</button>
          <button className="rounded bg-teal-700 px-4 py-2 text-sm font-medium text-white hover:bg-teal-800" onClick={onSave}>Save</button>
        </div>
      </div>
    </div>
  );
}

function ManagedInstallationPanel({ info, onInstallEspHome }: { info?: ManagedInstallationInfo; onInstallEspHome: () => void }) {
  const status = managedInstallationStatus(info);
  return (
    <div className="rounded border border-slate-200 bg-slate-50 p-3 text-sm text-slate-600">
      <div className="flex items-start gap-3">
        {status.tone === 'ok' ? <CheckCircle2 className="mt-0.5 text-emerald-600" size={17} /> : <CircleAlert className="mt-0.5 text-amber-600" size={17} />}
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <p className="font-medium text-slate-800">Managed ESPHome</p>
            <span className={`rounded px-2 py-0.5 text-xs font-medium ${status.className}`}>{status.label}</span>
          </div>
          <p className="mt-1">{status.description}</p>
        </div>
      </div>
      {info && (
        <dl className="mt-3 grid grid-cols-[auto,minmax(0,1fr)] gap-x-3 gap-y-1 text-xs">
          <dt className="text-slate-500">Version</dt>
          <dd className="truncate font-medium text-slate-700">{info.version ?? 'Unknown'}</dd>
          <dt className="text-slate-500">Directory</dt>
          <dd className="truncate font-mono text-slate-700" title={info.installDir}>{info.installDir}</dd>
          <dt className="text-slate-500">Executable</dt>
          <dd className="truncate font-mono text-slate-700" title={info.executablePath}>{info.executablePath}</dd>
        </dl>
      )}
      <button className="mt-3 rounded border border-slate-300 bg-white px-3 py-2 text-sm font-medium text-slate-700 hover:bg-slate-50" onClick={onInstallEspHome}>
        {info?.status === 'installed' ? 'Update ESPHome' : 'Install ESPHome'}
      </button>
    </div>
  );
}

function managedInstallationStatus(info?: ManagedInstallationInfo) {
  if (!info) {
    return {
      tone: 'warn',
      label: 'Checking',
      className: 'bg-slate-200 text-slate-700',
      description: 'Checking the managed installation.',
    };
  }
  if (info.status === 'installed') {
    return {
      tone: 'ok',
      label: 'Installed',
      className: 'bg-emerald-100 text-emerald-800',
      description: info.version ? `ESPHome ${info.version}` : 'Executable found.',
    };
  }
  if (info.status === 'incomplete') {
    return {
      tone: 'warn',
      label: 'Incomplete',
      className: 'bg-amber-100 text-amber-800',
      description: 'The installation directory exists, but the ESPHome executable was not found.',
    };
  }
  return {
    tone: 'warn',
    label: 'Not installed',
    className: 'bg-slate-200 text-slate-700',
    description: 'ESPHome will be installed under the config directory in .esphome-installation.',
  };
}

function TextInput({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  return (
    <label className="block text-sm font-medium text-slate-700">
      {label}
      <input className="mt-1 w-full rounded border border-slate-300 px-3 py-2 text-sm" value={value} onChange={(event) => onChange(event.target.value)} />
    </label>
  );
}
