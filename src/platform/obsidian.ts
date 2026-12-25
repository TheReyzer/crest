import { invoke } from "@tauri-apps/api/core";
import { isNative } from "./native";
import { holdOpen } from "../notch/useNotchState";

export interface ObsidianVault {
  id: string;
  name: string;
  path: string;
  open: boolean;
  detected: boolean;
}

export interface ObsidianNoteMeta {
  path: string;
  title: string;
  folder: string;
  modified: number;
  tags: string[];
  links: string[];
  excerpt: string;
}

export interface ObsidianGraphEdge {
  source: string;
  target: string;
}

export interface ObsidianIndex {
  vault: string;
  notes: ObsidianNoteMeta[];
  edges: ObsidianGraphEdge[];
  truncated: boolean;
}

export interface ObsidianNoteContent {
  path: string;
  title: string;
  content: string;
  modified: number;
}

export interface ObsidianSearchHit {
  path: string;
  title: string;
  folder: string;
  snippet: string;
  score: number;
}

// Lightweight browser/demo fallback when running outside Tauri.
const DEMO_VAULT: ObsidianVault = {
  id: "demo-brain",
  name: "Brain",
  path: "/demo/Brain",
  open: true,
  detected: true,
};

const demoNotes = new Map<string, ObsidianNoteContent>([
  [
    "Home.md",
    {
      path: "Home.md",
      title: "Home",
      content: "---\ntags:\n  - index\n  - obsidian\n---\n# Brain\n\nWelcome to your local knowledge base.\n\n- [[Projects/Crest|Crest Notes]]\n- [[Ideas/Graph View]]\n",
      modified: Date.now() - 10_000,
    },
  ],
  [
    "Projects/Crest.md",
    {
      path: "Projects/Crest.md",
      title: "Crest",
      content: "# Crest\n\nBack to [[Home]].\n\n> [!tip] Fast workflow\n> Click any wikilink or switch to Graph view to explore connections.\n\n- [x] Read and edit Markdown\n- [ ] Explore [[Ideas/Graph View]]\n",
      modified: Date.now() - 60_000,
    },
  ],
  [
    "Ideas/Graph View.md",
    {
      path: "Ideas/Graph View.md",
      title: "Graph View",
      content: "# Graph View\n\nLinked from [[Home]] and [[Projects/Crest]].\n\nTags: #graph #knowledge\n",
      modified: Date.now() - 120_000,
    },
  ],
]);

function mockIndex(): ObsidianIndex {
  const notes: ObsidianNoteMeta[] = [...demoNotes.values()].map((n) => {
    const folder = n.path.includes("/") ? n.path.slice(0, n.path.lastIndexOf("/")) : "";
    const links: string[] = [];
    for (const m of n.content.matchAll(/\[\[([^\]|#]+)(?:#[^\]|]+)?(?:\|[^\]]+)?\]\]/g)) {
      const raw = m[1].trim().toLowerCase();
      for (const candidate of demoNotes.keys()) {
        const stem = candidate.replace(/\.md$/i, "").split("/").pop()?.toLowerCase();
        if (candidate.toLowerCase() === `${raw}.md` || candidate.toLowerCase() === raw || stem === raw) {
          if (candidate !== n.path && !links.includes(candidate)) links.push(candidate);
        }
      }
    }
    const tags = [...new Set([...n.content.matchAll(/(?:^|\s)#([a-zA-Z][\w/-]*)/g)].map((m) => m[1]))];
    const firstLine = n.content.replace(/^---[\s\S]*?---\s*/, "").split("\n").find((l) => l.trim() && !l.trim().startsWith("#")) ?? "";
    return { path: n.path, title: n.title, folder, modified: n.modified, tags, links, excerpt: firstLine.trim().slice(0, 140) };
  });
  const edges: ObsidianGraphEdge[] = [];
  for (const n of notes) for (const target of n.links) edges.push({ source: n.path, target });
  return { vault: DEMO_VAULT.path, notes, edges, truncated: false };
}

export async function listVaults(customPaths: string[]): Promise<ObsidianVault[]> {
  if (!isNative) return [DEMO_VAULT];
  return invoke<ObsidianVault[]>("obsidian_vaults", { customPaths });
}

export async function pickVault(): Promise<ObsidianVault | null> {
  if (!isNative) return null;
  holdOpen(true);
  try {
    return await invoke<ObsidianVault | null>("obsidian_pick_vault");
  } finally {
    holdOpen(false);
  }
}

export async function indexVault(vaultPath: string): Promise<ObsidianIndex> {
  if (!isNative) return mockIndex();
  return invoke<ObsidianIndex>("obsidian_index", { vaultPath });
}

export async function readNote(vaultPath: string, relPath: string): Promise<ObsidianNoteContent> {
  if (!isNative) {
    const found = demoNotes.get(relPath);
    if (!found) throw "not-found";
    return found;
  }
  return invoke<ObsidianNoteContent>("obsidian_read_note", { vaultPath, relPath });
}

export async function writeNote(
  vaultPath: string,
  relPath: string,
  content: string,
  expectedModified: number | null,
): Promise<ObsidianNoteContent> {
  if (!isNative) {
    const title = relPath.replace(/\.md$/i, "").split("/").pop() ?? relPath;
    const updated: ObsidianNoteContent = { path: relPath, title, content, modified: Date.now() };
    demoNotes.set(relPath, updated);
    return updated;
  }
  return invoke<ObsidianNoteContent>("obsidian_write_note", { vaultPath, relPath, content, expectedModified });
}

export async function createNote(
  vaultPath: string,
  title: string,
  folder?: string,
  content?: string,
): Promise<ObsidianNoteContent> {
  if (!isNative) {
    const clean = title.trim();
    const relPath = folder?.trim() ? `${folder.trim()}/${clean}.md` : `${clean}.md`;
    if (demoNotes.has(relPath)) throw "exists";
    const created: ObsidianNoteContent = { path: relPath, title: clean, content: content ?? `# ${clean}\n\n`, modified: Date.now() };
    demoNotes.set(relPath, created);
    return created;
  }
  return invoke<ObsidianNoteContent>("obsidian_create_note", {
    vaultPath,
    title,
    folder: folder?.trim() || null,
    content: content ?? null,
  });
}

export async function deleteNote(vaultPath: string, relPath: string): Promise<void> {
  if (!isNative) {
    demoNotes.delete(relPath);
    return;
  }
  await invoke("obsidian_delete_note", { vaultPath, relPath });
}

export async function searchVault(vaultPath: string, query: string): Promise<ObsidianSearchHit[]> {
  if (!isNative) {
    const q = query.trim().toLowerCase();
    if (!q) return [];
    const hits: ObsidianSearchHit[] = [];
    for (const n of demoNotes.values()) {
      if (n.title.toLowerCase().includes(q) || n.content.toLowerCase().includes(q)) {
        const line = n.content.split("\n").find((l) => l.toLowerCase().includes(q)) ?? "";
        const folder = n.path.includes("/") ? n.path.slice(0, n.path.lastIndexOf("/")) : "";
        hits.push({ path: n.path, title: n.title, folder, snippet: line.trim().slice(0, 140), score: n.title.toLowerCase().includes(q) ? 80 : 20 });
      }
    }
    return hits;
  }
  return invoke<ObsidianSearchHit[]>("obsidian_search", { vaultPath, query });
}

export async function openInObsidian(vaultName: string, relPath?: string): Promise<void> {
  if (!isNative) return;
  await invoke("obsidian_open_in_app", { vaultName, relPath: relPath ?? null });
}
