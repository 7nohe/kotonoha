import { useEffect, useState } from "react";
import {
  checkOllama,
  deleteSession,
  exportSession,
  exportTranscript,
  listOllamaModels,
  listSessions,
  listWhisperModels,
  onCaptureState,
  resetOverlayPosition,
} from "../../lib/ipc";
import type { AutoExport, Config, Direction, SessionInfo, WhisperModelInfo } from "../../lib/types";
import { Group, Row, SliderRow, SwitchRow } from "./controls";

export interface PaneProps {
  config: Config;
  update: (patch: Partial<Config>) => void;
}

const DIRECTIONS: [Direction, string][] = [
  ["ja", "日本語"],
  ["en-ja", "英語→日本語"],
];

export function GeneralPane({ config, update }: PaneProps) {
  return (
    <>
      <Group title="会議の言語">
        <div className="segmented">
          {DIRECTIONS.map(([value, label]) => (
            <button
              key={value}
              className="seg"
              aria-pressed={config.direction === value}
              onClick={() => update({ direction: value })}
            >
              {label}
            </button>
          ))}
        </div>
      </Group>
      <Group title="聞く音" note="スピーカーで聞くと、相手の声をマイクも拾って字幕が重なります。ヘッドホンがおすすめです。">
        <SwitchRow
          label="マイク (自分の声)"
          checked={config.micEnabled}
          onChange={(micEnabled) => update({ micEnabled })}
        />
        <SwitchRow
          label="システム音声 (相手の声)"
          checked={config.systemEnabled}
          onChange={(systemEnabled) => update({ systemEnabled })}
        />
      </Group>
    </>
  );
}

export function CaptionPane({ config, update }: PaneProps) {
  return (
    <>
      <div className="preview">
        <div
          style={{
            background: `rgba(22, 27, 26, ${config.barOpacity / 100})`,
            fontSize: (21 * config.textSize) / 100,
          }}
        >
          <span>自分</span>この大きさで表示します
        </div>
      </div>
      <Group>
        <SliderRow
          label="文字の大きさ"
          value={config.textSize}
          min={80}
          max={150}
          step={5}
          onChange={(textSize) => update({ textSize })}
        />
        <SliderRow
          label="背景の濃さ"
          value={config.barOpacity}
          min={60}
          max={100}
          step={5}
          onChange={(barOpacity) => update({ barOpacity })}
        />
      </Group>
      <Group note="途中の字幕を切ると、話し終わるごとに出るようになり、Mac の負担が減ります。">
        <SwitchRow
          label="英語の原文も出す"
          checked={config.showOriginal}
          onChange={(showOriginal) => update({ showOriginal })}
        />
        <SwitchRow
          label="静かなときは 1 行に縮める"
          checked={config.shrinkWhenIdle}
          onChange={(shrinkWhenIdle) => update({ shrinkWhenIdle })}
        />
        <SwitchRow
          label="話している途中も字幕を出す"
          checked={config.livePartials}
          onChange={(livePartials) => update({ livePartials })}
        />
        <Row label="置く場所">
          <button className="action" onClick={() => void resetOverlayPosition()}>
            画面の下に戻す
          </button>
        </Row>
      </Group>
    </>
  );
}

export function ModelPane({ config, update }: PaneProps) {
  const [whisper, setWhisper] = useState<WhisperModelInfo | null>(null);
  const [ollamaUp, setOllamaUp] = useState<boolean | null>(null);
  const [ollamaModels, setOllamaModels] = useState<string[]>([]);

  useEffect(() => {
    // The backend loads the first catalog entry present on disk
    void listWhisperModels().then((models) => setWhisper(models.find((m) => m.downloaded) ?? null));
    void checkOllama().then((up) => {
      setOllamaUp(up);
      if (up) void listOllamaModels().then(setOllamaModels);
    });
  }, []);

  return (
    <>
      <Group title="文字起こし">
        <Row label="使っているモデル">
          <span className="value">{whisper?.label ?? ""}</span>
        </Row>
      </Group>
      <Group title="翻訳とサマリ" note="どちらも Ollama を使います。文字起こしだけなら要りません。">
        {ollamaUp === false ? (
          <Row label="Ollama が起動していません">
            <span className="value warn">`ollama serve` を実行</span>
          </Row>
        ) : (
          <Row label="モデル">
            <select
              aria-label="翻訳とサマリのモデル"
              value={config.ollamaModel ?? ""}
              onChange={(e) => update({ ollamaModel: e.target.value || null })}
            >
              <option value="">自動 (先頭のモデル)</option>
              {ollamaModels.map((m) => (
                <option key={m} value={m}>
                  {m}
                </option>
              ))}
            </select>
          </Row>
        )}
      </Group>
    </>
  );
}

function sessionTitle(s: SessionInfo): string {
  return new Date(s.startedAtMs).toLocaleString("ja-JP", {
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function sessionDetail(s: SessionInfo): string {
  const minutes = Math.max(1, Math.round((s.endedAtMs - s.startedAtMs) / 60000));
  return `${minutes}分・${s.utterances}発話`;
}

export function MinutesPane({ config, update }: PaneProps) {
  const [sessions, setSessions] = useState<SessionInfo[]>([]);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<string | null>(null);

  const refresh = () => {
    void listSessions()
      .then(setSessions)
      .catch(() => setSessions([]));
  };

  useEffect(() => {
    refresh();
    // A finished capture becomes a new stored session — but this window
    // outlives its visibility (close hides it), so only refresh when shown
    const refreshIfVisible = () => {
      if (document.visibilityState === "visible") refresh();
    };
    const unlisten = onCaptureState((capturing) => {
      if (!capturing) refreshIfVisible();
    });
    document.addEventListener("visibilitychange", refreshIfVisible);
    return () => {
      void unlisten.then((fn) => fn());
      document.removeEventListener("visibilitychange", refreshIfVisible);
    };
  }, []);

  /** Runs one task at a time and shows how it went (null: nothing to say) */
  const run = async (task: () => Promise<string | null>, progress: string | null = null) => {
    setBusy(true);
    setStatus(progress);
    try {
      setStatus(await task());
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  };

  const runExport = (task: () => Promise<string>, withSummary: boolean) =>
    run(
      async () => `保存しました: ${(await task()).split("/").pop()}`,
      withSummary ? "サマリを生成中..." : null,
    );

  return (
    <>
      {status && (
        <p className="status" role="status">
          {status}
        </p>
      )}
      <Group title="今の会議" note="~/Downloads に Markdown で保存します。メニューバーからも書き出せます。">
        <Row label="止めたら自動で書き出す">
          <select
            aria-label="止めたら自動で書き出す"
            value={config.autoExport}
            onChange={(e) => update({ autoExport: e.target.value as AutoExport })}
          >
            <option value="off">しない</option>
            <option value="transcript">会話だけ</option>
            <option value="summary">サマリ付き (Ollama)</option>
          </select>
        </Row>
        <Row label="今すぐ書き出す">
          <span className="actions">
            <button
              className="action"
              disabled={busy}
              onClick={() => void runExport(() => exportTranscript(false), false)}
            >
              会話だけ
            </button>
            <button
              className="action"
              disabled={busy}
              onClick={() => void runExport(() => exportTranscript(true), true)}
            >
              サマリ付き
            </button>
          </span>
        </Row>
      </Group>
      <Group title="過去の会議">
        {sessions.length === 0 && <Row label="まだありません" />}
        {sessions.map((s) => (
          <Row
            key={s.id}
            label={
              <>
                {sessionTitle(s)}
                <small>{sessionDetail(s)}</small>
              </>
            }
          >
            <span className="actions">
              <button
                className="action"
                disabled={busy}
                onClick={() => void runExport(() => exportSession(s.id, false), false)}
              >
                会話だけ
              </button>
              <button
                className="action"
                disabled={busy}
                onClick={() => void runExport(() => exportSession(s.id, true), true)}
              >
                サマリ付き
              </button>
              <button
                className="action danger"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    await deleteSession(s.id);
                    refresh();
                    return null;
                  })
                }
              >
                削除
              </button>
            </span>
          </Row>
        ))}
      </Group>
    </>
  );
}
