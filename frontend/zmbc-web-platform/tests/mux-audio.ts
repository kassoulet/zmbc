/**
 * globalTeardown — give the recorded videos their sound back.
 *
 * Playwright writes `video.webm` with no audio track at all (its recorder is
 * frames-only), which made the recordings useless for reviewing playback by
 * ear. `audio-tap.ts` captures the rendered audio into `audio.webm` in the
 * same per-test output dir; this pairs the two into `video-with-audio.webm`.
 *
 * Deliberately best-effort: a missing ffmpeg, or a test that recorded no
 * audio, leaves the originals untouched and never fails the run. The muxed
 * file is additional — `video.webm` is left exactly as Playwright wrote it.
 */
import { execFileSync } from "child_process";
import { existsSync, readdirSync, statSync } from "fs";
import { join } from "path";

const OUTPUT_DIR = "test-results";

function hasFfmpeg(): boolean {
  try {
    execFileSync("ffmpeg", ["-version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

function* testDirs(root: string): Generator<string> {
  if (!existsSync(root)) return;
  for (const entry of readdirSync(root)) {
    const p = join(root, entry);
    if (statSync(p).isDirectory()) yield p;
  }
}

export default function muxAudio(): void {
  if (!hasFfmpeg()) {
    console.log("[mux-audio] ffmpeg not found — leaving videos silent");
    return;
  }
  let muxed = 0;
  for (const dir of testDirs(OUTPUT_DIR)) {
    const video = join(dir, "video.webm");
    const audio = join(dir, "audio.webm");
    if (!existsSync(video) || !existsSync(audio)) continue;
    const out = join(dir, "video-with-audio.webm");
    try {
      execFileSync(
        "ffmpeg",
        ["-y", "-loglevel", "error", "-i", video, "-i", audio,
         "-c:v", "copy", "-c:a", "copy", "-shortest", out],
        { stdio: "ignore" },
      );
      muxed++;
    } catch {
      /* one failed mux must not fail the suite */
    }
  }
  if (muxed > 0) console.log(`[mux-audio] wrote ${muxed} video-with-audio.webm file(s)`);
}
