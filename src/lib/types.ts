export type Source = "mic" | "system";

export interface Caption {
  utteranceId: string;
  source: Source;
  /** Transcribed original text (Japanese in ja mode, English in en→ja mode) */
  original: string;
  /** Length of the leading part of `original` that the last pass left unchanged */
  stableLength: number;
  /** Streaming translation from Ollama (en→ja mode only) */
  translation?: string;
  isFinal: boolean;
  translationDone?: boolean;
}

export interface TranscriptEvent {
  utteranceId: string;
  source: Source;
  /** Empty with isFinal: the utterance yielded no text, remove its caption */
  text: string;
  isFinal: boolean;
}

export interface TranslationEvent {
  utteranceId: string;
  delta: string;
  done: boolean;
}

export type Direction = "ja" | "en-ja";

/** What to export automatically when capture stops */
export type AutoExport = "off" | "transcript" | "summary";

export interface Config {
  direction: Direction;
  ollamaModel: string | null;
  micEnabled: boolean;
  systemEnabled: boolean;
  autoExport: AutoExport;
  /** Caption text size in percent */
  textSize: number;
  /** Opacity of the caption bar's background in percent */
  barOpacity: number;
  /** Show the English transcript above its translation */
  showOriginal: boolean;
  /** Shrink to one line while nobody is speaking */
  shrinkWhenIdle: boolean;
  /** Show captions while an utterance is still being spoken */
  livePartials: boolean;
}

export interface SessionInfo {
  /** File stem of the stored session, e.g. "20260719-140302" */
  id: string;
  startedAtMs: number;
  endedAtMs: number;
  utterances: number;
}

export interface PermissionStatus {
  microphone: boolean;
  screenRecording: boolean;
  /** Whether this macOS can only capture system audio via Screen Recording */
  needsScreenRecording: boolean;
}

export interface WhisperModelInfo {
  label: string;
  file: string;
  sizeMb: number;
  downloaded: boolean;
}

export interface DownloadProgress {
  file: string;
  downloaded: number;
  total: number;
}
