import type { Caption, TranscriptEvent, TranslationEvent } from "./types";

/** Two are shown; the third takes over when one of them is retracted */
const MAX_CAPTIONS = 3;

function commonPrefixLength(a: string, b: string): number {
  const max = Math.min(a.length, b.length);
  let i = 0;
  while (i < max && a[i] === b[i]) i++;
  return i;
}

export function applyTranscript(captions: Caption[], ev: TranscriptEvent): Caption[] {
  // An empty final retracts partials that turned out not to be speech
  if (ev.isFinal && ev.text === "") {
    return captions.filter((c) => c.utteranceId !== ev.utteranceId);
  }
  const known = captions.find((c) => c.utteranceId === ev.utteranceId);
  if (!known) {
    const caption: Caption = {
      utteranceId: ev.utteranceId,
      source: ev.source,
      original: ev.text,
      stableLength: 0,
      isFinal: ev.isFinal,
    };
    return [...captions, caption].slice(-MAX_CAPTIONS);
  }
  const updated: Caption = {
    ...known,
    original: ev.text,
    stableLength: commonPrefixLength(known.original, ev.text),
    isFinal: ev.isFinal,
  };
  return captions.map((c) => (c === known ? updated : c));
}

export function applyTranslation(captions: Caption[], ev: TranslationEvent): Caption[] {
  // Return the same array when nothing matches to skip the re-render
  if (!captions.some((c) => c.utteranceId === ev.utteranceId)) return captions;
  return captions.map((c) =>
    c.utteranceId === ev.utteranceId
      ? { ...c, translation: (c.translation ?? "") + ev.delta, translationDone: ev.done }
      : c,
  );
}

/** Elapsed time as m:ss, or h:mm:ss from one hour on */
export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(total % 60)}` : `${m}:${pad(total % 60)}`;
}
