use crate::support::{GENERATED, SOURCE};
use eir::{
    eagle::{Item, item_path},
    imaging,
    replacer::{Replacer, UndoMode, digest},
};
use image::DynamicImage;
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime},
};

struct Revision {
    _root: tempfile::TempDir,
    library: PathBuf,
    backup: PathBuf,
    image: PathBuf,
    item: Item,
}

impl Revision {
    fn new(extension: &str, data: &[u8]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("pictures.library");
        let path = crate::support::place(&library, "item1", &format!("Fixture.{extension}"), data);
        let backup = root.path().join("backups");
        fs::create_dir(&backup).unwrap();
        Self {
            library: dunce::canonicalize(library).unwrap(),
            backup: dunce::canonicalize(backup).unwrap(),
            image: dunce::canonicalize(path).unwrap(),
            _root: root,
            item: Item {
                id: "item1".into(),
                name: "Fixture".into(),
                ext: extension.into(),
                folders: vec!["folder".into()],
                width: None,
                height: None,
            },
        }
    }

    fn replacer(&self) -> Replacer<'_> {
        Replacer::new(
            &self.backup,
            &self.library,
            "folder",
            &self.item,
            &self.image,
        )
        .unwrap()
    }
    fn original_backup(&self) -> PathBuf {
        self.backup
            .join(format!("folder/item1_Fixture_orig.{}", self.item.ext))
    }
}

#[test]
fn replace_preserves_mtime_and_keeps_the_original_permanently() {
    let fixture = Revision::new("png", SOURCE);
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_660_000_000);
    fs::File::options()
        .write(true)
        .open(&fixture.image)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let replacer = fixture.replacer();
    replacer
        .replace_direct(GENERATED, &fixture.image, &digest(SOURCE), false)
        .unwrap();
    assert_eq!(
        fs::metadata(&fixture.image).unwrap().modified().unwrap(),
        stamp
    );
    assert_eq!(fs::read(fixture.original_backup()).unwrap(), SOURCE);
    assert_eq!(fs::read(&fixture.image).unwrap(), GENERATED);
    replacer
        .replace_direct(SOURCE, &fixture.image, &digest(GENERATED), false)
        .unwrap();
    assert_eq!(fs::read(fixture.original_backup()).unwrap(), SOURCE);
    assert_eq!(
        fs::metadata(&fixture.image).unwrap().modified().unwrap(),
        stamp
    );
}

#[test]
fn replacement_rejects_wrong_dimensions_and_same_mtime_sha_conflict() {
    let fixture = Revision::new("png", SOURCE);
    let replacer = fixture.replacer();
    let wrong = imaging::encode(&DynamicImage::new_rgb8(8, 8), None, None).unwrap();
    assert_eq!(
        replacer
            .replace_direct(&wrong, &fixture.image, &digest(SOURCE), false)
            .err()
            .unwrap()
            .status,
        400
    );
    let timestamp = fs::metadata(&fixture.image).unwrap().modified().unwrap();
    fs::write(&fixture.image, GENERATED).unwrap();
    fs::File::options()
        .write(true)
        .open(&fixture.image)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    assert_eq!(
        replacer
            .replace_direct(SOURCE, &fixture.image, &digest(SOURCE), false)
            .err()
            .unwrap()
            .code,
        Some("image_conflict")
    );
    assert!(!fixture.original_backup().exists());
}

#[test]
fn original_previous_retention_and_reopened_checkpoint_branch() {
    let fixture = Revision::new("png", SOURCE);
    let replacer = fixture.replacer();
    let mut revisions = vec![SOURCE.to_vec()];
    for i in 1..9 {
        let pixels = image::RgbImage::from_pixel(64, 64, image::Rgb([10 * i, 0, 0]));
        let bytes = imaging::encode(&DynamicImage::ImageRgb8(pixels), None, None).unwrap();
        replacer
            .replace_direct(
                &bytes,
                &fixture.image,
                &digest(revisions.last().unwrap()),
                false,
            )
            .unwrap();
        revisions.push(bytes);
    }
    let checkpoint = fixture.backup.join("folder/item1_Fixture_orig.undo.json");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
    assert_eq!(saved["previous"].as_array().unwrap().len(), 5);
    assert_eq!(
        fs::read_dir(fixture.backup.join("folder")).unwrap().count(),
        7
    );
    let restarted = fixture.replacer();
    restarted.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&fixture.image).unwrap(), revisions[7]);
    restarted.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&fixture.image).unwrap(), revisions[6]);
    restarted
        .replace_direct(GENERATED, &fixture.image, &digest(&revisions[6]), false)
        .unwrap();
    let reopened = fixture.replacer();
    reopened.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&fixture.image).unwrap(), revisions[6]);
    reopened.undo(UndoMode::Previous, None, false).unwrap();
    assert_eq!(fs::read(&fixture.image).unwrap(), revisions[5]);
    reopened.undo(UndoMode::Original, None, false).unwrap();
    assert_eq!(fs::read(&fixture.image).unwrap(), SOURCE);
    assert_eq!(reopened.revision_status(), (true, false));
    assert_eq!(
        reopened
            .undo(UndoMode::Previous, None, false)
            .err()
            .unwrap()
            .status,
        404
    );
}

#[test]
fn legacy_undo_requires_sha_and_external_edit_refuses_restore() {
    let fixture = Revision::new("png", GENERATED);
    let backup = fixture.original_backup();
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::write(&backup, SOURCE).unwrap();
    let ok = fixture.replacer();
    assert_eq!(
        ok.undo(UndoMode::Original, None, false).err().unwrap().code,
        Some("image_conflict")
    );
    let trial = ok
        .undo(UndoMode::Original, Some(&digest(GENERATED)), true)
        .unwrap();
    assert!(trial.dry_run);
    assert_eq!(fs::read(&fixture.image).unwrap(), GENERATED);
    ok.undo(UndoMode::Original, Some(&digest(GENERATED)), false)
        .unwrap();
    ok.replace_direct(GENERATED, &fixture.image, &digest(SOURCE), false)
        .unwrap();
    let mtime = fs::metadata(&fixture.image).unwrap().modified().unwrap();
    fs::write(&fixture.image, SOURCE).unwrap();
    fs::File::options()
        .write(true)
        .open(&fixture.image)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert_eq!(
        ok.undo(UndoMode::Original, None, false).err().unwrap().code,
        Some("image_conflict")
    );
}

#[test]
fn jpeg_and_webp_conversion_keep_original_bytes_for_undo() {
    for (extension, format) in [
        ("jpg", image::ImageFormat::Jpeg),
        ("webp", image::ImageFormat::WebP),
    ] {
        let source = image::load_from_memory(GENERATED).unwrap();
        let mut buffer = std::io::Cursor::new(Vec::new());
        source.write_to(&mut buffer, format).unwrap();
        let original = buffer.into_inner();
        let fixture = Revision::new(extension, &original);
        let replacer = fixture.replacer();
        replacer
            .replace_direct(SOURCE, &fixture.image, &digest(&original), false)
            .unwrap();
        assert_eq!(fs::read(fixture.original_backup()).unwrap(), original);
        let actual = fs::read(&fixture.image).unwrap();
        assert_eq!(image::guess_format(&actual).unwrap(), format);
        let decoded = image::load_from_memory(&actual).unwrap().to_rgba8();
        let reference = if extension == "webp" {
            include_bytes!("../../../tests/fixtures/replace.webp").as_slice()
        } else {
            include_bytes!("../../../tests/fixtures/replace.jpg").as_slice()
        };
        let reference = image::load_from_memory(reference).unwrap().to_rgba8();
        let tolerance = if extension == "webp" { 0 } else { 3 };
        assert_eq!(decoded.dimensions(), reference.dimensions());
        assert!(
            decoded
                .as_raw()
                .iter()
                .zip(reference.as_raw())
                .all(|(a, b)| a.abs_diff(*b) <= tolerance)
        );
        let result = decoded.get_pixel(0, 0);
        if extension == "webp" {
            assert_eq!(result.0, [10, 50, 170, 196]);
        } else {
            for (index, channel) in [10, 50, 170].into_iter().enumerate() {
                assert!(result[index].abs_diff(imaging::blend(255, channel, 196)) <= 3);
            }
        }
        replacer.undo(UndoMode::Original, None, false).unwrap();
        assert_eq!(fs::read(&fixture.image).unwrap(), original);
    }
}

#[cfg(windows)]
#[test]
fn windows_share_violation_rolls_back_backup_and_keeps_source() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Revision::new("png", SOURCE);
    let opened = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&fixture.image)
        .unwrap();
    let error = fixture
        .replacer()
        .replace_direct(GENERATED, &fixture.image, &digest(SOURCE), false)
        .err()
        .unwrap();
    assert_eq!(error.code, Some("image_in_use"));
    assert!(!fixture.original_backup().exists());
    assert_eq!(fs::read(&fixture.image).unwrap(), SOURCE);
    drop(opened);
}

#[cfg(windows)]
#[test]
fn windows_readonly_failure_keeps_checkpoint_and_no_new_history() {
    let fixture = Revision::new("png", SOURCE);
    let replacer = fixture.replacer();
    replacer
        .replace_direct(GENERATED, &fixture.image, &digest(SOURCE), false)
        .unwrap();
    let checkpoint = fixture.backup.join("folder/item1_Fixture_orig.undo.json");
    let before = fs::read(checkpoint.clone()).unwrap();
    let original_permissions = fs::metadata(&fixture.image).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&fixture.image, permissions.clone()).unwrap();
    let retry = replacer.replace_direct(SOURCE, &fixture.image, &digest(GENERATED), false);
    fs::set_permissions(&fixture.image, original_permissions).unwrap();
    assert_eq!(retry.err().unwrap().code, Some("image_in_use"));
    assert_eq!(fs::read(checkpoint).unwrap(), before);
    assert_eq!(fs::read(&fixture.image).unwrap(), GENERATED);
    assert_eq!(fs::read(fixture.original_backup()).unwrap(), SOURCE);
    assert_eq!(
        fs::read_dir(fixture.backup.join("folder")).unwrap().count(),
        2
    );
}

#[test]
fn path_validation_and_ambiguous_fallback() {
    let mut fixture = Revision::new("png", SOURCE);
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false).unwrap(),
        fixture.image
    );
    fixture.item.name = "fallback?".into();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false).unwrap(),
        fixture.image
    );
    fs::write(fixture.image.with_file_name("second.png"), GENERATED).unwrap();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false)
            .unwrap_err()
            .status,
        404
    );
    fixture.item.name = "second".into();
    assert!(item_path(&fixture.library, &fixture.item, false).is_ok());
    fixture.item.name = "../escaped".into();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false)
            .unwrap_err()
            .status,
        403
    );
    fixture.item.id = "../item1".into();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false)
            .unwrap_err()
            .status,
        400
    );
}

#[cfg(windows)]
#[test]
fn windows_replacement_and_undo_keep_attributes_without_temporary_flag() {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    const ARCHIVE: u32 = 0x20;
    const NOT_CONTENT_INDEXED: u32 = 0x2000;
    const TEMPORARY: u32 = 0x100;
    let fixture = Revision::new("png", SOURCE);
    let path: Vec<u16> = fixture.image.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The fixture path is a live, null-terminated UTF-16 buffer.
    let changed = unsafe { SetFileAttributesW(path.as_ptr(), ARCHIVE | NOT_CONTENT_INDEXED) };
    assert_ne!(changed, 0, "{}", std::io::Error::last_os_error());
    let before = fs::metadata(&fixture.image).unwrap().file_attributes();
    assert_eq!(
        before & (ARCHIVE | NOT_CONTENT_INDEXED),
        ARCHIVE | NOT_CONTENT_INDEXED
    );
    let replacer = fixture.replacer();
    replacer
        .replace_direct(GENERATED, &fixture.image, &digest(SOURCE), false)
        .unwrap();
    let applied = fs::metadata(&fixture.image).unwrap().file_attributes();
    assert_eq!(
        applied & (TEMPORARY | ARCHIVE | NOT_CONTENT_INDEXED),
        ARCHIVE | NOT_CONTENT_INDEXED
    );
    replacer.undo(UndoMode::Original, None, false).unwrap();
    let restored = fs::metadata(&fixture.image).unwrap().file_attributes();
    assert_eq!(
        restored & (TEMPORARY | ARCHIVE | NOT_CONTENT_INDEXED),
        ARCHIVE | NOT_CONTENT_INDEXED
    );
}

#[test]
fn abandoned_staging_files_are_never_item_targets() {
    let mut fixture = Revision::new("png", SOURCE);
    let old_stage = fixture.image.with_file_name(".eir-abC123.png");
    let new_stage = fixture.image.with_file_name(".Fixture.png.abC123.tmp");
    fs::write(old_stage, GENERATED).unwrap();
    fs::write(new_stage, GENERATED).unwrap();
    fixture.item.name = "Renamed".into();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false).unwrap(),
        fixture.image
    );
    fs::remove_file(&fixture.image).unwrap();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false)
            .unwrap_err()
            .status,
        404
    );
    fixture.item.name = ".eir-abC123".into();
    assert_eq!(
        item_path(&fixture.library, &fixture.item, false)
            .unwrap_err()
            .status,
        404
    );
}
