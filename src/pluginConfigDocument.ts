import { pluginConfigSizeError, validatePluginConfigText } from "./codeyPlugins";

export type PluginConfigEntry = {
  id: string; key: string; path: (string | number)[];
  kind: "object" | "array" | "string" | "number" | "boolean" | "null";
  comment?: string; valueText: string; children: PluginConfigEntry[];
};
export type PluginConfigDocument = { content: string; entries: PluginConfigEntry[] };

type TokenNode = { key: string | number; path: (string | number)[]; start: number; end: number;
  kind: PluginConfigEntry["kind"]; valueText: string; children: TokenNode[] };
type CommentScope = { node: TokenNode; descriptions: Map<string, string>; keys: Set<string> };
const numberPattern = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;
// 宿主解析器从根对象开始计算，最多接受 127 层容器。
const maxDepth = 127;
const depthError = `配置嵌套不能超过 ${maxDepth} 层。`;
const unicodeError = (value: string) => /[\ud800-\udfff]/u.test(value) ? "字符串包含无效的 Unicode 字符。" : undefined;
type ConfigValueShape = { kind: PluginConfigEntry["kind"]; children: readonly ConfigValueShape[] };

export function isEditableConfigArray(entry: ConfigValueShape): boolean {
  return entry.kind === "array" && entry.children.every(child => child.kind !== "object" &&
    (child.kind !== "array" || isEditableConfigArray(child)));
}

function parseTokens(content: string): TokenNode {
  const error = validatePluginConfigText(content);
  if (error) throw new Error(error);
  let offset = 0;
  const whitespace = () => { while (/[\t\n\r ]/.test(content[offset] ?? "x")) offset++; };
  const stringToken = (): string => {
    const start = offset++;
    while (offset < content.length) {
      const char = content[offset++];
      if (char === "\\") offset++;
      else if (char === '"') {
        const value = JSON.parse(content.slice(start, offset)) as string;
        const invalid = unicodeError(value);
        if (invalid) throw new Error(invalid);
        return value;
      }
    }
    throw new Error("JSON 字符串不完整。");
  };
  const read = (key: string | number, path: (string | number)[]): TokenNode => {
    whitespace();
    const start = offset;
    const children: TokenNode[] = [];
    let kind: PluginConfigEntry["kind"];
    let valueText = "";
    const first = content[offset];
    if (first === "{" || first === "[") {
      if (path.length >= maxDepth) throw new Error(depthError);
      kind = first === "{" ? "object" : "array";
      const close = first === "{" ? "}" : "]";
      const keys = new Set<string>();
      offset++;
      whitespace();
      while (content[offset] !== close) {
        let childKey: string | number = children.length;
        if (kind === "object") {
          childKey = stringToken();
          if (keys.has(childKey)) throw new Error(`配置字段 ${JSON.stringify([...path, childKey])} 重复，无法安全编辑。`);
          keys.add(childKey);
          whitespace();
          offset++;
        }
        children.push(read(childKey, [...path, childKey]));
        whitespace();
        if (content[offset] !== ",") break;
        offset++;
        whitespace();
      }
      offset++;
      if (kind === "array" && isEditableConfigArray({ kind, children })) valueText = content.slice(start, offset);
    } else if (first === '"') {
      kind = "string";
      valueText = stringToken();
    } else {
      while (offset < content.length && !/[\t\n\r ,}\]]/.test(content[offset])) offset++;
      valueText = content.slice(start, offset);
      kind = valueText === "null" ? "null" : valueText === "true" || valueText === "false" ? "boolean" : "number";
      if (kind === "number" && !Number.isFinite(Number(valueText))) throw new Error(`配置字段 ${JSON.stringify(path)} 的数字必须为有限值。`);
    }
    return { key, path, start, end: offset, kind, valueText, children };
  };
  return read("", []);
}

export function parsePluginConfigDocument(content: string): PluginConfigDocument {
  const entries = (node: TokenNode, scopes: CommentScope[]): PluginConfigEntry[] => {
    const notes = node.children.find(child => child.key === "_comments");
    const nextScopes = notes ? [...scopes, {
      node,
      descriptions: new Map(notes.children.map(child => [String(child.key), child.valueText])),
      keys: new Set(node.children.map(child => String(child.key))),
    }] : scopes;
    return node.children.filter(child => node.kind !== "object" || child.key !== "_comments").map(child => {
      const id = JSON.stringify(child.path);
      let comment: string | undefined;
      if (typeof child.key === "string") {
        for (let i = nextScopes.length - 1; i >= 0; i--) {
          const scope = nextScopes[i];
          const relative = child.path.slice(scope.node.path.length).filter(part => typeof part === "string");
          const name = relative.join(".");
          if (relative.length > 1 && scope.keys.has(name)) continue;
          if (scope.descriptions.has(name)) { comment = scope.descriptions.get(name); break; }
        }
      }
      return { id, key: typeof child.key === "number" ? `[${child.key}]` : child.key,
        path: [...child.path], kind: child.kind, comment, valueText: child.valueText, children: entries(child, nextScopes) };
    });
  };
  return { content, entries: entries(parseTokens(content), []) };
}

export function validatePluginConfigValue(entry: PluginConfigEntry | TokenNode, text: string): string | undefined {
  switch (entry.kind) {
    case "object": return "只能修改配置项的值，不能修改对象结构。";
    case "array": {
      if (!isEditableConfigArray(entry)) return "包含对象的数组只能逐项修改字段值。";
      try {
        const value: unknown = JSON.parse(text);
        if (!Array.isArray(value)) return "请输入 JSON 数组，例如 [292, 300]。";
        const pending = [{ items: value, depth: entry.path.length + 1 }];
        while (pending.length) {
          const { items, depth } = pending.pop()!;
          if (depth > maxDepth) return depthError;
          for (const item of items) {
            if (Array.isArray(item)) pending.push({ items: item, depth: depth + 1 });
            else if (item !== null && typeof item === "object") return "值数组只能包含字符串、数字、布尔值、null 或这些值组成的数组。";
            else if (typeof item === "number" && !Number.isFinite(item)) return "数组中的数字必须为有限值。";
            else if (typeof item === "string") {
              const invalid = unicodeError(item);
              if (invalid) return invalid;
            }
          }
        }
        return undefined;
      } catch { return "请输入完整的 JSON 数组，例如 [292, 300]；字符串需使用双引号。"; }
    }
    case "string": return unicodeError(text);
    case "number": return numberPattern.test(text) && Number.isFinite(Number(text)) ? undefined : "请输入有限数字，如 0、1.5 或 1e3。";
    case "boolean": return text === "true" || text === "false" ? undefined : "布尔值只能为 true 或 false。";
    case "null": {
      try {
        const value: unknown = JSON.parse(text);
        if (value !== null && typeof value === "object") return "此配置项只能改为字符串、数字、布尔值或 null。";
        if (typeof value === "number" && !Number.isFinite(value)) return "请输入有限数字，如 0、1.5 或 1e3。";
        if (typeof value === "string") return unicodeError(value);
        return undefined;
      } catch { return "请输入有效的 JSON 标量值；字符串需使用双引号。"; }
    }
  }
}

export function serializePluginConfigDocument(document: PluginConfigDocument, edits: ReadonlyMap<string, string>): string {
  // 以原文为准，按来源顺序拼接一次。界面上的类型、位置和子项都不参与校验。
  const { content } = document;
  const parts: string[] = [];
  let cursor = 0;
  let remaining = edits.size;
  function write(parent: TokenNode) {
    for (const node of parent.children) {
      if (!remaining) break;
      if (node.key === "_comments") continue;
      const text = edits.get(JSON.stringify(node.path));
      if (text !== undefined) {
        remaining--;
        const error = validatePluginConfigValue(node, text);
        if (error) throw new Error(`${JSON.stringify(node.path)}：${error}`);
        if (text !== node.valueText) {
          if (node.start < cursor) throw new Error("不能同时修改整个数组及其中的元素。");
          parts.push(content.slice(cursor, node.start), node.kind === "string" ? JSON.stringify(text) : text);
          cursor = node.end;
        }
      }
      if (node.children.length) write(node);
    }
  }
  write(parseTokens(content));
  if (remaining) throw new Error("配置项不存在，无法保存修改。");
  if (!cursor) return content;
  parts.push(content.slice(cursor));
  const updated = parts.join("");
  // 替换内容已逐项校验，不能改变对象结构。拼接后只需核对整体字节上限。
  const error = pluginConfigSizeError(updated);
  if (error) throw new Error(error);
  return updated;
}
