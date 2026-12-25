import { test } from "node:test";
import assert from "node:assert/strict";
import { parseInline, parseObsidianMarkdown, resolveWikilink, toggleCheckboxAtLine } from "./markdown.ts";

test("parses frontmatter tags, properties, callouts, code blocks and checklists", () => {
  const md = [
    "---",
    "tags:",
    "  - projeto/crest",
    "  - obsidian",
    "status: ativo",
    "---",
    "# Crest",
    "",
    "> [!tip] Dica",
    "> Ver [[Crest - Discord|Discord]]",
    "",
    "- [ ] Primeira tarefa",
    "- [x] Feita",
    "",
    "```ts",
    "const x = 1;",
    "```",
  ].join("\n");

  const parsed = parseObsidianMarkdown(md);
  assert.deepEqual(parsed.frontmatter?.tags, ["projeto/crest", "obsidian"]);
  assert.deepEqual(parsed.frontmatter?.fields, [{ key: "status", value: "ativo" }]);
  assert.equal(parsed.blocks[0]?.kind, "heading");
  assert.equal(parsed.blocks[1]?.kind, "quote");
  if (parsed.blocks[1]?.kind === "quote") {
    assert.deepEqual(parsed.blocks[1].callout, { kind: "tip", title: "Dica" });
  }
  assert.equal(parsed.blocks[2]?.kind, "list");
  if (parsed.blocks[2]?.kind === "list") {
    assert.equal(parsed.blocks[2].items[0]?.checked, false);
    assert.equal(parsed.blocks[2].items[0]?.lineIndex, 11);
    assert.equal(parsed.blocks[2].items[1]?.checked, true);
  }
  assert.equal(parsed.blocks[3]?.kind, "code");
});

test("parses inline wikilinks, markdown note links, formatting and tags", () => {
  const tokens = parseInline("See [[Crest/Crest - Discord|Discord]] and **bold** #focus-mode `code` [doc](Sub/Ref.md)");
  assert.deepEqual(tokens, [
    { kind: "text", text: "See " },
    { kind: "wikilink", target: "Crest/Crest - Discord", heading: undefined, label: "Discord" },
    { kind: "text", text: " and " },
    { kind: "bold", text: "bold" },
    { kind: "text", text: " " },
    { kind: "tag", tag: "focus-mode" },
    { kind: "text", text: " " },
    { kind: "code", text: "code" },
    { kind: "text", text: " " },
    { kind: "wikilink", target: "Sub/Ref.md", label: "doc" },
  ]);
});

test("toggles checkbox at exact source line preserving CRLF", () => {
  const src = "---\ntitle: a\n---\n- [ ] task one\n- [x] task two".replace(/\n/g, "\r\n");
  const toggled = toggleCheckboxAtLine(src, 3);
  assert.ok(toggled.includes("- [x] task one\r\n"));
  assert.equal(toggleCheckboxAtLine(toggled, 3), src);
});

test("resolves wikilinks by exact path, same folder, then shortest stem", () => {
  const paths = ["Crest/Crest.md", "Crest/Discord.md", "Archive/Deep/Discord.md", "Root.md"];
  assert.equal(resolveWikilink("Crest/Crest", "Root.md", paths), "Crest/Crest.md");
  assert.equal(resolveWikilink("Discord", "Crest/Crest.md", paths), "Crest/Discord.md");
  assert.equal(resolveWikilink("Root", "Crest/Crest.md", paths), "Root.md");
  assert.equal(resolveWikilink("Missing", "Root.md", paths), null);
});
