use clap::Parser;

use zmbc_core::{
    AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, ZmbcHeader, PAR_4_3,
    PAR_SQUARE,
};

mod audio;
mod cli;
mod encode_one_gop;
mod estimate;
mod ffmpeg;
mod footer_tracker;
mod info;
mod native_avi;
mod pack;
mod report;
mod streaming;
mod tags;
mod temp;
mod thumbgrid;
mod validation;
mod verify;

use crate::audio::AUDIO_BITS_PER_SAMPLE;
use crate::cli::{Cli, Commands};
use crate::info::run_info;
use crate::tags::{run_tags_set, run_tags_show};
use crate::temp::{install_temp_signal_handlers, sweep_orphan_temp_dirs};
use crate::verify::run_verify;

/// Parse `--meta key=value` CLI args into `Vec<(String, String)>`.
/// Errors on malformed entries (missing `=`) — consistent with `tags set`.
fn parse_meta_pairs(raw: &[String]) -> Result<Vec<(String, String)>, String> {
    raw.iter()
        .map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .ok_or_else(|| format!("invalid --meta format: '{kv}' (expected KEY=VALUE)"))
        })
        .collect()
}

/// Build a [`ZmbcHeader`] from the common encoding-scoped parameters.
/// This is the binary-crate wrapper; cross-crate consumers
/// use `zmbc_encoder::header_factory::build_header` directly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_header(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    compression: CompressionType,
    audio_codec: AudioCodec,
    audio_channels: u8,
    audio_sample_rate: u32,
    framerate: Framerate,
    frame_count: u32,
    _emit_footer: bool,
    per_gop_framerate: bool,
    per_gop_audio: bool,
) -> ZmbcHeader {
    let has_audio = audio_codec_has_audio(audio_codec);
    // §E.7: at-start ZIDX is the only index layout — no header flag.
    let mut flags = HeaderFlags::EMPTY;
    if per_gop_framerate {
        flags = flags.with_per_gop_framerate(true);
    }
    if per_gop_audio {
        flags = flags.with_per_gop_audio(true);
    }
    // §R.9: this encoder stores audio payloads raw (no zlib/zstd wrapper).
    if has_audio {
        flags = flags.with_audio_payload_raw(true);
    }
    ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if has_audio { audio_channels } else { 0 },
        audio_sample_rate: if has_audio { audio_sample_rate } else { 0 },
        framerate,
        frame_count,
        flags,
        audio_bits_per_sample: if has_audio { AUDIO_BITS_PER_SAMPLE } else { 0 },
        display_aspect_ratio: auto_detect_par(width, height),
        gop_count: 0, // back-patched by the footer tracker at finalize
    }
}

pub(crate) fn auto_detect_par(width: u16, height: u16) -> u8 {
    if (width == 320 && height == 200) || (width == 640 && height == 400) {
        PAR_4_3
    } else {
        PAR_SQUARE
    }
}

/// Helper: return true when the given `AudioCodec` carries an audio stream.
pub(crate) fn audio_codec_has_audio(codec: AudioCodec) -> bool {
    matches!(codec, AudioCodec::Flac | AudioCodec::Opus | AudioCodec::Pcm)
}

fn main() {
    sweep_orphan_temp_dirs();
    install_temp_signal_handlers();

    let cli = Cli::parse();

    match cli.command {
        Commands::Encode {
            from_video,
            from_zmbc,
            input,
            output,
            width,
            height,
            framerate,
            audio,
            external_audio,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
            force_keyframes,
            pixel_format,
            force_pal8,
            force_rgb888,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report,
            report_frames,
            thumbgrid,
            per_gop_time_audio,
            loose_concat,
            multi_res,
            force_integer_zoom,
            no_per_gop_pal8_detect,
            no_per_gop_zoom,
            concat,
            no_concat,
            meta,
        } => match crate::pack::run_encode_dispatch(
            &from_video,
            from_zmbc.as_deref(),
            input.as_deref(),
            audio.as_deref(),
            external_audio.as_deref(),
            &output,
            width,
            height,
            framerate,
            pixel_format,
            no_audio,
            if mode == "zlib" {
                CompressionType::Zlib
            } else {
                CompressionType::Zstd
            },
            no_footer_index,
            keyframe_interval,
            &force_keyframes,
            force_pal8,
            force_rgb888,
            zstd_level,
            zlib_level,
            &audio_codec,
            opus_bitrate,
            report.as_deref(),
            report_frames,
            thumbgrid.as_deref(),
            per_gop_time_audio,
            loose_concat,
            multi_res,
            force_integer_zoom,
            !no_per_gop_pal8_detect, // auto-detection enabled by default
            !no_per_gop_zoom,        // per-GOP integer-zoom detection enabled by default
            &match parse_meta_pairs(&meta) {
                Ok(pairs) => pairs,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            },
            concat,
            no_concat,
        ) {
            Ok(()) => {}
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Info {
            input,
            frames,
            select,
            footer_details,
        } => {
            if let Err(e) = run_info(&input, frames, &select, footer_details) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Verify { input, verbose } => {
            if let Err(e) = run_verify(&input, verbose) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Tags { action } => match action {
            crate::cli::TagAction::Show { input } => {
                if let Err(e) = run_tags_show(&input) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
            crate::cli::TagAction::Set { input, meta, clear } => {
                // Parse --meta key=value pairs
                let entries: Result<Vec<(String, String)>, String> = meta
                    .iter()
                    .map(|kv| {
                        kv.split_once('=')
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .ok_or_else(|| {
                                format!("invalid --meta format: '{kv}' (expected KEY=VALUE)")
                            })
                    })
                    .collect();
                let entries = match entries {
                    Ok(e) => e,
                    Err(e) => {
                        eprintln!("Error: {e}");
                        std::process::exit(1);
                    }
                };
                if let Err(e) = run_tags_set(&input, entries, clear) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        },
    }
}
