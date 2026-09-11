/**
 * Audio tap — measure and capture what the player actually *renders*.
 *
 * Playwright's video recorder is frames-only: it muxes the browser's
 * screencast into WebM and never touches audio, so a recorded run looks
 * identical whether sound played perfectly or not at all. Every audio check in
 * this suite before this one asserted on the decoder's own bookkeeping
 * (`[zm-gop]` prefetch misses, silent-GOP counts) — real signals, but they
 * prove the pipeline believed it produced samples, not that any reached the
 * output.
 *
 * This taps the graph itself, without the app knowing. `AudioNode.connect` is
 * wrapped before any app code runs, so anything wired to `ctx.destination` is
 * also wired to (a) an `AnalyserNode` polled for RMS and (b) a
 * `MediaStreamAudioDestinationNode` feeding a `MediaRecorder`. No app change,
 * works headless, verified identical in Chromium and Firefox.
 */
import type { Page, TestInfo } from "@playwright/test";
import { writeFileSync } from "fs";

/** How often the in-page poller samples RMS. */
export const RMS_INTERVAL_MS = 50;

/** Anything quieter than this counts as silence for gap detection. */
const SILENCE_RMS = 1e-4;

export interface AudioTapResult {
  /** True if the tap ever saw a connection to an AudioDestinationNode. */
  tapped: boolean;
  /** Number of RMS samples collected. */
  samples: number;
  /** Loudest RMS seen — 0 means nothing was ever rendered. */
  peak: number;
  /**
   * Longest consecutive near-silent stretch *between* the first and last
   * audible sample, in ms. Silence before playback starts and after the clip
   * ends is excluded, so this measures dropouts rather than head/tail padding.
   */
  longestGapMs: number;
  /** Captured audio as base64 WebM/Opus, when MediaRecorder was available. */
  audioB64: string | null;
}

/**
 * Install the tap. MUST be called before `page.goto` — it runs as an init
 * script so the wrapper is in place before the app builds its audio graph.
 */
export async function installAudioTap(page: Page): Promise<void> {
  await page.addInitScript(
    ({ intervalMs, silenceRms }: { intervalMs: number; silenceRms: number }) => {
      const tap = {
        rms: [] as number[],
        analyser: null as AnalyserNode | null,
        streamDest: null as MediaStreamAudioDestinationNode | null,
        recorder: null as MediaRecorder | null,
        chunks: [] as Blob[],
        silenceRms,
      };
      (window as unknown as Record<string, unknown>).__audioTap = tap;

      const origConnect = AudioNode.prototype.connect;
      AudioNode.prototype.connect = function (
        this: AudioNode,
        ...args: Parameters<typeof origConnect>
      ): ReturnType<typeof origConnect> {
        const dest = args[0];
        try {
          if (dest instanceof AudioDestinationNode) {
            if (!tap.analyser) {
              const ctx = dest.context;
              const analyser = ctx.createAnalyser();
              analyser.fftSize = 2048;
              tap.analyser = analyser;
              const buf = new Float32Array(analyser.fftSize);
              setInterval(() => {
                analyser.getFloatTimeDomainData(buf);
                let sum = 0;
                for (const v of buf) sum += v * v;
                tap.rms.push(Math.sqrt(sum / buf.length));
              }, intervalMs);

              try {
                const sd = (ctx as AudioContext).createMediaStreamDestination();
                tap.streamDest = sd;
                const rec = new MediaRecorder(sd.stream, {
                  mimeType: "audio/webm;codecs=opus",
                });
                rec.ondataavailable = (e: BlobEvent) => {
                  if (e.data.size > 0) tap.chunks.push(e.data);
                };
                rec.start();
                tap.recorder = rec;
              } catch {
                /* MediaRecorder unavailable — RMS measurement still works. */
              }
            }
            // Tee every destination-bound source into both taps.
            if (tap.analyser) origConnect.call(this, tap.analyser);
            if (tap.streamDest) origConnect.call(this, tap.streamDest);
          }
        } catch {
          /* never let the tap break playback */
        }
        return origConnect.apply(this, args);
      } as typeof origConnect;
    },
    { intervalMs: RMS_INTERVAL_MS, silenceRms: SILENCE_RMS },
  );
}

/** Stop recording and read the tap's measurements out of the page. */
export async function readAudioTap(page: Page): Promise<AudioTapResult> {
  return page.evaluate(async (intervalMs: number): Promise<AudioTapResult> => {
    const tap = (window as unknown as Record<string, unknown>).__audioTap as
      | {
          rms: number[];
          analyser: AnalyserNode | null;
          recorder: MediaRecorder | null;
          chunks: Blob[];
          silenceRms: number;
        }
      | undefined;
    if (!tap) {
      return { tapped: false, samples: 0, peak: 0, longestGapMs: 0, audioB64: null };
    }

    let audioB64: string | null = null;
    if (tap.recorder && tap.recorder.state !== "inactive") {
      const rec = tap.recorder;
      await new Promise<void>((resolve) => {
        rec.onstop = () => resolve();
        rec.stop();
      });
      if (tap.chunks.length > 0) {
        const blob = new Blob(tap.chunks, { type: "audio/webm" });
        audioB64 = await new Promise<string>((resolve) => {
          const fr = new FileReader();
          fr.onloadend = () => resolve(String(fr.result).split(",")[1] ?? "");
          fr.readAsDataURL(blob);
        });
      }
    }

    const rms = tap.rms;
    const peak = rms.length > 0 ? Math.max(...rms) : 0;
    const audible: number[] = [];
    rms.forEach((v, i) => {
      if (v > tap.silenceRms) audible.push(i);
    });
    let longestGapMs = 0;
    if (audible.length > 1) {
      let run = 0;
      for (let i = audible[0]; i <= audible[audible.length - 1]; i++) {
        run = rms[i] > tap.silenceRms ? 0 : run + 1;
        longestGapMs = Math.max(longestGapMs, run * intervalMs);
      }
    }
    return { tapped: tap.analyser !== null, samples: rms.length, peak, longestGapMs, audioB64 };
  }, RMS_INTERVAL_MS);
}

/**
 * Write the captured audio into the test's output dir, beside the video
 * Playwright writes there. `mux-audio.ts` pairs them after the run.
 */
export function saveAudioCapture(result: AudioTapResult, testInfo: TestInfo): string | null {
  if (!result.audioB64) return null;
  const path = testInfo.outputPath("audio.webm");
  writeFileSync(path, Buffer.from(result.audioB64, "base64"));
  return path;
}
