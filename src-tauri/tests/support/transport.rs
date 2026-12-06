use crate::support::{GENERATED, MASK, Reply, SOURCE, Server, TOKEN};
use eir::nai::{self, InpaintBackend, NovelAIV5Backend, Request};
use std::{
    io::{Cursor, Write},
    time::{Duration, Instant},
};

fn request() -> Request {
    Request {
        size: (64, 64),
        steps: 14,
        scale: 4.0,
        sampler: Default::default(),
        n_samples: 2,
        strength: 0.65,
        model: nai::FULL.into(),
        prompt: "??".into(),
        negative_prompt: "noise".into(),
        image: SOURCE.to_vec(),
        mask: MASK.to_vec(),
    }
}

fn backend(server: &Server, timeout: Duration) -> NovelAIV5Backend {
    NovelAIV5Backend::local_mock(&server.origin, &server.origin, timeout).unwrap()
}

fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn request_payload(body: &[u8]) -> serde_json::Value {
    let marker = b"Content-Type: application/json\r\n\r\n";
    let start = body
        .windows(marker.len())
        .position(|part| part == marker)
        .unwrap()
        + marker.len();
    let payload = &body[start..];
    let end = payload.windows(2).position(|part| part == b"\r\n").unwrap();
    serde_json::from_slice(&payload[..end]).unwrap()
}

#[tokio::test]
async fn multipart_http1_content_length_response_zip_order_and_raw_png() {
    let archive = zip(&[
        ("2.PNG", GENERATED),
        ("metadata.json", b"{}"),
        ("1.png", SOURCE),
    ]);
    let server = Server::new(move |_| Reply::send(200, archive.clone())).await;
    let backend = backend(&server, Duration::from_secs(2));
    let mut input = request();
    input.steps = 28;
    input.scale = 5.5;
    input.sampler = nai::Sampler::Dpmpp2m;
    let results = backend.generate(TOKEN, input).await.unwrap();
    assert_eq!(results, [SOURCE, GENERATED]);
    let seen = server.seen.lock();
    let actual = &seen[0];
    assert_eq!(actual.line, "POST /ai/generate-image HTTP/1.1");
    assert!(
        actual
            .headers
            .contains(&format!("authorization: Bearer {TOKEN}\r\n"))
    );
    assert!(
        actual
            .headers
            .contains("user-agent: EagleInpaintReplacer/1.0")
    );
    assert!(
        actual
            .headers
            .contains(&format!("content-length: {}\r\n", actual.body.len()))
    );
    assert!(!actual.headers.contains("transfer-encoding"));
    assert!(actual.body.windows(SOURCE.len()).any(|part| part == SOURCE));
    assert!(actual.body.windows(MASK.len()).any(|part| part == MASK));
    let payload = request_payload(&actual.body);
    assert_eq!(payload["parameters"]["steps"], 28);
    assert_eq!(payload["parameters"]["scale"], 5.5);
    assert_eq!(payload["parameters"]["sampler"], "k_dpmpp_2m");
    assert_eq!(nai::DEFAULT_ORIGIN, "https://image.novelai.net");
}

#[tokio::test]
async fn medium_single_png_uses_fixed_steps_and_empty_negative() {
    let server = Server::new(|_| Reply::send(200, GENERATED)).await;
    let mut medium = request();
    medium.model = nai::MEDIUM.into();
    medium.n_samples = 1;
    medium.steps = 28;
    medium.sampler = nai::Sampler::Dpmpp2m;
    let result = backend(&server, Duration::from_secs(2))
        .generate(TOKEN, medium)
        .await
        .unwrap();
    assert_eq!(result, [GENERATED]);
    let seen = server.seen.lock();
    let data = request_payload(&seen[0].body);
    assert_eq!(data["parameters"]["steps"], 14);
    assert_eq!(data["parameters"]["sampler"], "k_euler_ancestral");
    assert_eq!(data["parameters"]["negative_prompt"], "");
    assert_eq!(
        data["parameters"]["v4_negative_prompt"]["caption"]["base_caption"],
        ""
    );
    let seed = data["parameters"]["seed"].as_u64().unwrap();
    assert!(seed > 0);
    assert_eq!(data["parameters"]["extra_noise_seed"], seed - 1);
}

#[tokio::test]
async fn transport_does_not_retry_disconnect() {
    let server = Server::new(|_| Reply::Drop).await;
    let error = backend(&server, Duration::from_secs(1))
        .generate(TOKEN, request())
        .await
        .unwrap_err();
    assert_eq!(error.status, 504);
    assert_eq!(server.count("POST "), 1);
}

#[tokio::test]
async fn transport_does_not_follow_redirect() {
    let server = Server::new(|_| Reply::Send {
        code: 307,
        body: vec![],
        headers: "Location: /must-not-be-called\r\n",
        delay: Duration::ZERO,
        drip: false,
    })
    .await;
    let error = backend(&server, Duration::from_secs(2))
        .generate(TOKEN, request())
        .await
        .unwrap_err();
    assert_eq!(error.status, 502);
    assert_eq!(server.count("POST "), 1);
    assert_eq!(server.count("must-not-be-called"), 0);
}

#[tokio::test]
async fn authentication_payment_and_rate_errors_are_single_attempt() {
    for code in [401, 402, 429] {
        let server = Server::new(move |_| Reply::send(code, TOKEN)).await;
        let error = backend(&server, Duration::from_secs(2))
            .generate(TOKEN, request())
            .await
            .unwrap_err();
        assert_eq!(error.status, code);
        assert_eq!(server.count("POST "), 1);
        assert!(!error.message.contains(TOKEN));
    }
}

#[tokio::test]
async fn gateway_error_mapping_and_token_redaction() {
    for (code, body, status) in [
        (400, format!(r#"{{"message":"refused {TOKEN}"}}"#), 400),
        (403, format!(r#"{{"message":"refused {TOKEN}"}}"#), 401),
        (403, format!("<html>{TOKEN}</html>"), 502),
        (500, format!(r#"{{"message":"failed {TOKEN}"}}"#), 502),
    ] {
        let server = Server::new(move |_| Reply::send(code, body.clone())).await;
        let error = backend(&server, Duration::from_secs(2))
            .generate(TOKEN, request())
            .await
            .unwrap_err();
        assert_eq!(error.status, status);
        assert!(!error.message.contains(TOKEN));
        if matches!(code, 400 | 500) {
            assert!(error.message.contains("[REDACTED]"));
        }
        assert_eq!(server.count("POST "), 1);
    }
}

#[tokio::test]
async fn deadline_overrides_dripping_response() {
    let server = Server::new(|_| Reply::Send {
        code: 200,
        body: vec![1; 100],
        headers: "",
        delay: Duration::from_millis(14),
        drip: true,
    })
    .await;
    let start = Instant::now();
    let error = backend(&server, Duration::from_millis(120))
        .generate(TOKEN, request())
        .await
        .unwrap_err();
    assert_eq!(error.status, 504);
    assert!(start.elapsed() < Duration::from_millis(850));
    assert_eq!(server.count("POST "), 1);
}

#[tokio::test]
async fn invalid_zip_contents_are_rejected() {
    let archives = [
        zip(&[
            ("a.png", GENERATED),
            ("b.png", GENERATED),
            ("c.png", GENERATED),
        ]),
        zip(&[("a.png", b"RIFFxxxxWEBP")]),
        zip(&[("a.txt", b"invalid")]),
        zip(&[(
            "wrong.png",
            &eir::imaging::encode(&image::DynamicImage::new_rgb8(8, 8), None, None).unwrap(),
        )]),
    ];
    for bytes in archives {
        let server = Server::new(move |_| Reply::send(200, bytes.clone())).await;
        let error = backend(&server, Duration::from_secs(2))
            .generate(TOKEN, request())
            .await
            .unwrap_err();
        assert_eq!(error.status, 502);
    }
}

#[tokio::test]
async fn duplicate_zip_names_are_rejected_even_when_library_collapses_them() {
    let mut archive = zip(&[("a.png", GENERATED), ("b.png", GENERATED)]);
    let name = b"b.png";
    for index in 0..archive.len() - name.len() {
        if &archive[index..index + name.len()] == name {
            archive[index] = b'a';
        }
    }
    let server = Server::new(move |_| Reply::send(200, archive.clone())).await;
    assert_eq!(
        backend(&server, Duration::from_secs(2))
            .generate(TOKEN, request())
            .await
            .unwrap_err()
            .status,
        502
    );
}

#[tokio::test]
async fn subscription_size_limit_and_loopback_get() {
    let server = Server::new(|_| Reply::send(200, vec![b' '; 64 * 1024 + 1])).await;
    assert_eq!(
        backend(&server, Duration::from_secs(2))
            .subscription(TOKEN)
            .await
            .unwrap_err()
            .status,
        502
    );
    assert_eq!(
        server.seen.lock()[0].line,
        "GET /user/subscription HTTP/1.1"
    );
    assert_eq!(server.count("POST "), 0);
}

#[tokio::test]
async fn webp_single_image_and_absent_token() {
    let image = image::load_from_memory(GENERATED).unwrap();
    let mut webp = Cursor::new(Vec::new());
    image.write_to(&mut webp, image::ImageFormat::WebP).unwrap();
    let webp = webp.into_inner();
    let reply = webp.clone();
    let server = Server::new(move |_| Reply::send(200, reply.clone())).await;
    let transport = backend(&server, Duration::from_secs(2));
    assert!(!transport.subscription("").await.unwrap().configured);
    assert_eq!(
        transport.generate("", request()).await.unwrap_err().status,
        400
    );
    assert_eq!(server.count("HTTP/1.1"), 0);
    assert_eq!(
        transport.generate(TOKEN, request()).await.unwrap(),
        vec![webp]
    );
}
