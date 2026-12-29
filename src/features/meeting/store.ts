import { useSyncExternalStore } from "react";
import { createStore } from "../../lib/store";
import { isNative, noWinApis } from "../../platform/native";
import { meeting, systemControls, windowShell, type MeetingInfo } from "../../platform/services";
import { settings } from "../../settings/store";
import { meetingElapsed, meetingScanIsCurrent } from "./model";

/** Rust starts with Crest visible to other apps' captures, so only a change from that is sent. */
let sent = false;
let started = false;

export interface LiveMeeting extends MeetingInfo {
  startedAt: number;
  elapsed: number;
}
export const liveMeeting = createStore<LiveMeeting | null>(null);
let poll: number | null = null;
let missed = 0;
let scanning = false;
let generation = 0;

const identity = (s: MeetingInfo) => `${s.provider}:${s.pid}:${s.hwnd}`;
export function useMeeting() {
  return useSyncExternalStore(liveMeeting.subscribe, liveMeeting.get);
}

/** Toggles the default microphone mute with immediate UI feedback. */
export async function toggleMeetingMic() {
  const current = liveMeeting.get();
  const next = !(current?.micMuted ?? false);
  if (current) liveMeeting.set({ ...current, micMuted: next });
  try {
    await systemControls.setMicMuted(next);
  } catch {
    if (current && liveMeeting.get()?.hwnd === current.hwnd) {
      liveMeeting.set({ ...liveMeeting.get()!, micMuted: current.micMuted });
    }
  }
}

async function scanMeeting() {
  if (scanning) return;
  const scanGeneration = generation;
  scanning = true;
  try {
    const found = await meeting.state();
    if (!meetingScanIsCurrent(scanGeneration, generation, poll !== null)) return;
    if (!found) {
      if (++missed >= 2) liveMeeting.set(null);
      return;
    }
    missed = 0;
    const previous = liveMeeting.get();
    const now = Date.now();
    const startedAt = previous && identity(previous) === identity(found) ? previous.startedAt : now;
    liveMeeting.set({ ...found, startedAt, elapsed: meetingElapsed(startedAt, now) });
  } finally {
    scanning = false;
  }
}

function syncMeetingPoll() {
  const enabled = isNative && !noWinApis && settings.get().closed.parts.meeting;
  if (!enabled) {
    if (poll !== null) {
      window.clearInterval(poll);
      generation++;
    }
    poll = null;
    missed = 0;
    liveMeeting.set(null);
  } else if (poll === null) {
    generation++;
    void scanMeeting();
    poll = window.setInterval(() => void scanMeeting(), 1000);
  }
}

/** Hide Crest from screen sharing and recordings: Rust gets the saved choice at start and every change after it. */
export function startMeeting() {
  if (started) return;
  const sync = () => {
    const on = settings.get().presentation.hideFromCapture === true;
    if (on !== sent) {
      sent = on;
      windowShell.hideFromCapture(on);
    }
    syncMeetingPoll();
  };
  started = true;
  sync();
  settings.subscribe(sync);
}
