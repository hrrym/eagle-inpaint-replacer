use super::*;
use flate2::{Compression, write::GzEncoder};
use image::{GrayImage, Rgba, RgbaImage};
use png::text_metadata::{ITXtChunk, TEXtChunk, ZTXtChunk};
use serde_json::json;
use std::io::Write;

fn text_png(write: impl FnOnce(&mut png::Writer<&mut Vec<u8>>)) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut writer = png::Encoder::new(&mut bytes, 8, 8).write_header().unwrap();
    write(&mut writer);
    writer.finish().unwrap();
    bytes
}

fn assert_prompts(bytes: &[u8], positive: &str, negative: &str) {
    let actual = open(bytes, true).unwrap().prompts();
    assert_eq!(actual.prompt.as_deref(), Some(positive));
    assert_eq!(actual.negative_prompt.as_deref(), Some(negative));
}

fn text_chunk(keyword: &str, text: &str) -> PngTextChunk {
    PngTextChunk {
        keyword: keyword.into(),
        text: text.into(),
    }
}

#[test]
fn novelai_v3_comment_reads_all_png_text_types() {
    let comment = r#"{"prompt":"Caf\u00e9","uc":"blur"}"#;
    let mut compressed_itxt = ITXtChunk::new("Comment", comment);
    compressed_itxt.compressed = true;
    let pngs = [
        text_png(|writer| {
            writer
                .write_text_chunk(&TEXtChunk::new("Comment", comment))
                .unwrap();
            writer.write_image_data(&[0; 64]).unwrap();
        }),
        text_png(|writer| {
            writer
                .write_text_chunk(&ZTXtChunk::new("Comment", comment))
                .unwrap();
            writer.write_image_data(&[0; 64]).unwrap();
        }),
        text_png(|writer| {
            writer.write_image_data(&[0; 64]).unwrap();
            writer
                .write_text_chunk(&ITXtChunk::new("Comment", comment))
                .unwrap();
        }),
        text_png(|writer| {
            writer.write_text_chunk(&compressed_itxt).unwrap();
            writer.write_image_data(&[0; 64]).unwrap();
        }),
    ];
    for bytes in pngs {
        assert_prompts(&bytes, "Caf\u{e9}", "blur");
    }
}

#[test]
fn novelai_modern_captions_prefer_base_and_distinct_character_prompts() {
    let image = DynamicImage::new_rgb8(8, 8);
    for with_characters in [false, true] {
        let characters = if with_characters {
            json!([{"char_caption":" first "}, {"char_caption":" "},
                   {"char_caption":" room "}, {"char_caption":"first"},
                   {"char_caption":"second"}])
        } else {
            json!([])
        };
        let negatives = if with_characters {
            json!([{"char_caption":"smudge"}, {"char_caption":""}])
        } else {
            json!([])
        };
        let comment = json!({
            "prompt":"classic positive", "uc":"classic negative",
            "v4_prompt":{"caption":{"base_caption":"room","char_captions":characters}},
            "v4_negative_prompt":{"caption":{"base_caption":"blur","char_captions":negatives}}
        });
        let chunks = [
            text_chunk("parameters", "A1111 prompt"),
            text_chunk("Description", "Description prompt"),
            text_chunk("Comment", &comment.to_string()),
        ];
        let bytes = encode_with_text(&image, &chunks, None).unwrap();
        if with_characters {
            assert_prompts(&bytes, "room\nfirst\nsecond", "blur\nsmudge");
        } else {
            assert_prompts(&bytes, "room", "blur");
        }
    }
}

#[test]
fn novelai_modern_missing_base_uses_classic_fields_and_empty_negative_is_valid() {
    let image = DynamicImage::new_rgb8(8, 8);
    let comment = json!({
        "prompt":"classic", "negative_prompt":"legacy negative",
        "v4_prompt":{"caption":{"char_captions":[{"char_caption":"unused"}]}},
        "v4_negative_prompt":{"caption":{"char_captions":[]}}
    });
    let bytes =
        encode_with_text(&image, &[text_chunk("Comment", &comment.to_string())], None).unwrap();
    assert_prompts(&bytes, "classic", "legacy negative");

    let comment = json!({
        "prompt":"classic", "uc":"legacy negative",
        "v4_negative_prompt":{"caption":{"base_caption":"","char_captions":[]}}
    });
    let bytes =
        encode_with_text(&image, &[text_chunk("Comment", &comment.to_string())], None).unwrap();
    assert_prompts(&bytes, "classic", "");
}

#[test]
fn description_follows_parameters_and_recovers_an_unusable_comment() {
    let image = DynamicImage::new_rgb8(8, 8);
    let description = text_chunk("Description", "a watercolor");
    let bytes = encode_with_text(&image, &[description], None).unwrap();
    assert_prompts(&bytes, "a watercolor", "");
    let mut chunks = vec![
        text_chunk("Comment", "{ invalid JSON"),
        text_chunk("Description", "a watercolor"),
    ];
    let bytes = encode_with_text(&image, &chunks, None).unwrap();
    assert_prompts(&bytes, "a watercolor", "");
    chunks.push(text_chunk(
        "parameters",
        r#"{"prompt":"A1111 JSON","uc":"blur"}"#,
    ));
    let bytes = encode_with_text(&image, &chunks, None).unwrap();
    assert_prompts(&bytes, "A1111 JSON", "blur");
}

#[test]
fn a1111_parameters_strip_steps_with_or_without_a_negative_prompt() {
    let image = DynamicImage::new_rgb8(8, 8);
    let text = "line one\r\nline two\r\nNegative prompt: blur\r\nsmudge\r\n  Steps: 20, Seed: 42";
    assert_prompts(
        &encode(&image, Some(text), None).unwrap(),
        "line one\r\nline two",
        "blur\r\nsmudge",
    );
    let text = "line one\nSteps: uphill\n\tSteps: 20, Seed: 42";
    assert_prompts(
        &encode(&image, Some(text), None).unwrap(),
        "line one\nSteps: uphill",
        "",
    );
}

fn stealth_png(magic: &[u8; 15], data: &[u8], bit_length: u32, chunks: &[PngTextChunk]) -> Vec<u8> {
    let width = ((19 + data.len()) * 8).div_ceil(37).max(73) as u32;
    let mut image = RgbaImage::from_pixel(width, 37, Rgba([12, 34, 56, 255]));
    let length = bit_length.to_be_bytes();
    let bits = magic
        .iter()
        .chain(&length)
        .chain(data)
        .flat_map(|byte| (0..8).rev().map(move |shift| (byte >> shift) & 1));
    for (index, bit) in bits.enumerate() {
        image[(index as u32 / 37, index as u32 % 37)][3] = 254 | bit;
    }
    encode_with_text(&DynamicImage::ImageRgba8(image), chunks, None).unwrap()
}

#[test]
fn novelai_stealth_reads_gzip_envelope_and_uncompressed_json() {
    let comment = r#"{"prompt":"hidden","uc":"noise"}"#;
    let envelope = json!({"Comment":comment,"Description":"description","Software":"NovelAI"});
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(envelope.to_string().as_bytes()).unwrap();
    let payload = gzip.finish().unwrap();
    let bytes = stealth_png(b"stealth_pngcomp", &payload, payload.len() as u32 * 8, &[]);
    assert_prompts(&bytes, "hidden", "noise");

    let direct = br#"{"prompt":"direct","negative_prompt":"negative"}"#;
    let bytes = stealth_png(b"stealth_pnginfo", direct, direct.len() as u32 * 8, &[]);
    assert_prompts(&bytes, "direct", "negative");

    let object = br#"{"Comment":{"prompt":"object","uc":""},"Description":"fallback"}"#;
    let bytes = stealth_png(b"stealth_pnginfo", object, object.len() as u32 * 8, &[]);
    assert_prompts(&bytes, "object", "");
    let bytes = stealth_png(
        b"stealth_pnginfo",
        object,
        object.len() as u32 * 8,
        &[text_chunk("Description", "visible")],
    );
    assert_prompts(&bytes, "visible", "");
}

#[test]
fn malformed_stealth_metadata_does_not_prevent_opening_the_image() {
    for (magic, data, bits) in [
        (b"stealth_pngcomp", b"bad gzip".as_slice(), 64),
        (b"stealth_pnginfo", b"{ nope }".as_slice(), 64),
        (b"stealth_pnginfo", b"".as_slice(), 0),
        (b"stealth_pnginfo", b"".as_slice(), u32::MAX - 7),
        (b"stealth_pnginfo", b"".as_slice(), 9),
    ] {
        let source = open(&stealth_png(magic, data, bits, &[]), true).unwrap();
        assert_eq!(source.image.dimensions(), (73, 37));
        assert_eq!(source.prompts(), Prompts::default());
    }
}

#[test]
fn stealth_gzip_rejects_json_above_the_decompression_limit() {
    let json = json!({"prompt": "valid", "padding": "x".repeat(2 * 1024 * 1024)});
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(json.to_string().as_bytes()).unwrap();
    let data = gzip.finish().unwrap();
    let bytes = stealth_png(b"stealth_pngcomp", &data, data.len() as u32 * 8, &[]);
    assert_eq!(open(&bytes, true).unwrap().prompts(), Prompts::default());
}

#[test]
fn png_replacement_preserves_order_and_text_across_chunk_types() {
    let chunks = vec![
        text_chunk("Comment", r#"{"prompt":"forest"}"#),
        text_chunk("Description", "forest"),
        text_chunk("Software", "NovelAI"),
        text_chunk("Source", "model"),
        text_chunk("parameters", "legacy prompt"),
        text_chunk("prompt", r#"{"nodes":[]}"#),
        text_chunk("workflow", "Caf\u{e9} \u{96ea}"),
        text_chunk("Description", "second description"),
    ];
    let bytes = text_png(|writer| {
        for chunk in &chunks[..3] {
            writer
                .write_text_chunk(&ZTXtChunk::new(&chunk.keyword, &chunk.text))
                .unwrap();
        }
        writer
            .write_text_chunk(&ITXtChunk::new(&chunks[3].keyword, &chunks[3].text))
            .unwrap();
        writer
            .write_text_chunk(&TEXtChunk::new(&chunks[4].keyword, &chunks[4].text))
            .unwrap();
        writer.write_image_data(&[0; 64]).unwrap();
        for chunk in &chunks[5..] {
            writer
                .write_text_chunk(&ITXtChunk::new(&chunk.keyword, &chunk.text))
                .unwrap();
        }
    });
    let source = open(&bytes, true).unwrap();
    assert_eq!(source.text_chunks, chunks);
    assert_eq!(source.parameters.as_deref(), Some("legacy prompt"));

    let mask = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255])));
    let mask = encode(&mask, None, None).unwrap();
    let prepared = Prepared::new(source, &mask, None, false).unwrap();
    let generated = DynamicImage::ImageLuma8(GrayImage::new(8, 8));
    let output = prepared
        .composite(&encode(&generated, None, None).unwrap())
        .unwrap();
    assert_eq!(open(&output, true).unwrap().text_chunks, chunks);
    assert_prompts(&output, "forest", "");
    let mut decoder = png::Decoder::new(Cursor::new(output)).read_info().unwrap();
    decoder.finish().unwrap();
    assert_eq!(decoder.info().uncompressed_latin1_text.len(), 7);
    assert_eq!(decoder.info().utf8_text[0].keyword, "workflow");
}

#[test]
fn unreadable_text_chunks_are_skipped_individually() {
    let mut bytes = text_png(|writer| {
        writer
            .write_chunk(png::chunk::tEXt, b"missing separator")
            .unwrap();
        writer
            .write_chunk(png::chunk::zTXt, b"Comment\0\0bad zlib")
            .unwrap();
        writer
            .write_chunk(png::chunk::iTXt, b"Comment\0\0\0\0\0\xff")
            .unwrap();
        writer
            .write_chunk(png::chunk::tEXt, b"\0bad keyword")
            .unwrap();
        writer
            .write_chunk(png::chunk::tEXt, b"Bad CRC\0bad CRC")
            .unwrap();
        writer.write_image_data(&[0; 64]).unwrap();
        writer
            .write_text_chunk(&TEXtChunk::new("Description", "readable"))
            .unwrap();
    });
    let corrupt = bytes
        .windows(b"Bad CRC\0".len())
        .position(|part| part == b"Bad CRC\0")
        .unwrap();
    bytes[corrupt] ^= 1;
    let source = open(&bytes, true).unwrap();
    assert_eq!(
        source.text_chunks,
        vec![text_chunk("Description", "readable")]
    );
    assert_prompts(&bytes, "readable", "");
}
