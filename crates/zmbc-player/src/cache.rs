use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
use std::thread;

use zmbc_core::{CompressionType, GopStreamDecoder, PixelFormat, ZmbzDecoder};

/// A single observation of the GOP cache state at a point in time.
/// Used by the stats-for-nerds time-series overlay.
/// Fields are public for the overlay to read; clippy `dead_code` is
/// suppressed because the overlay and snapshot are in separate files.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct GopCacheSnapshot {
    pub(crate) hit_rate: f64,
    pub(crate) prefetching: bool,
    pub(crate) total_hits: u64,
    pub(crate) total_misses: u64,
}

/// Decoded frames a [`GopStream`] may queue ahead of the player.
///
/// D7 (OPUS.md): the cache used to hold two whole decoded GOPs (front +
/// back, up to 2 × 255 × w·h·4 bytes — 4 GiB at 4K 32bpp). A stream holds
/// at most this many frames, plus the one its worker is decoding.
pub(crate) const STREAM_AHEAD_FRAMES: usize = 8;

/// One GOP decoded frame by frame on a worker thread, delivered in order
/// through a bounded channel. Dropping it stops the worker at its next send.
#[derive(Debug)]
pub(crate) struct GopStream {
    rx: Receiver<Result<Vec<u8>, String>>,
    /// Decoded frames the worker holds or has queued (F1 dashboard).
    pub(crate) buffered: Arc<AtomicUsize>,
    /// GOP offset of the frame the next [`Self::next_frame`] returns.
    pub(crate) next: usize,
}

impl GopStream {
    /// Start decoding `g` (sized to its own dims) on a worker thread.
    pub(crate) fn spawn(
        g: &zmbc_core::GopBlock,
        pixel_format: PixelFormat,
        compression: CompressionType,
    ) -> Self {
        let (tx, rx) = sync_channel(STREAM_AHEAD_FRAMES);
        let buffered = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&buffered);
        let (w, h) = (g.gop_width, g.gop_height);
        // the GOP's own pixel format, not the header's.
        let pf = g.pixel_format(pixel_format);
        let n_minus_one = u32::from(g.frame_count).saturating_sub(1);
        let kf = g.video.keyframe_decompressed;
        let declared = g.video.gop_video_uncompressed;
        let payload = g.video.gop_video_payload.clone();
        thread::spawn(move || {
            let mut decoder = ZmbzDecoder::new_with_pixel_format(w, h, pf);
            let body =
                match decoder.decompress_gop(&payload, compression, declared, kf, n_minus_one) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
            let mut stream = GopStreamDecoder::new(&mut decoder, &body, kf, n_minus_one);
            loop {
                let item = match stream.try_next() {
                    Ok(Some(f)) => Ok(f.pixels),
                    Ok(None) => return,
                    Err(e) => Err(e.to_string()),
                };
                let last = item.is_err();
                count.fetch_add(1, Ordering::Relaxed);
                if tx.send(item).is_err() || last {
                    return;
                }
            }
        });
        Self {
            rx,
            buffered,
            next: 0,
        }
    }

    /// The next frame, blocking until the worker has decoded it.
    pub(crate) fn next_frame(&mut self) -> Result<Vec<u8>, String> {
        let item = self
            .rx
            .recv()
            .map_err(|_| "GOP stream ended early".to_string())?;
        self.buffered.fetch_sub(1, Ordering::Relaxed);
        self.next += 1;
        item
    }
}

/// Streams the playing GOP and prefetches the next one, so a GOP boundary
/// swaps in a stream that is already decoding instead of blocking on an
/// inline decode.
///
/// `front_unit` / `back_unit` are `usize::MAX` when the corresponding
/// stream is absent.
#[derive(Debug)]
pub(crate) struct GopCache {
    /// Stream of the currently-playing GOP.
    pub(crate) front: Option<GopStream>,
    /// Unit index of the block `front` decodes. `usize::MAX` = none.
    pub(crate) front_unit: usize,
    /// Prefetch stream of the next GOP, decoding while `front` plays.
    pub(crate) back: Option<GopStream>,
    /// Unit index of the block `back` decodes. `usize::MAX` = none.
    pub(crate) back_unit: usize,
    /// Number of frames served by continuing the front stream.
    pub(crate) hits: u64,
    /// Number of frames that had to (re)start a GOP stream.
    pub(crate) misses: u64,
    /// Ring buffer of recent cache-state snapshots for the stats-for-nerds
    /// time-series overlay. Pushed on every GOP advance or cache
    /// miss/hit event. Bounded to the last 240 samples (~8 s at 30 fps).
    pub(crate) snapshot_history: VecDeque<GopCacheSnapshot>,
}

impl GopCache {
    /// Create an empty, invalidated cache.
    pub(crate) fn new() -> Self {
        Self {
            front: None,
            front_unit: usize::MAX,
            back: None,
            back_unit: usize::MAX,
            hits: 0,
            misses: 0,
            snapshot_history: VecDeque::with_capacity(240),
        }
    }

    /// RGBA of frame `offset` in GOP `unit`.
    ///
    /// Continues the front stream when it has not passed `offset`;
    /// otherwise (re)starts that GOP — taking the prefetched back stream
    /// when it is the one — and prefetches the GOP after it.
    pub(crate) fn frame(
        &mut self,
        unit: usize,
        offset: usize,
        frames: &[zmbc_core::ContainerBlock],
        pixel_format: PixelFormat,
        compression: CompressionType,
    ) -> Result<Vec<u8>, String> {
        let hit = self.front_unit == unit && self.front.as_ref().is_some_and(|s| s.next <= offset);
        if hit {
            self.hits += 1;
        } else {
            self.misses += 1;
            let zmbc_core::ContainerBlock::Gop(g) = frames.get(unit).ok_or("no such GOP")?;
            let prefetched = (self.back_unit == unit).then(|| self.back.take()).flatten();
            self.front =
                Some(prefetched.unwrap_or_else(|| GopStream::spawn(g, pixel_format, compression)));
            self.front_unit = unit;
            self.kick_decode(unit + 1, frames, pixel_format, compression);
        }
        let stream = self.front.as_mut().expect("front stream set above");
        loop {
            let pixels = stream.next_frame();
            if pixels.is_err() {
                self.front = None;
                self.front_unit = usize::MAX;
                return pixels;
            }
            if stream.next > offset {
                return pixels;
            }
        }
    }

    /// Invalidate both streams (their workers stop at their next send).
    /// Called on seek, retreat, and loop-wrap.
    pub(crate) fn invalidate(&mut self) {
        self.front = None;
        self.front_unit = usize::MAX;
        self.back = None;
        self.back_unit = usize::MAX;
        self.snapshot_history.clear();
    }

    /// Record a snapshot of the current cache state for the stats-for-nerds
    /// overlay. Bounded to 240 samples; oldest evicted on overflow.
    pub(crate) fn record_snapshot(&mut self) {
        let snap = GopCacheSnapshot {
            hit_rate: self.hit_rate(),
            prefetching: self.is_prefetching(),
            total_hits: self.hits,
            total_misses: self.misses,
        };
        if self.snapshot_history.len() >= 240 {
            self.snapshot_history.pop_front();
        }
        self.snapshot_history.push_back(snap);
    }

    /// Print cache performance stats to stderr.
    pub(crate) fn log_stats(&self, verbose: bool) {
        if !verbose {
            return;
        }
        let total = self.hits + self.misses;
        if total == 0 {
            return;
        }
        let hit_pct = (self.hits as f64 / total as f64) * 100.0;
        eprintln!(
            "[video] GOP cache stats: hits={} misses={} total={} hit_rate={hit_pct:.1}%",
            self.hits, self.misses, total
        );
    }

    /// Return the snapshot history for the stats-for-nerds overlay.
    pub(crate) fn snapshot_history(&self) -> &VecDeque<GopCacheSnapshot> {
        &self.snapshot_history
    }

    /// Cache hit rate in `0.0..=1.0`. Returns `0.0` when no advance
    /// has been counted yet — this avoids the divide-by-zero the raw
    /// `hits + misses` denominator would yield on a fresh cache.
    /// Exposed for the F1 debug dashboard's "Hit rate" readout (and
    /// useful for downstream cache-tuning tests).
    pub(crate) fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            return 0.0;
        }
        self.hits as f64 / total as f64
    }

    /// Is a prefetch stream for the next GOP open? Read by the F1 debug
    /// dashboard's "Prefetch in flight" readout.
    pub(crate) fn is_prefetching(&self) -> bool {
        self.back.is_some()
    }

    /// Replace the prefetch stream with one decoding the GOP at
    /// `next_unit`. Silently clears it when `next_unit` is out of range.
    pub(crate) fn kick_decode(
        &mut self,
        next_unit: usize,
        frames: &[zmbc_core::ContainerBlock],
        pixel_format: PixelFormat,
        compression: CompressionType,
    ) {
        self.back = None;
        self.back_unit = usize::MAX;
        if let Some(zmbc_core::ContainerBlock::Gop(g)) = frames.get(next_unit) {
            self.back = Some(GopStream::spawn(g, pixel_format, compression));
            self.back_unit = next_unit;
        }
    }
}
