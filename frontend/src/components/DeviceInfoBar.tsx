import { AlertTriangle, Cpu, Loader2, Radio, RefreshCw } from 'lucide-react';
import type { ReactNode } from 'react';
import { lanStatusLabel } from '../lib/deviceStatusLabels';
import type { ConfigTreeNode } from '../types/api';

interface Props {
  device?: ConfigTreeNode;
  metadataLoading?: boolean;
}

export function DeviceInfoBar({ device, metadataLoading = false }: Props) {
  if (!device || device.fileKind !== 'deviceYaml') return null;

  const online = device.device?.online ?? 'unknown';
  const statusClass = online === 'online' ? 'bg-emerald-500' : online === 'offline' ? 'bg-rose-500' : 'bg-slate-300';
  const isUnavailableMetadata = device.device?.metadataSource === 'unavailable';
  const hasConfigurationError = device.device?.metadataSource === 'configurationError';
  const deviceName = device.device?.name ?? '<Device name unknown>';
  const updateAvailable = device.device?.updateAvailable;

  return (
    <div className="shrink-0 border-t border-slate-200 bg-white px-4 py-3 text-xs text-slate-600">
      <div className="mb-3 flex min-w-0 items-start gap-3">
        <div className="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded bg-teal-50 text-teal-700">
          <Cpu size={20} />
        </div>
        <div className="min-w-0">
          <p className="truncate text-sm font-medium text-slate-900">{deviceName}</p>
          <p className="truncate text-slate-500">{device.name}</p>
        </div>
      </div>
      {metadataLoading ? (
        <div className="flex gap-2 rounded border border-slate-200 bg-slate-50 px-2 py-1.5 text-slate-600">
          <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin" />
          <span>Loading device details from ESPHome...</span>
        </div>
      ) : isUnavailableMetadata ? (
        <div className="flex gap-2 rounded border border-amber-200 bg-amber-50 px-2 py-1.5 text-amber-800">
          <AlertTriangle size={14} className="mt-0.5 shrink-0" />
          <span>ESPHome is unavailable. Configure a working ESPHome invocation before device details can load.</span>
        </div>
      ) : hasConfigurationError ? (
        <div className="flex gap-2 rounded border border-amber-200 bg-amber-50 px-2 py-1.5 text-amber-800">
          <AlertTriangle size={14} className="mt-0.5 shrink-0" />
          <span>ESPHome could not resolve this configuration. Fix config errors, including unavailable external components, before device details can load.</span>
        </div>
      ) : (
      <div className="space-y-1.5">
        <InfoItem label="Platform" value={device.device?.platform ?? 'Unknown'} />
        <InfoItem label="Built with" value={device.device?.esphomeVersion ?? 'Unknown'} />
        <InfoItem label="LAN status" value={<span className="flex items-center gap-1.5"><span className={`h-2 w-2 rounded-full ${statusClass}`} /><span>{lanStatusLabel(online)}</span></span>} />
        <InfoItem
          label="Update"
          value={
            <span className="flex min-w-0 items-center gap-1.5">
              {updateAvailable ? <RefreshCw size={13} className="shrink-0 text-slate-500" /> : <Radio size={13} className="shrink-0 text-slate-400" />}
              <span className="truncate">{updateLabel(updateAvailable)}</span>
            </span>
          }
        />
      </div>
      )}
    </div>
  );
}

function updateLabel(updateAvailable: boolean | null | undefined) {
  if (updateAvailable === true) return 'Update available';
  if (updateAvailable === false) return 'Built with current ESPHome';
  return 'Build metadata unavailable';
}

function InfoItem({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="grid min-w-0 grid-cols-[5.5rem_minmax(0,1fr)] gap-2">
      <span className="text-slate-400">{label}</span>
      <span className="min-w-0 truncate font-medium text-slate-700">{value}</span>
    </div>
  );
}
