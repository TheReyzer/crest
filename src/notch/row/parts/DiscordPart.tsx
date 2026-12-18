import { MicrophoneSlash, SpeakerSimpleSlash } from "../../../ui/iconset";
import type { DiscordCall } from "../../../platform/services";
import { Equalizer } from "../../../features/now-playing/Equalizer";
import { GuildIcon } from "../../../features/discord/DiscordView";
import { DISCORD_BASE_WIDTH, activeSpeakers, discordEqualizer, discordWidth } from "../../../features/discord/speakers";

/** Server icon, gap, and a 16 px box for the state. */
export const DISCORD_WIDTH = DISCORD_BASE_WIDTH;
export { discordWidth };

/**
 * A Discord call: server icon (or the active speaker's avatar with a green ring and +N badge when enabled),
 * followed by a green equalizer while someone talks (gray in Push-to-Talk until you speak), or red when deafened or muted.
 */
export function DiscordPart({ call, paused, showSpeakers = false }: { call: DiscordCall; paused: boolean; showSpeakers?: boolean }) {
  const { shown, extra } = showSpeakers ? activeSpeakers(call) : { shown: [], extra: 0 };
  const eq = discordEqualizer(call, paused);
  return (
    <span className="flex shrink-0 items-center gap-1.5">
      {shown.length > 0 ? (
        <span className="flex shrink-0 items-center gap-1">
          {shown.map((m) => (
            <span key={m.id} className="flex h-5 w-5 shrink-0 items-center justify-center">
              <img
                src={m.avatar}
                alt=""
                draggable={false}
                className="h-[18px] w-[18px] rounded-full object-cover ring-[1.5px] ring-green"
              />
            </span>
          ))}
          {extra > 0 && (
            <span className="flex h-4 min-w-[18px] shrink-0 items-center justify-center rounded-full bg-green/20 px-1 text-[10px] font-semibold leading-none tabular-nums text-green">
              +{extra}
            </span>
          )}
        </span>
      ) : (
        <GuildIcon call={call} size={20} />
      )}
      <span className="flex w-4 items-center justify-center">
        {call.deaf ? (
          <SpeakerSimpleSlash size={15} weight="fill" className="text-red" />
        ) : call.mute ? (
          <MicrophoneSlash size={15} weight="fill" className="text-red" />
        ) : (
          <Equalizer playing={eq.playing} tint={eq.tint} levels={false} />
        )}
      </span>
    </span>
  );
}
