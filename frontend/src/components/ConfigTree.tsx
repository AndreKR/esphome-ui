import { useEffect, useRef, useState } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import { createPortal } from 'react-dom';
import {
  ChevronRight,
  Copy,
  Cpu,
  File,
  FilePlus2,
  Folder,
  KeyRound,
  List,
  Boxes,
  Library,
  MoreVertical,
  RefreshCw,
  Trash2,
} from 'lucide-react';
import { lanStatusLabel } from '../lib/deviceStatusLabels';
import type { ConfigTreeNode, FolderIcon } from '../types/api';
import { DeviceInfoBar } from './DeviceInfoBar';

type DeviceDisplayMode = 'device' | 'file' | 'both';

interface Props {
  tree?: ConfigTreeNode;
  selected?: string;
  selectedDevice?: ConfigTreeNode;
  selectedDeviceMetadataLoading?: boolean;
  onSelect: (path: string) => void;
  onCreate: () => void;
  onDelete: (path: string) => void;
  onDuplicate: (path: string) => void;
  onChangeFolderIcon: (path: string, icon: FolderIcon) => void;
  onRefresh: () => void;
}

export function ConfigTree({ tree, selected, selectedDevice, selectedDeviceMetadataLoading = false, onSelect, onCreate, onDelete, onDuplicate, onChangeFolderIcon, onRefresh }: Props) {
  const [deviceDisplayMode, setDeviceDisplayMode] = useState<DeviceDisplayMode>(() => readDeviceDisplayMode());
  const changeDeviceDisplayMode = (mode: DeviceDisplayMode) => {
    setDeviceDisplayMode(mode);
    window.localStorage.setItem(DEVICE_DISPLAY_MODE_KEY, mode);
  };

  return (
    <aside className="flex min-h-0 w-96 shrink-0 flex-col border-r border-slate-200 bg-white">
      <div className="border-b border-slate-200 px-4 py-3">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold text-slate-900">Config</h2>
          <div className="flex gap-1">
            <button className="rounded p-2 text-slate-600 hover:bg-slate-100" onClick={onCreate} title="New device">
              <FilePlus2 size={18} />
            </button>
            <button className="rounded p-2 text-slate-600 hover:bg-slate-100" onClick={onRefresh} title="Refresh">
              <RefreshCw size={18} />
            </button>
          </div>
        </div>
        <DeviceDisplayToggle value={deviceDisplayMode} onChange={changeDeviceDisplayMode} />
      </div>
      <div className="min-h-0 flex-1 overflow-x-visible overflow-y-auto p-2">
        {!tree && <p className="px-3 py-8 text-sm text-slate-500">Loading file and device names...</p>}
        {tree && (
          <TreeChildren
            nodes={tree.children}
            selected={selected}
            deviceDisplayMode={deviceDisplayMode}
            onSelect={onSelect}
            onDelete={onDelete}
            onDuplicate={onDuplicate}
            onChangeFolderIcon={onChangeFolderIcon}
          />
        )}
      </div>
      <DeviceInfoBar device={selectedDevice} metadataLoading={selectedDeviceMetadataLoading} />
    </aside>
  );
}

function DeviceDisplayToggle({ value, onChange }: { value: DeviceDisplayMode; onChange: (value: DeviceDisplayMode) => void }) {
  return (
    <div className="mt-2 flex justify-end">
      <div className="flex rounded border border-slate-200 bg-slate-50 p-0.5">
        <IconToggleButton active={value === 'device'} title="Show device names" onClick={() => onChange('device')}>
          <Cpu size={14} />
        </IconToggleButton>
        <IconToggleButton active={value === 'file'} title="Show file names" onClick={() => onChange('file')}>
          <File size={14} />
        </IconToggleButton>
        <IconToggleButton active={value === 'both'} title="Show device and file names" onClick={() => onChange('both')}>
          <List size={14} />
        </IconToggleButton>
      </div>
    </div>
  );
}

function IconToggleButton({ active, title, onClick, children }: { active: boolean; title: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      className={`flex h-6 w-7 items-center justify-center rounded ${
        active ? 'bg-slate-300 text-slate-950 shadow-sm' : 'text-slate-500 hover:bg-slate-100 hover:text-slate-950'
      }`}
      onClick={onClick}
      title={title}
    >
      {children}
    </button>
  );
}

function TreeChildren({
  nodes,
  selected,
  deviceDisplayMode,
  onSelect,
  onDelete,
  onDuplicate,
  onChangeFolderIcon,
  depth = 0,
}: {
  nodes: ConfigTreeNode[];
  selected?: string;
  deviceDisplayMode: DeviceDisplayMode;
  onSelect: (path: string) => void;
  onDelete: (path: string) => void;
  onDuplicate: (path: string) => void;
  onChangeFolderIcon: (path: string, icon: FolderIcon) => void;
  depth?: number;
}) {
  return (
    <>
      {nodes.map((node) => (
        <TreeRow
          key={node.path}
          node={node}
          depth={depth}
          selected={selected}
          deviceDisplayMode={deviceDisplayMode}
          onSelect={onSelect}
          onDelete={onDelete}
          onDuplicate={onDuplicate}
          onChangeFolderIcon={onChangeFolderIcon}
        />
      ))}
    </>
  );
}

function TreeRow({
  node,
  depth,
  selected,
  deviceDisplayMode,
  onSelect,
  onDelete,
  onDuplicate,
  onChangeFolderIcon,
}: {
  node: ConfigTreeNode;
  depth: number;
  selected?: string;
  deviceDisplayMode: DeviceDisplayMode;
  onSelect: (path: string) => void;
  onDelete: (path: string) => void;
  onDuplicate: (path: string) => void;
  onChangeFolderIcon: (path: string, icon: FolderIcon) => void;
}) {
  const [expanded, setExpanded] = useState(depth < 1);
  const [menuOpen, setMenuOpen] = useState(false);
  const [iconMenuOpen, setIconMenuOpen] = useState(false);
  const [menuPosition, setMenuPosition] = useState<{ left: number; top: number }>();
  const menuButtonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const isFolder = node.kind === 'directory';
  const isSelected = selected === node.path;
  const isMutedOther = node.fileKind === 'other' && depth === 0;

  const activate = (event?: MouseEvent<HTMLAnchorElement>) => {
    if (isFolder) {
      setExpanded((value) => !value);
      return;
    }
    if (event && isModifiedNavigation(event)) {
      return;
    }
    event?.preventDefault();
    onSelect(node.path);
  };
  const href = node.path ? `#/file/${encodeURIComponent(node.path)}` : '#/';
  const closeMenu = () => {
    setMenuOpen(false);
    setIconMenuOpen(false);
  };
  const submenuPosition = () => {
    if (!menuPosition) return undefined;
    const submenuWidth = 160;
    const gap = 4;
    const rightSide = menuPosition.left + 176 + gap;
    const left = rightSide + submenuWidth <= window.innerWidth - 8 ? rightSide : Math.max(8, menuPosition.left - submenuWidth - gap);
    return {
      left,
      top: Math.max(8, Math.min(menuPosition.top, window.innerHeight - 132)),
    };
  };
  const toggleMenu = () => {
    const rect = menuButtonRef.current?.getBoundingClientRect();
    if (rect) {
      setMenuPosition({
        left: Math.max(8, Math.min(rect.right - 176, window.innerWidth - 184)),
        top: Math.max(8, Math.min(rect.bottom + 4, window.innerHeight - 180)),
      });
    }
    setMenuOpen((value) => !value);
    setIconMenuOpen(false);
  };

  useEffect(() => {
    if (!menuOpen) return;

    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target as Node;
      if (menuRef.current?.contains(target) || menuButtonRef.current?.contains(target)) return;
      closeMenu();
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeMenu();
    };

    document.addEventListener('pointerdown', handlePointerDown, true);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('pointerdown', handlePointerDown, true);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [menuOpen]);

  return (
    <div>
      <div
        className={`group relative mb-0.5 flex min-h-9 items-center gap-1 rounded px-1 text-sm ${
          isSelected ? 'bg-teal-50 text-teal-950 ring-1 ring-teal-200' : isMutedOther ? 'text-slate-400 hover:bg-slate-50' : 'text-slate-700 hover:bg-slate-100'
        }`}
        style={{ paddingLeft: 4 + depth * 14 }}
      >
        <button className="flex h-7 w-5 shrink-0 items-center justify-center rounded hover:bg-white/70" onClick={() => setExpanded((value) => !value)} title={expanded ? 'Collapse' : 'Expand'}>
          {isFolder ? <ChevronRight size={15} className={`transition-transform ${expanded ? 'rotate-90' : ''}`} /> : null}
        </button>
        {isFolder ? (
          <button className="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left" onClick={() => activate()} title={node.path || node.name}>
            <NodeIcon node={node} muted={isMutedOther} />
            <TreeRowLabel node={node} deviceDisplayMode={deviceDisplayMode} />
          </button>
        ) : (
          <a className="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left" href={href} onClick={activate} title={node.path || node.name}>
            <NodeIcon node={node} muted={isMutedOther} />
            <TreeRowLabel node={node} deviceDisplayMode={deviceDisplayMode} />
          </a>
        )}
        <button
          ref={menuButtonRef}
          className="rounded p-1.5 text-slate-500 opacity-0 hover:bg-white group-hover:opacity-100"
          onClick={(event) => {
            event.stopPropagation();
            toggleMenu();
          }}
          title="More"
        >
          <MoreVertical size={16} />
        </button>
        {menuOpen && menuPosition && createPortal(
          <div
            ref={menuRef}
            className="fixed z-50 w-44 rounded border border-slate-200 bg-white py-1 text-sm shadow-lg"
            style={{ left: menuPosition.left, top: menuPosition.top }}
          >
            {isFolder && (
              <div className="relative">
                <button
                  className="flex w-full items-center gap-2 px-3 py-2 text-left text-slate-700 hover:bg-slate-50"
                  onClick={() => setIconMenuOpen((value) => !value)}
                >
                  <FolderIconGlyph icon={node.folderIcon ?? 'folder'} />
                  <span className="min-w-0 flex-1">Change icon</span>
                  <ChevronRight size={14} className={`shrink-0 transition-transform ${iconMenuOpen ? 'rotate-90' : ''}`} />
                </button>
                {iconMenuOpen && submenuPosition() && (
                  <div
                    className="fixed z-50 w-40 rounded border border-slate-200 bg-white py-1 shadow-lg"
                    style={submenuPosition()}
                  >
                    <FolderIconMenuItem icon="folder" onSelect={(icon) => { closeMenu(); onChangeFolderIcon(node.path, icon); }} />
                    <FolderIconMenuItem icon="components" onSelect={(icon) => { closeMenu(); onChangeFolderIcon(node.path, icon); }} />
                    <FolderIconMenuItem icon="includes" onSelect={(icon) => { closeMenu(); onChangeFolderIcon(node.path, icon); }} />
                  </div>
                )}
              </div>
            )}
            {!isFolder && (
              <button className="flex w-full items-center gap-2 px-3 py-2 text-left text-slate-700 hover:bg-slate-50" onClick={() => { closeMenu(); onDuplicate(node.path); }}>
                <Copy size={15} /> Duplicate
              </button>
            )}
            <button className="flex w-full items-center gap-2 px-3 py-2 text-left text-rose-700 hover:bg-rose-50" onClick={() => { closeMenu(); onDelete(node.path); }}>
              <Trash2 size={15} /> Delete
            </button>
          </div>,
          document.body,
        )}
      </div>
      {isFolder && expanded && (
        <TreeChildren
          nodes={node.children}
          selected={selected}
          deviceDisplayMode={deviceDisplayMode}
          onSelect={onSelect}
          onDelete={onDelete}
          onDuplicate={onDuplicate}
          onChangeFolderIcon={onChangeFolderIcon}
          depth={depth + 1}
        />
      )}
    </div>
  );
}

function TreeRowLabel({ node, deviceDisplayMode }: { node: ConfigTreeNode; deviceDisplayMode: DeviceDisplayMode }) {
  return (
    <>
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate font-medium">{primaryLabel(node, deviceDisplayMode)}</span>
          <DeviceStatus node={node} />
        </span>
        <span className="flex min-w-0 gap-1 text-xs text-slate-500">
          {secondaryLabel(node, deviceDisplayMode) && <span className="truncate">{secondaryLabel(node, deviceDisplayMode)}</span>}
        </span>
      </span>
    </>
  );
}

function isModifiedNavigation(event: MouseEvent<HTMLAnchorElement>) {
  return event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey;
}

function FolderIconMenuItem({ icon, onSelect }: { icon: FolderIcon; onSelect: (icon: FolderIcon) => void }) {
  return (
    <button className="flex w-full items-center gap-2 px-3 py-2 text-left text-slate-700 hover:bg-slate-50" onClick={() => onSelect(icon)}>
      <FolderIconGlyph icon={icon} />
      {folderIconLabel(icon)}
    </button>
  );
}

function NodeIcon({ node, muted = false }: { node: ConfigTreeNode; muted?: boolean }) {
  if (node.fileKind === 'folder') return <FolderIconGlyph icon={node.folderIcon ?? 'folder'} />;
  if (node.fileKind === 'secrets') return <KeyRound size={17} className="shrink-0 text-yellow-600" />;
  if (node.fileKind === 'deviceYaml') return <Cpu size={17} className="shrink-0 text-teal-700" />;
  if (node.fileKind === 'includeYaml') return <File size={17} className="shrink-0 text-slate-600" />;
  return <File size={17} className={`shrink-0 ${muted ? 'text-slate-400' : 'text-slate-600'}`} />;
}

function FolderIconGlyph({ icon }: { icon: FolderIcon }) {
  if (icon === 'components') return <Boxes size={17} className="shrink-0 text-sky-600" />;
  if (icon === 'includes') return <Library size={17} className="shrink-0 text-indigo-600" />;
  return <Folder size={17} className="shrink-0 text-amber-500" />;
}

function folderIconLabel(icon: FolderIcon) {
  if (icon === 'components') return 'Components';
  if (icon === 'includes') return 'Includes';
  return 'Folder';
}

function DeviceStatus({ node }: { node: ConfigTreeNode }) {
  if (node.fileKind !== 'deviceYaml') return null;
  const online = node.device?.online ?? 'unknown';
  const updateAvailable = node.device?.updateAvailable;
  const color = online === 'online' ? 'bg-emerald-500' : online === 'offline' ? 'bg-rose-500' : 'bg-slate-300';
  return (
    <span className="flex shrink-0 items-center gap-1">
      <span className={`h-1.5 w-1.5 rounded-full ${color}`} title={`LAN status: ${lanStatusLabel(online)}`} />
      {updateAvailable && <span className="rounded border border-slate-200 px-1 text-[11px] font-medium text-slate-500">Update</span>}
    </span>
  );
}

function primaryLabel(node: ConfigTreeNode, mode: DeviceDisplayMode) {
  if (node.fileKind !== 'deviceYaml') return node.name;
  if (mode === 'file') return node.name;
  return deviceName(node);
}

function secondaryLabel(node: ConfigTreeNode, mode: DeviceDisplayMode) {
  if (node.fileKind !== 'deviceYaml') return undefined;
  if (mode === 'both') return node.name;
  if (mode === 'device') return undefined;
  return undefined;
}

function deviceName(node: ConfigTreeNode) {
  return node.device?.name ?? '<Device name unknown>';
}

const DEVICE_DISPLAY_MODE_KEY = 'esphome-ui.deviceDisplayMode';

function readDeviceDisplayMode(): DeviceDisplayMode {
  const value = window.localStorage.getItem(DEVICE_DISPLAY_MODE_KEY);
  if (value === 'device' || value === 'file' || value === 'both') {
    return value;
  }
  return 'both';
}
