import { test } from "node:test";
import assert from "node:assert/strict";
import { DISCORD_AVATAR_STEP, DISCORD_BADGE_WIDTH, DISCORD_BASE_WIDTH, activeSpeakers, discordEqualizer, discordWidth } from "./speakers.ts";
import type { DiscordMember } from "../../platform/services.ts";

const member = (id: string, speaking: boolean, speakingAt = 0): DiscordMember => ({
  id,
  name: id,
  avatar: `https://cdn.discordapp.com/embed/avatars/${id}.png`,
  speaking,
  speakingAt,
  muted: false,
});

test("activeSpeakers picks up to 2 most recent speakers and counts +N extra for more", () => {
  assert.deepEqual(activeSpeakers({ members: [member("1", false), member("2", false)] }), { shown: [], extra: 0 });
  const a = member("1", true, 1), b = member("2", true, 4), c = member("3", true, 2), d = member("4", true, 3);
  assert.deepEqual(activeSpeakers({ members: [member("0", false), a] }), { shown: [a], extra: 0 });
  assert.deepEqual(activeSpeakers({ members: [a, b] }), { shown: [b, a], extra: 0 });
  // 4 speaking -> 2 most recent (b, d) + "+2" overflow badge.
  assert.deepEqual(activeSpeakers({ members: [a, member("0", false), b, c, d] }), { shown: [b, d], extra: 2 });
});

test("discordEqualizer turns gray in push-to-talk when idle and green when you speak", () => {
  const otherTalking = [member("2", true)];
  const silent = [member("2", false)];

  // Voice activity stays green.
  assert.deepEqual(discordEqualizer({ speaking: false, pushToTalk: false, members: silent }, false), { playing: false, tint: "bg-green" });
  assert.deepEqual(discordEqualizer({ speaking: false, pushToTalk: false, members: otherTalking }, false), { playing: true, tint: "bg-green" });

  // Push-to-talk is gray while you are not speaking, and turns green when you speak.
  assert.deepEqual(discordEqualizer({ speaking: false, pushToTalk: true, members: silent }, false), { playing: false, tint: "bg-label-3" });
  assert.deepEqual(discordEqualizer({ speaking: false, pushToTalk: true, members: otherTalking }, false), { playing: true, tint: "bg-label-3" });
  assert.deepEqual(discordEqualizer({ speaking: true, pushToTalk: true, members: silent }, false), { playing: true, tint: "bg-green" });
  assert.deepEqual(discordEqualizer({ speaking: true, pushToTalk: true, members: silent }, true), { playing: false, tint: "bg-green" });
});

test("discordWidth expands for 2 avatars and +N badge only when closed speakers are on", () => {
  const one = { members: [member("1", true, 1)] };
  const two = { members: [member("1", true, 1), member("2", true, 2)] };
  const three = { members: [member("1", true, 1), member("2", true, 2), member("3", true, 3)] };
  assert.equal(discordWidth(false, three), DISCORD_BASE_WIDTH);
  assert.equal(discordWidth(true, one), DISCORD_BASE_WIDTH);
  assert.equal(discordWidth(true, two), DISCORD_BASE_WIDTH + DISCORD_AVATAR_STEP);
  assert.equal(discordWidth(true, three), DISCORD_BASE_WIDTH + DISCORD_AVATAR_STEP + DISCORD_BADGE_WIDTH);
});
