use crate::{
    config::atomic_write,
    eagle::{Item, validate_id},
    error::{AppError, Result},
    imaging,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default)]
pub struct ReplacerRegistry {
    pub folders: HashMap<String, FolderItems>,
}

#[derive(Clone)]
pub struct FolderItems {
    pub library: PathBuf,
    pub items: Arc<[Item]>,
    pub folders_truncated: bool,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn validate_sha(hash: &str) -> Result<()> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(AppError::invalid(
            "expected_sha256 must be a lowercase SHA-256 digest",
        ));
    }
    Ok(())
}

pub fn sanitize_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|ch| {
            if ch <= '\u{1f}' || "<>:\"/\\|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "unnamed".into()
    } else {
        clean.into()
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    path: PathBuf,
    sha256: String,
    previous: Vec<String>,
    original_pending: bool,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum UndoMode {
    Previous,
    Original,
}

#[derive(Serialize)]
pub struct Record {
    pub id: String,
    pub timestamp: String,
    pub source_file: String,
    pub source_path: String,
    pub status: &'static str,
    pub dry_run: bool,
    pub reason: &'static str,
    pub history_cleanup_failed: bool,
    pub thumbnail_refresh_failed: bool,
    pub item_id: String,
    pub item_name: String,
    pub item_ext: String,
    pub backup_orig_path: Option<PathBuf>,
    pub backup_hist_path: Option<PathBuf>,
    pub can_undo: bool,
    #[serde(skip)]
    pub(crate) installed_sha256: Option<String>,
}

pub struct Replacer<'a> {
    folder: PathBuf,
    item: &'a Item,
    target: &'a Path,
    prefix: String,
    suffix: String,
}

pub fn validate_backup_root(path: &Path, library: Option<&Path>) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(AppError::coded(
            400,
            "invalid_backup_path",
            "Backup path must be absolute",
        ));
    }
    let root = dunce::canonicalize(path)?;
    if !root.is_dir() {
        return Err(AppError::coded(
            400,
            "invalid_backup_path",
            "Backup path is not a directory",
        ));
    }
    if root.ancestors().any(|p| {
        p.extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("library"))
    }) || library.is_some_and(|library| root.starts_with(library))
    {
        return Err(AppError::coded(
            403,
            "backup_inside_library",
            "Backup directory must be outside the Eagle library",
        ));
    }
    Ok(root)
}

fn backup_folder(root: &Path, library: &Path, folder: &str) -> Result<PathBuf> {
    validate_id(folder)?;
    let folder = validate_backup_root(root, Some(library))?.join(folder);
    match fs::symlink_metadata(&folder) {
        Ok(_) if dunce::canonicalize(&folder)? != folder => {
            return Err(AppError::new(403, "Backup directory escaped its root"));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(folder)
}

fn backup_name_parts(item: &Item) -> (String, String) {
    (
        format!("{}_{}_", item.id, sanitize_name(&item.name)),
        format!(".{}", item.ext.trim_start_matches('.')),
    )
}

fn history_name_parts(name: &str) -> Option<(&str, &str, &str, u64)> {
    fn timestamp(stem: &str) -> Option<(&str, &str)> {
        let index = stem.len().checked_sub(15)?;
        let (prefix, stamp) = stem.split_at_checked(index)?;
        if prefix.ends_with('_')
            && stamp.bytes().enumerate().all(|(i, c)| {
                if i == 8 {
                    c == b'_'
                } else {
                    c.is_ascii_digit()
                }
            })
        {
            return Some((prefix, stamp));
        }
        None
    }

    let (stem, suffix) = name.split_at(name.rfind('.')?);
    if let Some((prefix, stamp)) = timestamp(stem) {
        return Some((prefix, suffix, stamp, 0));
    }
    let (stem, generation) = stem.rsplit_once('_')?;
    let generation = generation.parse().ok()?;
    let (prefix, stamp) = timestamp(stem)?;
    Some((prefix, suffix, stamp, generation))
}

fn original_name_key(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(name.to_uppercase())
    } else {
        Cow::Borrowed(name)
    }
}

pub(crate) struct BackupIndex {
    folder: PathBuf,
    originals: HashMap<String, HashSet<String>>,
    histories: HashMap<(String, String), HashSet<String>>,
    scan_incomplete: bool,
}

impl BackupIndex {
    pub(crate) fn read(root: &Path, library: &Path, folder: &str) -> Result<Self> {
        let folder = backup_folder(root, library, folder)?;
        let entries = fs::read_dir(&folder).map(|entries| {
            entries.map(|entry| {
                let entry = entry?;
                Ok((entry.file_name(), entry.file_type()?))
            })
        });
        Ok(Self::from_entries(folder, entries))
    }

    fn from_entries(
        folder: PathBuf,
        entries: io::Result<impl IntoIterator<Item = io::Result<(OsString, fs::FileType)>>>,
    ) -> Self {
        let mut index = Self {
            folder,
            originals: HashMap::new(),
            histories: HashMap::new(),
            // Folders without backups usually have no directory to scan.
            scan_incomplete: entries
                .as_ref()
                .is_err_and(|error| error.kind() != io::ErrorKind::NotFound),
        };
        for entry in entries.into_iter().flatten() {
            let Ok((name, file_type)) = entry else {
                index.scan_incomplete = true;
                continue;
            };
            let Ok(name) = name.into_string() else {
                continue;
            };
            if let Some((prefix, suffix, _, _)) = history_name_parts(&name) {
                if file_type.is_file() {
                    index
                        .histories
                        .entry((prefix.to_owned(), suffix.to_ascii_lowercase()))
                        .or_default()
                        .insert(name);
                }
            } else if name
                .rsplit_once('.')
                .is_some_and(|(stem, _)| stem.to_ascii_lowercase().ends_with("_orig"))
                && (file_type.is_file()
                    || (file_type.is_symlink() && index.folder.join(&name).is_file()))
            {
                index
                    .originals
                    .entry(original_name_key(&name).into_owned())
                    .or_default()
                    .insert(name);
            }
        }
        index
    }

    pub(crate) fn revision_status(&self, item: &Item, target: &Path) -> (bool, bool) {
        let (prefix, suffix) = backup_name_parts(item);
        let name = format!("{prefix}orig{suffix}");
        let path = self.folder.join(&name);
        let indexed_original = self
            .originals
            .get(original_name_key(&name).as_ref())
            .is_some_and(|names| names.contains(&name) || (cfg!(windows) && path.is_file()));
        // A failed scan can still leave known original paths accessible.
        let original = indexed_original || (self.scan_incomplete && path.is_file());
        let history = self.histories.get(&(prefix, suffix.to_ascii_lowercase()));
        let backup = original || history.is_some();
        if !backup {
            return (false, false);
        }
        let undo = match Replacer::read_checkpoint(&path.with_extension("undo.json"), target) {
            Ok(Some(saved)) => {
                (original && saved.original_pending)
                    || history.is_some_and(|entries| {
                        saved.previous.iter().any(|name| entries.contains(name))
                    })
            }
            Ok(None) => true,
            Err(_) => false,
        };
        (true, undo)
    }
}

impl<'a> Replacer<'a> {
    pub fn new(
        root: &Path,
        library: &Path,
        folder: &str,
        item: &'a Item,
        target: &'a Path,
    ) -> Result<Self> {
        validate_id(&item.id)?;
        let folder = backup_folder(root, library, folder)?;
        let (prefix, suffix) = backup_name_parts(item);
        Ok(Self {
            folder,
            item,
            target,
            prefix,
            suffix,
        })
    }

    fn original(&self) -> PathBuf {
        self.folder
            .join(format!("{}orig{}", self.prefix, self.suffix))
    }
    fn checkpoint_path(&self) -> PathBuf {
        self.original().with_extension("undo.json")
    }

    fn protected_read(path: &Path) -> Result<Vec<u8>> {
        if dunce::canonicalize(path)? != path {
            return Err(AppError::new(403, "Invalid backup file path"));
        }
        Ok(fs::read(path)?)
    }

    fn checkpoint(&self) -> Result<Option<Checkpoint>> {
        Self::read_checkpoint(&self.checkpoint_path(), self.target)
    }

    fn read_checkpoint(path: &Path, target: &Path) -> Result<Option<Checkpoint>> {
        let conflict =
            || AppError::conflict("Eagle undo checkpoint does not match the current item");
        let bytes = match Self::protected_read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.status == 404 => return Ok(None),
            Err(_) => return Err(conflict()),
        };
        let saved: Checkpoint = serde_json::from_slice(&bytes).map_err(|_| conflict())?;
        if saved.path != target || validate_sha(&saved.sha256).is_err() {
            return Err(conflict());
        }
        Ok(Some(saved))
    }

    fn history(&self) -> Result<Vec<String>> {
        let directory = match fs::read_dir(&self.folder) {
            Ok(directory) => directory,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut found = vec![];
        for entry in directory {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if let Some((prefix, suffix, stamp, generation)) = history_name_parts(&name)
                && prefix == self.prefix
                && suffix.eq_ignore_ascii_case(&self.suffix)
            {
                found.push((stamp.to_owned(), generation, name));
            }
        }
        found.sort_unstable();
        Ok(found.into_iter().map(|(_, _, name)| name).collect())
    }

    fn previous(history: &[String], checkpoint: Option<&Checkpoint>) -> Vec<String> {
        history
            .iter()
            .filter(|name| checkpoint.is_none_or(|saved| saved.previous.contains(name)))
            .cloned()
            .collect()
    }

    pub fn revision_status(&self) -> (bool, bool) {
        let original = self.original().is_file();
        let history = self.history().unwrap_or_default();
        let backup = original || !history.is_empty();
        let undo = match self.checkpoint() {
            Ok(Some(saved)) => {
                (original && saved.original_pending)
                    || !Self::previous(&history, Some(&saved)).is_empty()
            }
            Ok(None) => backup,
            Err(_) => false,
        };
        (backup, undo)
    }

    pub fn replace_direct(
        &self,
        candidate: &[u8],
        path: &Path,
        expected: &str,
        dry_run: bool,
    ) -> Result<Record> {
        if self.target != path {
            return Err(AppError::conflict(
                "Eagle item location changed after generation",
            ));
        }
        let source = fs::read(self.target)?;
        verify(&source, expected)?;
        let original = imaging::open(&source, false)?;
        let replacement = imaging::open(candidate, true)?;
        if (original.image.width(), original.image.height())
            != (replacement.image.width(), replacement.image.height())
        {
            return Err(AppError::invalid(
                "Candidate must match the original image dimensions",
            ));
        }
        let mut record = self.record("candidate.png", "direct_replace", dry_run, "replaced");
        if dry_run {
            return Ok(record);
        }

        let saved = self.checkpoint()?;
        let history = self.history()?;
        let mut previous = Self::previous(&history, saved.as_ref());
        fs::create_dir_all(&self.folder)?;
        let original_path = self.original();
        let backup = if fs::symlink_metadata(&original_path).is_ok() {
            Self::protected_read(&original_path)?;
            let base = format!(
                "{}{}",
                self.prefix,
                chrono::Local::now().format("%Y%m%d_%H%M%S")
            );
            let latest = history
                .iter()
                .filter_map(|name| {
                    let tail = name.strip_prefix(&base)?.strip_suffix(&self.suffix)?;
                    if tail.is_empty() {
                        Some(0)
                    } else {
                        tail.strip_prefix('_')?.parse::<u64>().ok()
                    }
                })
                .max();
            let name = latest.map_or_else(
                || format!("{base}{}", self.suffix),
                |n| format!("{base}_{}{}", n.saturating_add(1), self.suffix),
            );
            previous.push(name.clone());
            let backup = self.folder.join(name);
            record.backup_hist_path = Some(backup.clone());
            backup
        } else {
            original_path.clone()
        };
        if previous.len() > 5 {
            previous.drain(..previous.len() - 5);
        }

        let bytes = convert(candidate, &replacement.image, self.target)?;
        let new_checkpoint = Checkpoint {
            path: self.target.to_owned(),
            sha256: digest(&bytes),
            previous,
            original_pending: true,
        };
        let mut backup_file = tempfile::NamedTempFile::new_in(&self.folder)?;
        backup_file.write_all(&source)?;
        backup_file.as_file().sync_all()?;
        backup_file
            .persist_noclobber(&backup)
            .map_err(|e| AppError::from(e.error))?;

        if let Err((error, changed)) = self.commit(&bytes, &source, expected, &new_checkpoint) {
            if !changed {
                fs::remove_file(&backup)?;
            }
            return Err(error);
        }
        if let Ok(all) = self.history() {
            let excess = all.len().saturating_sub(5);
            for name in all
                .into_iter()
                .filter(|name| !new_checkpoint.previous.contains(name))
                .take(excess)
            {
                if fs::remove_file(self.folder.join(name)).is_err() {
                    record.history_cleanup_failed = true;
                }
            }
        } else {
            record.history_cleanup_failed = true;
        }
        record.installed_sha256 = Some(new_checkpoint.sha256);
        record.backup_orig_path = Some(original_path);
        record.can_undo = true;
        Ok(record)
    }

    pub fn undo(&self, mode: UndoMode, expected: Option<&str>, dry_run: bool) -> Result<Record> {
        if let Some(hash) = expected {
            validate_sha(hash)?;
        }
        let saved = self.checkpoint()?;
        let mut pending = saved.as_ref().is_none_or(|saved| saved.original_pending);
        let history = self.history()?;
        let mut previous = Self::previous(&history, saved.as_ref());
        let original = self.original();
        let path = match mode {
            UndoMode::Previous if !previous.is_empty() => self.folder.join(previous.pop().unwrap()),
            UndoMode::Original | UndoMode::Previous
                if pending || matches!(mode, UndoMode::Original) =>
            {
                pending = false;
                previous.clear();
                original.clone()
            }
            _ => return Err(AppError::new(404, "No earlier Eagle image revision")),
        };
        let restored = Self::protected_read(&path)?;
        let hash = saved
            .as_ref()
            .map(|state| state.sha256.as_str())
            .or(expected)
            .ok_or_else(|| {
                AppError::conflict("Legacy backup requires an explicitly confirmed current SHA-256")
            })?;
        if expected.is_some_and(|input| input != hash) {
            return Err(AppError::conflict(
                "Eagle image changed since the last tracked revision",
            ));
        }
        let source = fs::read(self.target)?;
        verify(&source, hash)?;
        let converted = if extension(&path) == extension(self.target) {
            restored
        } else {
            let image = imaging::open(&restored, false)?.image;
            convert(&restored, &image, self.target)?
        };
        let name = path
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(AppError::internal)?;
        let reason = match mode {
            UndoMode::Original => "undo_original",
            UndoMode::Previous => "undo_previous",
        };
        let mut record = self.record(name, reason, dry_run, "undone");
        record.source_path = path.to_string_lossy().into_owned();
        if !dry_run {
            let sha256 = digest(&converted);
            if previous.is_empty()
                && original.is_file()
                && sha256 == digest(&Self::protected_read(&original)?)
            {
                pending = false;
            }
            let checkpoint = Checkpoint {
                path: self.target.to_owned(),
                sha256,
                previous,
                original_pending: pending,
            };
            self.commit(&converted, &source, hash, &checkpoint)
                .map_err(|(e, _)| e)?;
        }
        Ok(record)
    }

    fn commit(
        &self,
        bytes: &[u8],
        original: &[u8],
        expected: &str,
        new: &Checkpoint,
    ) -> std::result::Result<(), (AppError, bool)> {
        let checkpoint = serde_json::to_vec(new).map_err(|_| (AppError::internal(), false))?;
        let metadata = fs::metadata(self.target).map_err(|e| (e.into(), false))?;
        write_target(self.target, bytes, &metadata, expected).map_err(|e| (e, false))?;
        if atomic_write(&self.checkpoint_path(), &checkpoint).is_err() {
            let failed = write_target(self.target, original, &metadata, &new.sha256).is_err();
            return Err((AppError::internal(), failed));
        }
        Ok(())
    }

    fn record(
        &self,
        source: &str,
        reason: &'static str,
        dry_run: bool,
        status: &'static str,
    ) -> Record {
        let original = self.original();
        let backup = original.is_file();
        Record {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
            timestamp: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            source_file: source.into(),
            source_path: String::new(),
            status: if dry_run { "dry_run_matched" } else { status },
            dry_run,
            reason,
            history_cleanup_failed: false,
            thumbnail_refresh_failed: false,
            item_id: self.item.id.clone(),
            item_name: self.item.name.clone(),
            item_ext: self.item.ext.clone(),
            backup_orig_path: backup.then_some(original),
            backup_hist_path: None,
            can_undo: backup,
            installed_sha256: None,
        }
    }
}

fn verify(bytes: &[u8], expected: &str) -> Result<()> {
    if digest(bytes) != expected {
        return Err(AppError::conflict(
            "Eagle image changed since it was opened",
        ));
    }
    Ok(())
}

fn write_target(path: &Path, bytes: &[u8], metadata: &fs::Metadata, expected: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(AppError::internal)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(AppError::internal)?;
    let prefix = if name.len() <= 210 {
        format!(".{name}.")
    } else {
        ".eir-".into()
    };
    let mut file = tempfile::Builder::new()
        .prefix(&prefix)
        .rand_bytes(32)
        .suffix(".tmp")
        .make_in(parent, |staged| options.open(staged))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.as_file().set_times(
        fs::FileTimes::new()
            .set_accessed(metadata.accessed()?)
            .set_modified(metadata.modified()?),
    )?;
    let (handle, staged) = file.into_parts();
    drop(handle);
    #[cfg(windows)]
    copy_windows_attributes(staged.as_ref(), metadata)?;
    if dunce::canonicalize(path)? != path {
        return Err(AppError::new(403, "Eagle file escaped its item directory"));
    }
    let mut reader = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    drop(reader);
    if format!("{:x}", hash.finalize()) != expected {
        return Err(AppError::conflict("Eagle image changed before replacement"));
    }
    fs::rename(staged.as_ref() as &Path, path).map_err(|e| {
        if matches!(e.raw_os_error(), Some(5 | 32 | 33))
            || e.kind() == std::io::ErrorKind::PermissionDenied
        {
            AppError::coded(
                409,
                "image_in_use",
                "Eagle or another app is using the file or it is read-only",
            )
        } else {
            e.into()
        }
    })
}

#[cfg(windows)]
fn copy_windows_attributes(staged: &Path, source: &fs::Metadata) -> std::io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
    };

    let attrs = source.file_attributes()
        & (FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
            | FILE_ATTRIBUTE_SYSTEM);
    let attrs = if attrs == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attrs
    };
    let path = fs::canonicalize(staged)?;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The canonical path is a live, null-terminated UTF-16 buffer.
    if unsafe { SetFileAttributesW(path.as_ptr(), attrs) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn convert(original_bytes: &[u8], image: &image::DynamicImage, path: &Path) -> Result<Vec<u8>> {
    match extension(path).as_str() {
        "png" => Ok(original_bytes.to_vec()),
        "webp" => {
            use image::ImageEncoder;
            let mut output = vec![];
            let rgba = image.to_rgba8();
            image::codecs::webp::WebPEncoder::new_lossless(&mut output)
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|_| AppError::internal())?;
            Ok(output)
        }
        "jpg" | "jpeg" => {
            let rgba = image.to_rgba8();
            let mut rgb = Vec::with_capacity((rgba.width() * rgba.height() * 3) as usize);
            for pixel in rgba.pixels() {
                rgb.extend(
                    pixel.0[..3]
                        .iter()
                        .map(|channel| imaging::blend(255, *channel, pixel[3])),
                );
            }
            let mut output = vec![];
            let mut encoder = jpeg_encoder::Encoder::new(&mut output, 95);
            encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
            encoder
                .encode(
                    &rgb,
                    rgba.width().try_into().map_err(|_| AppError::internal())?,
                    rgba.height().try_into().map_err(|_| AppError::internal())?,
                    jpeg_encoder::ColorType::Rgb,
                )
                .map_err(|_| AppError::internal())?;
            Ok(output)
        }
        _ => Err(AppError::invalid("Unsupported Eagle image extension")),
    }
}

#[cfg(test)]
mod backup_index_tests {
    use super::*;

    fn item(id: &str) -> Item {
        Item {
            id: id.into(),
            name: "Fixture".into(),
            ext: "png".into(),
            folders: vec![],
            width: None,
            height: None,
        }
    }

    #[test]
    fn backup_scan_keeps_entries_before_and_after_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let folder = dunce::canonicalize(temp.path()).unwrap();
        let first = "first_Fixture_20260102_030405.png";
        let second = "second_Fixture_20260102_030405.png";
        for name in [first, second] {
            fs::write(folder.join(name), b"backup").unwrap();
        }
        let entry = |name: &str| {
            Ok((
                name.into(),
                fs::metadata(folder.join(name)).unwrap().file_type(),
            ))
        };
        let index = BackupIndex::from_entries(
            folder.clone(),
            Ok([
                entry(first),
                Err(io::ErrorKind::PermissionDenied.into()),
                entry(second),
            ]),
        );
        let target = folder.join("target.png");
        assert_eq!(index.revision_status(&item("first"), &target), (true, true));
        assert_eq!(
            index.revision_status(&item("second"), &target),
            (true, true)
        );
    }

    #[test]
    fn failed_backup_scan_checks_known_originals_and_their_checkpoints() {
        let temp = tempfile::tempdir().unwrap();
        let folder = dunce::canonicalize(temp.path()).unwrap();
        fs::write(folder.join("item_Fixture_orig.png"), b"backup").unwrap();
        let failed_scan =
            |kind: io::ErrorKind| Err::<[io::Result<(OsString, fs::FileType)>; 0], _>(kind.into());
        let index =
            BackupIndex::from_entries(folder.clone(), failed_scan(io::ErrorKind::PermissionDenied));
        let target = folder.join("target.png");
        assert_eq!(index.revision_status(&item("item"), &target), (true, true));
        assert_eq!(
            index.revision_status(&item("missing"), &target),
            (false, false)
        );
        fs::write(folder.join("item_Fixture_orig.undo.json"), b"invalid").unwrap();
        assert_eq!(index.revision_status(&item("item"), &target), (true, false));

        let missing = BackupIndex::from_entries(folder, failed_scan(io::ErrorKind::NotFound));
        assert_eq!(
            missing.revision_status(&item("item"), &target),
            (false, false)
        );
    }
}
