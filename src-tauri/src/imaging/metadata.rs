use flate2::read::GzDecoder;
use image::RgbaImage;
use serde_json::Value;
use std::{collections::HashSet, io::Read};

use super::PNG_MAGIC;

const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
const MAX_STEALTH_COMPRESSED: usize = 1024 * 1024;
const MAX_STEALTH_JSON: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct PngTextChunk {
    pub keyword: String,
    pub text: String,
}

pub(super) fn valid_keyword(keyword: &str) -> bool {
    (1..=79).contains(&keyword.chars().count())
        && keyword
            .chars()
            .all(|c| matches!(c, ' '..='~' | '\u{a1}'..='\u{ff}'))
        && !keyword.starts_with(' ')
        && !keyword.ends_with(' ')
        && !keyword.contains("  ")
}

pub(super) fn read_text_chunks(bytes: &[u8]) -> Vec<PngTextChunk> {
    // The PNG decoder groups text by type and may reject malformed text fields.
    // Walk the chunk framing separately to preserve file order and isolate bad entries.
    let mut remaining = &bytes[PNG_MAGIC.len()..];
    let mut budget = MAX_TEXT_BYTES;
    let mut chunks = Vec::new();
    while let Some((length, rest)) = remaining.split_first_chunk::<4>() {
        let length = u32::from_be_bytes(*length) as usize;
        let Some((kind, rest)) = rest.split_first_chunk::<4>() else {
            break;
        };
        if kind == b"IEND" {
            break;
        }
        let Some((data, rest)) = rest.split_at_checked(length) else {
            break;
        };
        let Some((crc, rest)) = rest.split_first_chunk::<4>() else {
            break;
        };
        remaining = rest;
        if matches!(kind, b"tEXt" | b"zTXt" | b"iTXt") {
            let mut checksum = crc32fast::Hasher::new();
            checksum.update(kind);
            checksum.update(data);
            if checksum.finalize() == u32::from_be_bytes(*crc)
                && let Some(chunk) = decode_text(kind, data, budget)
            {
                budget -= chunk.keyword.len() + chunk.text.len();
                chunks.push(chunk);
            }
        }
    }
    chunks
}

fn split_at_nul(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let index = bytes.iter().position(|&byte| byte == 0)?;
    Some((&bytes[..index], &bytes[index + 1..]))
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

fn decode_text(kind: &[u8; 4], data: &[u8], budget: usize) -> Option<PngTextChunk> {
    let (keyword, _) = split_at_nul(&data[..data.len().min(80)])?;
    let data = &data[keyword.len() + 1..];
    let keyword = latin1(keyword);
    let budget = budget.checked_sub(keyword.len())?;
    if !valid_keyword(&keyword) {
        return None;
    }
    let decompress = |bytes| fdeflate::decompress_to_vec_bounded(bytes, budget).ok();
    let text = match kind {
        b"tEXt" if data.len() <= budget => latin1(data),
        b"zTXt" => latin1(&decompress(data.strip_prefix(&[0])?)?),
        b"iTXt" => {
            let (&[flag, method], data) = data.split_first_chunk::<2>()?;
            let (language, data) = split_at_nul(data)?;
            let (translated, text) = split_at_nul(data)?;
            if !language.is_ascii() || std::str::from_utf8(translated).is_err() {
                return None;
            }
            match (flag, method) {
                (0, _) if text.len() <= budget => std::str::from_utf8(text).ok()?.into(),
                (1, 0) => String::from_utf8(decompress(text)?).ok()?,
                _ => return None,
            }
        }
        _ => return None,
    };
    (text.len() <= budget && !text.contains('\0')).then_some(PngTextChunk { keyword, text })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Prompts {
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
}

pub(super) fn read_prompts(chunks: &[PngTextChunk], stealth_image: Option<&RgbaImage>) -> Prompts {
    let texts = |keyword| {
        chunks
            .iter()
            .filter(move |chunk| chunk.keyword == keyword)
            .map(|chunk| chunk.text.as_str())
    };
    texts("Comment")
        .filter_map(|text| serde_json::from_str(text).ok())
        .find_map(|json| json_prompts(&json))
        .or_else(|| texts("parameters").find_map(parameter_prompts))
        .or_else(|| texts("Description").find_map(|text| prompts(text, "")))
        .or_else(|| stealth_image.and_then(stealth_prompts))
        .unwrap_or_default()
}

fn prompts(positive: &str, negative: &str) -> Option<Prompts> {
    let positive = positive.trim();
    (!positive.is_empty()).then(|| Prompts {
        prompt: Some(positive.into()),
        negative_prompt: Some(negative.trim().into()),
    })
}

fn caption(metadata: &Value, key: &str) -> Option<String> {
    let caption = &metadata[key]["caption"];
    let base = caption["base_caption"].as_str()?.trim();
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for part in std::iter::once(base).chain(
        caption["char_captions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["char_caption"].as_str().map(str::trim)),
    ) {
        if !part.is_empty() && seen.insert(part) {
            parts.push(part);
        }
    }
    Some(parts.join("\n"))
}

fn json_prompts(metadata: &Value) -> Option<Prompts> {
    let positive = caption(metadata, "v4_prompt");
    let positive = positive
        .as_deref()
        .or_else(|| metadata["prompt"].as_str())?;
    let negative = caption(metadata, "v4_negative_prompt");
    let negative = negative
        .as_deref()
        .or_else(|| metadata["uc"].as_str())
        .or_else(|| metadata["negative_prompt"].as_str())
        .unwrap_or_default();
    prompts(positive, negative)
}

fn parameter_prompts(text: &str) -> Option<Prompts> {
    const NEGATIVE: &str = "Negative prompt:";
    if let Ok(json @ Value::Object(_)) = serde_json::from_str(text) {
        return json_prompts(&json);
    }
    let mut negative = None;
    let mut end = text.len();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line
            .trim_start()
            .strip_prefix("Steps:")
            .is_some_and(|rest| rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        {
            end = offset;
            break;
        }
        if offset != 0
            && negative.is_none()
            && line
                .get(..NEGATIVE.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(NEGATIVE))
        {
            negative = Some(offset);
        }
        offset += line.len();
    }
    match negative {
        Some(start) => prompts(&text[..start], &text[start + NEGATIVE.len()..end]),
        None => prompts(&text[..end], ""),
    }
}

fn stealth_prompts(image: &RgbaImage) -> Option<Prompts> {
    const HEADER_BITS: usize = (b"stealth_pngcomp".len() + size_of::<u32>()) * 8;
    let mut alpha =
        (0..image.width()).flat_map(|x| (0..image.height()).map(move |y| image[(x, y)][3] & 1));
    let mut read_byte = || (0..8).try_fold(0, |byte, _| Some((byte << 1) | alpha.next()?));
    let mut magic = [0; 15];
    for byte in &mut magic {
        *byte = read_byte()?;
    }
    let compressed = match &magic {
        b"stealth_pngcomp" => true,
        b"stealth_pnginfo" => false,
        _ => return None,
    };
    let mut length = [0; 4];
    for byte in &mut length {
        *byte = read_byte()?;
    }
    let bits = u32::from_be_bytes(length) as usize;
    let bytes = bits / 8;
    let limit = if compressed {
        MAX_STEALTH_COMPRESSED
    } else {
        MAX_STEALTH_JSON
    };
    let capacity = image.as_raw().len() / 4;
    if bytes == 0 || !bits.is_multiple_of(8) || bits > capacity - HEADER_BITS || bytes > limit {
        return None;
    }
    let data: Vec<u8> = (0..bytes).map(|_| read_byte()).collect::<Option<_>>()?;
    let json = if compressed {
        let mut decoded = Vec::new();
        GzDecoder::new(data.as_slice())
            .take((MAX_STEALTH_JSON + 1) as u64)
            .read_to_end(&mut decoded)
            .ok()?;
        if decoded.len() > MAX_STEALTH_JSON {
            return None;
        }
        serde_json::from_slice::<Value>(&decoded).ok()?
    } else {
        serde_json::from_slice::<Value>(&data).ok()?
    };
    let comment = &json["Comment"];
    let comment_prompts = if let Some(text) = comment.as_str() {
        serde_json::from_str(text)
            .ok()
            .and_then(|value| json_prompts(&value))
    } else {
        json_prompts(comment)
    };
    comment_prompts
        .or_else(|| json_prompts(&json))
        .or_else(|| prompts(json["Description"].as_str()?, ""))
}
