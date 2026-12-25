import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowClockwise,
  ArrowSquareOut,
  CaretLeft,
  Check,
  Crosshair,
  Eye,
  FolderOpen,
  LinkSimple,
  MagnifyingGlass,
  PencilSimple,
  Plus,
  Trash,
  Warning,
  X,
} from "../../ui/iconset";
import { ObsidianLogo } from "../../ui/brands";
import { HeaderActions, HeaderButton } from "../../notch/header";
import { Button, Empty, Segmented, Select } from "../../ui/controls";
import { createStore } from "../../lib/store";
import { t } from "../../i18n";
import {
  createNote,
  deleteNote,
  indexVault,
  listVaults,
  openInObsidian,
  pickVault,
  readNote,
  searchVault,
  writeNote,
  type ObsidianIndex,
  type ObsidianNoteMeta,
  type ObsidianSearchHit,
  type ObsidianVault,
} from "../../platform/obsidian";
import {
  parseInline,
  parseObsidianMarkdown,
  resolveWikilink,
  toggleCheckboxAtLine,
  type InlineToken,
  type MdBlock,
} from "./markdown";
import { GraphCanvas } from "./GraphCanvas";

interface ObsidianState {
  selectedVaultPath: string | null;
  customVaults: string[];
  lastNotes: Record<string, string>;
  mode: "notes" | "graph";
  graphScope: "global" | "local";
  showOrphans: boolean;
}

const DEFAULT_STATE: ObsidianState = {
  selectedVaultPath: null,
  customVaults: [],
  lastNotes: {},
  mode: "notes",
  graphScope: "global",
  showOrphans: true,
};

const obsidianState = createStore<ObsidianState>(DEFAULT_STATE, { persist: "obsidian" });
obsidianState.set((s) => ({
  selectedVaultPath: typeof s?.selectedVaultPath === "string" ? s.selectedVaultPath : null,
  customVaults: Array.isArray(s?.customVaults) ? s.customVaults.filter((v): v is string => typeof v === "string") : [],
  lastNotes: s?.lastNotes && typeof s.lastNotes === "object" ? s.lastNotes : {},
  mode: s?.mode === "graph" ? "graph" : "notes",
  graphScope: s?.graphScope === "local" ? "local" : "global",
  showOrphans: typeof s?.showOrphans === "boolean" ? s.showOrphans : true,
}));

const PICK_VAULT_VALUE = "__pick_vault__";

const CALLOUT_ACCENT: Record<string, string> = {
  tip: "border-green/50 bg-green/10 text-green",
  hint: "border-green/50 bg-green/10 text-green",
  warning: "border-orange/50 bg-orange/10 text-orange",
  caution: "border-orange/50 bg-orange/10 text-orange",
  danger: "border-red/50 bg-red/10 text-red",
  bug: "border-red/50 bg-red/10 text-red",
  important: "border-purple/50 bg-purple/10 text-purple",
  note: "border-accent/50 bg-accent/10 text-accent",
  info: "border-accent/50 bg-accent/10 text-accent",
};

function renderInlineTokens(
  tokens: InlineToken[],
  notePaths: readonly string[],
  currentPath: string,
  onOpenWiki: (target: string, resolved: string | null) => void,
  onClickTag: (tag: string) => void,
) {
  return tokens.map((tok, i) => {
    switch (tok.kind) {
      case "text":
        return <span key={i}>{tok.text}</span>;
      case "bold":
        return (
          <strong key={i} className="font-semibold text-label">
            {tok.text}
          </strong>
        );
      case "italic":
        return (
          <em key={i} className="italic">
            {tok.text}
          </em>
        );
      case "strike":
        return (
          <del key={i} className="text-label-3 line-through">
            {tok.text}
          </del>
        );
      case "code":
        return (
          <code key={i} className="rounded bg-fill-2 px-1 py-0.5 font-mono text-[11px] text-label">
            {tok.text}
          </code>
        );
      case "tag":
        return (
          <button
            key={i}
            type="button"
            onClick={() => onClickTag(tok.tag)}
            className="mx-0.5 inline-flex items-center rounded-full bg-purple/15 px-1.5 py-0.25 text-[11px] font-medium text-purple hover:bg-purple/25"
          >
            #{tok.tag}
          </button>
        );
      case "wikilink": {
        const resolved = resolveWikilink(tok.target, currentPath, notePaths);
        return (
          <button
            key={i}
            type="button"
            onClick={() => onOpenWiki(tok.target, resolved)}
            title={resolved ?? t("Notiz erstellen: {name}", { name: tok.target })}
            className={`inline font-medium underline underline-offset-2 transition-colors ${
              resolved ? "text-purple decoration-purple/50 hover:decoration-purple" : "text-label-3 decoration-dashed decoration-label-3/50 hover:text-label-2"
            }`}
          >
            {tok.label}
          </button>
        );
      }
      case "link":
        return (
          <a
            key={i}
            href={/^https?:\/\//i.test(tok.href) ? tok.href : undefined}
            target="_blank"
            rel="noreferrer"
            className="text-link underline underline-offset-2 hover:opacity-80"
          >
            {tok.label}
          </a>
        );
    }
  });
}

function headingClass(level: 1 | 2 | 3 | 4 | 5 | 6): string {
  switch (level) {
    case 1:
      return "text-[17px] font-bold tracking-[-0.01em] text-label mt-1 mb-1.5";
    case 2:
      return "text-[14.5px] font-semibold text-label mt-3 mb-1";
    case 3:
      return "text-[13px] font-semibold text-label mt-2.5 mb-1";
    default:
      return "text-[12px] font-semibold text-label-2 mt-2 mb-0.5";
  }
}

export function ObsidianView() {
  const st = obsidianState.use();
  const [vaults, setVaults] = useState<ObsidianVault[]>([]);
  const [loadingVaults, setLoadingVaults] = useState(true);
  const [index, setIndex] = useState<ObsidianIndex | null>(null);
  const [loadingIndex, setLoadingIndex] = useState(false);

  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [history, setHistory] = useState<string[]>([]);
  const [noteContent, setNoteContent] = useState("");
  const [noteModified, setNoteModified] = useState<number | null>(null);
  const [loadingNote, setLoadingNote] = useState(false);
  const [editing, setEditing] = useState(false);

  const [saveState, setSaveState] = useState<"idle" | "dirty" | "saving" | "saved" | "conflict" | "error">("idle");
  const [searchQuery, setSearchQuery] = useState("");
  const [tagFilter, setTagFilter] = useState<string | null>(null);
  const [searchHits, setSearchHits] = useState<ObsidianSearchHit[] | null>(null);
  const [searching, setSearching] = useState(false);

  const [creating, setCreating] = useState(false);
  const [newTitle, setNewTitle] = useState("");
  const [createError, setCreateError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const saveTimerRef = useRef<number | null>(null);
  const deleteTimerRef = useRef<number | null>(null);
  const editorRef = useRef<HTMLTextAreaElement>(null);
  const newInputRef = useRef<HTMLInputElement>(null);

  const activeVault = useMemo(
    () => vaults.find((v) => v.path === st.selectedVaultPath) ?? vaults[0] ?? null,
    [vaults, st.selectedVaultPath],
  );

  // Discover Obsidian vaults + user-added folders on mount or custom vault list change.
  const reloadVaults = useCallback(async () => {
    setLoadingVaults(true);
    try {
      const found = await listVaults(obsidianState.get().customVaults);
      setVaults(found);
      if (found.length && !found.some((v) => v.path === obsidianState.get().selectedVaultPath)) {
        obsidianState.set((s) => ({ ...s, selectedVaultPath: found[0].path }));
      }
    } finally {
      setLoadingVaults(false);
    }
  }, []);

  useEffect(() => {
    void reloadVaults();
  }, [reloadVaults, st.customVaults]);

  // Index the active vault.
  const reloadIndex = useCallback(async (vaultPath: string, keepSelection = true) => {
    setLoadingIndex(true);
    try {
      const idx = await indexVault(vaultPath);
      setIndex(idx);
      const savedLast = obsidianState.get().lastNotes[vaultPath];
      setSelectedPath((cur) => {
        if (keepSelection && cur && idx.notes.some((n) => n.path === cur)) return cur;
        if (savedLast && idx.notes.some((n) => n.path === savedLast)) return savedLast;
        return idx.notes[0]?.path ?? null;
      });
    } catch {
      setIndex(null);
    } finally {
      setLoadingIndex(false);
    }
  }, []);

  useEffect(() => {
    if (!activeVault) {
      setIndex(null);
      setSelectedPath(null);
      return;
    }
    setSearchQuery("");
    setSearchHits(null);
    setTagFilter(null);
    setHistory([]);
    void reloadIndex(activeVault.path, false);
  }, [activeVault?.path, reloadIndex]);

  // Load selected note content.
  const loadNote = useCallback(async (vaultPath: string, relPath: string) => {
    setLoadingNote(true);
    setSaveState("idle");
    setConfirmDelete(false);
    try {
      const data = await readNote(vaultPath, relPath);
      setNoteContent(data.content);
      setNoteModified(data.modified);
      obsidianState.set((s) => ({ ...s, lastNotes: { ...s.lastNotes, [vaultPath]: relPath } }));
    } catch {
      setNoteContent("");
      setNoteModified(null);
    } finally {
      setLoadingNote(false);
    }
  }, []);

  useEffect(() => {
    if (!activeVault || !selectedPath) {
      setNoteContent("");
      setNoteModified(null);
      return;
    }
    void loadNote(activeVault.path, selectedPath);
  }, [activeVault?.path, selectedPath, loadNote]);

  // Flush pending autosave timer on unmount or note switch.
  useEffect(() => {
    return () => {
      if (saveTimerRef.current) window.clearTimeout(saveTimerRef.current);
      if (deleteTimerRef.current) window.clearTimeout(deleteTimerRef.current);
    };
  }, []);

  const persistNote = useCallback(
    async (vaultPath: string, relPath: string, content: string, expected: number | null) => {
      setSaveState("saving");
      try {
        const saved = await writeNote(vaultPath, relPath, content, expected);
        setNoteModified(saved.modified);
        setSaveState("saved");
        // Refresh vault index in background so graph links and tags update live.
        void indexVault(vaultPath).then(setIndex).catch(() => {});
      } catch (err) {
        const msg = String(err);
        setSaveState(msg.includes("conflict") ? "conflict" : "error");
      }
    },
    [],
  );

  const scheduleSave = useCallback(
    (nextContent: string) => {
      setNoteContent(nextContent);
      if (!activeVault || !selectedPath) return;
      setSaveState("dirty");
      if (saveTimerRef.current) window.clearTimeout(saveTimerRef.current);
      const vp = activeVault.path;
      const rp = selectedPath;
      const exp = noteModified;
      saveTimerRef.current = window.setTimeout(() => {
        saveTimerRef.current = null;
        void persistNote(vp, rp, nextContent, exp);
      }, 850);
    },
    [activeVault, selectedPath, noteModified, persistNote],
  );

  const saveNow = useCallback(
    async (force = false) => {
      if (saveTimerRef.current) {
        window.clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
      if (!activeVault || !selectedPath) return;
      await persistNote(activeVault.path, selectedPath, noteContent, force ? null : noteModified);
    },
    [activeVault, selectedPath, noteContent, noteModified, persistNote],
  );

  // Debounced Rust full-text search.
  useEffect(() => {
    const q = searchQuery.trim();
    if (!q || !activeVault) {
      setSearchHits(null);
      setSearching(false);
      return;
    }
    let cancelled = false;
    setSearching(true);
    const timer = window.setTimeout(() => {
      void searchVault(activeVault.path, q)
        .then((hits) => {
          if (!cancelled) setSearchHits(hits);
        })
        .catch(() => {
          if (!cancelled) setSearchHits([]);
        })
        .finally(() => {
          if (!cancelled) setSearching(false);
        });
    }, 180);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [searchQuery, activeVault?.path]);

  const navigateToNote = useCallback(
    (nextPath: string, pushHistory = true) => {
      if (nextPath === selectedPath) return;
      if (saveState === "dirty") void saveNow();
      if (pushHistory && selectedPath) {
        setHistory((h) => [...h.slice(-19), selectedPath]);
      }
      setSelectedPath(nextPath);
      setEditing(false);
    },
    [selectedPath, saveState, saveNow],
  );

  const goBack = () => {
    if (!history.length) return;
    const prev = history[history.length - 1];
    setHistory((h) => h.slice(0, -1));
    setSelectedPath(prev);
    setEditing(false);
  };

  const handlePickVault = async () => {
    const picked = await pickVault();
    if (!picked) return;
    obsidianState.set((s) => ({
      ...s,
      selectedVaultPath: picked.path,
      customVaults: s.customVaults.includes(picked.path) ? s.customVaults : [...s.customVaults, picked.path],
    }));
  };

  const handleCreateNote = async (titleInput?: string, folderOverride?: string) => {
    if (!activeVault) return;
    const raw = (titleInput ?? newTitle).trim();
    if (!raw) return;
    setCreateError(null);
    const currentFolder = folderOverride ?? selectedMeta?.folder ?? "";
    try {
      const created = await createNote(activeVault.path, raw, currentFolder || undefined);
      setCreating(false);
      setNewTitle("");
      await reloadIndex(activeVault.path, false);
      setSelectedPath(created.path);
      setNoteContent(created.content);
      setNoteModified(created.modified);
      setEditing(true);
      obsidianState.set((s) => ({ ...s, mode: "notes" }));
      window.setTimeout(() => editorRef.current?.focus(), 40);
    } catch (err) {
      const msg = String(err);
      setCreateError(msg.includes("exists") ? t("Notiz existiert bereits") : t("Ungültiger Notizname"));
    }
  };

  const handleDeleteNote = async () => {
    if (!activeVault || !selectedPath) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      if (deleteTimerRef.current) window.clearTimeout(deleteTimerRef.current);
      deleteTimerRef.current = window.setTimeout(() => setConfirmDelete(false), 3500);
      return;
    }
    setConfirmDelete(false);
    const removing = selectedPath;
    try {
      await deleteNote(activeVault.path, removing);
      setHistory((h) => h.filter((p) => p !== removing));
      await reloadIndex(activeVault.path, false);
    } catch {
      setSaveState("error");
    }
  };

  const handleOpenWiki = (target: string, resolved: string | null) => {
    if (resolved) {
      navigateToNote(resolved, true);
      return;
    }
    // Unresolved wikilink: create the target note cleanly in the vault.
    const parts = target.split("/");
    const title = parts.pop() ?? target;
    const folder = parts.join("/");
    void handleCreateNote(title, folder);
  };

  const handleToggleCheckbox = (lineIndex: number) => {
    if (!activeVault || !selectedPath) return;
    const next = toggleCheckboxAtLine(noteContent, lineIndex);
    if (next === noteContent) return;
    setNoteContent(next);
    void persistNote(activeVault.path, selectedPath, next, noteModified);
  };

  const notes = index?.notes ?? [];
  const edges = index?.edges ?? [];
  const notePaths = useMemo(() => notes.map((n) => n.path), [notes]);
  const selectedMeta = useMemo(() => notes.find((n) => n.path === selectedPath) ?? null, [notes, selectedPath]);

  const backlinks = useMemo(() => {
    if (!selectedPath) return [];
    const fromSet = new Set(edges.filter((e) => e.target === selectedPath).map((e) => e.source));
    return notes.filter((n) => fromSet.has(n.path));
  }, [edges, notes, selectedPath]);

  const visibleNotes = useMemo((): { meta: ObsidianNoteMeta; snippet?: string }[] => {
    const q = searchQuery.trim().toLowerCase();
    if (q && searchHits !== null) {
      const byPath = new Map(notes.map((n) => [n.path, n]));
      return searchHits
        .map((hit) => {
          const meta = byPath.get(hit.path);
          return meta ? { meta, snippet: hit.snippet } : null;
        })
        .filter((x): x is { meta: ObsidianNoteMeta; snippet: string } => x !== null)
        .filter(({ meta }) => !tagFilter || meta.tags.some((tg) => tg.toLowerCase() === tagFilter.toLowerCase()));
    }
    return notes
      .filter((n) => {
        if (tagFilter && !n.tags.some((tg) => tg.toLowerCase() === tagFilter.toLowerCase())) return false;
        if (!q) return true;
        return (
          n.title.toLowerCase().includes(q) ||
          n.folder.toLowerCase().includes(q) ||
          n.tags.some((tg) => tg.toLowerCase().includes(q)) ||
          n.excerpt.toLowerCase().includes(q)
        );
      })
      .map((meta) => ({ meta }));
  }, [notes, searchQuery, searchHits, tagFilter]);

  const parsed = useMemo(() => parseObsidianMarkdown(noteContent), [noteContent]);

  const onEditorKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Escape") {
      e.stopPropagation();
      e.currentTarget.blur();
      return;
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
      e.preventDefault();
      void saveNow();
      return;
    }
    if (e.key === "Tab" && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      const el = e.currentTarget;
      const a = el.selectionStart;
      const b = el.selectionEnd;
      if (a === b && !e.shiftKey) {
        el.setRangeText("  ", a, b, "end");
      } else {
        const lineStart = el.value.lastIndexOf("\n", a - 1) + 1;
        const block = el.value.slice(lineStart, b);
        const next = e.shiftKey ? block.replace(/^ {1,2}/gm, "") : block.replace(/^/gm, "  ");
        el.setRangeText(next, lineStart, b, a === b ? "end" : "select");
      }
      scheduleSave(el.value);
    }
  };

  const renderBlock = (block: MdBlock, idx: number) => {
    if (!selectedPath) return null;
    switch (block.kind) {
      case "heading":
        return (
          <div key={idx} className={headingClass(block.level)}>
            {renderInlineTokens(parseInline(block.text), notePaths, selectedPath, handleOpenWiki, (tg) => setTagFilter(tg))}
          </div>
        );
      case "paragraph":
        return (
          <p key={idx} className="my-1.5 text-[12.5px] leading-[1.55] text-label-2">
            {renderInlineTokens(parseInline(block.text), notePaths, selectedPath, handleOpenWiki, (tg) => setTagFilter(tg))}
          </p>
        );
      case "hr":
        return <hr key={idx} className="my-2.5 border-fill-3" />;
      case "code":
        return (
          <pre key={idx} className="my-2 overflow-x-auto rounded-[8px] bg-fill-2 px-2.5 py-2 font-mono text-[11px] leading-[1.45] text-label">
            <code>{block.code}</code>
          </pre>
        );
      case "quote": {
        const calloutTone = block.callout ? CALLOUT_ACCENT[block.callout.kind] ?? CALLOUT_ACCENT.note : null;
        if (block.callout && calloutTone) {
          return (
            <div key={idx} className={`my-2 rounded-[8px] border-l-2 px-2.5 py-1.5 ${calloutTone}`}>
              <div className="mb-0.5 text-[11.5px] font-semibold">{block.callout.title}</div>
              {block.lines.map((l, li) => (
                <div key={li} className="text-[12px] leading-[1.5] text-label-2">
                  {renderInlineTokens(parseInline(l), notePaths, selectedPath, handleOpenWiki, (tg) => setTagFilter(tg))}
                </div>
              ))}
            </div>
          );
        }
        return (
          <blockquote key={idx} className="my-2 border-l-2 border-label-4 pl-2.5 text-[12px] leading-[1.5] text-label-3">
            {block.lines.map((l, li) => (
              <div key={li}>
                {renderInlineTokens(parseInline(l), notePaths, selectedPath, handleOpenWiki, (tg) => setTagFilter(tg))}
              </div>
            ))}
          </blockquote>
        );
      }
      case "list":
        return (
          <ul key={idx} className="my-1.5 space-y-1">
            {block.items.map((item, ii) => (
              <li
                key={ii}
                style={{ paddingLeft: `${item.indent * 14}px` }}
                className="flex items-start gap-1.5 text-[12.5px] leading-[1.5] text-label-2"
              >
                {item.checked !== undefined ? (
                  <button
                    type="button"
                    aria-label={item.checked ? t("Als offen markieren") : t("Als erledigt markieren")}
                    onClick={() => handleToggleCheckbox(item.lineIndex)}
                    className={`mt-0.5 flex size-3.5 shrink-0 items-center justify-center rounded-[4px] border transition-colors ${
                      item.checked ? "border-purple bg-purple text-white" : "border-label-4 hover:border-label-2"
                    }`}
                  >
                    {item.checked && <Check size={9} weight="bold" />}
                  </button>
                ) : (
                  <span className="mt-0.5 w-3.5 shrink-0 text-right text-[11px] text-label-4 select-none">
                    {block.ordered ? `${ii + 1}.` : "•"}
                  </span>
                )}
                <span className={item.checked ? "text-label-3 line-through" : undefined}>
                  {renderInlineTokens(parseInline(item.text), notePaths, selectedPath, handleOpenWiki, (tg) => setTagFilter(tg))}
                </span>
              </li>
            ))}
          </ul>
        );
    }
  };

  const vaultOptions = [
    ...vaults.map((v) => ({ value: v.path, label: v.name })),
    { value: PICK_VAULT_VALUE, label: t("Ordner hinzufügen…") },
  ];

  return (
    <div className="flex h-full flex-col px-4 pt-1 pb-2">
      <HeaderActions>
        {activeVault && (
          <>
            <Select
              width="w-32"
              value={activeVault.path}
              onChange={(val) => {
                if (val === PICK_VAULT_VALUE) {
                  void handlePickVault();
                } else {
                  obsidianState.set((s) => ({ ...s, selectedVaultPath: val }));
                }
              }}
              options={vaultOptions}
            />
            <Segmented
              id="obsidian-mode"
              size="sm"
              label={t("Ansicht")}
              value={st.mode}
              onChange={(mode) => obsidianState.set((s) => ({ ...s, mode }))}
              options={[
                { value: "notes", label: t("Notizen") },
                { value: "graph", label: t("Graph") },
              ]}
            />
            <HeaderButton
              label={t("Neue Notiz")}
              onClick={() => {
                obsidianState.set((s) => ({ ...s, mode: "notes" }));
                setCreating(true);
                setCreateError(null);
                window.setTimeout(() => newInputRef.current?.focus(), 30);
              }}
            >
              <Plus size={14} weight="bold" />
            </HeaderButton>
            <HeaderButton
              label={t("Aktualisieren")}
              onClick={() => void reloadIndex(activeVault.path, true)}
              disabled={loadingIndex}
            >
              <ArrowClockwise size={14} weight="bold" className={loadingIndex ? "animate-spin" : undefined} />
            </HeaderButton>
            <HeaderButton
              label={t("In Obsidian öffnen")}
              onClick={() => void openInObsidian(activeVault.name, selectedPath ?? undefined)}
            >
              <ArrowSquareOut size={14} weight="bold" />
            </HeaderButton>
          </>
        )}
      </HeaderActions>

      {!activeVault ? (
        <Empty
          icon={ObsidianLogo}
          title={loadingVaults ? t("Suche nach Obsidian-Vaults…") : t("Kein Obsidian-Vault gefunden")}
          text={t("Wähle deinen Obsidian-Ordner mit Markdown-Notizen aus.")}
          action={
            !loadingVaults ? (
              <Button primary icon={FolderOpen} onClick={() => void handlePickVault()}>
                {t("Ordner auswählen")}
              </Button>
            ) : undefined
          }
        />
      ) : st.mode === "graph" ? (
        <GraphCanvas
          notes={notes}
          edges={edges}
          activeNotePath={selectedPath}
          scope={st.graphScope}
          showOrphans={st.showOrphans}
          onScopeChange={(graphScope) => obsidianState.set((s) => ({ ...s, graphScope }))}
          onToggleOrphans={() => obsidianState.set((s) => ({ ...s, showOrphans: !s.showOrphans }))}
          onSelectNote={(path) => {
            if (path !== null) setSelectedPath(path);
          }}
          onOpenNote={(path) => {
            navigateToNote(path, true);
            obsidianState.set((s) => ({ ...s, mode: "notes" }));
          }}
          onOpenInObsidian={(path) => void openInObsidian(activeVault.name, path)}
        />
      ) : (
        <div className="flex min-h-0 flex-1 gap-2.5">
          {/* Left sidebar: search, new note prompt, and note list */}
          <div className="flex w-[196px] shrink-0 flex-col gap-1.5">
            <div className="flex h-7 items-center gap-1.5 rounded-[10px] bg-fill-1 px-2.5 ring-1 ring-transparent focus-within:ring-fill-3">
              <MagnifyingGlass size={13} weight="bold" className="shrink-0 text-label-3" />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    setSearchQuery("");
                    e.currentTarget.blur();
                  }
                }}
                placeholder={t("Notizen durchsuchen…")}
                className="min-w-0 flex-1 bg-transparent text-caption text-label outline-none placeholder:text-label-4"
              />
              {searchQuery && (
                <button
                  aria-label={t("Suche leeren")}
                  onClick={() => setSearchQuery("")}
                  className="text-label-3 hover:text-label"
                >
                  <X size={11} weight="bold" />
                </button>
              )}
            </div>

            {tagFilter && (
              <div className="flex items-center justify-between rounded-[8px] bg-purple/15 px-2 py-1 text-[11px] font-medium text-purple">
                <span className="truncate">#{tagFilter}</span>
                <button aria-label={t("Filter leeren")} onClick={() => setTagFilter(null)} className="hover:opacity-75">
                  <X size={11} weight="bold" />
                </button>
              </div>
            )}

            {creating && (
              <div className="flex flex-col gap-1 rounded-[10px] bg-fill-1 p-2 ring-1 ring-purple/40">
                <input
                  ref={newInputRef}
                  value={newTitle}
                  onChange={(e) => {
                    setNewTitle(e.target.value);
                    setCreateError(null);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void handleCreateNote();
                    } else if (e.key === "Escape") {
                      e.stopPropagation();
                      setCreating(false);
                      setNewTitle("");
                      setCreateError(null);
                    }
                  }}
                  placeholder={t("Titel der neuen Notiz…")}
                  className="bg-transparent text-caption text-label outline-none placeholder:text-label-4"
                />
                {createError && <span className="text-[10.5px] text-red">{createError}</span>}
                <div className="flex items-center justify-end gap-1">
                  <button
                    onClick={() => {
                      setCreating(false);
                      setNewTitle("");
                    }}
                    className="rounded-full px-2 py-0.5 text-[11px] text-label-3 hover:text-label"
                  >
                    {t("Abbrechen")}
                  </button>
                  <button
                    onClick={() => void handleCreateNote()}
                    disabled={!newTitle.trim()}
                    className="rounded-full bg-primary px-2 py-0.5 text-[11px] font-medium text-on-primary disabled:opacity-40"
                  >
                    {t("Erstellen")}
                  </button>
                </div>
              </div>
            )}

            <div className="min-h-0 flex-1 space-y-0.5 overflow-y-auto pr-0.5 [scrollbar-width:thin]">
              {visibleNotes.map(({ meta, snippet }) => {
                const active = meta.path === selectedPath;
                return (
                  <button
                    key={meta.path}
                    onClick={() => navigateToNote(meta.path, false)}
                    className={`w-full rounded-[9px] px-2.5 py-1.5 text-left transition-colors ${
                      active
                        ? "bg-secondary-container text-on-secondary-container"
                        : "text-label-2 hover:bg-fill-1 hover:text-label"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-1">
                      <span className="truncate text-caption font-medium">{meta.title}</span>
                      {meta.links.length > 0 && (
                        <span className={`shrink-0 text-[10px] tabular-nums ${active ? "opacity-75" : "text-label-4"}`}>
                          {meta.links.length}
                        </span>
                      )}
                    </div>
                    <div className={`truncate text-[10.5px] ${active ? "opacity-75" : "text-label-4"}`}>
                      {snippet || meta.folder || meta.excerpt || "·"}
                    </div>
                  </button>
                );
              })}

              {!visibleNotes.length && !loadingIndex && (
                <div className="px-2 py-6 text-center text-caption text-label-4">
                  {searching ? t("Suche…") : searchQuery || tagFilter ? t("Keine Treffer") : t("Noch keine Notizen")}
                </div>
              )}
            </div>
          </div>

          {/* Right pane: reader / editor + backlinks */}
          <div className="flex min-w-0 flex-1 flex-col overflow-hidden rounded-[12px] bg-fill-1">
            {selectedMeta ? (
              <>
                <div className="flex shrink-0 items-center justify-between gap-2 border-b border-fill-2 px-3 py-1.5">
                  <div className="flex min-w-0 items-center gap-1.5">
                    {history.length > 0 && (
                      <button
                        aria-label={t("Zurück")}
                        title={t("Zurück")}
                        onClick={goBack}
                        className="pressable flex size-5 shrink-0 items-center justify-center rounded-full text-label-3 hover:bg-fill-2 hover:text-label"
                      >
                        <CaretLeft size={12} weight="bold" />
                      </button>
                    )}
                    <div className="min-w-0">
                      <div className="truncate text-footnote font-semibold text-label">{selectedMeta.title}</div>
                      {selectedMeta.folder && <div className="truncate text-[10.5px] text-label-4">{selectedMeta.folder}</div>}
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    {saveState === "saving" && <span className="text-[10.5px] text-label-4">{t("Speichert…")}</span>}
                    {saveState === "saved" && <span className="text-[10.5px] text-green">{t("Gespeichert")}</span>}
                    {saveState === "dirty" && (
                      <button
                        onClick={() => void saveNow()}
                        className="rounded-full bg-fill-2 px-2 py-0.5 text-[10.5px] font-medium text-label-2 hover:text-label"
                      >
                        {t("Speichern")}
                      </button>
                    )}

                    <button
                      aria-label={t("Lokaler Graph")}
                      title={t("Lokaler Graph")}
                      onClick={() => obsidianState.set((s) => ({ ...s, mode: "graph", graphScope: "local" }))}
                      className="pressable flex size-6 items-center justify-center rounded-full text-label-3 hover:bg-fill-2 hover:text-label"
                    >
                      <Crosshair size={13} weight="bold" />
                    </button>

                    <button
                      aria-label={editing ? t("Lesen") : t("Bearbeiten")}
                      title={editing ? t("Lesen") : t("Bearbeiten")}
                      onClick={() => {
                        if (editing && saveState === "dirty") void saveNow();
                        setEditing((v) => !v);
                      }}
                      className={`pressable flex h-6 items-center gap-1 rounded-full px-2 text-caption font-medium ${
                        editing
                          ? "bg-secondary-container text-on-secondary-container"
                          : "bg-fill-2 text-label-2 hover:text-label"
                      }`}
                    >
                      {editing ? <Eye size={12} weight="bold" /> : <PencilSimple size={12} weight="bold" />}
                      <span>{editing ? t("Lesen") : t("Bearbeiten")}</span>
                    </button>

                    <button
                      aria-label={confirmDelete ? t("Nochmal klicken zum Löschen") : t("Löschen")}
                      title={confirmDelete ? t("Nochmal klicken zum Löschen") : t("Löschen")}
                      onClick={() => void handleDeleteNote()}
                      className={`pressable flex h-6 items-center justify-center rounded-full transition-colors ${
                        confirmDelete
                          ? "bg-red/20 px-2 text-[10.5px] font-medium text-red"
                          : "size-6 text-label-3 hover:bg-fill-2 hover:text-red"
                      }`}
                    >
                      {confirmDelete ? t("Löschen?") : <Trash size={13} weight="bold" />}
                    </button>
                  </div>
                </div>

                {saveState === "conflict" && (
                  <div className="flex items-center justify-between gap-2 bg-orange/15 px-3 py-1.5 text-[11px] text-orange">
                    <span className="flex items-center gap-1.5">
                      <Warning size={13} weight="bold" />
                      {t("Notiz wurde extern geändert.")}
                    </span>
                    <div className="flex items-center gap-1.5">
                      <button
                        onClick={() => void loadNote(activeVault.path, selectedMeta.path)}
                        className="rounded-full bg-fill-2 px-2 py-0.5 font-medium text-label"
                      >
                        {t("Neu laden")}
                      </button>
                      <button
                        onClick={() => void saveNow(true)}
                        className="rounded-full bg-orange/25 px-2 py-0.5 font-medium text-orange"
                      >
                        {t("Überschreiben")}
                      </button>
                    </div>
                  </div>
                )}

                {loadingNote ? (
                  <div className="flex flex-1 items-center justify-center text-caption text-label-4">{t("Lädt…")}</div>
                ) : editing ? (
                  <textarea
                    ref={editorRef}
                    value={noteContent}
                    onChange={(e) => scheduleSave(e.target.value)}
                    onKeyDown={onEditorKeyDown}
                    spellCheck
                    className="min-h-0 flex-1 resize-none bg-transparent px-3 py-2.5 font-mono text-[12px] leading-[1.6] text-label outline-none [scrollbar-width:thin]"
                  />
                ) : (
                  <div className="min-h-0 flex-1 overflow-y-auto px-3.5 py-2.5 [scrollbar-width:thin]">
                    {parsed.frontmatter && (parsed.frontmatter.tags.length > 0 || parsed.frontmatter.fields.length > 0) && (
                      <div className="mb-2.5 flex flex-wrap items-center gap-1">
                        {parsed.frontmatter.tags.map((tg) => (
                          <button
                            key={tg}
                            onClick={() => setTagFilter(tg)}
                            className="rounded-full bg-purple/15 px-2 py-0.5 text-[10.5px] font-medium text-purple hover:bg-purple/25"
                          >
                            #{tg}
                          </button>
                        ))}
                        {parsed.frontmatter.fields.slice(0, 4).map((f) => (
                          <span key={f.key} className="rounded-full bg-fill-2 px-2 py-0.5 text-[10.5px] text-label-3">
                            {f.key}: {f.value}
                          </span>
                        ))}
                      </div>
                    )}

                    {parsed.blocks.length > 0 ? (
                      parsed.blocks.map((b, i) => renderBlock(b, i))
                    ) : (
                      <div className="py-4 text-caption text-label-4">{t("Leere Notiz")}</div>
                    )}

                    {backlinks.length > 0 && (
                      <div className="mt-4 border-t border-fill-2 pt-2.5">
                        <div className="mb-1.5 flex items-center gap-1 text-[10.5px] font-semibold uppercase tracking-wide text-label-4">
                          <LinkSimple size={11} weight="bold" />
                          <span>{t("Rückverweise ({n})", { n: backlinks.length })}</span>
                        </div>
                        <div className="flex flex-wrap gap-1">
                          {backlinks.map((b) => (
                            <button
                              key={b.path}
                              onClick={() => navigateToNote(b.path, true)}
                              className="rounded-full bg-fill-2 px-2 py-0.5 text-[11px] text-label-2 transition-colors hover:bg-fill-3 hover:text-label"
                            >
                              {b.title}
                            </button>
                          ))}
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </>
            ) : (
              <div className="flex flex-1 flex-col items-center justify-center gap-2 text-caption text-label-4">
                <span>{t("Wähle eine Notiz aus oder erstelle eine neue.")}</span>
                <Button
                  icon={Plus}
                  onClick={() => {
                    setCreating(true);
                    window.setTimeout(() => newInputRef.current?.focus(), 30);
                  }}
                >
                  {t("Neue Notiz")}
                </Button>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
