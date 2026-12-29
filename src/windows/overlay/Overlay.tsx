import { useEffect, useRef, useState, type CSSProperties } from "react";
import { applyTranscript, applyTranslation, formatElapsed } from "../../lib/captions";
import {
  getConfig,
  onCaptureState,
  onConfigChanged,
  onPipelineError,
  onTranscript,
  onTranslation,
  setClickThrough,
  setOverlayContentSize,
  showSettings,
  startCapture,
  stopCapture,
} from "../../lib/ipc";
import type { Caption, Config } from "../../lib/types";
import CaptionBar from "./CaptionBar";
import { ClickThroughIcon, MinimizeIcon, RecordIcon, SettingsIcon, StopIcon } from "./Icons";
import "./overlay.css";

/** Long enough to finish reading a caption that filled both lines */
const IDLE_AFTER_MS = 8000;

export default function Overlay() {
  const [config, setConfig] = useState<Config | null>(null);
  const [captions, setCaptions] = useState<Caption[]>([]);
  const [idle, setIdle] = useState(false);
  const [recordingSince, setRecordingSince] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const recording = recordingSince !== null;
  const contentRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const unlisteners = [
      onTranscript((ev) => {
        // A retraction is not speech, so it does not clear a visible error
        if (ev.text !== "") setError(null);
        setCaptions((prev) => applyTranscript(prev, ev));
      }),
      onTranslation((ev) => setCaptions((prev) => applyTranslation(prev, ev))),
      onPipelineError(setError),
      onCaptureState((capturing) => {
        setRecordingSince((since) => (capturing ? (since ?? Date.now()) : null));
        if (capturing) setError(null);
      }),
      onConfigChanged(setConfig),
    ];
    void getConfig().then(setConfig);
    // Start capturing on launch (works with zero interaction)
    startCapture().catch((e) => setError(String(e)));
    return () => {
      unlisteners.forEach((p) => p.then((un) => un()));
    };
  }, []);

  // Every caption change restarts the countdown to the one-line form
  useEffect(() => {
    setIdle(false);
    const timer = setTimeout(() => setIdle(true), IDLE_AFTER_MS);
    return () => clearTimeout(timer);
  }, [captions]);

  // Report the content size (toolbar row + bar) so the backend keeps the
  // window hugging it — clicks outside the visible UI reach apps underneath
  useEffect(() => {
    const el = contentRef.current;
    if (!el) return;
    const report = () => {
      void setOverlayContentSize(el.offsetWidth, el.offsetHeight);
    };
    report();
    const observer = new ResizeObserver(report);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const toggleRecording = async () => {
    try {
      if (recording) {
        await stopCapture();
      } else {
        await startCapture();
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const current = captions[captions.length - 1];
  const compact = !error && idle && (config?.shrinkWhenIdle ?? true);
  const style = {
    "--text-scale": (config?.textSize ?? 100) / 100,
    "--bar-opacity": (config?.barOpacity ?? 90) / 100,
  } as CSSProperties;

  return (
    <div className="overlay-root" style={style}>
      <div ref={contentRef} className="overlay-content">
        {!collapsed && (
          <div className="toolbar">
            <button
              className="tool"
              title={recording ? "字幕を止める" : "字幕を始める"}
              aria-label={recording ? "字幕を止める" : "字幕を始める"}
              onClick={toggleRecording}
            >
              {recording ? <StopIcon /> : <RecordIcon />}
            </button>
            <button
              className="tool"
              title="クリックスルー (解除はメニューバーの kotonoha から)"
              aria-label="クリックスルー"
              // Disabled again from the menu bar (the window stops receiving mouse events)
              onClick={() => void setClickThrough(true)}
            >
              <ClickThroughIcon />
            </button>
            <button
              className="tool"
              title="設定"
              aria-label="設定"
              onClick={() => void showSettings()}
            >
              <SettingsIcon />
            </button>
            <button
              className="tool"
              title="縮小"
              aria-label="縮小"
              onClick={() => setCollapsed(true)}
            >
              <MinimizeIcon />
            </button>
            <span className="tool grip" title="ドラッグで移動" data-tauri-drag-region>
              ⠿
            </span>
          </div>
        )}
        {collapsed ? (
          <Chip recordingSince={recordingSince} onExpand={() => setCollapsed(false)} />
        ) : (
          <div className="bar" data-tauri-drag-region>
            {error && <div className="error">{error}</div>}
            {current ? (
              <CaptionBar
                current={current}
                previous={captions[captions.length - 2]}
                translating={config?.direction === "en-ja"}
                showOriginal={config?.showOriginal ?? true}
                compact={compact}
              />
            ) : (
              !error && (
                <div className="hint" data-tauri-drag-region>
                  <span className={`rec-dot ${recording ? "on" : ""}`} />
                  {recording ? "聞いています。話し始めると字幕が出ます" : "字幕は止まっています"}
                </div>
              )
            )}
          </div>
        )}
      </div>
    </div>
  );
}

interface ChipProps {
  recordingSince: number | null;
  onExpand: () => void;
}

function Chip({ recordingSince, onExpand }: ChipProps) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const recording = recordingSince !== null;

  return (
    <div className="chip" data-tauri-drag-region>
      <span className="tool grip" title="ドラッグで移動" data-tauri-drag-region>
        ⠿
      </span>
      <button className="chip-button" title="字幕を表示" onClick={onExpand}>
        <span className={`rec-dot ${recording ? "on" : ""}`} />
        {recording ? formatElapsed(now - recordingSince) : "停止中"}
      </button>
    </div>
  );
}
