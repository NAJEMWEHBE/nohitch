/**
 * Readers for the UI <-> backend IPC contract check (tests/ipcContract.test.ts).
 *
 * Rust side: the command list in `tauri::generate_handler![...]` and each command's
 * parameters and return type, read from the backend source text.
 * TypeScript side: every `invoke(...)` / `invoke<T>(...)` call and every interface,
 * read with the TypeScript compiler's parser.
 */
import * as ts from 'typescript';

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

export interface RustParam {
  /** Name as the UI must send it (Tauri v2 turns snake_case into camelCase). */
  jsName: string;
  rustName: string;
  type: string;
  optional: boolean;
}

/** What a command sends back, reduced to what the JSON looks like. */
export type RustReturn =
  | { kind: 'void' }
  | { kind: 'unknown' }
  | { kind: 'string' | 'number' | 'boolean' | 'array'; nullable: boolean }
  | { kind: 'struct'; name: string; nullable: boolean };

export interface RustCommand {
  name: string;
  params: RustParam[];
  returns: RustReturn;
}

/** Tauri-injected parameters the UI never sends. */
const INJECTED_PARAM = /^(?:tauri::)?(?:State|AppHandle|Window|WebviewWindow|Webview)\b/;

export function snakeToCamel(name: string): string {
  return name.replace(/_([a-z0-9])/g, (_, c: string) => c.toUpperCase());
}

/** Command names inside `tauri::generate_handler![...]`. */
export function registeredCommands(rustSource: string): string[] {
  const m = rustSource.match(/generate_handler!\s*\[([\s\S]*?)\]/);
  if (!m) throw new Error('No tauri::generate_handler![...] found in the backend source.');
  return m[1]
    .split(',')
    .map((s) => s.replace(/\/\/.*$/gm, '').trim())
    .filter(Boolean)
    .map((s) => s.split('::').pop()!);
}

/** Splits on commas that are not inside <...>, (...) or [...]. */
function splitTopLevel(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === '<' || ch === '(' || ch === '[') depth += 1;
    else if (ch === '>' || ch === ')' || ch === ']') depth -= 1;
    else if (ch === ',' && depth === 0) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(text.slice(start));
  return parts.map((p) => p.trim()).filter(Boolean);
}

/** `Wrapper<Inner>` -> Inner when the outer name matches, else null. */
function unwrapGeneric(type: string, wrapper: string): string | null {
  const t = type.trim();
  const re = new RegExp(`^(?:[A-Za-z_][A-Za-z0-9_]*::)*${wrapper}\\s*<([\\s\\S]*)>$`);
  const m = t.match(re);
  return m ? m[1].trim() : null;
}

export function classifyRustType(type: string): RustReturn {
  let t = type.trim();
  if (t === '' || t === '()') return { kind: 'void' };

  const resultInner = unwrapGeneric(t, 'Result');
  if (resultInner !== null) t = splitTopLevel(resultInner)[0];

  let nullable = false;
  const optionInner = unwrapGeneric(t, 'Option');
  if (optionInner !== null) {
    nullable = true;
    t = optionInner;
  }

  if (t === '()') return { kind: 'void' };
  if (/^(?:serde_json::)?Value$/.test(t)) return { kind: 'unknown' };
  if (t === 'String' || t === '&str' || t === 'PathBuf') return { kind: 'string', nullable };
  if (t === 'bool') return { kind: 'boolean', nullable };
  if (/^(?:u|i)(?:8|16|32|64|128|size)$|^f(?:32|64)$/.test(t)) return { kind: 'number', nullable };
  if (unwrapGeneric(t, 'Vec') !== null) return { kind: 'array', nullable };

  const name = t.replace(/<[\s\S]*$/, '').split('::').pop()!.trim();
  return { kind: 'struct', name, nullable };
}

/** Reads `fn <name>(...) -> Ret {` for one command from the backend source. */
export function readRustCommand(rustSource: string, name: string): RustCommand {
  const head = new RegExp(`\\bfn\\s+${name}\\s*\\(`).exec(rustSource);
  if (!head) throw new Error(`Backend registers "${name}" but no "fn ${name}(" was found in its source.`);

  let i = head.index + head[0].length;
  let depth = 1;
  const paramsStart = i;
  while (i < rustSource.length && depth > 0) {
    if (rustSource[i] === '(') depth += 1;
    else if (rustSource[i] === ')') depth -= 1;
    i += 1;
  }
  const paramsText = rustSource.slice(paramsStart, i - 1);
  const bodyStart = rustSource.indexOf('{', i);
  const tail = rustSource.slice(i, bodyStart).trim();
  const returnType = tail.startsWith('->') ? tail.slice(2).trim() : '';

  const params: RustParam[] = [];
  for (const raw of splitTopLevel(paramsText)) {
    const colon = raw.indexOf(':');
    const rustName = raw.slice(0, colon).replace(/^mut\s+/, '').trim();
    const type = raw.slice(colon + 1).trim();
    if (INJECTED_PARAM.test(type)) continue;
    params.push({
      rustName,
      jsName: snakeToCamel(rustName),
      type,
      optional: unwrapGeneric(type, 'Option') !== null,
    });
  }

  return { name, params, returns: classifyRustType(returnType) };
}

// ---------------------------------------------------------------------------
// TypeScript
// ---------------------------------------------------------------------------

export interface InvokeCall {
  file: string;
  line: number;
  /** Null when the command name is not a plain string literal. */
  command: string | null;
  /** The `T` in `invoke<T>(...)`, or null when there is none. */
  resultType: ts.TypeNode | null;
  /** Keys of the argument object, or null when the second argument is not an object literal. */
  argKeys: string[] | null;
  sourceFile: ts.SourceFile;
}

export function parseSource(file: string, text: string): ts.SourceFile {
  const kind = file.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  return ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, kind);
}

function isInvokeCallee(expr: ts.Expression): boolean {
  if (ts.isIdentifier(expr)) return expr.text === 'invoke';
  if (ts.isPropertyAccessExpression(expr)) return expr.name.text === 'invoke';
  if (ts.isNonNullExpression(expr)) return isInvokeCallee(expr.expression);
  return false;
}

function propertyKey(name: ts.PropertyName): string | null {
  if (ts.isIdentifier(name) || ts.isStringLiteral(name) || ts.isNumericLiteral(name)) return name.text;
  return null;
}

export function findInvokeCalls(sf: ts.SourceFile): InvokeCall[] {
  const calls: InvokeCall[] = [];
  const visit = (node: ts.Node): void => {
    if (ts.isCallExpression(node) && isInvokeCallee(node.expression)) {
      const [cmdArg, argsArg] = node.arguments;
      const command =
        cmdArg && (ts.isStringLiteral(cmdArg) || ts.isNoSubstitutionTemplateLiteral(cmdArg)) ? cmdArg.text : null;
      let argKeys: string[] | null = [];
      if (argsArg) {
        argKeys = ts.isObjectLiteralExpression(argsArg)
          ? argsArg.properties.map((p) =>
              ts.isShorthandPropertyAssignment(p) ? p.name.text : p.name ? (propertyKey(p.name) ?? '?') : '?'
            )
          : null;
      }
      calls.push({
        file: sf.fileName,
        line: sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1,
        command,
        resultType: node.typeArguments?.[0] ?? null,
        argKeys,
        sourceFile: sf,
      });
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return calls;
}

/** Every interface and type alias declared in the UI sources, by name. */
export interface TypeIndex {
  interfaces: Map<string, ts.InterfaceDeclaration[]>;
  aliases: Map<string, ts.TypeAliasDeclaration[]>;
}

export function indexTypes(files: ts.SourceFile[]): TypeIndex {
  const interfaces = new Map<string, ts.InterfaceDeclaration[]>();
  const aliases = new Map<string, ts.TypeAliasDeclaration[]>();
  const add = <T>(map: Map<string, T[]>, key: string, v: T) => map.set(key, [...(map.get(key) ?? []), v]);
  for (const sf of files) {
    const visit = (node: ts.Node): void => {
      if (ts.isInterfaceDeclaration(node)) add(interfaces, node.name.text, node);
      else if (ts.isTypeAliasDeclaration(node)) add(aliases, node.name.text, node);
      ts.forEachChild(node, visit);
    };
    visit(sf);
  }
  return { interfaces, aliases };
}

export type JsonKind = 'string' | 'number' | 'boolean' | 'null' | 'array' | 'object';
const ANY: ReadonlySet<JsonKind | 'any'> = new Set(['any']);

export function jsonKind(v: unknown): JsonKind {
  if (v === null) return 'null';
  if (Array.isArray(v)) return 'array';
  return typeof v as 'string' | 'number' | 'boolean' | 'object';
}

/** The JSON value kinds a TypeScript type accepts ('any' = not checked). */
export function acceptedKinds(node: ts.TypeNode, index: TypeIndex, seen = new Set<string>()): Set<JsonKind | 'any'> {
  switch (node.kind) {
    case ts.SyntaxKind.StringKeyword:
      return new Set(['string']);
    case ts.SyntaxKind.NumberKeyword:
      return new Set(['number']);
    case ts.SyntaxKind.BooleanKeyword:
      return new Set(['boolean']);
    case ts.SyntaxKind.NullKeyword:
      return new Set(['null']);
    case ts.SyntaxKind.UndefinedKeyword:
    case ts.SyntaxKind.VoidKeyword:
      return new Set();
    case ts.SyntaxKind.UnknownKeyword:
    case ts.SyntaxKind.AnyKeyword:
      return new Set(ANY);
    default:
      break;
  }
  if (ts.isParenthesizedTypeNode(node)) return acceptedKinds(node.type, index, seen);
  if (ts.isLiteralTypeNode(node)) {
    const lit = node.literal;
    if (lit.kind === ts.SyntaxKind.NullKeyword) return new Set(['null']);
    if (lit.kind === ts.SyntaxKind.TrueKeyword || lit.kind === ts.SyntaxKind.FalseKeyword) return new Set(['boolean']);
    if (ts.isStringLiteral(lit) || ts.isNoSubstitutionTemplateLiteral(lit)) return new Set(['string']);
    if (ts.isNumericLiteral(lit) || ts.isPrefixUnaryExpression(lit)) return new Set(['number']);
    return new Set(ANY);
  }
  if (ts.isUnionTypeNode(node)) {
    const out = new Set<JsonKind | 'any'>();
    for (const t of node.types) for (const k of acceptedKinds(t, index, seen)) out.add(k);
    return out;
  }
  if (ts.isArrayTypeNode(node) || ts.isTupleTypeNode(node)) return new Set(['array']);
  if (ts.isTypeOperatorNode(node)) return acceptedKinds(node.type, index, seen); // readonly T[]
  if (ts.isTypeLiteralNode(node)) return new Set(['object']);
  if (ts.isTypeReferenceNode(node)) {
    const name = node.typeName.getText();
    if (name === 'Array' || name === 'ReadonlyArray') return new Set(['array']);
    if (name === 'Record') return new Set(['object']);
    if (index.interfaces.has(name)) return new Set(['object']);
    const alias = index.aliases.get(name);
    if (alias && alias.length === 1 && !seen.has(name)) {
      seen.add(name);
      return acceptedKinds(alias[0].type, index, seen);
    }
  }
  return new Set(ANY);
}

export interface DeclaredField {
  name: string;
  type: ts.TypeNode | null;
}

/** Fields an interface declares, including ones it inherits from other UI interfaces. */
export function interfaceFields(decl: ts.InterfaceDeclaration, index: TypeIndex): DeclaredField[] {
  const fields: DeclaredField[] = [];
  for (const m of decl.members) {
    if (ts.isPropertySignature(m) && m.name) {
      const key = propertyKey(m.name);
      if (key) fields.push({ name: key, type: m.type ?? null });
    }
  }
  for (const clause of decl.heritageClauses ?? []) {
    for (const t of clause.types) {
      for (const parent of index.interfaces.get(t.expression.getText()) ?? []) {
        fields.push(...interfaceFields(parent, index));
      }
    }
  }
  return fields;
}

/** The interface names a type refers to at top level (`Foo`, `Foo | null`). */
export function referencedInterfaces(node: ts.TypeNode, index: TypeIndex): string[] {
  if (ts.isUnionTypeNode(node)) return node.types.flatMap((t) => referencedInterfaces(t, index));
  if (ts.isParenthesizedTypeNode(node)) return referencedInterfaces(node.type, index);
  if (ts.isTypeReferenceNode(node)) {
    const name = node.typeName.getText();
    if (index.interfaces.has(name)) return [name];
  }
  return [];
}

/**
 * Checks that every field the named UI interface declares is present in the backend
 * sample with a JSON type the UI accepts. Nested UI interfaces are checked too.
 */
export function compareInterfaceWithSample(
  interfaceName: string,
  sample: unknown,
  index: TypeIndex,
  path = interfaceName
): string[] {
  const problems: string[] = [];
  if (jsonKind(sample) !== 'object') return [`${path}: backend sends ${jsonKind(sample)}, UI expects an object`];
  const obj = sample as Record<string, unknown>;
  for (const decl of index.interfaces.get(interfaceName) ?? []) {
    const where = decl.getSourceFile().fileName;
    for (const field of interfaceFields(decl, index)) {
      const fieldPath = `${path}.${field.name}`;
      if (!(field.name in obj)) {
        problems.push(`${fieldPath} (declared in ${where}) is not in the backend's JSON`);
        continue;
      }
      if (!field.type) continue;
      problems.push(...checkValue(field.type, obj[field.name], index, fieldPath, where));
    }
  }
  return problems;
}

type ArrayShape = { element: ts.TypeNode } | { tuple: ts.TypeNode[] };

/** What an array type declares for its items (`T[]`, `Array<T>`, a tuple), or null when it is not one. */
function arrayShape(node: ts.TypeNode, index: TypeIndex, seen = new Set<string>()): ArrayShape | null {
  if (ts.isParenthesizedTypeNode(node) || ts.isTypeOperatorNode(node)) return arrayShape(node.type, index, seen);
  if (ts.isArrayTypeNode(node)) return { element: node.elementType };
  if (ts.isTupleTypeNode(node)) {
    return { tuple: node.elements.map((e) => (ts.isNamedTupleMember(e) ? e.type : e)) };
  }
  if (ts.isUnionTypeNode(node)) {
    const shapes = node.types.map((t) => arrayShape(t, index, seen)).filter((s): s is ArrayShape => s !== null);
    return shapes.length === 1 ? shapes[0] : null;
  }
  if (ts.isTypeReferenceNode(node)) {
    const name = node.typeName.getText();
    if ((name === 'Array' || name === 'ReadonlyArray') && node.typeArguments?.length === 1) {
      return { element: node.typeArguments[0] };
    }
    const alias = index.aliases.get(name);
    if (alias && alias.length === 1 && !seen.has(name)) {
      seen.add(name);
      return arrayShape(alias[0].type, index, seen);
    }
  }
  return null;
}

/** Problems with one backend JSON value against its UI type: its kind, each array item and tuple position, nested interfaces. */
function checkValue(type: ts.TypeNode, value: unknown, index: TypeIndex, path: string, where: string): string[] {
  const accepted = acceptedKinds(type, index);
  const actual = jsonKind(value);
  if (!accepted.has('any') && !accepted.has(actual)) {
    return [`${path} (declared in ${where}) is ${[...accepted].join(' | ')} in the UI but the backend sends ${actual}`];
  }
  if (actual === 'object') {
    return referencedInterfaces(type, index).flatMap((nested) => compareInterfaceWithSample(nested, value, index, path));
  }
  if (actual === 'array') {
    const shape = arrayShape(type, index);
    const items = value as unknown[];
    if (shape && 'element' in shape) {
      return items.flatMap((v, i) => checkValue(shape.element, v, index, `${path}[${i}]`, where));
    }
    if (shape && 'tuple' in shape) {
      if (items.length !== shape.tuple.length) {
        return [
          `${path} (declared in ${where}) is a ${shape.tuple.length}-item tuple in the UI but the backend sends ${items.length} items`,
        ];
      }
      return shape.tuple.flatMap((t, i) => checkValue(t, items[i], index, `${path}[${i}]`, where));
    }
  }
  return [];
}
