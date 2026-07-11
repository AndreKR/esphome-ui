import type { Completion, CompletionContext, CompletionResult } from '@codemirror/autocomplete';
import type { Text } from '@codemirror/state';
import type { EditorSchema, EditorSchemaBundle, EditorSchemaComponent, EditorSchemaField, EditorSchemaValueKind } from '../types/api';

const KEY_RE = /^(\s*)(?:-\s*)?([A-Za-z0-9_.$-]*)$/;
const VALUE_RE = /^(\s*)(?:-\s*)?([A-Za-z0-9_.$-]+):\s*([A-Za-z0-9_.$!{}/-]*)$/;

export function createEditorSchemaCompletionSource(
  getSchema: () => EditorSchema | undefined,
  getComponent: (key: string) => Promise<EditorSchemaComponent | undefined>,
) {
  return async (context: CompletionContext): Promise<CompletionResult | null> => {
    const schema = getSchema();
    if (!schema) return null;

    const line = context.state.doc.lineAt(context.pos);
    const before = line.text.slice(0, context.pos - line.from);
    if (isInsideComment(before)) return null;

    const valueMatch = before.match(VALUE_RE);
    if (valueMatch) {
      return completeValue(context, schema, line.from, valueMatch);
    }

    const keyMatch = before.match(KEY_RE);
    if (!keyMatch) return null;

    const [, indentText, partial] = keyMatch;
    const from = context.pos - partial.length;
    const indent = indentText.length;
    const options = indent === 0
      ? topLevelOptions(schema.components)
      : await nestedOptions(schema, getComponent, context.state.doc, line.number, indent);
    if (options.length === 0) return null;

    return {
      from,
      options,
      validFor: /^[A-Za-z0-9_.$-]*$/,
    };
  };
}

function completeValue(context: CompletionContext, schema: EditorSchema, lineFrom: number, match: RegExpMatchArray): CompletionResult | null {
  const [, indentText, key, partial] = match;
  const parent = findParentComponent(schema, context.state.doc, context.state.doc.lineAt(context.pos).number, indentText.length);
  const field = parent?.children.find((child) => child.key === key);
  const from = lineFrom + match[0].length - partial.length;

  if (field?.valueKind === 'boolean') {
    return { from, options: valueOptions(['true', 'false'], 'boolean'), validFor: /^[A-Za-z0-9_-]*$/ };
  }
  if (field?.valueKind === 'enum' && field.values.length > 0) {
    return { from, options: valueOptions(field.values, 'enum'), validFor: /^[A-Za-z0-9_-]*$/ };
  }

  return null;
}

function topLevelOptions(components: EditorSchemaComponent[]): Completion[] {
  return components.map((component) => ({
    label: component.key,
    type: 'class',
    detail: 'component',
    info: component.description,
    apply: `${component.key}:\n  `,
  }));
}

async function nestedOptions(
  schema: EditorSchema,
  getComponent: (key: string) => Promise<EditorSchemaComponent | undefined>,
  doc: Text,
  lineNumber: number,
  indent: number,
): Promise<Completion[]> {
  const parent = findParentComponent(schema, doc, lineNumber, indent);
  if (!parent) return [];
  const hydratedParent = parent.children.length > 0 ? parent : await getComponent(parent.key);
  if (!hydratedParent) return [];
  const siblings = siblingKeysAtIndent(doc, lineNumber, indent);
  return hydratedParent.children
    .filter((field) => !siblings.has(field.key))
    .map((field) => fieldCompletion(field));
}

function fieldCompletion(field: EditorSchemaField): Completion {
  const block = field.valueKind === 'block';
  return {
    label: field.key,
    type: 'property',
    detail: field.valueKind,
    info: field.description,
    apply: block ? `${field.key}:\n  ` : `${field.key}: `,
  };
}

function valueOptions(values: string[], detail: string): Completion[] {
  return values.map((value) => ({ label: value, type: 'constant', detail }));
}

function findParentComponent(schema: EditorSchema, doc: Text, lineNumber: number, indent: number): EditorSchemaComponent | undefined {
  for (let current = lineNumber - 1; current >= 1; current -= 1) {
    const line = doc.line(current).text;
    if (!line.trim() || line.trimStart().startsWith('#')) continue;
    const lineIndent = leadingSpaces(line);
    if (lineIndent >= indent) continue;
    if (lineIndent === 0) {
      const key = line.match(/^([A-Za-z0-9_.$-]+):/)?.[1];
      return schema.components.find((component) => component.key === key);
    }
  }
  return undefined;
}

function siblingKeysAtIndent(doc: Text, lineNumber: number, indent: number): Set<string> {
  const keys = new Set<string>();
  for (let current = lineNumber - 1; current >= 1; current -= 1) {
    const line = doc.line(current).text;
    if (!line.trim()) continue;
    const lineIndent = leadingSpaces(line);
    if (lineIndent < indent) break;
    if (lineIndent === indent) {
      const key = line.match(/^\s*(?:-\s*)?([A-Za-z0-9_.$-]+):/)?.[1];
      if (key) keys.add(key);
    }
  }
  return keys;
}

function leadingSpaces(line: string): number {
  return line.match(/^ */)?.[0].length ?? 0;
}

function isInsideComment(text: string): boolean {
  let quote: '"' | "'" | undefined;
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (quote) {
      if (char === quote && text[index - 1] !== '\\') quote = undefined;
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      continue;
    }
    if (char === '#' && (index === 0 || /\s/.test(text[index - 1]))) {
      return true;
    }
  }
  return false;
}

export function componentFromSchemaBundle(key: string, bundle: EditorSchemaBundle): EditorSchemaComponent | undefined {
  const entry = bundle[key];
  if (!isRecord(entry)) return undefined;

  const configVars = getConfigVars(entry);
  if (configVars) {
    return {
      key,
      description: languageSchemaDescription(key, entry, `ESPHome \`${key}\` component.`),
      children: Object.entries(configVars)
        .map(([fieldKey, fieldValue]) => fieldFromLanguageSchemaVar(fieldKey, fieldValue))
        .sort((left, right) => left.key.localeCompare(right.key)),
    };
  }

  const components = entry.components;
  if (isRecord(components)) {
    return {
      key,
      description: languageSchemaDescription(key, entry, `ESPHome \`${key}\` component.`),
      children: [{
        key: 'platform',
        description: `ESPHome \`${key}\` platform.`,
        valueKind: 'string',
        values: [],
      }],
    };
  }

  return undefined;
}

function getConfigVars(value: Record<string, unknown>): Record<string, unknown> | undefined {
  const schemas = value.schemas;
  if (!isRecord(schemas)) return undefined;
  const configSchema = schemas.CONFIG_SCHEMA;
  if (!isRecord(configSchema)) return undefined;
  const schema = configSchema.schema;
  if (!isRecord(schema)) return undefined;
  const configVars = schema.config_vars;
  return isRecord(configVars) ? configVars : undefined;
}

function fieldFromLanguageSchemaVar(key: string, value: unknown): EditorSchemaField {
  const record = isRecord(value) ? value : {};
  return {
    key,
    description: languageSchemaDescription(key, record, languageSchemaFieldSummary(key, record)),
    valueKind: editorSchemaValueKind(record),
    values: languageSchemaValues(record),
  };
}

function editorSchemaValueKind(value: Record<string, unknown>): EditorSchemaValueKind {
  if (value.is_list === true) return 'block';
  switch (value.type) {
    case 'boolean':
      return 'boolean';
    case 'enum':
      return 'enum';
    case 'schema':
    case 'typed':
    case 'trigger':
    case 'registry':
    case 'pin':
      return 'block';
    default:
      return 'string';
  }
}

function languageSchemaValues(value: Record<string, unknown>): string[] {
  const values = value.values;
  if (Array.isArray(values)) {
    return values
      .filter((item): item is string | number => typeof item === 'string' || typeof item === 'number')
      .map(String)
      .sort();
  }
  if (isRecord(values)) {
    return Object.keys(values).sort();
  }
  return [];
}

function languageSchemaDescription(key: string, value: Record<string, unknown>, fallback: string): string {
  const parts: string[] = [];
  if (typeof value.docs === 'string' && value.docs.trim()) {
    parts.push(value.docs.trim());
  } else if (typeof value.description === 'string' && value.description.trim()) {
    parts.push(value.description.trim());
  }

  if (typeof value.default === 'string' || typeof value.default === 'boolean' || typeof value.default === 'number') {
    parts.push(`Default: ${value.default}`);
  }

  return parts.length === 0 ? fallback : `${parts.join('\n\n')}\n\n\`${key}\``;
}

function languageSchemaFieldSummary(key: string, value: Record<string, unknown>): string {
  const parts = [`${humanizeSchemaKey(key)}.`];
  if (typeof value.type === 'string') {
    const type = humanizeSchemaType(value.type);
    parts.push(value.is_list === true ? `List of ${type}.` : `Type: ${type}.`);
  } else if (value.is_list === true) {
    parts.push('List value.');
  }

  if (typeof value.key === 'string') {
    if (value.key === 'Required') parts.push('Required.');
    if (value.key === 'Optional') parts.push('Optional.');
    if (value.key === 'GeneratedID') parts.push('Generated ID.');
    if (value.key === 'String') parts.push('Arbitrary string key.');
  }

  return parts.join('\n\n');
}

function humanizeSchemaKey(key: string): string {
  const words = key.split(/[_\-.]/).filter(Boolean).map((word) => `${word.charAt(0).toUpperCase()}${word.slice(1)}`);
  return words.length === 0 ? key : words.join(' ');
}

function humanizeSchemaType(type: string): string {
  switch (type) {
    case 'boolean':
      return 'boolean';
    case 'enum':
      return 'one of the listed values';
    case 'integer':
      return 'integer';
    case 'pin':
      return 'pin';
    case 'registry':
      return 'registry entry';
    case 'schema':
      return 'mapping';
    case 'string':
      return 'string';
    case 'trigger':
      return 'automation trigger';
    case 'typed':
      return 'typed mapping';
    case 'use_id':
      return 'ID reference';
    default:
      return 'value';
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
