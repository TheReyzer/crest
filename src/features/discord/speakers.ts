// Pure display helpers for the Discord part in the closed notch and taskbar widget.

import type { DiscordCall, DiscordMember } from "../../platform/services.ts";

/** Base width: 20 px icon/avatar box, 6 px gap, 16 px equalizer/mute box. */
export const DISCORD_BASE_WIDTH = 20 + 6 + 16;
/** Extra width for each additional 20 px speaker avatar + 4 px gap. */
export const DISCORD_AVATAR_STEP = 20 + 4;
/** Extra width added when a +N overflow badge is shown beside the avatars. */
export const DISCORD_BADGE_WIDTH = 22;
/** Maximum number of simultaneous speaker avatars shown before collapsing the rest into +N. */
export const DISCORD_MAX_SPEAKERS = 2;

export interface ClosedSpeakerView {
  shown: DiscordMember[];
  extra: number;
}

/** Picks up to `max` most recently started speaking members and counts any remaining simultaneous speakers (+N). */
export function activeSpeakers(call: Pick<DiscordCall, "members">, max = DISCORD_MAX_SPEAKERS): ClosedSpeakerView {
  const speaking = call.members.filter((m) => m.speaking);
  if (!speaking.length) return { shown: [], extra: 0 };
  speaking.sort((a, b) => (b.speakingAt ?? 0) - (a.speakingAt ?? 0));
  return {
    shown: speaking.slice(0, max),
    extra: Math.max(0, speaking.length - max),
  };
}

/**
 * Equalizer state and tint for the closed Discord indicator:
 * - Voice activity (default): green bars, animated while anyone speaks.
 * - Push-to-talk: gray bars while your mic is closed, turning green while you speak.
 */
export function discordEqualizer(
  call: Pick<DiscordCall, "speaking" | "pushToTalk" | "members">,
  paused: boolean,
): { playing: boolean; tint: "bg-green" | "bg-label-3" } {
  const anyone = call.speaking || call.members.some((m) => m.speaking);
  if (call.pushToTalk) {
    return {
      playing: !paused && anyone,
      tint: call.speaking ? "bg-green" : "bg-label-3",
    };
  }
  return {
    playing: !paused && anyone,
    tint: "bg-green",
  };
}

/** Width of the Discord part: expands cleanly for a 2nd avatar and/or +N badge when closed-notch speakers are enabled. */
export function discordWidth(showSpeakers: boolean, call: Pick<DiscordCall, "members">): number {
  if (!showSpeakers) return DISCORD_BASE_WIDTH;
  const { shown, extra } = activeSpeakers(call);
  const extraAvatars = Math.max(0, shown.length - 1) * DISCORD_AVATAR_STEP;
  return DISCORD_BASE_WIDTH + extraAvatars + (extra > 0 ? DISCORD_BADGE_WIDTH : 0);
}
