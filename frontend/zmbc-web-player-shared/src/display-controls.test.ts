/**
 * @vitest-environment jsdom
 *
 * DisplayControls — the scale / aspect / CRT wiring shared by the watch page
 * and the simple player. The renderer is a plain stub: only the fields the
 * controls read and write matter here.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  DisplayControls,
  PAR_4_3,
  PAR_SQUARE,
  crtOptionsHtml,
  normalizeCrtChoice,
  pixelAspectFor,
} from "./display-controls";
import type { Renderer } from "./renderer";

function stubRenderer() {
  return {
    scalingMode: "two-pass",
    crtPreset: "off",
    crtDeluxe: null,
    onDeluxeUnavailable: null,
    pixelAspectRatio: 1,
    setPixelAspect: vi.fn(function (this: any, v: number) { this.pixelAspectRatio = v; }),
    resize: vi.fn(),
  } as unknown as Renderer & { setPixelAspect: ReturnType<typeof vi.fn>; resize: ReturnType<typeof vi.fn> };
}

function dom() {
  document.body.innerHTML = `
    <select id="scale"><option value="two-pass"></option><option value="padding"></option><option value="smooth"></option></select>
    <select id="crt">${crtOptionsHtml()}</select>
    <button id="aspect" hidden></button>
    <button id="crt-settings" hidden></button>
    <div id="crt-panel" hidden></div>`;
  const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
  return {
    scaleSelect: $<HTMLSelectElement>("scale"),
    crtSelect: $<HTMLSelectElement>("crt"),
    aspectButton: $<HTMLButtonElement>("aspect"),
    crtSettingsButton: $<HTMLButtonElement>("crt-settings"),
    crtPanel: $<HTMLElement>("crt-panel"),
  };
}

function key(k: string, target: EventTarget = document.body): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { key: k });
  Object.defineProperty(e, "target", { value: target });
  return e;
}

beforeEach(() => {
  localStorage.clear();
});

describe("pixelAspectFor", () => {
  it("stretches rows by 1.2 only for PAR_4_3 in auto mode", () => {
    expect(pixelAspectFor(PAR_4_3, "auto")).toBe(1.2);
    expect(pixelAspectFor(PAR_4_3, "square")).toBe(1);
    expect(pixelAspectFor(PAR_SQUARE, "auto")).toBe(1);
  });
});

describe("normalizeCrtChoice", () => {
  it("accepts tier presets and known Deluxe presets, rejects the rest", () => {
    expect(normalizeCrtChoice("slot-mask")).toBe("slot-mask");
    expect(normalizeCrtChoice("deluxe:crt-36")).toBe("deluxe:crt-36");
    expect(normalizeCrtChoice("deluxe:nope")).toBe("off");
    expect(normalizeCrtChoice("phosphor-rgb")).toBe("off"); // retired id
  });
});

describe("DisplayControls", () => {
  it("applies PAR 4:3 from the header and shows the aspect toggle", () => {
    const r = stubRenderer();
    const el = dom();
    const redraw = vi.fn();
    const c = new DisplayControls({ renderer: r, ...el, crtEnabled: true, redraw });
    c.setVideo(320, 200, PAR_4_3);
    expect(r.setPixelAspect).toHaveBeenLastCalledWith(1.2);
    expect(el.aspectButton.hidden).toBe(false);
    expect(el.aspectButton.textContent).toBe("4:3");

    el.aspectButton.click();
    expect(r.setPixelAspect).toHaveBeenLastCalledWith(1);
    expect(el.aspectButton.textContent).toBe("1:1");
    expect(redraw).toHaveBeenCalled();
  });

  it("gives each mode of a multi-mode file its own pixel aspect", () => {
    const r = stubRenderer();
    const c = new DisplayControls({ renderer: r, ...dom(), crtEnabled: true, redraw: () => {} });
    c.setVideo(320, 200, PAR_4_3);
    // An earlier test may have left the (stored) aspect toggle on "square".
    if ((r.setPixelAspect as any).mock.lastCall[0] === 1) c.toggleAspect();
    const par = (r as any).framePixelAspect as (w: number, h: number) => number;
    expect(par(320, 200)).toBe(1.2); // the header's own size
    expect(par(640, 400)).toBeCloseTo(1.2); // same 4:3 mode, scaled
    expect(par(640, 480)).toBe(1); // already 4:3
    expect(par(640, 350)).toBeCloseTo(1.37, 2); // EGA
    c.setVideo(320, 200, PAR_SQUARE);
    expect(par(640, 400)).toBe(1);
  });

  it("hides the toggle and ignores A for square-pixel content", () => {
    const r = stubRenderer();
    const el = dom();
    const c = new DisplayControls({ renderer: r, ...el, crtEnabled: true, redraw: () => {} });
    c.setVideo(640, 480, PAR_SQUARE);
    expect(el.aspectButton.hidden).toBe(true);
    expect(c.handleKey(key("a"))).toBe(false);
  });

  it("persists the CRT choice across instances (the old presets reset on load)", () => {
    const el = dom();
    const r1 = stubRenderer();
    const c1 = new DisplayControls({ renderer: r1, ...el, crtEnabled: true, redraw: () => {} });
    c1.setCrt("aperture-grille");
    expect(r1.crtPreset).toBe("aperture-grille");
    c1.destroy();

    const r2 = stubRenderer();
    new DisplayControls({ renderer: r2, ...dom(), crtEnabled: true, redraw: () => {} });
    expect(r2.crtPreset).toBe("aperture-grille");
  });

  it("a Deluxe choice sets renderer.crtDeluxe, shows the settings button and fills the panel", () => {
    const r = stubRenderer();
    const el = dom();
    const c = new DisplayControls({ renderer: r, ...el, crtEnabled: true, redraw: () => {} });
    c.setCrt("deluxe:crt-33");
    expect(r.crtDeluxe?.preset).toBe("crt-33");
    expect(r.crtPreset).toBe("off");
    expect(el.crtSettingsButton.hidden).toBe(false);
    el.crtSettingsButton.click();
    expect(el.crtPanel.hidden).toBe(false);
    const slider = el.crtPanel.querySelector<HTMLInputElement>('input[data-crt="destruction"]')!;
    slider.value = "0.9";
    slider.dispatchEvent(new Event("input", { bubbles: true }));
    expect(r.crtDeluxe?.destruction).toBeCloseTo(0.9);

    // Sliders survive a reload of the same preset.
    const r2 = stubRenderer();
    new DisplayControls({ renderer: r2, ...dom(), crtEnabled: true, redraw: () => {} });
    expect(r2.crtDeluxe?.destruction).toBeCloseTo(0.9);
  });

  it("follows the renderer when Deluxe turns out to be unavailable", () => {
    const r = stubRenderer();
    const el = dom();
    const notify = vi.fn();
    const c = new DisplayControls({ renderer: r, ...el, crtEnabled: true, redraw: () => {}, notify });
    c.setCrt("deluxe:crt-26");
    (r as any).crtDeluxe = null;
    r.onDeluxeUnavailable!();
    expect(notify).toHaveBeenCalled();
    expect(el.crtSelect.value).toBe("off");
    expect(el.crtSettingsButton.hidden).toBe(true);
  });

  it("keyboard: S cycles scaling, C cycles CRT, typing in a field is ignored", () => {
    const r = stubRenderer();
    const el = dom();
    const c = new DisplayControls({ renderer: r, ...el, crtEnabled: true, redraw: () => {} });
    c.setVideo(320, 200, PAR_4_3);
    expect(c.handleKey(key("s"))).toBe(true);
    expect(r.scalingMode).toBe("padding");
    expect(r.resize).toHaveBeenCalled();
    expect(c.handleKey(key("C"))).toBe(true);
    expect(r.crtPreset).toBe("scanline");
    const input = document.createElement("input");
    expect(c.handleKey(key("s", input))).toBe(false);
  });

  it("C cycles through the tier into the platform's Deluxe default and back to off", () => {
    const r = stubRenderer();
    const c = new DisplayControls({ renderer: r, ...dom(), crtEnabled: true, redraw: () => {} });
    c.setVideo(320, 256, PAR_SQUARE); // PAL Amiga → 1084S
    c.setCrt("off"); // preferences are cached per module, not per test
    for (let i = 0; i < 6; i++) c.cycleCrt(); // off → 5 tier presets → deluxe
    expect(r.crtDeluxe?.preset).toBe("crt-36");
    c.cycleCrt();
    expect(r.crtDeluxe).toBeNull();
    expect(r.crtPreset).toBe("off");
  });

  it("with the CRT flag off, no CRT is ever applied", () => {
    new DisplayControls({ renderer: stubRenderer(), ...dom(), crtEnabled: true, redraw: () => {} }).setCrt("arcade");
    const r = stubRenderer();
    const c = new DisplayControls({ renderer: r, ...dom(), crtEnabled: false, redraw: () => {} });
    expect(r.crtPreset).toBe("off");
    expect(c.handleKey(key("c"))).toBe(false);
  });
});
