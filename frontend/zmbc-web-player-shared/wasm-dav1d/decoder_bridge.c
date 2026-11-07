/*
 * Thin JS-facing wrapper around dav1d for the browser: AV1 4:4:4 in (8, 10 or
 * 12-bit), raw Y/U/V plane pointers into the wasm heap out (zero-copy).
 *
 * Call order: init_decoder → [input_buffer, (write chunk), decode_packet,
 * get_frame (until 0), frame_info, (read planes), free_frame]* → destroy_decoder.
 * The planes stay valid until free_frame (or the next get_frame). Growing the
 * wasm heap detaches JS views, so JS builds its views per frame, after the call.
 */
#include <emscripten.h>
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "dav1d/dav1d.h"

/* Layout read from JS via HEAPU32 (9 words) + HEAPF64 at byte 40. */
typedef struct {
  uint32_t width;
  uint32_t height;
  uint32_t stride_y;  /* bytes, as dav1d reports it */
  uint32_t stride_uv; /* bytes; U and V share it */
  uint32_t ptr_y;
  uint32_t ptr_u;
  uint32_t ptr_v;
  uint32_t layout; /* Dav1dPixelLayout: 0 = I400, 1 = I420, 2 = I422, 3 = I444 */
  uint32_t bpc;    /* bits per component: 8, 10 or 12 */
  double pts;      /* the timestamp passed to decode_packet */
} FrameInfo;

enum {
  FRAME_NONE = 0,
  FRAME_READY = 1,
  ERR_UNSUPPORTED = -1000, /* not 4:4:4, or an unsupported bit depth */
  ERR_BUSY = -1001,        /* a frame is still pending: drain with get_frame */
};

static Dav1dContext *ctx;
static Dav1dPicture pic; /* the picture handed to JS, until free_frame */
static int have_pic;
static Dav1dPicture pending; /* decoded while send_data wanted a drain */
static int have_pending;
static FrameInfo info;
static uint8_t *in_buf;
static size_t in_cap;

EMSCRIPTEN_KEEPALIVE int init_decoder(int threads) {
  if (ctx) return 0;
  Dav1dSettings s;
  dav1d_default_settings(&s);
#ifdef __EMSCRIPTEN_PTHREADS__
  s.n_threads = threads > 0 ? threads : 1;
#else
  (void)threads; /* single-threaded build: workers need SharedArrayBuffer */
  s.n_threads = 1;
#endif
  s.max_frame_delay = 1; /* low latency: a frame out per packet in */
  s.all_layers = 0;
  s.logger.callback = NULL;
  return dav1d_open(&ctx, &s);
}

/* Scratch buffer JS writes the next chunk into; grows, never shrinks. */
EMSCRIPTEN_KEEPALIVE uint8_t *input_buffer(size_t size) {
  if (size > in_cap) {
    uint8_t *p = realloc(in_buf, size);
    if (!p) return NULL;
    in_buf = p;
    in_cap = size;
  }
  return in_buf;
}

/* Feed one temporal unit. 0 = accepted; negative = dav1d errno / ERR_*. */
EMSCRIPTEN_KEEPALIVE int decode_packet(const uint8_t *data, size_t size, double pts) {
  if (!ctx) return DAV1D_ERR(EINVAL);
  Dav1dData d;
  uint8_t *buf = dav1d_data_create(&d, size);
  if (!buf) return DAV1D_ERR(ENOMEM);
  memcpy(buf, data, size);
  d.m.timestamp = (int64_t)pts;
  while (d.sz > 0) {
    int r = dav1d_send_data(ctx, &d);
    if (r == 0) break;
    if (r != DAV1D_ERR(EAGAIN)) {
      dav1d_data_unref(&d);
      return r;
    }
    /* Input is blocked on output: park one picture, then retry. */
    if (have_pending) {
      dav1d_data_unref(&d);
      return ERR_BUSY;
    }
    r = dav1d_get_picture(ctx, &pending);
    if (r == 0) have_pending = 1;
    else if (r != DAV1D_ERR(EAGAIN)) {
      dav1d_data_unref(&d);
      return r;
    }
  }
  return 0;
}

/* 1 = a frame is ready (see frame_info), 0 = need more data, <0 = error. */
EMSCRIPTEN_KEEPALIVE int get_frame(void) {
  if (!ctx) return DAV1D_ERR(EINVAL);
  if (have_pic) {
    dav1d_picture_unref(&pic);
    have_pic = 0;
  }
  if (have_pending) {
    pic = pending;
    have_pending = 0;
  } else {
    int r = dav1d_get_picture(ctx, &pic);
    if (r == DAV1D_ERR(EAGAIN)) return FRAME_NONE;
    if (r != 0) return r;
  }
  have_pic = 1;
  if (
    pic.p.layout != DAV1D_PIXEL_LAYOUT_I444 ||
    (pic.p.bpc != 8 && pic.p.bpc != 10 && pic.p.bpc != 12)
  ) {
    dav1d_picture_unref(&pic);
    have_pic = 0;
    return ERR_UNSUPPORTED;
  }
  info.width = (uint32_t)pic.p.w;
  info.height = (uint32_t)pic.p.h;
  info.stride_y = (uint32_t)pic.stride[0];
  info.stride_uv = (uint32_t)pic.stride[1];
  info.ptr_y = (uint32_t)(uintptr_t)pic.data[0];
  info.ptr_u = (uint32_t)(uintptr_t)pic.data[1];
  info.ptr_v = (uint32_t)(uintptr_t)pic.data[2];
  info.layout = (uint32_t)pic.p.layout;
  info.bpc = (uint32_t)pic.p.bpc;
  info.pts = (double)pic.m.timestamp;
  return FRAME_READY;
}

EMSCRIPTEN_KEEPALIVE const FrameInfo *frame_info(void) { return &info; }

EMSCRIPTEN_KEEPALIVE void free_frame(void) {
  if (have_pic) {
    dav1d_picture_unref(&pic);
    have_pic = 0;
  }
}

/* Drop queued state (seek): the next packet must be a keyframe. */
EMSCRIPTEN_KEEPALIVE void flush_decoder(void) {
  free_frame();
  if (have_pending) {
    dav1d_picture_unref(&pending);
    have_pending = 0;
  }
  if (ctx) dav1d_flush(ctx);
}

EMSCRIPTEN_KEEPALIVE void destroy_decoder(void) {
  flush_decoder();
  if (ctx) dav1d_close(&ctx);
  free(in_buf);
  in_buf = NULL;
  in_cap = 0;
}
