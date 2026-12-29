import { VideoCamera } from "../../../ui/iconset";
import { t } from "../../../i18n";
import type { LiveMeeting } from "../../../features/meeting/store";
import { formatMeetingElapsed } from "../../../features/meeting/model";
import { CAPTION_FONT, measureTabular } from "../measure";

/** Compact width for side edges (CompactColumn): call icon fits inside the vertical strip. */
export const MEETING_SIDE_WIDTH = 20;

export const meetingWidth = (meeting: LiveMeeting) =>
  18 + 4 + measureTabular(meeting.appName, CAPTION_FONT) + 4 + measureTabular(formatMeetingElapsed(meeting.elapsed), CAPTION_FONT);

export function MeetingPart({ meeting, side = false }: { meeting: LiveMeeting; side?: boolean }) {
  const elapsed = formatMeetingElapsed(meeting.elapsed);
  const label = `${t("Besprechung: {app}", { app: meeting.appName })}, ${elapsed}`;

  return (
    <span className="flex shrink-0 items-center gap-1" aria-label={label} title={label}>
      <VideoCamera size={16} weight="fill" className="shrink-0 text-indigo" />
      {!side && (
        <>
          <span className="text-caption font-medium text-label tabular">{meeting.appName}</span>
          <span className="text-caption font-medium text-label-2 tabular">{elapsed}</span>
        </>
      )}
    </span>
  );
}
