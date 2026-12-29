import type { Caption } from "../../lib/types";

const SPEAKER = { mic: "自分", system: "相手" } as const;

/** Partials get re-transcribed as a whole; only what survived the last pass is settled */
function Transcript({ caption }: { caption: Caption }) {
  if (caption.isFinal) return <>{caption.original}</>;
  return (
    <>
      {caption.original.slice(0, caption.stableLength)}
      <span className="unsettled">{caption.original.slice(caption.stableLength)}</span>
    </>
  );
}

/** The translation while there is one to show or wait for, otherwise the transcript */
function MainText({ caption, translating }: { caption: Caption; translating: boolean }) {
  if (caption.translation) return <>{caption.translation}</>;
  const waiting = translating && !caption.translationDone;
  return waiting ? <span className="unsettled">…</span> : <Transcript caption={caption} />;
}

interface Props {
  current: Caption;
  previous?: Caption;
  /** English meeting: the main line is the translation */
  translating: boolean;
  showOriginal: boolean;
  /** Nobody is speaking: only the last caption, on one line */
  compact: boolean;
}

/**
 * The previous caption on one line, the current one below it. Every line keeps
 * its room even while empty, so text never shifts when a translation arrives.
 */
export default function CaptionBar({ current, previous, translating, showOriginal, compact }: Props) {
  const older = compact ? current : previous;
  // Without a translation the transcript becomes the main text and takes both rooms
  const untranslated = current.translationDone && !current.translation;
  const withOriginal = translating && showOriginal;

  return (
    <>
      {older && (
        <div className={`line older ${older.source}`} data-tauri-drag-region>
          <span className="speaker">{SPEAKER[older.source]}</span>
          <span className="older-text">
            <MainText caption={older} translating={translating} />
          </span>
        </div>
      )}
      {!compact && (
        <div className={`line current ${current.source}`} data-tauri-drag-region>
          <span className="speaker">{SPEAKER[current.source]}</span>
          <div>
            {withOriginal && !untranslated && (
              <div className="tail original">
                <div>
                  <Transcript caption={current} />
                </div>
              </div>
            )}
            <div className={`tail main-text ${withOriginal && untranslated ? "tall" : ""}`}>
              <div>
                <MainText caption={current} translating={translating} />
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
