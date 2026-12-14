/**
 * Lightweight, zero-dependency O(N) token syntax highlighter for DiffReviewPane.
 * Supports TS/JS, Rust, Python, JSON, CSS, Markdown, Shell, and generic code,
 * plus optional case-insensitive search match highlighting.
 */

import React from "react";

export type DiffHighlightLanguage =
  | "ts"
  | "rust"
  | "python"
  | "json"
  | "css"
  | "markdown"
  | "shell"
  | "generic";

export type HighlightTokenKind =
  | "plain"
  | "comment"
  | "string"
  | "keyword"
  | "type"
  | "number"
  | "property"
  | "decorator"
  | "heading";

export interface HighlightToken {
  kind: HighlightTokenKind;
  text: string;
}

const MAX_HIGHLIGHT_LINE_LEN = 600;

export function detectDiffLanguage(filePath: string): DiffHighlightLanguage {
  const clean = filePath.trim().toLowerCase();
  const base = clean.slice(clean.lastIndexOf("/") + 1);
  if (
    base === "makefile" ||
    base === "dockerfile" ||
    base === ".bashrc" ||
    base === ".zshrc" ||
    base.startsWith(".env")
  ) {
    return "shell";
  }
  const dot = base.lastIndexOf(".");
  if (dot < 0) return "generic";
  const ext = base.slice(dot);
  switch (ext) {
    case ".ts":
    case ".tsx":
    case ".js":
    case ".jsx":
    case ".mjs":
    case ".cjs":
    case ".mts":
    case ".cts":
      return "ts";
    case ".rs":
      return "rust";
    case ".py":
    case ".pyi":
    case ".pyw":
      return "python";
    case ".json":
    case ".jsonc":
    case ".json5":
      return "json";
    case ".css":
    case ".scss":
    case ".sass":
    case ".less":
      return "css";
    case ".md":
    case ".mdx":
    case ".markdown":
      return "markdown";
    case ".sh":
    case ".bash":
    case ".zsh":
    case ".fish":
      return "shell";
    default:
      return "generic";
  }
}

const TS_KEYWORDS = new Set([
  "const",
  "let",
  "var",
  "function",
  "return",
  "if",
  "else",
  "for",
  "while",
  "do",
  "switch",
  "case",
  "break",
  "continue",
  "async",
  "await",
  "import",
  "export",
  "from",
  "default",
  "type",
  "interface",
  "class",
  "extends",
  "implements",
  "new",
  "try",
  "catch",
  "finally",
  "throw",
  "typeof",
  "keyof",
  "readonly",
  "enum",
  "as",
  "in",
  "of",
  "void",
  "null",
  "undefined",
  "true",
  "false",
  "this",
  "super",
  "satisfies",
]);

const TS_TYPES = new Set([
  "string",
  "number",
  "boolean",
  "unknown",
  "never",
  "any",
  "object",
  "symbol",
  "bigint",
  "Promise",
  "Record",
  "Array",
  "Map",
  "Set",
  "Partial",
  "Required",
  "Readonly",
  "Omit",
  "Pick",
  "React",
]);

const RUST_KEYWORDS = new Set([
  "fn",
  "pub",
  "struct",
  "enum",
  "impl",
  "trait",
  "match",
  "return",
  "if",
  "else",
  "for",
  "while",
  "loop",
  "async",
  "await",
  "use",
  "mod",
  "where",
  "let",
  "mut",
  "const",
  "static",
  "ref",
  "move",
  "type",
  "unsafe",
  "extern",
  "crate",
  "super",
  "self",
  "Self",
  "in",
  "as",
  "dyn",
  "true",
  "false",
  "break",
  "continue",
]);

const RUST_TYPES = new Set([
  "String",
  "Vec",
  "Option",
  "Result",
  "Some",
  "None",
  "Ok",
  "Err",
  "Box",
  "Arc",
  "Rc",
  "HashMap",
  "HashSet",
  "BTreeMap",
  "usize",
  "isize",
  "u8",
  "u16",
  "u32",
  "u64",
  "u128",
  "i8",
  "i16",
  "i32",
  "i64",
  "i128",
  "f32",
  "f64",
  "bool",
  "str",
  "char",
]);

const PYTHON_KEYWORDS = new Set([
  "def",
  "class",
  "return",
  "if",
  "elif",
  "else",
  "for",
  "while",
  "try",
  "except",
  "finally",
  "with",
  "as",
  "import",
  "from",
  "pass",
  "break",
  "continue",
  "async",
  "await",
  "yield",
  "lambda",
  "and",
  "or",
  "not",
  "in",
  "is",
  "None",
  "True",
  "False",
  "raise",
  "assert",
  "global",
  "nonlocal",
  "match",
  "case",
  "self",
]);

const SHELL_KEYWORDS = new Set([
  "if",
  "then",
  "else",
  "elif",
  "fi",
  "for",
  "do",
  "done",
  "while",
  "until",
  "case",
  "esac",
  "in",
  "function",
  "local",
  "export",
  "return",
  "exit",
  "echo",
  "printf",
  "set",
  "unset",
  "shift",
  "true",
  "false",
  "source",
  "cd",
  "exec",
]);

const GENERIC_KEYWORDS = new Set([
  ...TS_KEYWORDS,
  ...RUST_KEYWORDS,
  ...PYTHON_KEYWORDS,
]);

const TOKEN_PATTERNS: Record<Exclude<DiffHighlightLanguage, "markdown">, RegExp> = {
  ts: /(\/\/.*$|\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|@[A-Za-z_]\w*|\b0x[0-9a-fA-F]+\b|\b\d+(?:\.\d+)?\b|\b[A-Za-z_]\w*\b)/g,
  rust: /(\/\/.*$|\/\*[\s\S]*?\*\/|r#*"[^"]*"#*|"(?:\\.|[^"\\])*"|#!\[[^\]]*\]|#\[[^\]]*\]|'[a-z_]\w*\b|\b[a-z_]\w*!|\b0x[0-9a-fA-F_]+\b|\b\d[\d_]*(?:\.\d[\d_]*)?(?:[ui](?:8|16|32|64|128|size)|f(?:32|64))?\b|\b[A-Za-z_]\w*\b)/g,
  python: /(#.*$|"""[\s\S]*?"""|'''[\s\S]*?'''|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|@[A-Za-z_][\w.]*|\b0x[0-9a-fA-F]+\b|\b\d+(?:\.\d+)?\b|\b[A-Za-z_]\w*\b)/g,
  json: /(\/\/.*$|"(?:\\.|[^"\\])*"(?=\s*:)|"(?:\\.|[^"\\])*"|\b(?:true|false|null)\b|-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b)/g,
  css: /(\/\*[\s\S]*?\*\/|\/\/.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|@[a-zA-Z-]+|--[a-zA-Z0-9-]+|#[0-9a-fA-F]{3,8}\b|\b[a-zA-Z-]+(?=\s*:)|-?\b\d+(?:\.\d+)?(?:px|rem|em|vh|vw|%|ms|s|deg|fr|ch)?\b)/g,
  shell: /(#.*$|"(?:\\.|[^"\\])*"|'[^']*'|\$\{[^}]+\}|\$[A-Za-z_]\w*|\$\d+|(?<=^|\s)--?[A-Za-z0-9_-]+|\b\d+(?:\.\d+)?\b|\b[A-Za-z_]\w*\b)/g,
  generic: /(\/\/.*$|#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Za-z_]\w*\b)/g,
};

const MD_TOKEN_RE = /(`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|\[[^\]]+\]\([^)]+\))/g;

function tokenizeMarkdownLine(line: string): HighlightToken[] {
  if (/^\s*#{1,6}\s/.test(line)) {
    return [{ kind: "heading", text: line }];
  }
  if (/^\s*```/.test(line)) {
    return [{ kind: "decorator", text: line }];
  }
  if (/^\s*>\s?/.test(line)) {
    return [{ kind: "comment", text: line }];
  }

  const tokens: HighlightToken[] = [];
  MD_TOKEN_RE.lastIndex = 0;
  let lastIdx = 0;
  let match = MD_TOKEN_RE.exec(line);

  while (match !== null) {
    if (match.index > lastIdx) {
      tokens.push({ kind: "plain", text: line.slice(lastIdx, match.index) });
    }
    const raw = match[0];
    if (raw.startsWith("`")) {
      tokens.push({ kind: "string", text: raw });
    } else if (raw.startsWith("**") || raw.startsWith("__")) {
      tokens.push({ kind: "keyword", text: raw });
    } else {
      tokens.push({ kind: "property", text: raw });
    }
    lastIdx = match.index + raw.length;
    if (raw.length === 0) MD_TOKEN_RE.lastIndex += 1;
    match = MD_TOKEN_RE.exec(line);
  }

  if (lastIdx < line.length) {
    tokens.push({ kind: "plain", text: line.slice(lastIdx) });
  }
  return tokens;
}

function classifyToken(
  token: string,
  lang: Exclude<DiffHighlightLanguage, "markdown">,
  line: string,
  matchEnd: number,
): HighlightTokenKind {
  if (lang === "json") {
    if (token.startsWith("//")) return "comment";
    if (token.startsWith('"')) {
      // Lookahead already confirmed `:` when key
      const rest = line.slice(matchEnd);
      return /^\s*:/.test(rest) ? "property" : "string";
    }
    if (token === "true" || token === "false" || token === "null") {
      return "keyword";
    }
    return "number";
  }

  if (lang === "css") {
    if (token.startsWith("/*") || token.startsWith("//")) return "comment";
    if (token.startsWith('"') || token.startsWith("'")) return "string";
    if (token.startsWith("@")) return "keyword";
    if (token.startsWith("--")) return "decorator";
    if (token.startsWith("#")) return "number";
    if (/^-?\d/.test(token)) return "number";
    return "property";
  }

  if (lang === "shell") {
    if (token.startsWith("#")) return "comment";
    if (token.startsWith('"') || token.startsWith("'")) return "string";
    if (token.startsWith("$")) return "decorator";
    if (token.startsWith("-")) return "property";
    if (/^\d/.test(token)) return "number";
    if (SHELL_KEYWORDS.has(token)) return "keyword";
    return "plain";
  }

  if (
    token.startsWith("//") ||
    token.startsWith("/*") ||
    (token.startsWith("#") && lang !== "rust")
  ) {
    return "comment";
  }
  if (
    token.startsWith('"') ||
    token.startsWith("'") ||
    token.startsWith("`") ||
    token.startsWith('r#"') ||
    token.startsWith('r"')
  ) {
    if (lang === "rust" && token.startsWith("'") && !token.endsWith("'")) {
      return "decorator";
    }
    return "string";
  }
  if (
    token.startsWith("@") ||
    token.startsWith("#[") ||
    token.startsWith("#![") ||
    (lang === "rust" && token.endsWith("!"))
  ) {
    return "decorator";
  }
  if (/^\d/.test(token)) {
    return "number";
  }
  if (lang === "ts") {
    if (TS_KEYWORDS.has(token)) return "keyword";
    if (TS_TYPES.has(token)) return "type";
    return "plain";
  }
  if (lang === "rust") {
    if (RUST_KEYWORDS.has(token)) return "keyword";
    if (RUST_TYPES.has(token)) return "type";
    return "plain";
  }
  if (lang === "python") {
    if (PYTHON_KEYWORDS.has(token)) return "keyword";
    return "plain";
  }
  if (GENERIC_KEYWORDS.has(token)) return "keyword";
  return "plain";
}

export function tokenizeCodeLine(
  line: string,
  language: DiffHighlightLanguage,
): HighlightToken[] {
  if (line.length === 0) return [];
  if (line.length > MAX_HIGHLIGHT_LINE_LEN) {
    return [{ kind: "plain", text: line }];
  }
  if (language === "markdown") {
    return tokenizeMarkdownLine(line);
  }

  const regex = TOKEN_PATTERNS[language];
  regex.lastIndex = 0;
  const tokens: HighlightToken[] = [];
  let lastIdx = 0;
  let match = regex.exec(line);

  while (match !== null) {
    if (match.index > lastIdx) {
      tokens.push({ kind: "plain", text: line.slice(lastIdx, match.index) });
    }
    const raw = match[0];
    const matchEnd = match.index + raw.length;
    const kind = classifyToken(raw, language, line, matchEnd);
    tokens.push({ kind, text: raw });
    lastIdx = matchEnd;
    if (raw.length === 0) {
      regex.lastIndex += 1;
    }
    match = regex.exec(line);
  }

  if (lastIdx < line.length) {
    tokens.push({ kind: "plain", text: line.slice(lastIdx) });
  }
  return tokens;
}

const TOKEN_COLORS: Record<Exclude<HighlightTokenKind, "plain">, string> = {
  comment: "var(--gato-dimmed)",
  string: "var(--gato-running)",
  keyword: "var(--gato-group)",
  type: "var(--gato-accent)",
  number: "var(--gato-waiting)",
  property: "var(--gato-diff-header)",
  decorator: "var(--gato-fresh-idle)",
  heading: "var(--gato-accent)",
};

function renderWithSearchMarks(
  text: string,
  lowerQuery: string,
  isActiveMatch: boolean,
  keyPrefix: string,
): React.ReactNode {
  if (!lowerQuery) return text;
  const lowerText = text.toLowerCase();
  if (!lowerText.includes(lowerQuery)) return text;

  const parts: React.ReactNode[] = [];
  let cursor = 0;
  let hitIdx = lowerText.indexOf(lowerQuery, cursor);
  let partIdx = 0;

  while (hitIdx !== -1) {
    if (hitIdx > cursor) {
      parts.push(text.slice(cursor, hitIdx));
    }
    const matched = text.slice(hitIdx, hitIdx + lowerQuery.length);
    parts.push(
      <mark
        key={`${keyPrefix}-m-${partIdx}`}
        data-diff-search-match={isActiveMatch ? "active" : "match"}
        className="rounded-xs px-0.5"
        style={{
          backgroundColor: isActiveMatch
            ? "var(--gato-search)"
            : "var(--gato-waiting)",
          color: "var(--gato-bg)",
        }}
      >
        {matched}
      </mark>,
    );
    cursor = hitIdx + lowerQuery.length;
    partIdx += 1;
    hitIdx = lowerText.indexOf(lowerQuery, cursor);
  }

  if (cursor < text.length) {
    parts.push(text.slice(cursor));
  }
  return parts;
}

export function renderHighlightedDiffLine(
  line: string,
  language: DiffHighlightLanguage,
  searchQuery?: string,
  isActiveSearchMatch = false,
): React.ReactNode {
  if (line.length === 0) return "\u00A0";
  const lowerQuery = searchQuery ? searchQuery.trim().toLowerCase() : "";
  const tokens = tokenizeCodeLine(line, language);
  if (tokens.length === 0) return "\u00A0";

  return tokens.map((tok, idx) => {
    const content = renderWithSearchMarks(
      tok.text,
      lowerQuery,
      isActiveSearchMatch,
      String(idx),
    );
    if (tok.kind === "plain") {
      return <React.Fragment key={idx}>{content}</React.Fragment>;
    }
    return (
      <span
        key={idx}
        data-token={tok.kind}
        style={{
          color: TOKEN_COLORS[tok.kind],
          fontStyle: tok.kind === "comment" ? "italic" : undefined,
          fontWeight: tok.kind === "heading" ? 600 : undefined,
        }}
      >
        {content}
      </span>
    );
  });
}
