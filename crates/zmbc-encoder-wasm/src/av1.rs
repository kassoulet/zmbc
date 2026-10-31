//! AV1 video encoding for the browser's AV1 + Opus rendition.
//!
//! One `Av1GopEncoder` encodes exactly one GOP: its first frame is the
//! keyframe, so the TypeScript driver can split a multi-file source into
//! independent GOPs (and give each file's resolution its own sequence
//! header). Packets come back with the encoder's input frame number and
//! keyframe flag; the TypeScript side supplies timestamps and muxes them.

use js_sys::{Array, Object, Reflect, Uint8Array};
use rav1e::prelude::*;
use wasm_bindgen::prelude::*;

/// Encodes one GOP of 8-bit 4:4:4 AV1 frames with rav1e.
#[wasm_bindgen]
pub struct Av1GopEncoder {
    ctx: Context<u8>,
    width: usize,
    height: usize,
    finished: bool,
}

#[wasm_bindgen]
impl Av1GopEncoder {
    /// Create a GOP encoder. The first frame pushed becomes the keyframe.
    #[wasm_bindgen(constructor)]
    pub fn new(
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        quantizer: u8,
    ) -> Result<Av1GopEncoder, JsValue> {
        console_error_panic_hook::set_once();
        let width = width as usize;
        let height = height as usize;
        let mut speed_settings = SpeedSettings::from_preset(10);
        // One keyframe per `Av1GopEncoder`: the caller forces the GOP boundary and
        // the thumbgrid's `gopCount` assumes exactly one. Scene-cut keyframes would
        // desynchronise that mapping.
        speed_settings.scene_detection_mode = SceneDetectionSpeed::None;
        let cfg = Config::new().with_encoder_config(EncoderConfig {
            width,
            height,
            sample_aspect_ratio: Rational::new(1, 1),
            time_base: Rational::new(fps_den as u64, fps_num as u64),
            bit_depth: 8,
            chroma_sampling: ChromaSampling::Cs444,
            chroma_sample_position: ChromaSamplePosition::Unknown,
            pixel_range: PixelRange::Full,
            color_description: Some(ColorDescription {
                color_primaries: ColorPrimaries::BT709,
                transfer_characteristics: TransferCharacteristics::BT709,
                matrix_coefficients: MatrixCoefficients::BT709,
            }),
            mastering_display: None,
            content_light: None,
            level_idx: None,
            enable_timing_info: false,
            still_picture: false,
            error_resilient: false,
            switch_frame_interval: 0,
            min_key_frame_interval: 0,
            max_key_frame_interval: 0,
            reservoir_frame_delay: None,
            low_latency: true,
            quantizer: quantizer as usize,
            min_quantizer: quantizer,
            bitrate: 0,
            tune: Tune::Psychovisual,
            film_grain_params: None,
            tile_cols: 0,
            tile_rows: 0,
            tiles: 0,
            speed_settings,
        });
        let ctx = cfg
            .new_context()
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(Self {
            ctx,
            width,
            height,
            finished: false,
        })
    }

    /// Push one I444 frame (three full-size planes); returns any packets the
    /// encoder finished.
    pub fn push_i444(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<Array, JsValue> {
        if self.finished {
            return Err(JsValue::from_str("encoder already finished"));
        }
        let n = self.width * self.height;
        if y.len() < n || u.len() < n || v.len() < n {
            return Err(JsValue::from_str("I444 plane is smaller than the frame"));
        }
        let mut frame = self.ctx.new_frame();
        for (plane, src) in frame.planes.iter_mut().zip([y, u, v]) {
            plane.copy_from_raw_u8(src, self.width, 1);
            plane.pad(self.width, self.height);
        }
        self.ctx
            .send_frame(frame)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.drain()
    }

    /// Flush the remaining packets. Safe to call more than once.
    pub fn finish(&mut self) -> Result<Array, JsValue> {
        if self.finished {
            return Ok(Array::new());
        }
        self.finished = true;
        self.ctx.flush();
        self.drain()
    }
}

impl Av1GopEncoder {
    fn drain(&mut self) -> Result<Array, JsValue> {
        let out = Array::new();
        loop {
            match self.ctx.receive_packet() {
                Ok(packet) => {
                    let obj = Object::new();
                    Reflect::set(
                        &obj,
                        &"inputFrameno".into(),
                        &JsValue::from_f64(packet.input_frameno as f64),
                    )?;
                    Reflect::set(
                        &obj,
                        &"keyframe".into(),
                        &JsValue::from_bool(packet.frame_type == FrameType::KEY),
                    )?;
                    let data = Uint8Array::from(&packet.data[..]);
                    Reflect::set(&obj, &"data".into(), &data)?;
                    out.push(&obj);
                }
                Err(
                    EncoderStatus::NeedMoreData
                    | EncoderStatus::Encoded
                    | EncoderStatus::LimitReached
                    | EncoderStatus::EnoughData,
                ) => break,
                Err(e) => return Err(JsValue::from_str(&e.to_string())),
            }
        }
        Ok(out)
    }
}
