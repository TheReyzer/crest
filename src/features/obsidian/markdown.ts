// Pure Obsidian Markdown + YAML frontmatter + wikilink parser.
// Zero HTML string output: everything parses into typed tokens rendered directly as React nodes.

export interface Frontmatter {
  tags: string[];
  fields: { key: string; value: string }[];
  bodyStartLine: number;
}

export type InlineToken =
  | { kind: "text"; text: string }
  | { kind: "bold"; text: string }
  | { kind: "italic"; text: string }
  | { kind: "strike"; text: string }
  | { kind: "code"; text: string }
  | { kind: "wikilink"; target: string; heading?: string; label: string }
  | { kind: "link"; href: string; label: string }
  | { kind: "tag"; tag: string };

export type MdBlock =
  | { kind: "heading"; level: 1 | 2 | 3 | 4 | 5 | 6; text: string }
  | { kind: "paragraph"; text: string }
  | { kind: "code"; lang: string; code: string }
  | { kind: "quote"; callout?: { kind: string; title: string }; lines: string[] }
  | { kind: "list"; ordered: boolean; items: { text: string; checked?: boolean; lineIndex: number; indent: number }[] }
  | { kind: "hr" };

export interface ParsedNote {
  frontmatter: Frontmatter | null;
  blocks: MdBlock[];
}

/** Splits optional YAML frontmatter (`--- ... ---`) and returns parsed properties plus remaining lines. */
export function parseFrontmatter(content: string): { frontmatter: Frontmatter | null; lines: string[]; bodyStartLine: number } {
  const clean = content.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const allLines = clean.split("\n");
  if (allLines[0]?.trim() !== "---") {
    return { frontmatter: null, lines: allLines, bodyStartLine: 0 };
  }
  let end = -1;
  for (let i = 1; i < allLines.length; i++) {
    const t = allLines[i].trim();
    if (t === "---" || t === "...") {
      end = i;
      break;
    }
  }
  if (end === -1) {
    return { frontmatter: null, lines: allLines, bodyStartLine: 0 };
  }

  const tags: string[] = [];
  const fields: { key: string; value: string }[] = [];
  let inTags = false;
  for (let i = 1; i < end; i++) {
    const raw = allLines[i];
    const trimmed = raw.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    if (inTags && trimmed.startsWith("- ")) {
      const t = trimmed.slice(2).trim().replace(/^["']|["']$/g, "").replace(/^#/, "");
      if (t && !tags.includes(t)) tags.push(t);
      continue;
    }
    inTags = false;
    const colon = trimmed.indexOf(":");
    if (colon <= 0) continue;
    const key = trimmed.slice(0, colon).trim();
    const val = trimmed.slice(colon + 1).trim();
    if (key === "tags" || key === "tag") {
      if (!val) {
        inTags = true;
      } else if (val.startsWith("[") && val.endsWith("]")) {
        for (const p of val.slice(1, -1).split(",")) {
          const t = p.trim().replace(/^["']|["']$/g, "").replace(/^#/, "");
          if (t && !tags.includes(t)) tags.push(t);
        }
      } else {
        for (const p of val.split(/[,\s]+/)) {
          const t = p.trim().replace(/^["']|["']$/g, "").replace(/^#/, "");
          if (t && !tags.includes(t)) tags.push(t);
        }
      }
    } else if (val) {
      fields.push({ key, value: val.replace(/^["']|["']$/g, "") });
    }
  }

  return {
    frontmatter: { tags, fields, bodyStartLine: end + 1 },
    lines: allLines.slice(end + 1),
    bodyStartLine: end + 1,
  };
}

/** Parses Obsidian Markdown into safe structured blocks with absolute source line indices for interactive checkboxes. */
export function parseObsidianMarkdown(content: string): ParsedNote {
  const { frontmatter, lines, bodyStartLine } = parseFrontmatter(content);
  const blocks: MdBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i++;
      continue;
    }

    // Fenced code block
    const fence = trimmed.match(/^(`{3,}|~{3,})(.*)$/);
    if (fence) {
      const marker = fence[1][0].repeat(fence[1].length);
      const lang = fence[2].trim();
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith(marker)) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ kind: "code", lang, code: codeLines.join("\n") });
      continue;
    }

    // Horizontal rule
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      blocks.push({ kind: "hr" });
      i++;
      continue;
    }

    // Heading
    const heading = trimmed.match(/^(#{1,6})\s+(.+)$/);
    if (heading) {
      blocks.push({ kind: "heading", level: heading[1].length as 1 | 2 | 3 | 4 | 5 | 6, text: heading[2].trim() });
      i++;
      continue;
    }

    // Blockquote / Obsidian callout (`> [!tip] Title`)
    if (trimmed.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith(">")) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ""));
        i++;
      }
      let callout: { kind: string; title: string } | undefined;
      const firstCallout = quoteLines[0]?.match(/^\[!([a-zA-Z0-9_-]+)\][+-]?\s*(.*)$/);
      if (firstCallout) {
        const kind = firstCallout[1].toLowerCase();
        const title = firstCallout[2].trim() || kind[0].toUpperCase() + kind.slice(1);
        callout = { kind, title };
        quoteLines.shift();
      }
      blocks.push({ kind: "quote", callout, lines: quoteLines });
      continue;
    }

    // Unordered / checklist / ordered list
    const listMatch = line.match(/^(\s*)(?:([-*+])\s+(?:\[([ xX])\]\s+)?|(\d+)\.\s+)(.*)$/);
    if (listMatch) {
      const ordered = Boolean(listMatch[4]);
      const items: { text: string; checked?: boolean; lineIndex: number; indent: number }[] = [];
      while (i < lines.length) {
        const m = lines[i].match(/^(\s*)(?:([-*+])\s+(?:\[([ xX])\]\s+)?|(\d+)\.\s+)(.*)$/);
        if (!m || Boolean(m[4]) !== ordered) break;
        const indent = Math.min(4, Math.floor(m[1].replace(/\t/g, "  ").length / 2));
        const checked = m[3] !== undefined ? m[3].toLowerCase() === "x" : undefined;
        items.push({ text: m[5], checked, lineIndex: bodyStartLine + i, indent });
        i++;
      }
      blocks.push({ kind: "list", ordered, items });
      continue;
    }

    // Paragraph (join contiguous plain lines)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const l = lines[i];
      const tr = l.trim();
      if (
        !tr ||
        /^(#{1,6})\s+/.test(tr) ||
        /^(`{3,}|~{3,})/.test(tr) ||
        tr.startsWith(">") ||
        /^(-{3,}|\*{3,}|_{3,})$/.test(tr) ||
        /^(\s*)(?:[-*+]\s+|\d+\.\s+)/.test(l)
      ) {
        break;
      }
      paraLines.push(tr);
      i++;
    }
    if (paraLines.length) {
      blocks.push({ kind: "paragraph", text: paraLines.join(" ") });
    } else {
      i++;
    }
  }

  return { frontmatter, blocks };
}

/** Parses inline Markdown: inline code, [[wikilinks]], [links](url), **bold**, *italic*, ~~strike~~, and #tags. */
export function parseInline(text: string): InlineToken[] {
  const tokens: InlineToken[] = [];
  let i = 0;
  let buf = "";

  const flush = () => {
    if (buf) {
      tokens.push({ kind: "text", text: buf });
      buf = "";
    }
  };

  while (i < text.length) {
    // Inline code `...`
    if (text[i] === "`") {
      const end = text.indexOf("`", i + 1);
      if (end > i + 1) {
        flush();
        tokens.push({ kind: "code", text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    // Wikilink [[target#heading|alias]] (skipping image embeds ![[img.png]])
    if (text[i] === "[" && text[i + 1] === "[") {
      const end = text.indexOf("]]", i + 2);
      if (end > i + 2) {
        flush();
        const inner = text.slice(i + 2, end);
        const [refPart, aliasPart] = inner.split("|");
        const [rawTarget, rawHeading] = (refPart ?? "").split("#");
        const target = rawTarget.trim();
        const heading = rawHeading?.trim() || undefined;
        const baseName = target.split("/").pop() || target;
        const label = aliasPart?.trim() || (heading ? `${baseName} > ${heading}` : baseName);
        if (target) {
          tokens.push({ kind: "wikilink", target, heading, label });
        } else {
          buf += text.slice(i, end + 2);
        }
        i = end + 2;
        continue;
      }
    }

    // Markdown link [label](href)
    if (text[i] === "[") {
      const closeBracket = text.indexOf("]", i + 1);
      if (closeBracket > i + 1 && text[closeBracket + 1] === "(") {
        const closeParen = text.indexOf(")", closeBracket + 2);
        if (closeParen > closeBracket + 2) {
          const label = text.slice(i + 1, closeBracket);
          const href = text.slice(closeBracket + 2, closeParen).trim();
          flush();
          if (href.toLowerCase().endsWith(".md") && !href.includes("://")) {
            tokens.push({ kind: "wikilink", target: decodeSafe(href), label: label || href });
          } else {
            tokens.push({ kind: "link", href, label: label || href });
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    // Bold **...**
    if (text[i] === "*" && text[i + 1] === "*") {
      const end = text.indexOf("**", i + 2);
      if (end > i + 2) {
        flush();
        tokens.push({ kind: "bold", text: text.slice(i + 2, end) });
        i = end + 2;
        continue;
      }
    }

    // Strikethrough ~~...~~
    if (text[i] === "~" && text[i + 1] === "~") {
      const end = text.indexOf("~~", i + 2);
      if (end > i + 2) {
        flush();
        tokens.push({ kind: "strike", text: text.slice(i + 2, end) });
        i = end + 2;
        continue;
      }
    }

    // Italic *...*
    if (text[i] === "*" && text[i + 1] !== "*" && text[i + 1] !== " ") {
      const end = text.indexOf("*", i + 1);
      if (end > i + 1) {
        flush();
        tokens.push({ kind: "italic", text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    // Inline #tag
    if (text[i] === "#" && (i === 0 || /[\s([,;]/.test(text[i - 1]))) {
      const m = text.slice(i + 1).match(/^([\p{L}][\p{L}\p{N}_/-]{0,63})/u);
      if (m) {
        flush();
        tokens.push({ kind: "tag", tag: m[1] });
        i += 1 + m[1].length;
        continue;
      }
    }

    buf += text[i];
    i++;
  }

  flush();
  return tokens;
}

function decodeSafe(s: string): string {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/** Toggles a Markdown checklist box (`- [ ]` <-> `- [x]`) on a 0-based line index. */
export function toggleCheckboxAtLine(content: string, lineIndex: number): string {
  const crlf = content.includes("\r\n");
  const lines = content.replace(/\r\n/g, "\n").split("\n");
  if (lineIndex < 0 || lineIndex >= lines.length) return content;
  const line = lines[lineIndex];
  const next = line.replace(/^(\s*[-*+]\s+\[)([ xX])(\]\s+)/, (_, pre: string, mark: string, post: string) =>
    `${pre}${mark.toLowerCase() === "x" ? " " : "x"}${post}`,
  );
  if (next === line) return content;
  lines[lineIndex] = next;
  return lines.join(crlf ? "\r\n" : "\n");
}

/** Resolves a clicked [[wikilink]] target to a vault note relative path. */
export function resolveWikilink(target: string, fromPath: string, notePaths: readonly string[]): string | null {
  const norm = target.trim().replaceAll("\\", "/").replace(/^\/+/, "");
  if (!norm) return null;
  const lower = norm.toLowerCase();

  // 1. Exact relative match
  for (const p of notePaths) {
    const pl = p.toLowerCase();
    if (pl === lower || pl === `${lower}.md`) return p;
  }

  // 2. Relative to current note's folder
  const fromFolder = fromPath.includes("/") ? fromPath.slice(0, fromPath.lastIndexOf("/")) : "";
  if (fromFolder) {
    const joined = `${fromFolder}/${norm}`.toLowerCase();
    for (const p of notePaths) {
      const pl = p.toLowerCase();
      if (pl === joined || pl === `${joined}.md`) return p;
    }
  }

  // 3. Stem match (shortest path)
  const wantedStem = lower.split("/").pop()?.replace(/\.md$/, "") ?? lower;
  const matches = notePaths.filter((p) => {
    const stem = p.toLowerCase().split("/").pop()?.replace(/\.md$/, "");
    return stem === wantedStem;
  });
  if (!matches.length) return null;
  if (fromFolder) {
    const prefix = `${fromFolder.toLowerCase()}/`;
    const same = matches.find((p) => p.toLowerCase().startsWith(prefix));
    if (same) return same;
  }
  return matches.sort((a, b) => a.length - b.length)[0];
}
