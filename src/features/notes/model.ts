// Data model of the notes tool: multiple plain-text notes with titles, legacy migration, and bar preview. Pure.

import { noteLine } from "./line.ts";

export const TITLE_LIMIT = 160;
/** Shared character budget across all notes so they never crowd out other Crest tools in localStorage. */
export const TOTAL_LIMIT = 1_000_000;
export const MAX_NOTES = 200;

export interface NoteItem {
  id: string;
  title: string;
  body: string;
  createdAt: number;
  updatedAt: number;
}

export interface NotesState {
  notes: NoteItem[];
  active: string | null;
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** Single-line title without line breaks, clamped to TITLE_LIMIT. */
export function cleanTitle(raw: string): string {
  return raw.replace(/[\r\n]+/g, " ").slice(0, TITLE_LIMIT);
}

/** Body text clamped to `limit`. */
export function cleanBody(raw: string, limit = TOTAL_LIMIT): string {
  return raw.slice(0, Math.max(0, limit));
}

/** Remaining characters available for `id`'s body within TOTAL_LIMIT across all notes. */
export function remainingBodyLimit(state: NotesState, id: string | null): number {
  let used = 0;
  for (const n of state.notes) {
    if (n.id === id) used += n.title.length;
    else used += n.title.length + n.body.length;
  }
  return Math.max(0, TOTAL_LIMIT - used);
}

/** Most recently edited first, with newest created as tie-breaker. */
export function sortNotes(notes: NoteItem[]): NoteItem[] {
  return [...notes].sort((a, b) => (b.updatedAt !== a.updatedAt ? b.updatedAt - a.updatedAt : b.createdAt - a.createdAt));
}

/** Whether a note has neither title nor body text. */
export function isEmptyNote(item: Pick<NoteItem, "title" | "body">): boolean {
  return !item.title.trim() && !item.body.trim();
}

/** The selected note, falling back to the most recently updated note when `active` is stale, or null when empty. */
export function activeNote(state: NotesState): NoteItem | null {
  if (state.active !== null) {
    const found = state.notes.find((n) => n.id === state.active);
    if (found) return found;
  }
  return sortNotes(state.notes)[0] ?? null;
}

function sanitizeNote(raw: unknown, i: number, now: number, budget: number): NoteItem | null {
  if (!isObj(raw)) return null;
  const title = typeof raw.title === "string" ? cleanTitle(raw.title) : "";
  const bodyRoom = Math.max(0, budget - title.length);
  const body = typeof raw.body === "string" ? cleanBody(raw.body, bodyRoom) : "";
  const id = typeof raw.id === "string" && raw.id.trim() ? raw.id : `n${now}-${i}`;
  const createdAt = num(raw.createdAt) ?? now - i;
  const updatedAt = num(raw.updatedAt) ?? createdAt;
  return { id, title, body, createdAt, updatedAt };
}

/**
 * Turns whatever is saved into a valid NotesState. `saved` is `notch:notes` (null on first start after upgrade);
 * `legacy` is the old single note string (`notch:note`), migrated once when it has text.
 */
export function migrateNotes(saved: unknown, legacy: unknown, now: number): NotesState {
  if (isObj(saved) && Array.isArray(saved.notes)) {
    const seen = new Set<string>();
    const notes: NoteItem[] = [];
    let remaining = TOTAL_LIMIT;
    for (let i = 0; i < saved.notes.length && notes.length < MAX_NOTES; i++) {
      const item = sanitizeNote(saved.notes[i], i, now, remaining);
      if (!item || seen.has(item.id)) continue;
      seen.add(item.id);
      remaining = Math.max(0, remaining - item.title.length - item.body.length);
      notes.push(item);
    }
    const ordered = sortNotes(notes);
    const active = typeof saved.active === "string" && seen.has(saved.active) ? saved.active : (ordered[0]?.id ?? null);
    return { notes, active };
  }
  if (typeof legacy === "string" && legacy.trim().length > 0) {
    const item: NoteItem = { id: "legacy", title: "", body: cleanBody(legacy), createdAt: now, updatedAt: now };
    return { notes: [item], active: item.id };
  }
  return { notes: [], active: null };
}

/**
 * Adds a new empty note and selects it. If the currently active note is already completely empty,
 * reuses it instead of piling up blank entries.
 */
export function createNote(state: NotesState, id: string, now: number): NotesState {
  const current = activeNote(state);
  if (current && isEmptyNote(current)) {
    return state.active === current.id ? state : { ...state, active: current.id };
  }
  if (state.notes.length >= MAX_NOTES) return state;
  const item: NoteItem = { id, title: "", body: "", createdAt: now, updatedAt: now };
  return { notes: [item, ...state.notes], active: id };
}

/** Updates a note's title and/or body and bumps `updatedAt`. Creates `id` when typing into an empty draft. */
export function upsertNote(state: NotesState, id: string, patch: { title?: string; body?: string }, now: number): NotesState {
  const idx = state.notes.findIndex((n) => n.id === id);
  if (idx === -1) {
    if (state.notes.length >= MAX_NOTES) return state;
    const title = patch.title !== undefined ? cleanTitle(patch.title) : "";
    const room = Math.max(0, remainingBodyLimit(state, null) - title.length);
    const body = patch.body !== undefined ? cleanBody(patch.body, room) : "";
    if (!title && !body) return state;
    const item: NoteItem = { id, title, body, createdAt: now, updatedAt: now };
    return { notes: [item, ...state.notes], active: id };
  }
  const prev = state.notes[idx];
  const title = patch.title !== undefined ? cleanTitle(patch.title) : prev.title;
  const baseUsed = state.notes.reduce((sum, n) => sum + (n.id === id ? 0 : n.title.length + n.body.length), 0);
  const bodyRoom = Math.max(0, TOTAL_LIMIT - baseUsed - title.length);
  const body = patch.body !== undefined ? cleanBody(patch.body, bodyRoom) : cleanBody(prev.body, bodyRoom);
  if (title === prev.title && body === prev.body) return state;
  const next: NoteItem = { id: prev.id, title, body, createdAt: prev.createdAt, updatedAt: now };
  const notes = state.notes.slice();
  notes[idx] = next;
  return { ...state, notes };
}

/** Deletes a note and selects the neighboring note in display order (or null if none remain). */
export function removeNote(state: NotesState, id: string): NotesState {
  const ordered = sortNotes(state.notes);
  const pos = ordered.findIndex((n) => n.id === id);
  if (pos === -1) return state;
  const notes = state.notes.filter((n) => n.id !== id);
  if (state.active !== id) return { ...state, notes };
  const next = ordered[pos + 1] ?? ordered[pos - 1] ?? null;
  return { notes, active: next?.id ?? null };
}

/** First non-empty line of a note's body, for the sidebar preview. */
export function notePreview(item: Pick<NoteItem, "body">): string {
  return noteLine(item.body);
}

/** One-line preview for the taskbar Note widget: active note's title if set, otherwise its first body line. */
export function noteBarLine(state: unknown): string {
  if (!isObj(state) || !Array.isArray(state.notes)) return "";
  const valid = migrateNotes(state, null, 0);
  const current = activeNote(valid);
  if (!current) return "";
  const title = noteLine(current.title);
  return title || notePreview(current);
}

export type StorageLike = Pick<Storage, "getItem" | "setItem" | "removeItem">;

/**
 * Migrates the legacy single-note key (`notch:note`) into `notch:notes` once and removes `notch:note`
 * once the new key is safely stored, so deleting the note removes it from storage and future backups.
 */
export function migrateLegacyStorage(storage: StorageLike, now: number): void {
  const key = "notch:notes";
  const legacyKey = "notch:note";
  const rawLegacy = storage.getItem(legacyKey);
  if (rawLegacy === null) return;
  if (storage.getItem(key) !== null) {
    storage.removeItem(legacyKey);
    return;
  }
  let parsedLegacy: unknown = null;
  try {
    parsedLegacy = JSON.parse(rawLegacy);
  } catch {
    // Broken legacy entry: leave alone so nothing is silently dropped.
    return;
  }
  const migrated = migrateNotes(null, parsedLegacy, now);
  if (migrated.notes.length > 0) {
    try {
      storage.setItem(key, JSON.stringify(migrated));
    } catch {
      // Storage full: keep the legacy key intact until there is room.
      return;
    }
  }
  storage.removeItem(legacyKey);
}
