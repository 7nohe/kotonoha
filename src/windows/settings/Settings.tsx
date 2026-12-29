import { useEffect, useRef, useState, type ComponentType } from "react";
import { getConfig, isOnboardingNeeded, setConfig } from "../../lib/ipc";
import type { Config } from "../../lib/types";
import Onboarding from "./Onboarding";
import { CaptionPane, GeneralPane, MinutesPane, ModelPane, type PaneProps } from "./panes";
import "./settings.css";

const PANES: [string, ComponentType<PaneProps>][] = [
  ["一般", GeneralPane],
  ["字幕", CaptionPane],
  ["モデル", ModelPane],
  ["議事録", MinutesPane],
];

export default function Settings() {
  const [config, setConfigState] = useState<Config | null>(null);
  const [onboarding, setOnboarding] = useState<boolean | null>(null);
  const [selected, setSelected] = useState(0);
  const saving = useRef<Promise<void>>(Promise.resolve());

  useEffect(() => {
    void isOnboardingNeeded().then(setOnboarding);
    void getConfig().then(setConfigState);
  }, []);

  if (onboarding) {
    return (
      <div className="settings-root">
        <Onboarding onComplete={() => setOnboarding(false)} />
      </div>
    );
  }

  if (!config) return <div className="settings-root" />;

  const update = (patch: Partial<Config>) => {
    const next = { ...config, ...patch };
    setConfigState(next);
    // One at a time: a dragged slider sends many, and the last one has to win
    saving.current = saving.current.then(() => setConfig(next)).catch(() => {});
  };

  const [, Pane] = PANES[selected];

  return (
    <div className="settings-root">
      <div className="tabs" role="tablist">
        {PANES.map(([title], i) => (
          <button
            key={title}
            className="tab"
            role="tab"
            aria-selected={i === selected}
            onClick={() => setSelected(i)}
          >
            {title}
          </button>
        ))}
      </div>
      <Pane config={config} update={update} />
    </div>
  );
}
