use crate::{
    eagle::loopback,
    error::{AppError, Result, redact},
    imaging::{self, MAX_PIXELS, OPUS_PIXELS, PNG_MAGIC},
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Read},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

pub const FULL: &str = "nai-diffusion-5-full-inpainting";
pub const MEDIUM: &str = "nai-diffusion-5-full-medium-inpainting";
pub const DEFAULT_ORIGIN: &str = "https://image.novelai.net";
const MAX_RESULT: usize = 64 * 1024 * 1024;

pub fn default_steps() -> u32 {
    14
}

pub fn default_scale() -> f64 {
    4.0
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub enum Sampler {
    #[default]
    #[serde(rename = "k_euler_ancestral")]
    EulerAncestral,
    #[serde(rename = "k_euler")]
    Euler,
    #[serde(rename = "k_dpmpp_2m")]
    Dpmpp2m,
}

pub struct Request {
    pub size: (u32, u32),
    pub steps: u32,
    pub scale: f64,
    pub sampler: Sampler,
    pub n_samples: u32,
    pub strength: f64,
    pub model: String,
    pub prompt: String,
    pub negative_prompt: String,
    pub image: Vec<u8>,
    pub mask: Vec<u8>,
}

impl Request {
    fn effective_steps(&self) -> u32 {
        if self.model == MEDIUM {
            default_steps()
        } else {
            self.steps
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Subscription {
    #[serde(rename = "nai_configured")]
    pub configured: bool,
    pub anlas_balance: Option<u64>,
    pub usage: Option<f64>,
    pub is_opus: bool,
    pub opus_quota_exhausted: bool,
}

#[derive(Debug, Serialize)]
pub struct Estimate {
    pub estimated_anlas: u64,
    pub unit_cost: u64,
    pub opus_discount: u32,
    pub max_n_samples: u32,
}

pub fn estimate(req: &Request, status: &Subscription) -> Result<Estimate> {
    let (w, h) = req.size;
    let pixels = u64::from(w) * u64::from(h);
    if !matches!(req.model.as_str(), FULL | MEDIUM) {
        return Err(AppError::invalid("Unsupported V5 inpainting model"));
    }
    if w.min(h) < 64 || w % 64 != 0 || h % 64 != 0 || pixels > MAX_PIXELS {
        return Err(AppError::invalid(
            "Request dimensions must be multiples of 64 within the supported pixel area",
        ));
    }
    if !(1..=50).contains(&req.steps) || !(0.1..=1.0).contains(&req.strength) {
        return Err(AppError::coded(
            400,
            "invalid_generation_settings",
            "Invalid steps or inpaint strength",
        ));
    }
    if !(0.0..=10.0).contains(&req.scale) {
        return Err(AppError::coded(
            400,
            "invalid_generation_settings",
            "Invalid guidance scale",
        ));
    }
    let max_n_samples = if pixels <= OPUS_PIXELS { 4 } else { 1 };
    if !(1..=max_n_samples).contains(&req.n_samples) {
        return Err(AppError::coded(
            400,
            "invalid_sample_count",
            "Invalid sample count at this resolution",
        ));
    }
    let steps = req.effective_steps();
    let factor = if req.model == MEDIUM {
        1.0 / 1.06521739
    } else {
        1.0
    };
    let base = ((pixels as f64)
        * (2.951823174884865e-6 + 5.753298233447344e-7 * f64::from(steps) * factor))
        .ceil();
    let unit_cost = ((base * 1.5 * req.strength).ceil() as u64).max(2);
    if unit_cost > 140 {
        return Err(AppError::coded(
            400,
            "per_image_cost_exceeded",
            "Estimated per-image cost exceeds the V5 limit",
        ));
    }
    let opus_discount = u32::from(
        status.is_opus
            && !status.opus_quota_exhausted
            && status.usage.unwrap_or(0.0) > 0.0
            && steps <= 28
            && pixels <= OPUS_PIXELS,
    );
    Ok(Estimate {
        estimated_anlas: unit_cost * u64::from(req.n_samples - opus_discount),
        unit_cost,
        opus_discount,
        max_n_samples,
    })
}

pub fn parse_subscription(value: &Value, now: f64) -> Result<Subscription> {
    fn parse(value: &Value, now: f64) -> Option<Subscription> {
        fn integer(value: Option<&Value>) -> Option<u64> {
            value.map_or(Some(0), Value::as_u64)
        }
        fn percent(value: Option<&Value>) -> Option<f64> {
            value.map_or(Some(0.0), |v| {
                v.as_f64().filter(|n| n.is_finite()).map(|n| n.max(0.0))
            })
        }
        let balance = value.get("trainingStepsLeft")?;
        let balance = if let Some(object) = balance.as_object() {
            if object.is_empty() {
                return None;
            }
            integer(object.get("fixedTrainingStepsLeft"))?
                .checked_add(integer(object.get("purchasedTrainingSteps"))?)?
        } else {
            balance.as_u64()?
        };
        let mut exhausted = false;
        let usage = match value.get("usage") {
            Some(Value::Object(fields)) => {
                exhausted = fields
                    .get("isNegative")
                    .is_some_and(|v| v != &Value::Bool(false));
                let regular = if exhausted {
                    0.0
                } else {
                    percent(fields.get("percent"))?
                };
                let sum =
                    regular + percent(fields.get("purchasedPercent").filter(|v| !v.is_null()))?;
                if !sum.is_finite() {
                    return None;
                }
                Some(sum)
            }
            Some(number) if !number.is_null() => Some(percent(Some(number))?),
            _ => None,
        };
        let active = match value.get("expiresAt").filter(|v| !v.is_null()) {
            Some(expiry) => expiry.as_f64().is_some_and(|seconds| seconds > now),
            None => value["active"] == true,
        } || matches!(value["accountType"].as_u64(), Some(1..=4));
        Some(Subscription {
            configured: true,
            anlas_balance: Some(balance),
            usage,
            is_opus: value["tier"].as_u64() == Some(3) && active,
            opus_quota_exhausted: exhausted,
        })
    }
    parse(value, now).ok_or_else(|| AppError::new(502, "Invalid NovelAI subscription response"))
}

#[async_trait]
pub trait InpaintBackend: Send + Sync {
    async fn subscription(&self, token: &str) -> Result<Subscription>;
    async fn generate(&self, token: &str, request: Request) -> Result<Vec<Vec<u8>>>;
}

pub struct NovelAIV5Backend {
    image: Url,
    subscription: Url,
    timeout: Duration,
    http: reqwest::Client,
}

impl NovelAIV5Backend {
    pub fn production() -> Result<Self> {
        let origin = Url::parse(DEFAULT_ORIGIN).expect("constant NovelAI URL");
        Self::build(origin.clone(), origin, Duration::from_secs(90))
    }

    pub fn local_mock(image: &str, subscription: &str, timeout: Duration) -> Result<Self> {
        Self::build(loopback(image)?, loopback(subscription)?, timeout)
    }

    fn build(image: Url, subscription: Url, timeout: Duration) -> Result<Self> {
        let http = reqwest::Client::builder()
            .http1_only()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .user_agent("EagleInpaintReplacer/1.0")
            .build()
            .map_err(|_| AppError::internal())?;
        Ok(Self {
            image,
            subscription,
            timeout,
            http,
        })
    }

    async fn request(
        &self,
        request: reqwest::RequestBuilder,
        token: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let transport = || AppError::new(504, "NovelAI connection failed or timed out");
        if token.is_empty() {
            return Err(AppError::invalid("NAI_API_TOKEN is not configured"));
        }
        tokio::time::timeout(timeout, async {
            let mut response = request
                .bearer_auth(token)
                .send()
                .await
                .map_err(|_| transport())?;
            let code = response.status().as_u16();
            let success = response.status().is_success();
            let cap = if success {
                limit
            } else if matches!(code, 400 | 403 | 500) {
                8192
            } else {
                0
            };
            let mut bytes = vec![];
            while success || bytes.len() < cap {
                let Some(chunk) = response.chunk().await.map_err(|_| transport())? else {
                    break;
                };
                if success && chunk.len() > cap - bytes.len() {
                    return Err(AppError::new(
                        502,
                        "NovelAI response exceeded the size limit",
                    ));
                }
                bytes.extend_from_slice(&chunk[..chunk.len().min(cap - bytes.len())]);
            }
            if success {
                Ok(bytes)
            } else {
                Err(http_error(code, &bytes, token))
            }
        })
        .await
        .map_err(|_| transport())?
    }
}

fn http_error(code: u16, data: &[u8], token: &str) -> AppError {
    let parsed: Value = serde_json::from_slice(data).unwrap_or(Value::Null);
    match code {
        401 => AppError::new(401, "NovelAI authentication failed"),
        403 if parsed.is_object() => AppError::new(401, "NovelAI authentication failed"),
        403 => AppError::new(502, "NovelAI gateway blocked the request"),
        402 => AppError::new(402, "Insufficient Anlas or generation quota"),
        429 => AppError::new(429, "NovelAI rate limit reached"),
        _ => {
            let message = parsed["message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("NovelAI request failed");
            let message: String = redact(message, token).chars().take(300).collect();
            AppError::new(if code == 400 { 400 } else { 502 }, message)
        }
    }
}

#[async_trait]
impl InpaintBackend for NovelAIV5Backend {
    async fn subscription(&self, token: &str) -> Result<Subscription> {
        if token.is_empty() {
            return Ok(Subscription::default());
        }
        let endpoint = self
            .subscription
            .join("/user/subscription")
            .expect("constant API path");
        let bytes = self
            .request(
                self.http.get(endpoint),
                token,
                64 * 1024,
                self.timeout.min(Duration::from_secs(10)),
            )
            .await?;
        let value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::new(502, "Invalid NovelAI subscription response"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        parse_subscription(&value, now)
    }

    async fn generate(&self, token: &str, request: Request) -> Result<Vec<Vec<u8>>> {
        estimate(&request, &Subscription::default())?;
        let endpoint = self
            .image
            .join("/ai/generate-image")
            .expect("constant API path");
        let boundary = uuid::Uuid::new_v4().simple().to_string();
        let seed_bytes = *uuid::Uuid::new_v4().as_bytes();
        let seed = u32::from_be_bytes(seed_bytes[..4].try_into().expect("four bytes")).max(1);
        let body = multipart(&request, &boundary, seed);
        let builder = self
            .http
            .post(endpoint)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        let data = self
            .request(builder, token, MAX_RESULT, self.timeout)
            .await?;
        tokio::task::spawn_blocking(move || decode_result(data, &request))
            .await
            .map_err(|_| AppError::new(502, "Invalid NovelAI generation result"))?
    }
}

pub fn multipart(req: &Request, boundary: &str, seed: u32) -> Vec<u8> {
    let negative = if req.model == MEDIUM {
        ""
    } else {
        &req.negative_prompt
    };
    let payload = json!({
        "input": req.prompt, "model": req.model, "action": "infill", "image": "image", "mask": "mask",
        "parameters": {
            "params_version": 4, "width": req.size.0, "height": req.size.1,
            "steps": req.effective_steps(), "n_samples": req.n_samples, "scale": req.scale,
            "sampler": if req.model == MEDIUM { Sampler::EulerAncestral } else { req.sampler }, "noise_schedule": "native", "cfg_rescale": 0.0,
            "seed": seed, "extra_noise_seed": seed.saturating_sub(1), "add_original_image": false,
            "image_format": "png", "negative_prompt": negative,
            "v4_prompt": {"caption": {"base_caption": req.prompt, "char_captions": []}, "use_coords": false, "use_order": true},
            "v4_negative_prompt": {"caption": {"base_caption": negative, "char_captions": []}, "legacy_uc": false},
            "image": "image", "mask": "mask", "inpaintImg2ImgStrength": req.strength,
            "img2img": {"strength": req.strength, "color_correct": true}
        }
    });
    let json = python_json(&payload);
    let mut output = Vec::new();
    for (name, mime, part) in [
        ("image", "image/png", req.image.as_slice()),
        ("mask", "image/png", req.mask.as_slice()),
        ("request", "application/json", json.as_bytes()),
    ] {
        output.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"blob\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
        output.extend_from_slice(part);
        output.extend_from_slice(b"\r\n");
    }
    output.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    output
}

fn python_json(value: &Value) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    let mut string = false;
    let mut escaped = false;
    for ch in value.to_string().chars() {
        match ch {
            '"' if !escaped => {
                string = !string;
                output.push(ch);
            }
            ':' | ',' if !string => {
                output.push(ch);
                output.push(' ');
            }
            c if c >= '\u{7f}' => {
                for code in c.encode_utf16(&mut [0; 2]) {
                    write!(output, "\\u{code:04x}").unwrap();
                }
            }
            _ => output.push(ch),
        }
        escaped = ch == '\\' && !escaped;
    }
    output
}

fn decode_result(data: Vec<u8>, req: &Request) -> Result<Vec<Vec<u8>>> {
    fn unpack(data: Vec<u8>, samples: u32) -> Option<Vec<Vec<u8>>> {
        if !data.starts_with(b"PK") {
            return (data.starts_with(PNG_MAGIC)
                || (data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP")))
            .then_some(vec![data]);
        }
        let mut zip = zip::ZipArchive::new(Cursor::new(data.as_slice())).ok()?;
        if !unique_zip_entries(
            &data,
            zip.central_directory_start().try_into().ok()?,
            zip.len(),
        ) {
            return None;
        }
        let mut entries = vec![];
        let mut remaining = MAX_RESULT as u64;
        for index in 0..zip.len() {
            let entry = zip.by_index(index).ok()?;
            if entry.is_dir() || !entry.name().to_ascii_lowercase().ends_with(".png") {
                continue;
            }
            remaining = remaining.checked_sub(entry.size())?;
            entries.push((entry.name().to_owned(), index, entry.size()));
        }
        if !(1..=samples as usize).contains(&entries.len()) {
            return None;
        }
        entries.sort_unstable();
        entries
            .into_iter()
            .map(|(_, index, size)| {
                let mut png = Vec::new();
                zip.by_index(index)
                    .ok()?
                    .take(size + 1)
                    .read_to_end(&mut png)
                    .ok()?;
                (png.len() as u64 == size && png.starts_with(PNG_MAGIC)).then_some(png)
            })
            .collect()
    }
    let bad = || AppError::new(502, "Invalid NovelAI generation result");
    let images = unpack(data, req.n_samples).ok_or_else(bad)?;
    for data in &images {
        let result = imaging::open(data, false).map_err(|_| bad())?;
        if (result.image.width(), result.image.height()) != req.size {
            return Err(bad());
        }
    }
    Ok(images)
}

fn unique_zip_entries(bytes: &[u8], start: usize, unique_count: usize) -> bool {
    // ZipArchive indexes entries by name and collapses duplicates. Count the
    // original central-directory entries before trusting its index.
    let Some(mut directory) = bytes.get(start..) else {
        return false;
    };
    for _ in 0..unique_count {
        let Some(header) = directory.get(..46).filter(|h| h.starts_with(b"PK\x01\x02")) else {
            return false;
        };
        let variable_len: usize = header[28..34]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|n| usize::from(u16::from_le_bytes(*n)))
            .sum();
        let Some(next) = directory.get(46 + variable_len..) else {
            return false;
        };
        directory = next;
    }
    !directory.starts_with(b"PK\x01\x02")
}
