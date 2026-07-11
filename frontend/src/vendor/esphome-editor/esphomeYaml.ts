/*
 * Adapted from ESPHome Device Builder's CodeMirror ESPHome YAML support.
 * Upstream project license: Apache-2.0.
 */
import { cppLanguage } from '@codemirror/lang-cpp';
import { foldInside, foldNodeProp, indentService, LanguageSupport, LRLanguage } from '@codemirror/language';
import type { Input, SyntaxNode, SyntaxNodeRef } from '@lezer/common';
import { parseMixed } from '@lezer/common';
import { parser as yamlParser } from '@lezer/yaml';

const LAMBDA_TAG = '!lambda';
const RE_LIST_ITEM = /^ *-\s/;
const RE_BLOCK_OPENER = /:\s*$/;
const RE_BLOCK_SCALAR_OPENER = /:\s*[|>][+-]?\s*$/;

export const ESPHOME_YAML_INDENT = '  ';

function lambdaSpan(node: SyntaxNode): { from: number; to: number } | null {
  const literal = node.getChild('Literal');
  if (literal) return { from: literal.from, to: literal.to };
  const quoted = node.getChild('QuotedLiteral');
  if (quoted) return { from: quoted.from + 1, to: quoted.to - 1 };
  const content = node.getChild('BlockLiteral')?.getChild('BlockLiteralContent');
  if (content) return { from: content.from, to: content.to };
  return null;
}

function nestLambdas(node: SyntaxNodeRef, input: Input) {
  if (node.name !== 'Tagged') return null;
  const tagNode = node.node.getChild('Tag');
  if (!tagNode || input.read(tagNode.from, tagNode.to) !== LAMBDA_TAG) return null;
  const span = lambdaSpan(node.node);
  if (!span || span.from >= span.to) return null;
  return { parser: cppLanguage.parser, overlay: [span] };
}

export const esphomeYamlLanguage = LRLanguage.define({
  name: 'esphome-yaml',
  parser: yamlParser.configure({
    wrap: parseMixed(nestLambdas),
    props: [
      foldNodeProp.add({
        'FlowMapping FlowSequence': foldInside,
        'Item Pair BlockLiteral': (node, state) => ({
          from: state.doc.lineAt(node.from).to,
          to: node.to,
        }),
      }),
    ],
  }),
  languageData: {
    commentTokens: { line: '#' },
    indentOnInput: /^\s*[\]}]$/,
  },
});

const yamlIndentService = indentService.of((context, pos) => {
  const step = context.unit;
  const breakLine = context.lineAt(pos, -1);

  // If the line being broken has no content of its own, honour whatever
  // indentation the user has explicitly typed on it (including none). Without
  // this, the backward scan below skips blank lines entirely and re-derives
  // indent from the last content line, so a manually dedented blank line gets
  // silently re-indented on Enter.
  if (!breakLine.text.trim()) {
    return indentOf(breakLine.text);
  }

  const startNumber = context.state.doc.lineAt(breakLine.from).number;

  for (let n = startNumber; n >= 1; n -= 1) {
    const text = n === startNumber ? breakLine.text : context.state.doc.line(n).text;
    if (!text.trim()) continue;

    const baseIndent = RE_LIST_ITEM.test(text) ? indentOf(text) + step : indentOf(text);
    const noComment = stripComment(text);
    if (RE_BLOCK_OPENER.test(noComment) || RE_BLOCK_SCALAR_OPENER.test(noComment)) {
      return baseIndent + step;
    }
    return baseIndent;
  }

  return null;
});

export function esphomeYaml(): LanguageSupport {
  return new LanguageSupport(esphomeYamlLanguage, [yamlIndentService]);
}

function indentOf(line: string): number {
  const match = line.match(/^ */);
  return match ? match[0].length : 0;
}

function stripComment(line: string): string {
  let quote: '"' | "'" | undefined;
  for (let index = 0; index < line.length; index += 1) {
    const char = line[index];
    if (quote) {
      if (char === quote && line[index - 1] !== '\\') quote = undefined;
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      continue;
    }
    if (char === '#' && (index === 0 || /\s/.test(line[index - 1]))) {
      return line.slice(0, index).trimEnd();
    }
  }
  return line.trimEnd();
}
