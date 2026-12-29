import type { ReactNode } from "react";

/** A titled block of rows, as in macOS System Settings */
export function Group({ title, note, children }: { title?: string; note?: string; children: ReactNode }) {
  return (
    <section>
      {title && <h2 className="group-title">{title}</h2>}
      <div className="group">{children}</div>
      {note && <p className="note">{note}</p>}
    </section>
  );
}

export function Row({ label, children }: { label: ReactNode; children?: ReactNode }) {
  return (
    <div className="row">
      <span className="row-label">{label}</span>
      {children}
    </div>
  );
}

interface SwitchProps {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}

export function SwitchRow({ label, checked, onChange }: SwitchProps) {
  return (
    <Row label={label}>
      <button
        className="switch"
        role="switch"
        aria-checked={checked}
        aria-label={label}
        onClick={() => onChange(!checked)}
      />
    </Row>
  );
}

interface SliderProps {
  label: string;
  value: number;
  min: number;
  max: number;
  step: number;
  onChange: (value: number) => void;
}

export function SliderRow({ label, value, min, max, step, onChange }: SliderProps) {
  return (
    <Row label={label}>
      <span className="slider">
        <input
          type="range"
          aria-label={label}
          min={min}
          max={max}
          step={step}
          value={value}
          onChange={(e) => onChange(Number(e.target.value))}
        />
        <output>{value}%</output>
      </span>
    </Row>
  );
}

export function ProgressBar({ ratio }: { ratio: number }) {
  return (
    <div className="progress" role="progressbar" aria-valuenow={Math.round(ratio * 100)}>
      <div className="progress-bar" style={{ width: `${ratio * 100}%` }} />
    </div>
  );
}
