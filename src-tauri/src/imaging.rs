use crate::error::{AppError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ColorType, DynamicImage, GenericImage, GenericImageView, ImageDecoder, ImageFormat, Luma,
    RgbImage,
};
use std::io::Cursor;

mod metadata;
#[cfg(test)]
mod metadata_tests;
pub use metadata::{PngTextChunk, Prompts};

pub const OPUS_PIXELS: u64 = 1024 * 1024;
pub const MAX_PIXELS: u64 = 3 * OPUS_PIXELS;
pub const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_INPUT: usize = 20 * 1024 * 1024;

fn invalid_image() -> AppError {
    AppError::coded(400, "invalid_image", "Invalid image data")
}

pub struct Source {
    pub image: DynamicImage,
    pub parameters: Option<String>,
    pub text_chunks: Vec<PngTextChunk>,
    profile: Option<Vec<u8>>,
    color: ColorType,
    format: ImageFormat,
}

impl Source {
    pub fn prompts(&self) -> Prompts {
        let stealth_image = if self.format == ImageFormat::Png {
            self.image.as_rgba8()
        } else {
            None
        };
        metadata::read_prompts(&self.text_chunks, stealth_image)
    }
}

pub fn open(bytes: &[u8], png_only: bool) -> Result<Source> {
    let format = image::guess_format(bytes).map_err(|_| invalid_image())?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) || (png_only && format != ImageFormat::Png)
    {
        return Err(invalid_image());
    }
    if format == ImageFormat::Png {
        return open_png(bytes);
    }
    if format == ImageFormat::WebP {
        let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .map_err(|_| invalid_image())?;
        if decoder.has_animation() {
            return Err(AppError::coded(
                400,
                "invalid_image",
                "Expected a single image",
            ));
        }
    }
    let mut decoder = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|_| invalid_image())?;
    check_pixels(decoder.dimensions())?;
    let force_rgb = !matches!(
        decoder.original_color_type(),
        image::ExtendedColorType::L8
            | image::ExtendedColorType::La8
            | image::ExtendedColorType::Rgb8
            | image::ExtendedColorType::Rgba8
    );
    let profile = decoder.icc_profile().map_err(|_| invalid_image())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| invalid_image())?;
    let profile = if !force_rgb
        && matches!(
            image.color(),
            ColorType::Rgb8 | ColorType::Rgba8 | ColorType::L8 | ColorType::La8
        ) {
        profile
    } else {
        image = DynamicImage::ImageRgb8(image.to_rgb8());
        None
    };
    let color = image.color();
    Ok(Source {
        image,
        parameters: None,
        text_chunks: Vec::new(),
        profile,
        color,
        format,
    })
}

fn open_png(bytes: &[u8]) -> Result<Source> {
    use png::{BitDepth, ColorType as PngColor};

    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND);
    decoder.set_ignore_text_chunk(true);
    let mut png = decoder.read_info().map_err(|_| invalid_image())?;
    let info = png.info();
    if info.animation_control.is_some() {
        return Err(AppError::coded(
            400,
            "invalid_image",
            "Expected a single image",
        ));
    }
    check_pixels((info.width, info.height))?;
    let input_color = info.color_type;
    let depth = info.bit_depth;
    let mut pixels = vec![0; png.output_buffer_size().ok_or_else(invalid_image)?];
    let frame = png.next_frame(&mut pixels).map_err(|_| invalid_image())?;
    pixels.truncate(frame.buffer_size());
    png.finish().map_err(|_| invalid_image())?;
    if png.info().animation_control.is_some() {
        return Err(AppError::coded(
            400,
            "invalid_image",
            "Expected a single image",
        ));
    }
    if frame.bit_depth == BitDepth::Sixteen {
        pixels = pixels
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| ((u32::from(u16::from_be_bytes(*sample)) * 255 + 32767) / 65535) as u8)
            .collect();
    }
    let (width, height) = (frame.width, frame.height);
    let mut image = match frame.color_type {
        PngColor::Grayscale => {
            image::GrayImage::from_raw(width, height, pixels).map(DynamicImage::ImageLuma8)
        }
        PngColor::GrayscaleAlpha => {
            image::GrayAlphaImage::from_raw(width, height, pixels).map(DynamicImage::ImageLumaA8)
        }
        PngColor::Rgb => {
            image::RgbImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
        }
        PngColor::Rgba => {
            image::RgbaImage::from_raw(width, height, pixels).map(DynamicImage::ImageRgba8)
        }
        PngColor::Indexed => None,
    }
    .ok_or_else(invalid_image)?;
    let info = png.info();
    let keep_profile =
        depth != BitDepth::Sixteen && depth != BitDepth::One && input_color != PngColor::Indexed;
    if !keep_profile || input_color == PngColor::Rgb {
        image = DynamicImage::ImageRgb8(image.into_rgb8());
    } else if input_color == PngColor::Grayscale {
        image = DynamicImage::ImageLuma8(image.into_luma8());
    }
    let text_chunks = metadata::read_text_chunks(bytes);
    let parameters = text_chunks
        .iter()
        .find(|chunk| chunk.keyword == "parameters")
        .map(|chunk| chunk.text.clone());
    let color = image.color();
    let profile = if keep_profile {
        info.icc_profile.as_ref().map(|profile| profile.to_vec())
    } else {
        None
    };
    Ok(Source {
        image,
        parameters,
        text_chunks,
        profile,
        color,
        format: ImageFormat::Png,
    })
}

fn check_pixels((width, height): (u32, u32)) -> Result<()> {
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(AppError::coded(
            400,
            "image_too_large",
            "Image exceeds the supported pixel area",
        ));
    }
    Ok(())
}

#[derive(Debug)]
pub struct DecodedInputs {
    pub mask: Option<Vec<u8>>,
    pub paint: Option<Vec<u8>>,
}

pub fn decode_inputs(mask: Option<&str>, paint: Option<&str>) -> Result<DecodedInputs> {
    fn decode(input: Option<&str>, budget: usize) -> Result<Option<Vec<u8>>> {
        input
            .map(|input| {
                let input = input
                    .strip_prefix("data:image/png;base64,")
                    .unwrap_or(input);
                if input.len() > budget.div_ceil(3) * 4 {
                    return Err(AppError::new(413, "Request body too large"));
                }
                let data = STANDARD
                    .decode(input)
                    .map_err(|_| AppError::coded(400, "invalid_image", "Expected a base64 PNG"))?;
                if data.len() > budget {
                    return Err(AppError::new(413, "Request body too large"));
                }
                Ok(data)
            })
            .transpose()
    }
    let mask = decode(mask, MAX_INPUT)?;
    let paint = decode(paint, MAX_INPUT - mask.as_ref().map_or(0, Vec::len))?;
    Ok(DecodedInputs { mask, paint })
}

pub fn encode(
    image: &DynamicImage,
    parameters: Option<&str>,
    profile: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let chunks = parameters.map(|text| PngTextChunk {
        keyword: "parameters".into(),
        text: text.into(),
    });
    encode_with_text(image, chunks.as_slice(), profile)
}

fn encode_with_text(
    image: &DynamicImage,
    chunks: &[PngTextChunk],
    profile: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use png::text_metadata::{ITXtChunk, TEXtChunk};

    let mut bytes = Vec::new();
    let mut info = png::Info::with_size(image.width(), image.height());
    info.color_type = match image.color() {
        ColorType::L8 => png::ColorType::Grayscale,
        ColorType::La8 => png::ColorType::GrayscaleAlpha,
        ColorType::Rgb8 => png::ColorType::Rgb,
        ColorType::Rgba8 => png::ColorType::Rgba,
        _ => return Err(AppError::internal()),
    };
    info.icc_profile = profile.map(std::borrow::Cow::Borrowed);
    let encoder = png::Encoder::with_info(&mut bytes, info).map_err(|_| AppError::internal())?;
    let mut writer = encoder.write_header().map_err(|_| AppError::internal())?;
    for chunk in chunks {
        if !metadata::valid_keyword(&chunk.keyword) {
            continue;
        }
        let result = if chunk.text.chars().all(|c| u32::from(c) <= 255) {
            writer.write_text_chunk(&TEXtChunk::new(&chunk.keyword, &chunk.text))
        } else {
            writer.write_text_chunk(&ITXtChunk::new(&chunk.keyword, &chunk.text))
        };
        result.map_err(|_| AppError::internal())?;
    }
    writer
        .write_image_data(image.as_bytes())
        .map_err(|_| AppError::internal())?;
    writer.finish().map_err(|_| AppError::internal())?;
    Ok(bytes)
}

pub fn crop_box(size: (u32, u32), bounds: [u32; 4]) -> Result<[u32; 4]> {
    fn axis(limit: u32, start: u32, end: u32) -> Result<(u32, u32)> {
        let first = start.saturating_sub(128);
        let last = (end + 128).min(limit);
        let length = ((last - first).div_ceil(64) * 64).min((limit / 64) * 64);
        let origin = first.min(limit - length);
        if length < 64 || origin + length < end {
            return Err(AppError::coded(
                400,
                "crop_does_not_fit",
                "Mask cannot fit an equal-scale crop",
            ));
        }
        Ok((origin, length))
    }
    let (x, width) = axis(size.0, bounds[0], bounds[2])?;
    let (y, height) = axis(size.1, bounds[1], bounds[3])?;
    if u64::from(width) * u64::from(height) > OPUS_PIXELS {
        return Err(AppError::coded(
            400,
            "crop_too_large",
            "Mask crop exceeds the free area",
        ));
    }
    Ok([x, y, width, height])
}

pub struct Prepared {
    source: Source,
    rect: [u32; 4],
    mask: image::GrayImage,
    guide: RgbImage,
}

impl Prepared {
    pub fn new(source: Source, mask: &[u8], paint: Option<&[u8]>, crop: bool) -> Result<Self> {
        let size = source.image.dimensions();
        let mask = open(mask, true)?.image;
        if mask.dimensions() != size || !mask.color().has_alpha() {
            return Err(AppError::coded(
                400,
                "mask_dimensions",
                "Mask must have alpha and match the Eagle image",
            ));
        }
        let mut bounds = [size.0, size.1, 0, 0];
        let mask = image::GrayImage::from_fn(size.0, size.1, |x, y| {
            if mask.get_pixel(x, y)[3] < 128 {
                return Luma([0]);
            }
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x + 1),
                bounds[3].max(y + 1),
            ];
            Luma([255])
        });
        if bounds[2] == 0 {
            return Err(AppError::coded(400, "empty_mask", "Mask is empty"));
        }
        let rect = if crop {
            crop_box(size, bounds)?
        } else {
            [0, 0, size.0, size.1]
        };
        let mut guide = source.image.to_rgb8();
        if let Some(paint) = paint {
            let paint = open(paint, true)?.image.to_rgba8();
            if paint.dimensions() != size {
                return Err(AppError::invalid(
                    "Underpaint dimensions must match the Eagle image",
                ));
            }
            for (base, layer) in guide.pixels_mut().zip(paint.pixels()) {
                for channel in 0..3 {
                    base[channel] = blend(base[channel], layer[channel], layer[3]);
                }
            }
        }
        let [x, y, w, h] = rect;
        let mask = image::imageops::crop_imm(&mask, x, y, w, h).to_image();
        let guide = image::imageops::crop_imm(&guide, x, y, w, h).to_image();
        Ok(Self {
            source,
            rect,
            mask,
            guide,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        self.mask.dimensions()
    }

    pub fn request_images(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let (w, h) = self.size();
        if w % 8 != 0 || h % 8 != 0 {
            return Err(AppError::coded(
                400,
                "mask_dimensions",
                "Invalid mask dimensions",
            ));
        }
        let grid = image::GrayImage::from_fn(w / 8, h / 8, |x, y| {
            let marked =
                (0..8).any(|dy| (0..8).any(|dx| self.mask[(x * 8 + dx, y * 8 + dy)][0] != 0));
            Luma([if marked { 255 } else { 0 }])
        });
        let mask = RgbImage::from_fn(w, h, |x, y| image::Rgb([grid[(x / 8, y / 8)][0]; 3]));
        Ok((
            encode(&DynamicImage::ImageRgb8(self.guide.clone()), None, None)?,
            encode(&DynamicImage::ImageRgb8(mask), None, None)?,
        ))
    }

    pub fn composite(&self, generated: &[u8]) -> Result<Vec<u8>> {
        let generated = open(generated, false)?.image;
        if generated.dimensions() != self.size() {
            return Err(invalid_image());
        }
        let [ox, oy, _, _] = self.rect;
        let mut output = self.source.image.clone();
        let color = self.source.color;
        let feather = blur(&self.mask);
        for (x, y, pixel) in feather.enumerate_pixels() {
            let alpha = pixel[0];
            if alpha == 0 || self.mask[(x, y)][0] == 0 {
                continue;
            }
            let [r, g, b, _] = generated.get_pixel(x, y).0;
            let x_out = ox + x;
            let y_out = oy + y;
            let gray = ((19595 * u32::from(r) + 38470 * u32::from(g) + 7471 * u32::from(b) + 32768)
                >> 16) as u8;
            match &mut output {
                DynamicImage::ImageLuma8(img) => {
                    img[(x_out, y_out)][0] = blend(img[(x_out, y_out)][0], gray, alpha)
                }
                DynamicImage::ImageLumaA8(img) => {
                    img[(x_out, y_out)][0] = blend(img[(x_out, y_out)][0], gray, alpha)
                }
                _ => {
                    let mut value = output.get_pixel(x_out, y_out);
                    for (channel, replacement) in [r, g, b].into_iter().enumerate() {
                        value[channel] = blend(value[channel], replacement, alpha);
                    }
                    output.put_pixel(x_out, y_out, value);
                }
            }
        }
        debug_assert_eq!(color, output.color());
        encode_with_text(
            &output,
            &self.source.text_chunks,
            self.source.profile.as_deref(),
        )
    }
}

pub fn blend(base: u8, layer: u8, a: u8) -> u8 {
    let alpha = u32::from(a);
    ((u32::from(base) * (255 - alpha) + u32::from(layer) * alpha + 127) / 255) as u8
}

fn blur(mask: &image::GrayImage) -> image::GrayImage {
    let (w, h) = mask.dimensions();
    let mut input = mask.clone();
    // Three extended box passes per axis reproduce Pillow GaussianBlur(3).
    let inner = ((1u32 << 24) as f32 / (2.0 * (2.0 + 15.0 / 36.0) + 1.0)) as u32;
    let outer = ((1u32 << 24) - 5 * inner) / 2;
    for vertical in [false, true] {
        for _ in 0..3 {
            input = image::GrayImage::from_fn(w, h, |x, y| {
                let get = |offset: i32| {
                    let xx = if vertical {
                        x
                    } else {
                        (x as i32 + offset).clamp(0, w as i32 - 1) as u32
                    };
                    let yy = if vertical {
                        (y as i32 + offset).clamp(0, h as i32 - 1) as u32
                    } else {
                        y
                    };
                    u32::from(input[(xx, yy)][0])
                };
                let total = (-2..=2).map(get).sum::<u32>() * inner + (get(-3) + get(3)) * outer;
                Luma([((total + (1 << 23)) >> 24) as u8])
            });
        }
    }
    input
}
