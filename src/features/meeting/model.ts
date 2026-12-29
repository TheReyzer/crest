export const meetingElapsed = (startedAt: number, now: number) => Math.max(0, Math.floor((now - startedAt) / 1000));
export const meetingScanIsCurrent = (scanGeneration: number, activeGeneration: number, polling: boolean) => polling && scanGeneration === activeGeneration;

export const formatMeetingElapsed = (seconds: number) => {
  const total = Math.max(0, Math.floor(seconds)), h = Math.floor(total / 3600), m = Math.floor(total / 60) % 60, s = total % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${String(Math.floor(total / 60)).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
};
