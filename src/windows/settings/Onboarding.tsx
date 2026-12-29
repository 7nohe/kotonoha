import { useEffect, useState } from "react";
import {
  checkPermissions,
  downloadWhisperModel,
  listWhisperModels,
  onDownloadProgress,
  requestMicrophonePermission,
  requestScreenRecordingPermission,
  requestSystemAudioPermission,
  startCapture,
} from "../../lib/ipc";
import type { DownloadProgress, PermissionStatus, WhisperModelInfo } from "../../lib/types";
import { ProgressBar } from "./controls";

const STEPS = 3;

/** One decision per step; the model downloads in the background from step 1 on */
export default function Onboarding({ onComplete }: { onComplete: () => void }) {
  const [step, setStep] = useState(1);
  const [perms, setPerms] = useState<PermissionStatus | null>(null);
  const [models, setModels] = useState<WhisperModelInfo[]>([]);
  const [light, setLight] = useState(false);
  const [progress, setProgress] = useState<DownloadProgress | null>(null);
  const [downloaded, setDownloaded] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The catalog lists the recommended model first, the light one last
  const model = models[light ? models.length - 1 : 0];

  useEffect(() => {
    void listWhisperModels().then(setModels);
    void checkPermissions().then(setPerms);
    // Permissions can be granted in System Settings, so re-check periodically
    const timer = setInterval(() => void checkPermissions().then(setPerms), 2000);
    const unlisten = onDownloadProgress(setProgress);
    return () => {
      clearInterval(timer);
      void unlisten.then((un) => un());
    };
  }, []);

  const download = async () => {
    if (!model) return;
    setError(null);
    try {
      await downloadWhisperModel(model.file);
      setDownloaded(true);
    } catch (e) {
      setError(String(e));
    }
  };

  const begin = () => {
    void download();
    if (!perms?.microphone) void requestMicrophonePermission().catch(() => {});
    setStep(2);
  };

  const allowSystemAudio = () => {
    const request = perms?.needsScreenRecording
      ? requestScreenRecordingPermission
      : requestSystemAudioPermission;
    void request().catch(() => {});
    setStep(3);
  };

  const finish = () => {
    // The overlay reports capture problems itself
    void startCapture().catch(() => {});
    onComplete();
  };

  // The small VAD model downloads first under its own name
  const received = progress && progress.file === model?.file ? progress.downloaded : 0;
  const totalMb = model?.sizeMb ?? 0;
  const receivedMb = Math.min(totalMb, Math.round(received / 1_000_000));

  return (
    <div className="onboarding">
      <Leaf />
      {step === 1 && (
        <>
          <h1>会議の声を、字幕にします</h1>
          <p>
            音声はこの Mac の中だけで処理します。
            <br />
            はじめに、マイクの許可と音声認識の準備をします。
          </p>
          <button className="primary" disabled={!model} onClick={begin}>
            始める
          </button>
          <label className="light-model">
            <input type="checkbox" checked={light} onChange={(e) => setLight(e.target.checked)} />
            軽いモデルにする (精度は下がります)
          </label>
          {model && <p className="note">{model.sizeMb}MB をダウンロードします</p>}
        </>
      )}
      {step === 2 && (
        <>
          <h1>相手の声も字幕にします</h1>
          <p>
            Mac で鳴っている音だけを聞きます。
            <br />
            録音も、データの送信もしません。
          </p>
          <button className="primary" onClick={allowSystemAudio}>
            許可に進む
          </button>
          <p className="note">
            {perms?.needsScreenRecording
              ? "この macOS では「画面収録」の許可を使います。許可したあと、アプリの再起動が必要な場合があります。"
              : "macOS が「システムオーディオ録音」の許可を聞いてきます。"}
          </p>
        </>
      )}
      {step === 3 && (
        <>
          <h1>{downloaded ? "準備ができました" : "あと少しです"}</h1>
          <p>
            字幕は画面の下に出ます。
            <br />
            言語や文字の大きさは、メニューバーの葉のアイコンから変えられます。
          </p>
          <button className="primary" disabled={!downloaded} onClick={finish}>
            字幕を始める
          </button>
        </>
      )}
      <div className="onboarding-foot">
        {step > 1 && !downloaded && (
          <div className="download">
            {error ? (
              <>
                <p className="warn">{error}</p>
                <button className="action" onClick={() => void download()}>
                  もう一度
                </button>
              </>
            ) : (
              <>
                <p>音声認識を準備中</p>
                <ProgressBar ratio={totalMb > 0 ? receivedMb / totalMb : 0} />
                <p className="note">
                  {totalMb}MB のうち {receivedMb}MB
                </p>
              </>
            )}
          </div>
        )}
        <p className="note">
          {step} / {STEPS}
        </p>
      </div>
    </div>
  );
}

/** The leaf of the app icon (design/logo.svg) */
function Leaf() {
  return (
    <svg className="leaf" viewBox="180 190 660 620" aria-hidden="true">
      <path d="M700 244Q816 624 330 744Q214 364 700 244Z" fill="#28a08e" />
      <path
        d="M662 284Q478 470 356 702"
        stroke="#fff"
        strokeWidth="26"
        strokeLinecap="round"
        fill="none"
      />
    </svg>
  );
}
