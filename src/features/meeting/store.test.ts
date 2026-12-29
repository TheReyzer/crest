import { test } from "node:test";
import assert from "node:assert/strict";
import { formatMeetingElapsed, meetingElapsed, meetingScanIsCurrent } from "./model.ts";

test("meeting elapsed time uses an absolute start time and remains correct across clock gaps", () => {
  assert.equal(meetingElapsed(10_000, 14_999), 4);
  assert.equal(meetingElapsed(10_000, 3_000), 0);
  assert.equal(formatMeetingElapsed(0), "00:00");
  assert.equal(formatMeetingElapsed(4 * 60 + 12), "04:12");
  assert.equal(formatMeetingElapsed(3_723), "1:02:03");
});

test("a meeting scan cannot publish after opt-out invalidates its generation", () => {
  assert.equal(meetingScanIsCurrent(4, 4, true), true);
  assert.equal(meetingScanIsCurrent(4, 5, true), false);
  assert.equal(meetingScanIsCurrent(4, 4, false), false);
});
