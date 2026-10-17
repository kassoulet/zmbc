/**
 * The AV1 codec string for a Matroska track — what `VideoDecoder.configure`
 * needs before it will decode a single frame.
 *
 * WebCodecs takes a `codec` string (`av01.0.05M.08`), not a bitstream, and for
 * AV1 that string carries the *profile*, *level+tier* and *bit depth* of the
 * stream. Guessing it is not an option: a level below the stream's is a
 * configuration the decoder may refuse or mis-time, and the platform plays
 * whatever a user uploaded. So the parameters are read from the file, in two
 * places, in this order:
 *
 * 1. **`CodecPrivate`** — many muxers (ffmpeg + libsvtav1 among them, verified
 *    on the committed fixtures) write an ISOBMFF `AV1CodecConfigurationRecord`
 *    (`av1C`) into the track, whose first four bytes *are* those parameters.
 * 2. **The in-band sequence header OBU** — AV1 is self-describing and every
 *    random-access point carries a `SEQ_HEADER`; some muxers write no
 *    `CodecPrivate` at all. That path parses the OBU and the beginning of the
 *    sequence header per the AV1 spec, down to the bit depth.
 *
 * Both paths are covered by tests: the committed fixture exercises (1) and the
 * sequence header inside its first keyframe exercises (2), so a change to one
 * that disagrees with the other is caught rather than shipped.
 *
 * The sequence-header walk stops as soon as the bit depth is known — everything
 * after it (frame dimensions are read only incidentally, `film_grain_…`, the
 * rest of `color_config`) cannot change the codec string, and parsing it would
 * be more code to keep in step with the spec.
 */
import type { MkvHeader } from "./mkv-demux";

/** The three parameters an AV1 codec string encodes, plus what parsing them reveals. */
export interface Av1CodecInfo {
  /** 0 = Main, 1 = High, 2 = Professional. */
  profile: number;
  /** `seq_level_idx` — 0 = level 2.0 … 23 = level 7.3, the spec's numbering. */
  level: number;
  tier: "M" | "H";
  /** 8, 10 or 12. */
  bitDepth: number;
  /** `max_frame_width_minus_1 + 1` — the coded width the sequence header declares. */
  width: number;
  /** `max_frame_height_minus_1 + 1` — the coded height. */
  height: number;
}

/** OBU type 1 — the sequence header, the one OBU that describes the stream. */
const OBU_SEQUENCE_HEADER = 1;

/**
 * Render the WebCodecs / ISO-BMFF codec string, `av01.<profile>.<level><tier>.<bitDepth>`.
 *
 * The level field is `seq_level_idx` itself, two digits: the AV1 levels are
 * 2.0–7.3 and `seq_level_idx = (major - 2) * 4 + minor`, so index 5 is level
 * 3.1 — the familiar `av01.0.05M.08` for 1080p Main.
 */
export function av1CodecString(info: Av1CodecInfo): string {
  const profile = info.profile.toString(10);
  const level = info.level.toString(10).padStart(2, "0");
  const depth = info.bitDepth.toString(10).padStart(2, "0");
  return `av01.${profile}.${level}${info.tier}.${depth}`;
}

/**
 * Read the parameters out of an `AV1CodecConfigurationRecord`.
 *
 * Layout (ISOBMFF AV1 binding): `marker(1) | version(7)`, then
 * `seq_profile(3) | seq_level_idx_0(5)`, then
 * `seq_tier_0(1) | high_bitdepth(1) | twelve_bit(1) | monochrome(1) |
 * chroma_subsampling_x(1) | chroma_subsampling_y(1) | chroma_sample_position(2)`,
 * then a reserved byte, then the `configOBUs`. Returns null for anything that
 * is not a well-formed record, so the caller falls through to the in-band
 * sequence header instead of trusting a guess.
 */
export function parseAv1CodecPrivate(bytes: Uint8Array | null): Av1CodecInfo | null {
  if (!bytes || bytes.length < 4) return null;
  if ((bytes[0] & 0x80) !== 0x80) return null; // marker bit
  if ((bytes[0] & 0x7f) !== 1) return null; // version
  const profile = (bytes[1] >> 5) & 0x07;
  const level = bytes[1] & 0x1f;
  const tier = (bytes[2] & 0x80) !== 0 ? "H" : "M";
  const highBitDepth = (bytes[2] & 0x40) !== 0;
  const twelveBit = (bytes[2] & 0x20) !== 0;
  // The record does not carry the coded size; the demuxer's track header does,
  // and the codec string does not need it. 0 means "not in this source".
  return {
    profile,
    level,
    tier,
    bitDepth: bitDepthOf(profile, highBitDepth, twelveBit),
    width: 0,
    height: 0,
  };
}

function bitDepthOf(profile: number, highBitDepth: boolean, twelveBit: boolean): number {
  if (profile === 2 && highBitDepth) return twelveBit ? 12 : 10;
  return highBitDepth ? 10 : 8;
}

/** MSB-first bit reader over one OBU payload. */
class BitReader {
  private bit = 0;

  constructor(private readonly bytes: Uint8Array) {}

  f(n: number): number {
    let value = 0;
    for (let i = 0; i < n; i++) {
      const byte = this.bytes[this.bit >> 3];
      if (byte === undefined) throw new RangeError("sequence header ran out of bits");
      value = (value << 1) | ((byte >> (7 - (this.bit & 7))) & 1);
      this.bit++;
    }
    return value;
  }

  /** `uvlc()` from the spec: leading zeros give the width. */
  uvlc(): number {
    let leading = 0;
    while (this.f(1) === 0) {
      leading++;
      if (leading > 32) throw new RangeError("uvlc is too long");
    }
    if (leading === 0) return 0;
    return 2 ** leading - 1 + this.f(leading);
  }
}

/**
 * Parse a sequence header OBU's payload down to the bit depth.
 *
 * Mirrors AV1 spec §5.5.1 (`sequence_header_obu`) through `color_config()`.
 *
 * The field order is pinned to measurement, not to memory: `ffmpeg -c:v copy
 * -bsf:v trace_headers` prints every field with its bit offset, and the
 * committed fixture's header was hand-checked against it (payload bit 29 is
 * `frame_width_bits_minus_1`, 54 is `frame_id_numbers_present_flag`, 89 is
 * `high_bitdepth`, all as this walk reads them). Two subtleties that trace
 * caught and a from-memory parse gets wrong: the per-operating-point
 * decoder-model fields are only present when `decoder_model_info_present_flag`
 * is set (reading them unconditionally desynchronises the whole walk by two
 * bits), and `frame_id_numbers_present_flag` sits *after* the frame dimensions
 * rather than with the operating points.
 *
 * A stream can advertise several operating points; the codec string describes
 * the first, which is what the muxer writes for a single rendition.
 */
export function parseAv1SequenceHeader(payload: Uint8Array): Av1CodecInfo | null {
  try {
    return walkSequenceHeader(payload);
  } catch {
    // A truncated or malformed header is a reason to fall back to the
    // `<video>` path, not to fail the whole load.
    return null;
  }
}

function walkSequenceHeader(payload: Uint8Array): Av1CodecInfo | null {
  const br = new BitReader(payload);
  const profile = br.f(3);
  br.f(1); // still_picture
  const reduced = br.f(1);

  let level = 0;
  let tier: "M" | "H" = "M";
  if (reduced) {
    // A reduced header has exactly one operating point, no tier bits, and no
    // decoder model.
    level = br.f(5);
  } else {
    const timingInfoPresent = br.f(1) === 1;
    let decoderModelPresent = false;
    let bufferDelayLengthMinus1 = 0;
    if (timingInfoPresent) {
      // timing_info()
      br.f(32); // num_units_in_display_tick
      br.f(32); // time_scale
      if (br.f(1)) br.uvlc(); // num_ticks_per_picture_minus_1
      decoderModelPresent = br.f(1) === 1;
      if (decoderModelPresent) {
        // decoder_model_info()
        bufferDelayLengthMinus1 = br.f(5);
        br.f(32); // num_units_in_decoding_tick
        br.f(5); // buffer_removal_time_length_minus_1
        br.f(5); // frame_presentation_time_length_minus_1
      }
    }
    const initialDisplayDelayPresent = br.f(1) === 1;
    const operatingPoints = br.f(5) + 1;
    for (let i = 0; i < operatingPoints; i++) {
      br.f(12); // operating_point_idc
      const opLevel = br.f(5);
      const opTier = opLevel > 7 ? br.f(1) : 0;
      if (i === 0) {
        level = opLevel;
        tier = opTier === 1 ? "H" : "M";
      }
      if (decoderModelPresent) {
        if (br.f(1)) {
          // operating_parameters_info(i)
          br.f(bufferDelayLengthMinus1 + 1); // decoder_buffer_delay
          br.f(bufferDelayLengthMinus1 + 1); // encoder_buffer_delay
          br.f(1); // low_delay_mode_flag
        }
      }
      if (initialDisplayDelayPresent && br.f(1)) {
        br.f(4); // initial_display_delay_minus_1
      }
    }
  }

  const widthBits = br.f(4) + 1;
  const heightBits = br.f(4) + 1;
  const width = br.f(widthBits) + 1; // max_frame_width_minus_1
  const height = br.f(heightBits) + 1; // max_frame_height_minus_1
  if (br.f(1)) {
    // frame_id_numbers_present_flag
    br.f(4); // delta_frame_id_length_minus_2
    br.f(3); // additional_frame_id_length_minus_1
  }

  br.f(1); // use_128x128_superblock
  br.f(1); // enable_filter_intra
  br.f(1); // enable_intra_edge_filter
  if (!reduced) {
    br.f(1); // enable_interintra_compound
    br.f(1); // enable_masked_compound
    br.f(1); // enable_warped_motion
    br.f(1); // enable_dual_filter
    const orderHint = br.f(1);
    if (orderHint) {
      br.f(1); // enable_jnt_comp
      br.f(1); // enable_ref_frame_mvs
    }
    const chooseScreenContent = br.f(1);
    const forceScreenContent = chooseScreenContent ? 2 : br.f(1);
    if (forceScreenContent > 0) {
      const chooseIntegerMv = br.f(1);
      if (!chooseIntegerMv) br.f(1); // seq_force_integer_mv
    }
    if (orderHint) br.f(3); // seq_order_hint_bits_minus_1
  }
  br.f(1); // seq_enable_superres
  br.f(1); // enable_cdef
  br.f(1); // enable_restoration

  // color_config(): the first two bits are the bit depth (for profile 2 the
  // second one selects 10 vs 12).
  const highBitDepth = br.f(1);
  const twelveBit = profile === 2 && highBitDepth ? br.f(1) : 0;
  return {
    profile,
    level,
    tier,
    bitDepth: bitDepthOf(profile, highBitDepth === 1, twelveBit === 1),
    width,
    height,
  };
}

/**
 * Walk an OBU stream for the sequence header and parse it.
 *
 * Every OBU is `header byte → [extension header] → [leb128 size] → payload`;
 * a `SEQ_HEADER` is followed by more OBUs (frame headers, tiles), so the walk
 * stops at the first one. Returns null when there is none in `bytes`.
 */
export function parseAv1Obus(bytes: Uint8Array): Av1CodecInfo | null {
  let pos = 0;
  while (pos < bytes.length) {
    const header = bytes[pos];
    const type = (header >> 3) & 0x0f;
    const extension = (header >> 2) & 0x01;
    const hasSize = (header >> 1) & 0x01;
    pos++;
    if (extension) pos++; // temporal/spatial id and the reserved bits
    let size: number;
    if (hasSize) {
      const read = readLeb128(bytes, pos);
      if (!read) return null;
      size = read.value;
      pos = read.next;
    } else {
      // The last OBU in a temporal unit may omit the size: it runs to the end.
      size = bytes.length - pos;
    }
    if (pos + size > bytes.length) return null;
    if (type === OBU_SEQUENCE_HEADER) {
      const info = parseAv1SequenceHeader(bytes.subarray(pos, pos + size));
      if (info) return info;
    }
    pos += size;
  }
  return null;
}

/**
 * The `SEQ_HEADER` OBU itself — header, size and payload, exactly as it sits
 * in the bitstream.
 *
 * A muxer needs the OBU bytes, not just the parsed fields: `av1C` carries the
 * stream's sequence header inside `configOBUs`, and rewriting it from parsed
 * values would risk a record that describes a different stream than the one
 * the frame data decodes to.
 */
export function extractAv1SequenceHeaderObu(bytes: Uint8Array): Uint8Array | null {
  let pos = 0;
  while (pos < bytes.length) {
    const start = pos;
    const header = bytes[pos];
    const type = (header >> 3) & 0x0f;
    const extension = (header >> 2) & 0x01;
    const hasSize = (header >> 1) & 0x01;
    pos++;
    if (extension) pos++;
    let size: number;
    if (hasSize) {
      const read = readLeb128(bytes, pos);
      if (!read) return null;
      size = read.value;
      pos = read.next;
    } else {
      size = bytes.length - pos;
    }
    if (pos + size > bytes.length) return null;
    if (type === OBU_SEQUENCE_HEADER) return bytes.subarray(start, pos + size);
    pos += size;
  }
  return null;
}

/** LEB128 as OBUs use it: 7 bits per byte, MSB set on every byte but the last. */
function readLeb128(bytes: Uint8Array, at: number): { value: number; next: number } | null {
  let value = 0;
  let shift = 0;
  let pos = at;
  for (;;) {
    if (pos >= bytes.length || shift > 28) return null;
    const byte = bytes[pos++];
    value |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) return { value, next: pos };
    shift += 7;
  }
}

/**
 * The codec string for a demuxed track, from its `CodecPrivate` when the muxer
 * wrote one and from the first keyframe's in-band sequence header otherwise.
 *
 * `null` means neither source described the stream — the caller then has no
 * WebCodecs configuration and must use the `<video>` path.
 */
export function av1CodecStringFor(
  header: MkvHeader,
  firstKeyframe: Uint8Array | null,
): string | null {
  const fromPrivate = parseAv1CodecPrivate(header.video?.codecPrivate ?? null);
  if (fromPrivate) return av1CodecString(fromPrivate);
  if (firstKeyframe) {
    const fromStream = parseAv1Obus(firstKeyframe);
    if (fromStream) return av1CodecString(fromStream);
  }
  return null;
}
