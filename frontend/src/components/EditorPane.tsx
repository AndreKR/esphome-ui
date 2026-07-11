import { autocompletion } from '@codemirror/autocomplete';
import { indentWithTab } from '@codemirror/commands';
import { indentUnit } from '@codemirror/language';
import { EditorState } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { basicSetup } from 'codemirror';
import { Check, Copy, Download, Radio, Save, ScrollText, Terminal, UploadCloud, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../lib/api';
import { componentFromSchemaBundle, createEditorSchemaCompletionSource } from '../lib/editorSchemaCompletions';
import type { EditorSchema, EditorSchemaComponent } from '../types/api';
import { ESPHOME_YAML_INDENT, esphomeYaml } from '../vendor/esphome-editor/esphomeYaml';

interface Props {
  path?: string;
  value: string;
  dirty: boolean;
  saving: boolean;
  onChange: (value: string) => void;
  onSave: () => void;
  onCompile: () => void;
  onOta: () => void;
  onPublish: () => void;
  onDownloadFirmware: (artifact: 'factory' | 'ota') => void;
  onLogs: () => void;
  onCloseFile: () => void;
}

const PUBLISH_DIRECTIVE_EXAMPLE = '# esphome-ui.publish_shell_command: python3 publish.py';

export function EditorPane({ path, value, dirty, saving, onChange, onSave, onCompile, onOta, onPublish, onDownloadFirmware, onLogs, onCloseFile }: Props) {
  const [schema, setSchema] = useState<EditorSchema>();
  const [schemaError, setSchemaError] = useState<string>();
  const [downloadMenuOpen, setDownloadMenuOpen] = useState(false);
  const [publishHelpOpen, setPublishHelpOpen] = useState(false);
  const [publishLineCopied, setPublishLineCopied] = useState(false);
  const schemaRef = useRef<EditorSchema>();
  const componentCacheRef = useRef(new Map<string, Promise<EditorSchemaComponent | undefined>>());
  const editorHostRef = useRef<HTMLDivElement>(null);
  const editorViewRef = useRef<EditorView>();
  const loadedPathRef = useRef(path);
  const valueRef = useRef(value);
  const onChangeRef = useRef(onChange);
  const onSaveRef = useRef(onSave);
  const hasPublishDirective = /^\s*#\s*esphome-ui\.publish_shell_command:\s*\S.*$/m.test(value);

  const copyPublishDirective = () => {
    void navigator.clipboard.writeText(PUBLISH_DIRECTIVE_EXAMPLE).then(() => {
      setPublishLineCopied(true);
      window.setTimeout(() => setPublishLineCopied(false), 1500);
    });
  };

  useEffect(() => {
    onChangeRef.current = onChange;
    onSaveRef.current = onSave;
  }, [onChange, onSave]);

  useEffect(() => {
    let cancelled = false;
    api.editorSchema().then((nextSchema) => {
      if (!cancelled) {
        setSchema(nextSchema);
        setSchemaError(undefined);
      }
    }).catch((error) => {
      if (!cancelled) {
        setSchema(undefined);
        setSchemaError(error instanceof Error ? error.message : String(error));
      }
    });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    schemaRef.current = schema;
  }, [schema]);

  const completionSource = useMemo(() => createEditorSchemaCompletionSource(
    () => schemaRef.current,
    (key) => {
      const cached = componentCacheRef.current.get(key);
      if (cached) return cached;
      const request = api.editorSchemaBundle(key)
        .then((bundle) => componentFromSchemaBundle(key, bundle))
        .catch(() => undefined);
      componentCacheRef.current.set(key, request);
      return request;
    },
  ), []);

  useEffect(() => {
    const host = editorHostRef.current;
    if (!host) return;

    const view = new EditorView({
      parent: host,
      state: EditorState.create({
        doc: valueRef.current,
        extensions: [
          basicSetup,
          esphomeYaml(),
          indentUnit.of(ESPHOME_YAML_INDENT),
          keymap.of([
            indentWithTab,
            {
              key: 'Mod-s',
              preventDefault: true,
              run: () => {
                onSaveRef.current();
                return true;
              },
            },
          ]),
          autocompletion({ override: [completionSource] }),
          EditorView.lineWrapping,
          EditorView.updateListener.of((update) => {
            if (!update.docChanged) return;
            const nextValue = update.state.doc.toString();
            valueRef.current = nextValue;
            onChangeRef.current(nextValue);
          }),
          editorTheme,
        ],
      }),
    });

    editorViewRef.current = view;
    return () => {
      view.destroy();
      editorViewRef.current = undefined;
    };
  }, [completionSource]);

  useEffect(() => {
    const view = editorViewRef.current;
    if (!view) return;
    if (path === loadedPathRef.current) return;

    loadedPathRef.current = path;
    const current = view.state.doc.toString();
    if (current === value) {
      valueRef.current = value;
      return;
    }
    valueRef.current = value;
    if (path !== undefined) {
      dispatchMinimalDocumentChange(view, current, value);
    }
  }, [path, value]);

  return (
    <section className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      <div className="flex min-h-14 items-center justify-between border-b border-slate-200 bg-white px-4">
        <div className="min-w-0">
          <h1 className="truncate text-sm font-semibold text-slate-950">{path ?? 'Select a device'}</h1>
        </div>
        <div className="flex items-center gap-2">
          <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40" disabled={!path || saving || !dirty} onClick={onSave} title="Save">
            <Save size={18} />
          </button>
          <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40" disabled={!path} onClick={onCloseFile} title="Close file">
            <X size={18} />
          </button>
          <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40" disabled={!path || saving} onClick={onCompile} title="Build firmware">
            <Terminal size={18} />
          </button>
          <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40" disabled={!path || saving} onClick={onOta} title="OTA update">
            <Radio size={18} />
          </button>
          <button
            className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40"
            disabled={!path || saving}
            onClick={hasPublishDirective ? onPublish : () => setPublishHelpOpen(true)}
            title="Publish firmware"
          >
            <UploadCloud size={18} />
          </button>
          <div className="relative">
            <button
              className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40"
              disabled={!path || saving}
              onClick={() => setDownloadMenuOpen((open) => !open)}
              title="Download firmware"
            >
              <Download size={18} />
            </button>
            {downloadMenuOpen && (
              <div className="absolute right-0 top-10 z-20 w-44 overflow-hidden rounded border border-slate-200 bg-white py-1 text-sm shadow-lg">
                <button
                  className="block w-full px-3 py-2 text-left text-slate-700 hover:bg-slate-50"
                  onClick={() => {
                    setDownloadMenuOpen(false);
                    onDownloadFirmware('factory');
                  }}
                >
                  Factory image
                </button>
                <button
                  className="block w-full px-3 py-2 text-left text-slate-700 hover:bg-slate-50"
                  onClick={() => {
                    setDownloadMenuOpen(false);
                    onDownloadFirmware('ota');
                  }}
                >
                  OTA image
                </button>
              </div>
            )}
          </div>
          <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50 disabled:opacity-40" disabled={!path} onClick={onLogs} title="Logs">
            <ScrollText size={18} />
          </button>
        </div>
      </div>
      {schemaError && (
        <div className="border-b border-amber-200 bg-amber-50 px-4 py-2 text-sm text-amber-900">
          Editor completions are unavailable because the ESPHome schema could not be loaded: {schemaError}
        </div>
      )}
      {publishHelpOpen && (
        <div className="fixed inset-0 z-40 flex items-center justify-center bg-slate-950/30 px-4" role="dialog" aria-modal="true" aria-labelledby="publish-help-title">
          <div className="w-full max-w-lg rounded border border-slate-200 bg-white shadow-xl">
            <div className="flex items-center justify-between border-b border-slate-200 px-4 py-3">
              <h2 id="publish-help-title" className="text-sm font-semibold text-slate-950">Publish command missing</h2>
              <button className="rounded p-1 text-slate-500 hover:bg-slate-100 hover:text-slate-800" onClick={() => setPublishHelpOpen(false)} title="Close">
                <X size={18} />
              </button>
            </div>
            <div className="space-y-3 px-4 py-4 text-sm text-slate-600">
              <p>Add this top-level comment to the device YAML, then edit the command for your publish script.</p>
              <div className="flex min-w-0 items-center gap-2">
                <input
                  className="min-w-0 flex-1 rounded border border-slate-300 bg-slate-50 px-3 py-2 font-mono text-xs text-slate-800"
                  readOnly
                  value={PUBLISH_DIRECTIVE_EXAMPLE}
                  onFocus={(event) => event.currentTarget.select()}
                />
                <button className="rounded border border-slate-200 p-2 text-slate-700 hover:bg-slate-50" onClick={copyPublishDirective} title="Copy line">
                  {publishLineCopied ? <Check size={18} /> : <Copy size={18} />}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
      <div className="min-h-0 flex-1 bg-white">
        <div ref={editorHostRef} className="h-full" />
      </div>
    </section>
  );
}

function dispatchMinimalDocumentChange(view: EditorView, current: string, next: string) {
  const scrollTop = view.scrollDOM.scrollTop;
  const oldLength = current.length;
  const newLength = next.length;
  const minLength = Math.min(oldLength, newLength);
  let prefix = 0;
  while (prefix < minLength && current[prefix] === next[prefix]) {
    prefix += 1;
  }
  let suffix = 0;
  while (suffix < minLength - prefix && current[oldLength - 1 - suffix] === next[newLength - 1 - suffix]) {
    suffix += 1;
  }

  view.dispatch({
    changes: {
      from: prefix,
      to: oldLength - suffix,
      insert: next.slice(prefix, newLength - suffix),
    },
  });
  view.scrollDOM.scrollTop = scrollTop;
}

const editorTheme = EditorView.theme({
  '&': {
    height: '100%',
    fontSize: '14px',
    caretColor: '#0f172a',
  },
  '.cm-scroller': {
    fontFamily: '"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
    lineHeight: '1.55',
  },
  '.cm-content': {
    padding: '12px 0',
  },
  '.cm-line': {
    padding: '0 16px',
  },
  '.cm-gutters': {
    backgroundColor: '#ffffff',
    borderRight: '1px solid #e2e8f0',
    color: '#94a3b8',
  },
  '.cm-activeLineGutter': {
    backgroundColor: '#f1f5f9',
    color: '#334155',
  },
  '.cm-cursor, .cm-dropCursor': {
    borderLeftColor: '#0f172a',
  },
  '.cm-tooltip': {
    border: '1px solid #cbd5e1',
    borderRadius: '6px',
    boxShadow: '0 12px 30px rgb(15 23 42 / 0.16)',
  },
});
