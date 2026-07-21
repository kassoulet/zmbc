use std::collections::VecDeque;
use std::thread;

use zmbc_core::{CompressionType, PixelFormat, ZmbzDecoder};

/// A single observation of the GOP cache state at a point in time.
/// Used by the stats-for-nerds time-series overlay.
/// Fields are public for the overlay to read; clippy `dead_code` is
/// suppressed because the overlay and snapshot are in separate files.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct GopCacheSnapshot {
    pub(crate) hit_rate: f64,
    pub(crate) front_frames: usize,
    pub(crate) back_frames: usize,
    pub(crate) prefetching: bool,
    pub(crate) total_hits: u64,
    pub(crate) total_misses: u64,
}

/// Manages the double-buffered GOP decode cache for smooth playback.
///
/// The front buffer serves the currently-playing GOP; the back buffer is
/// pre-decoded by a background thread for the next GOP, enabling
/// non-blocking GOP boundary transitions (swap instead of inline decode).
///
/// # Invariants
///
/// * `front_unit` and `back_unit` are `usize::MAX` when the corresponding
///   buffer is invalid (empty). No decoded frame data can have index
///   `usize::MAX`, so the sentinel is unambiguous.
/// * `prefetch_handle` is `Some` while a background decode is in flight,
///   `None` otherwise. The handle is consumed (joined or dropped) before
///   a new decode is kicked, so at most one background decode runs at a time.
#[derive(Debug)]
pub(crate) struct GopCache {
    /// Front buffer: decoded RGBA pixel buffers for the currently-playing GOP.
    pub(crate) front: Vec<Vec<u8>>,
    /// Unit index of the block whose decoded frames are in the front buffer.
    /// `usize::MAX` means the cache is invalid.
    pub(crate) front_unit: usize,
    /// Back buffer: pre-decoded pixel buffers for the next GOP, filled by
    /// a background thread while the front buffer plays.
    pub(crate) back: Vec<Vec<u8>>,
    /// Unit index of the block whose decoded frames are in the back buffer.
    /// `usize::MAX` means no back buffer is ready.
    pub(crate) back_unit: usize,
    /// Handle for the background thread decoding the next GOP into the
    /// back buffer. `None` when no decode is in flight or the decode
    /// has already been consumed.
    pub(crate) prefetch_handle: Option<thread::JoinHandle<Option<Vec<Vec<u8>>>>>,
    /// Number of advances satisfied by the GOP cache (cache hits).
    pub(crate) hits: u64,
    /// Number of advances that required a full GOP decode (cache misses).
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
            front: Vec::new(),
            front_unit: usize::MAX,
            back: Vec::new(),
            back_unit: usize::MAX,
            prefetch_handle: None,
            hits: 0,
            misses: 0,
            snapshot_history: VecDeque::with_capacity(240),
        }
    }

    /// Check if the background decode has completed and move its result
    /// into the back buffer. Called by `advance()` before checking for a
    /// swap, so the back buffer is as fresh as possible when the GOP
    /// boundary arrives.
    pub(crate) fn poll_background_decode(&mut self) {
        let Some(handle) = self.prefetch_handle.take() else {
            return;
        };
        if !handle.is_finished() {
            // Not done yet — put the handle back for the next poll cycle.
            self.prefetch_handle = Some(handle);
            return;
        }
        // Thread finished — collect result into back buffer.
        if let Ok(Some(pixels)) = handle.join() {
            self.back = pixels;
            self.back_unit = self.front_unit.wrapping_add(1);
        }
        // If thread returned None (decode error) or join failed,
        // back buffer stays empty and the next cache miss will
        // inline-decode.
    }

    /// Invalidate both front and back caches and cancel any in-flight
    /// background decode. Called on seek, retreat, and loop-wrap.
    pub(crate) fn invalidate(&mut self) {
        self.front.clear();
        self.front_unit = usize::MAX;
        self.back.clear();
        self.back_unit = usize::MAX;
        self.snapshot_history.clear();
        // Drop the handle; the thread will finish but its result is discarded.
        self.prefetch_handle = self.prefetch_handle.take();
    }

    /// Record a snapshot of the current cache state for the stats-for-nerds
    /// overlay. Bounded to 240 samples; oldest evicted on overflow.
    pub(crate) fn record_snapshot(&mut self) {
        let snap = GopCacheSnapshot {
            hit_rate: self.hit_rate(),
            front_frames: self.front.len(),
            back_frames: self.back.len(),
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

    /// Is a background decode currently in flight (spawned by
    /// `kick_decode` and not yet collected by `poll_background_decode`)?
    /// The F1 debug dashboard's "Prefetch in flight" readout maps this
    /// to a YES/no label so the user can see when the double buffer
    /// is being filled.
    ///
    /// **Race-window caveat (read-only):** `JoinHandle::is_finished()`
    /// is sampled without holding the handle, so this can return
    /// `true` for one render cycle after the thread has actually
    /// finished but before the next `poll_background_decode` collects
    /// the result. Acceptable for a read-only debug overlay; not
    /// authoritative — the next `poll_background_decode` is the
    /// single source of truth for swap/collect timing.
    pub(crate) fn is_prefetching(&self) -> bool {
        self.prefetch_handle
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    /// Cancel any stale in-flight decode, clear the back buffer, then
    /// spawn a background thread to decode the GOP at `next_unit` into
    /// pixel buffers. The `JoinHandle` is stored internally; call
    /// `poll_background_decode()` to collect the result.
    ///
    /// Only GOP blocks are prefetched — `Frame` blocks are cheap enough
    /// to decode inline. Silently returns when `next_unit` is out of
    /// range or the block at that unit is not a `GopBlock`.
    pub(crate) fn kick_decode(
        &mut self,
        next_unit: usize,
        frames: &[zmbc_core::ContainerBlock],
        gop_width: u16,
        gop_height: u16,
        pixel_format: PixelFormat,
        compression: CompressionType,
    ) {
        // Cancel any stale in-flight decode — we're moving to a new unit.
        self.prefetch_handle = self.prefetch_handle.take();
        self.back.clear();
        self.back_unit = usize::MAX;

        if next_unit >= frames.len() {
            return;
        }
        // Only prefetch GOP blocks — Frame blocks are cheap to decode inline.
        let zmbc_core::ContainerBlock::Gop(g) = &frames[next_unit] else {
            return;
        };
        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
        let payload = g.video.gop_video_payload.clone();
        let uncompressed = g.video.gop_video_uncompressed;
        let keyframe_decompressed = g.video.keyframe_decompressed;
        let handle = thread::spawn(move || -> Option<Vec<Vec<u8>>> {
            let mut decoder =
                ZmbzDecoder::new_with_pixel_format(gop_width, gop_height, pixel_format);
            let result = decoder.decode_gop_atomic(
                &payload,
                compression,
                uncompressed,
                keyframe_decompressed,
                n_minus_one,
            );
            match result {
                Ok(frames) => {
                    let pixels: Vec<Vec<u8>> = frames.into_iter().map(|f| f.pixels).collect();
                    Some(pixels)
                }
                Err(_) => None,
            }
        });
        self.prefetch_handle = Some(handle);
    }
}
