/**
 * Display controls shared by the watch page and the simple player: scaling
 * mode, pixel aspect (4:3 / square), CRT choice (tier preset or Deluxe) and
 * the Deluxe sliders — wiring, persistence and keyboard shortcuts in one
 * place so the two views cannot drift.
 *
 * The CRT `<select>` value is `off`, a CRT-tier preset id, or
 * `deluxe:<preset id>`; the same string is what `user-preferences` stores.
 */

import type { Renderer } from "./renderer";
import {
  CRT_PRESETS,
  CRTPreset,
  SCALING_MODES,
  ScalingMode,
  crtPresetLabel,
  scalingModeLabel,
} from "./shaders";
import {
  CRT_DELUXE_PRESETS,
  CrtDeluxeSettings,
  defaultDeluxePresetFor,
  deluxeDefaults,
  findDeluxePreset,
} from "./crt-deluxe";
import {
  getPlayerAspect,
  getPlayerCrt,
  getPlayerCrtDeluxe,
  getPlayerScaling,
  savePlayerAspect,
  savePlayerCrt,
  savePlayerCrtDeluxe,
  savePlayerScaling,
} from "./user-preferences";

/** Header `display_aspect_ratio` byte → displayed pixel height / width. */
export const PAR_SQUARE = 0x00;
export const PAR_4_3 = 0x01;
export function pixelAspectFor(parByte: number, mode: "auto" | "square"): number {
  return mode === "auto" && parByte === PAR_4_3 ? 1.2 : 1;
}

const DELUXE_PREFIX = "deluxe:";

/** `<option>`s for the scaling `<select>`. */
export function scaleOptionsHtml(): string {
  return SCALING_MODES.map((m) => `<option value="${m}">${scalingModeLabel(m)}</option>`).join("");
}

/** `<option>`s for the CRT `<select>`: Off, then the two tiers as groups. */
export function crtOptionsHtml(): string {
  const tier = CRT_PRESETS.filter((p) => p !== "off")
    .map((p) => `<option value="${p}">${crtPresetLabel(p)}</option>`)
    .join("");
  const deluxe = CRT_DELUXE_PRESETS
    .map((p) => `<option value="${DELUXE_PREFIX}${p.id}">${p.name}</option>`)
    .join("");
  return `<option value="off">${crtPresetLabel("off")}</option>` +
    `<optgroup label="CRT">${tier}</optgroup>` +
    `<optgroup label="CRT Deluxe">${deluxe}</optgroup>`;
}

/** Markup for the Deluxe slider panel (hidden until a Deluxe preset is on).
 *  Sliders are addressed by `data-crt` inside the panel — no global ids. */
export function crtPanelHtml(): string {
  const slider = (key: string, label: string, title: string) =>
    `<label class="crt-slider" title="${title}"><span>${label}</span>` +
    `<input type="range" data-crt="${key}" min="0" max="1" step="0.05"></label>`;
  return slider("details", "Details", "How much fine CRT structure is emulated (mask, bloom, convergence)") +
    slider("destruction", "Wear", "Age and signal degradation (noise, flicker, drift, ghosting)") +
    slider("curvature", "Curvature", "Barrel distortion of the glass");
}

/** Normalise a stored / selected CRT value; unknown → "off". */
export function normalizeCrtChoice(v: string): string {
  if (v.startsWith(DELUXE_PREFIX)) {
    return findDeluxePreset(v.slice(DELUXE_PREFIX.length)) ? v : "off";
  }
  return (CRT_PRESETS as readonly string[]).includes(v) ? v : "off";
}

/** Next value in `list` after `v` (wrapping). */
function cycle<T>(list: readonly T[], v: T): T {
  const i = list.indexOf(v);
  return list[(i + 1) % list.length];
}

export interface DisplayControlsOptions {
  renderer: Renderer;
  scaleSelect?: HTMLSelectElement | null;
  crtSelect?: HTMLSelectElement | null;
  /** Toggles "4:3" / "Square"; hidden for square-pixel content. */
  aspectButton?: HTMLButtonElement | null;
  /** Opens [`DisplayControlsOptions.crtPanel`]; shown only for Deluxe. */
  crtSettingsButton?: HTMLButtonElement | null;
  /** Container filled with [`crtPanelHtml`]. */
  crtPanel?: HTMLElement | null;
  /** CRT feature flag (`isCrtEnabled()`); off → CRT never applied. */
  crtEnabled: boolean;
  /** Redraw the current frame after a change. */
  redraw: () => void;
  /** User-visible notice (Deluxe unavailable). */
  notify?: (msg: string) => void;
}

export class DisplayControls {
  private readonly o: DisplayControlsOptions;
  private crtChoice: string;
  private aspectMode: "auto" | "square";
  private parByte = PAR_SQUARE;
  private videoW = 0;
  private videoH = 0;
  private readonly cleanups: (() => void)[] = [];

  constructor(o: DisplayControlsOptions) {
    this.o = o;
    const r = o.renderer;
    r.scalingMode = getPlayerScaling() as ScalingMode;
    this.aspectMode = getPlayerAspect();
    this.crtChoice = o.crtEnabled ? normalizeCrtChoice(getPlayerCrt()) : "off";
    r.onDeluxeUnavailable = () => {
      o.notify?.("CRT Deluxe is not supported by this GPU — using the CRT tier instead.");
      this._syncUi();
    };

    this.listen(o.scaleSelect, "change", () => this.setScaling(o.scaleSelect!.value as ScalingMode));
    this.listen(o.crtSelect, "change", () => this.setCrt(o.crtSelect!.value));
    this.listen(o.aspectButton, "click", () => this.toggleAspect());
    this.listen(o.crtSettingsButton, "click", () => {
      if (o.crtPanel) o.crtPanel.hidden = !o.crtPanel.hidden;
    });
    if (o.crtPanel) {
      o.crtPanel.innerHTML = crtPanelHtml();
      o.crtPanel.hidden = true;
      this.listen(o.crtPanel, "input", (e) => {
        const t = e.target as HTMLInputElement;
        const key = t.dataset?.crt as keyof Omit<CrtDeluxeSettings, "preset"> | undefined;
        const d = r.crtDeluxe;
        if (!key || !d) return;
        d[key] = parseFloat(t.value);
        savePlayerCrtDeluxe({ details: d.details, destruction: d.destruction, curvature: d.curvature });
        o.redraw();
      });
    }
    this._apply();
    this._syncUi();
  }

  /** Call when a file is loaded (header known): applies the pixel aspect
   *  and remembers the size for the platform-default Deluxe preset. */
  setVideo(width: number, height: number, parByte: number): void {
    this.videoW = width;
    this.videoH = height;
    this.parByte = parByte;
    this.o.renderer.setPixelAspect(pixelAspectFor(parByte, this.aspectMode));
    // A frame of another size (multi-mode file) gets its own pixel aspect: a
    // 4:3-flagged file shows every mode at a 4:3 picture (320×200 → 1.2,
    // 640×480 → 1.0), the header's own size keeps the header's aspect.
    this.o.renderer.framePixelAspect = (w, h) => {
      if (w === width && h === height) return pixelAspectFor(this.parByte, this.aspectMode);
      return this.aspectMode === "auto" && this.parByte === PAR_4_3
        ? Math.min(1.5, Math.max(1, (0.75 * w) / h))
        : 1;
    };
    this._syncUi();
  }

  setScaling(mode: ScalingMode): void {
    if (!SCALING_MODES.includes(mode)) return;
    const r = this.o.renderer;
    if (mode !== r.scalingMode) {
      r.scalingMode = mode;
      savePlayerScaling(mode);
      r.resize();
    }
    this._syncUi();
    this.o.redraw();
  }

  setCrt(value: string): void {
    if (!this.o.crtEnabled) return;
    this.crtChoice = normalizeCrtChoice(value);
    savePlayerCrt(this.crtChoice);
    // A different Deluxe preset reseeds the sliders from its own levels.
    if (this.crtChoice.startsWith(DELUXE_PREFIX)) savePlayerCrtDeluxe(null);
    this._apply();
    this._syncUi();
    this.o.redraw();
  }

  toggleAspect(): void {
    if (this.parByte !== PAR_4_3) return; // square content: nothing to toggle
    this.aspectMode = this.aspectMode === "auto" ? "square" : "auto";
    savePlayerAspect(this.aspectMode);
    this.o.renderer.setPixelAspect(pixelAspectFor(this.parByte, this.aspectMode));
    this._syncUi();
    this.o.redraw();
  }

  cycleScaling(): void {
    this.setScaling(cycle(SCALING_MODES, this.o.renderer.scalingMode));
  }

  /** C: Off → CRT-tier presets → the platform's default Deluxe preset → Off
   *  (all nine Deluxe presets stay in the menu; cycling through them all
   *  from the keyboard would bury the tier). */
  cycleCrt(): void {
    const deluxe = DELUXE_PREFIX + defaultDeluxePresetFor(this.videoW, this.videoH);
    const order: string[] = [...CRT_PRESETS, deluxe];
    const cur = this.crtChoice.startsWith(DELUXE_PREFIX) ? deluxe : this.crtChoice;
    this.setCrt(cycle(order, cur));
  }

  /** Keyboard shortcuts: C (CRT), A (aspect), S (scaling). Returns true
   *  when the key was handled. Ignores typing in form fields and chords. */
  handleKey(e: KeyboardEvent): boolean {
    if (e.ctrlKey || e.metaKey || e.altKey) return false;
    const t = e.target as HTMLElement | null;
    if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return false;
    switch (e.key.toLowerCase()) {
      case "c": if (!this.o.crtEnabled) return false; this.cycleCrt(); return true;
      case "a": if (this.parByte !== PAR_4_3) return false; this.toggleAspect(); return true;
      case "s": this.cycleScaling(); return true;
      default: return false;
    }
  }

  /** Current state for the perf console / details overlay. */
  describe(): string {
    const r = this.o.renderer;
    const crt = r.crtDeluxe
      ? `CRT Deluxe ${r.crtDeluxe.preset} (det ${r.crtDeluxe.details.toFixed(2)}, wear ${r.crtDeluxe.destruction.toFixed(2)}, curv ${r.crtDeluxe.curvature.toFixed(2)})`
      : r.crtPreset !== "off" ? `CRT ${r.crtPreset}` : "no CRT";
    return `${r.scalingMode} · PAR ${r.pixelAspectRatio === 1 ? "1:1" : "5:6 (4:3)"} · ${crt}`;
  }

  destroy(): void {
    for (const c of this.cleanups) c();
    this.cleanups.length = 0;
    this.o.renderer.onDeluxeUnavailable = null;
  }

  /** Push the CRT choice into the renderer. */
  private _apply(): void {
    const r = this.o.renderer;
    if (this.crtChoice.startsWith(DELUXE_PREFIX)) {
      const id = this.crtChoice.slice(DELUXE_PREFIX.length);
      const saved = getPlayerCrtDeluxe();
      r.crtDeluxe = { ...deluxeDefaults(id), ...(saved ?? {}) };
      r.crtPreset = "off";
    } else {
      r.crtDeluxe = null;
      r.crtPreset = this.crtChoice as CRTPreset;
    }
  }

  /** Reflect renderer state in the controls. */
  private _syncUi(): void {
    const o = this.o;
    const r = o.renderer;
    // The renderer may have dropped Deluxe (GPU fallback) — follow it.
    if (this.crtChoice.startsWith(DELUXE_PREFIX) && !r.crtDeluxe) {
      this.crtChoice = "off";
      savePlayerCrt("off");
    }
    if (o.scaleSelect) o.scaleSelect.value = r.scalingMode;
    if (o.crtSelect) o.crtSelect.value = this.crtChoice;
    if (o.aspectButton) {
      o.aspectButton.hidden = this.parByte !== PAR_4_3;
      o.aspectButton.textContent = this.aspectMode === "auto" ? "4:3" : "1:1";
      o.aspectButton.title = this.aspectMode === "auto"
        ? "Pixel aspect: 4:3 as displayed on the original monitor (A) — click for square pixels"
        : "Pixel aspect: square stored pixels (A) — click for 4:3";
    }
    const deluxe = r.crtDeluxe;
    if (o.crtSettingsButton) o.crtSettingsButton.hidden = !deluxe;
    if (o.crtPanel) {
      if (!deluxe) o.crtPanel.hidden = true;
      for (const input of o.crtPanel.querySelectorAll<HTMLInputElement>("input[data-crt]")) {
        const key = input.dataset.crt as "details" | "destruction" | "curvature";
        if (deluxe) input.value = String(deluxe[key]);
      }
    }
  }

  private listen(
    el: EventTarget | null | undefined,
    type: string,
    fn: (e: Event) => void,
  ): void {
    if (!el) return;
    el.addEventListener(type, fn);
    this.cleanups.push(() => el.removeEventListener(type, fn));
  }
}
