/**
 * Several AVIs as one `Av1FrameSource`, in the order given.
 *
 * Each file keeps its own resolution and frame rate: its frames carry their own
 * size and duration, and its first frame is flagged `segmentStart` so the
 * encoder starts a GOP (and reconfigures) there. Timestamps accumulate across
 * files. The track size is the largest file's. Audio is one stream, so every
 * file must have the same layout (or none): the files are decoded one at a
 * time, only the current one held in memory.
 */
import { av1KeyframeEvery, type Av1Frame, type Av1FrameSource } from "./av1-encode";

/** What `probe_avi_details` reports about one file. */
export interface Av1ConcatMeta {
  width: number;
  height: number;
  fpsNum: number;
  fpsDen: number;
  frameCount: number;
  hasAudio: boolean;
  audioSampleRate: number;
  audioChannels: number;
}

export class ConcatAviSource implements Av1FrameSource {
  readonly width: number;
  readonly height: number;
  readonly fpsNum: number;
  readonly fpsDen: number;
  readonly hasAudio: boolean;
  readonly audioSampleRate: number;
  readonly audioChannels: number;

  private file = -1;
  private current: Av1FrameSource | null = null;
  private fileStartUs = 0;
  private fileFirstFrame = true;
  private index = 0;

  /** `open(i)` makes file `i`'s source; it is called once per file, in order. */
  constructor(
    private readonly metas: Av1ConcatMeta[],
    private readonly open: (index: number) => Av1FrameSource,
  ) {
    if (metas.length === 0) throw new Error("no AVI files to encode");
    const first = metas[0];
    metas.forEach((m, i) => {
      if (m.hasAudio !== first.hasAudio) {
        throw new Error(`file ${i + 1}: some files have audio and some do not; every file must match`);
      }
      if (m.hasAudio && (m.audioSampleRate !== first.audioSampleRate || m.audioChannels !== first.audioChannels)) {
        throw new Error(`file ${i + 1}: audio sample rate/channels differ from file 1; every file must match`);
      }
    });
    this.width = Math.max(...metas.map((m) => m.width));
    this.height = Math.max(...metas.map((m) => m.height));
    this.fpsNum = first.fpsNum;
    this.fpsDen = first.fpsDen;
    this.hasAudio = first.hasAudio;
    this.audioSampleRate = first.audioSampleRate;
    this.audioChannels = first.audioChannels;
  }

  nextFrame(): Av1Frame | null {
    for (;;) {
      if (!this.current) {
        if (this.file + 1 >= this.metas.length) return null;
        this.file++;
        this.current = this.open(this.file);
        this.fileFirstFrame = true;
      }
      const frame = this.current.nextFrame();
      if (!frame) {
        const meta = this.metas[this.file];
        // The next file starts where this one's video ends.
        this.fileStartUs += (this.fileFrames * 1e6 * meta.fpsDen) / meta.fpsNum;
        this.current.free?.();
        this.current = null;
        this.fileFrames = 0;
        continue;
      }
      const meta = this.metas[this.file];
      const out: Av1Frame = {
        ...frame,
        ptsUs: Math.round(this.fileStartUs + frame.ptsUs),
        index: this.index++,
        // A source that put its frames on an integer scale reports the coded
        // size itself; the probe's size is only the fallback.
        width: frame.width ?? meta.width,
        height: frame.height ?? meta.height,
        durationUs: Math.round((1e6 * meta.fpsDen) / meta.fpsNum),
        segmentStart: this.fileFirstFrame,
      };
      this.fileFirstFrame = false;
      this.fileFrames++;
      return out;
    }
  }

  /** Frames returned from the current file. */
  private fileFrames = 0;

  free(): void {
    this.current?.free?.();
    this.current = null;
  }
}

/**
 * The rendition's keyframe count for several files: a GOP never spans two
 * files, and each file's interval comes from its own frame duration, exactly
 * as `encodeAv1Mkv` derives it from the frames this source emits.
 */
export function concatGopCount(metas: Av1ConcatMeta[], keyframeIntervalSecs?: number): number {
  return metas.reduce((total, m) => {
    const durationUs = Math.round((1e6 * m.fpsDen) / m.fpsNum);
    return total + Math.ceil(m.frameCount / av1KeyframeEvery(1e6, durationUs, keyframeIntervalSecs));
  }, 0);
}
