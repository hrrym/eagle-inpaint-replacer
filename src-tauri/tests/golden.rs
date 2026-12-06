use eir::{
    imaging::{self, Prepared},
    nai::{self, Request, Subscription},
    replacer::{self, Replacer, UndoMode},
};
use image::{DynamicImage, GenericImageView};
use serde::Deserialize;
use serde_json::Value;
use std::{fs, path::PathBuf};

const SOURCE: &[u8] = include_bytes!("../../tests/fixtures/source.png");
const MASK: &[u8] = include_bytes!("../../tests/fixtures/mask.png");
const PAINT: &[u8] = include_bytes!("../../tests/fixtures/underpaint.png");
const GENERATED: &[u8] = include_bytes!("../../tests/fixtures/generated.png");
const COMPOSITE: &[u8] = include_bytes!("../../tests/fixtures/composite.png");
const GRID: &[u8] = include_bytes!("../../tests/fixtures/grid.png");
const GUIDE: &[u8] = include_bytes!("../../tests/fixtures/guide_painted.png");

fn pixels(data: &[u8]) -> DynamicImage {
    imaging::open(data, false).unwrap().image
}

fn prepared(base: &[u8], paint: Option<&[u8]>) -> Prepared {
    Prepared::new(imaging::open(base, true).unwrap(), MASK, paint, false).unwrap()
}

#[test]
fn python_alpha_cutoff_and_8px_quantization() {
    let (_, grid) = prepared(SOURCE, None).request_images().unwrap();
    assert_eq!(pixels(&grid), pixels(GRID));
    assert_eq!(pixels(&grid).get_pixel(63, 0)[0], 0);
    assert_eq!(pixels(&grid).get_pixel(63, 63)[0], 255);
}

#[test]
fn python_underpaint_absent_present_and_candidate_base() {
    for (base, paint, expected) in [
        (
            SOURCE,
            None,
            include_bytes!("../../tests/fixtures/guide_no_paint.png").as_slice(),
        ),
        (SOURCE, Some(PAINT), GUIDE),
        (
            COMPOSITE,
            Some(PAINT),
            include_bytes!("../../tests/fixtures/guide_candidate_painted.png").as_slice(),
        ),
    ] {
        let (guide, _) = prepared(base, paint).request_images().unwrap();
        assert_eq!(pixels(&guide), pixels(expected));
    }
}

#[test]
fn python_feather_outside_exact_boundary_tolerance_and_alpha_preserved() {
    let expected = pixels(COMPOSITE);
    let actual = prepared(SOURCE, None).composite(GENERATED).unwrap();
    let output = imaging::open(&actual, true).unwrap();
    assert_eq!(
        output.parameters,
        Some("\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30d7}\u{30ed}\u{30f3}\u{30d7}\u{30c8} ☀".into())
    );
    let source = pixels(SOURCE);
    let mask = pixels(MASK);
    for y in 0..64 {
        for x in 0..64 {
            let actual = output.image.get_pixel(x, y);
            let original = source.get_pixel(x, y);
            assert_eq!(actual[3], original[3], "{x},{y}");
            if mask.get_pixel(x, y)[3] < 128 {
                assert_eq!(actual, original, "{x},{y}");
            } else if expected.get_pixel(x, y).0[..3] == [232, 225, 20] {
                assert_eq!(actual, expected.get_pixel(x, y), "{x},{y}");
            } else {
                for channel in 0..3 {
                    assert!(
                        actual[channel].abs_diff(expected.get_pixel(x, y)[channel]) <= 3,
                        "{x},{y},{channel}: {actual:?} vs {:?}",
                        expected.get_pixel(x, y)
                    );
                }
            }
        }
    }
    assert!(actual.windows(4).any(|window| window == b"iCCP"));
    assert!(actual.windows(4).any(|window| window == b"iTXt"));
}

#[derive(Deserialize)]
struct Crop {
    size: (u32, u32),
    bounds: [u32; 4],
    expected: Option<[u32; 4]>,
}

#[test]
fn python_crop_coordinates_and_rejections() {
    let rows: Vec<Crop> =
        serde_json::from_str(include_str!("../../tests/fixtures/crops.json")).unwrap();
    for row in rows {
        assert_eq!(
            imaging::crop_box(row.size, row.bounds).ok(),
            row.expected,
            "{:?}",
            row.bounds
        );
    }
}

#[derive(Deserialize)]
struct CostRow {
    request: CostInput,
    status: StatusInput,
    expected: Option<Value>,
}

#[derive(Deserialize)]
struct CostInput {
    size: (u32, u32),
    steps: u32,
    n_samples: u32,
    strength: f64,
    model: String,
}

#[derive(Deserialize)]
struct StatusInput {
    configured: bool,
    anlas_balance: Option<u64>,
    usage: Option<f64>,
    is_opus: bool,
    opus_quota_exhausted: bool,
}

#[test]
fn python_anlas_table_covers_steps_models_opus_samples_and_boundaries() {
    let rows: Vec<CostRow> =
        serde_json::from_str(include_str!("../../tests/fixtures/costs.json")).unwrap();
    for row in rows {
        let input = row.request;
        let status = row.status;
        let request = Request {
            size: input.size,
            steps: input.steps,
            scale: 4.0,
            sampler: Default::default(),
            n_samples: input.n_samples,
            strength: input.strength,
            model: input.model,
            prompt: String::new(),
            negative_prompt: String::new(),
            image: vec![],
            mask: vec![],
        };
        let status = Subscription {
            configured: status.configured,
            anlas_balance: status.anlas_balance,
            usage: status.usage,
            is_opus: status.is_opus,
            opus_quota_exhausted: status.opus_quota_exhausted,
        };
        let actual = nai::estimate(&request, &status)
            .ok()
            .map(|estimate| serde_json::to_value(estimate).unwrap());
        assert_eq!(
            actual, row.expected,
            "{:?}, {}",
            request.size, request.steps
        );
    }
}

#[test]
fn python_subscription_table_and_strict_types() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/subscriptions.json")).unwrap();
    for mut row in rows {
        let parsed = nai::parse_subscription(&row["payload"], 124.0);
        if row["expected"].is_null() {
            assert_eq!(parsed.unwrap_err().status, 502);
        } else {
            row["expected"]["nai_configured"] = row["expected"]["configured"].take();
            row["expected"]
                .as_object_mut()
                .unwrap()
                .remove("configured");
            assert_eq!(
                serde_json::to_value(parsed.unwrap()).unwrap(),
                row["expected"]
            );
        }
    }
}

#[test]
fn python_multipart_matches_every_byte() {
    let request = Request {
        size: (64, 64),
        steps: 14,
        scale: 4.0,
        sampler: Default::default(),
        n_samples: 1,
        strength: 0.65,
        model: nai::MEDIUM.into(),
        prompt: "\u{96ea}😀".into(),
        negative_prompt: "ignored".into(),
        image: GUIDE.to_vec(),
        mask: GRID.to_vec(),
    };
    assert_eq!(
        nai::multipart(&request, "12345678123456781234567812345678", 42),
        include_bytes!("../../tests/fixtures/multipart.bin").as_slice()
    );
}

#[test]
fn python_filename_sanitization() {
    let names: Vec<(String, String)> =
        serde_json::from_str(include_str!("../../tests/fixtures/names.json")).unwrap();
    for (input, expected) in names {
        assert_eq!(replacer::sanitize_name(&input), expected);
    }
}

#[test]
fn python_backups_and_checkpoint_restore_with_dunce_path() {
    let temp = tempfile::tempdir().unwrap();
    let library = temp.path().join("test.library");
    let target = library.join("images/item1.info/Fixture.png");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, GENERATED).unwrap();
    let target = dunce::canonicalize(&target).unwrap();
    #[cfg(windows)]
    assert!(!target.display().to_string().starts_with(r"\\?\"));
    let backup = temp.path().join("backups");
    let folder = backup.join("folder");
    fs::create_dir_all(&folder).unwrap();
    let fixtures =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/legacy_backups");
    for file in fs::read_dir(fixtures).unwrap() {
        let file = file.unwrap();
        if file.path().extension().unwrap() == "json" {
            let mut saved: Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
            assert_eq!(saved["path"], "$TARGET");
            saved["path"] = serde_json::to_value(&target).unwrap();
            fs::write(
                folder.join(file.file_name()),
                serde_json::to_vec(&saved).unwrap(),
            )
            .unwrap();
        } else {
            fs::copy(file.path(), folder.join(file.file_name())).unwrap();
        }
    }
    let item = eir::eagle::Item {
        id: "item1".into(),
        name: "Fixture".into(),
        ext: "png".into(),
        folders: vec!["folder".into()],
        width: None,
        height: None,
    };
    let replacer = Replacer::new(
        &backup,
        &dunce::canonicalize(library).unwrap(),
        "folder",
        &item,
        &target,
    )
    .unwrap();
    assert_eq!(replacer.revision_status(), (true, true));
    replacer.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&target).unwrap(), COMPOSITE);
    replacer.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&target).unwrap(), SOURCE);
    assert_eq!(replacer.revision_status(), (true, false));
    let checkpoint: Value =
        serde_json::from_slice(&fs::read(folder.join("item1_Fixture_orig.undo.json")).unwrap())
            .unwrap();
    assert_eq!(checkpoint["path"], serde_json::to_value(target).unwrap());
    assert_eq!(checkpoint["sha256"], replacer::digest(SOURCE));
    assert_eq!(checkpoint["original_pending"], false);
}

#[test]
fn png_parameters_latin1_compressed_and_utf8() {
    let image = pixels(SOURCE);
    let latin = imaging::encode(&image, Some("Café"), None).unwrap();
    let unicode = imaging::encode(&image, Some("\u{96ea}"), None).unwrap();
    assert!(latin.windows(4).any(|w| w == b"tEXt"));
    assert!(unicode.windows(4).any(|w| w == b"iTXt"));
    let mut compressed = vec![];
    let mut encoder = png::Encoder::new(&mut compressed, 64, 64);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .add_ztxt_chunk("parameters".into(), "Café".into())
        .unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(image.as_bytes()).unwrap();
    writer.finish().unwrap();
    for (data, expected) in [(latin, "Café"), (unicode, "\u{96ea}"), (compressed, "Café")] {
        assert_eq!(
            imaging::open(&data, true).unwrap().parameters.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn color_modes_and_alpha_are_preserved() {
    use image::{ColorType, Luma, LumaA, Rgb, Rgba};
    for image in [
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(64, 64, Rgb([30, 70, 170]))),
        DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            64,
            64,
            Rgba([30, 70, 170, 11]),
        )),
        DynamicImage::ImageLuma8(image::GrayImage::from_pixel(64, 64, Luma([37]))),
        DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_pixel(64, 64, LumaA([37, 19]))),
    ] {
        let source = imaging::encode(&image, None, Some(b"fixture profile")).unwrap();
        let output = prepared(&source, None).composite(GENERATED).unwrap();
        let result = pixels(&output);
        assert_eq!(result.color(), image.color());
        assert!(output.windows(4).any(|w| w == b"iCCP"));
        if matches!(image.color(), ColorType::Rgba8 | ColorType::La8) {
            assert_eq!(result.get_pixel(30, 34)[3], image.get_pixel(30, 34)[3]);
        }
    }
}

#[test]
fn python_rgb_transparency_and_low_bit_grayscale_match_pixels_mode_and_icc() {
    const CASES: &[(&[u8], &[u8], image::ColorType, bool)] = &[
        (
            include_bytes!("../../tests/fixtures/rgb_trns.png"),
            include_bytes!("../../tests/fixtures/rgb_trns_composite.png"),
            image::ColorType::Rgb8,
            true,
        ),
        (
            include_bytes!("../../tests/fixtures/gray1.png"),
            include_bytes!("../../tests/fixtures/gray1_composite.png"),
            image::ColorType::Rgb8,
            false,
        ),
        (
            include_bytes!("../../tests/fixtures/gray2.png"),
            include_bytes!("../../tests/fixtures/gray2_composite.png"),
            image::ColorType::L8,
            true,
        ),
        (
            include_bytes!("../../tests/fixtures/gray4.png"),
            include_bytes!("../../tests/fixtures/gray4_composite.png"),
            image::ColorType::L8,
            true,
        ),
    ];
    for (source, expected, color, profile) in CASES {
        let output = prepared(source, None).composite(GENERATED).unwrap();
        let actual = pixels(&output);
        let expected = pixels(expected);
        assert_eq!(actual.color(), *color);
        assert_eq!(output.windows(4).any(|chunk| chunk == b"iCCP"), *profile);
        assert!(
            actual
                .as_bytes()
                .iter()
                .zip(expected.as_bytes())
                .all(|(a, b)| a.abs_diff(*b) <= 3)
        );
    }
}

#[test]
fn animation_oversized_and_non_png_are_rejected() {
    let mut bytes = vec![];
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_animated(2, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0; 4]).unwrap();
    writer.write_image_data(&[0; 4]).unwrap();
    writer.finish().unwrap();
    assert!(imaging::open(&bytes, true).is_err());
    assert!(imaging::open(b"not an image", true).is_err());
    let oversized = DynamicImage::new_luma8(2048, 1600);
    assert!(imaging::open(&imaging::encode(&oversized, None, None).unwrap(), true).is_err());
}

#[test]
fn decoded_payload_budget_is_combined() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let each = STANDARD.encode(vec![0; 11 * 1024 * 1024]);
    assert_eq!(
        imaging::decode_inputs(Some(&each), Some(&each))
            .unwrap_err()
            .status,
        413
    );
    assert_eq!(
        imaging::decode_inputs(Some("!!!"), None)
            .unwrap_err()
            .status,
        400
    );
}
