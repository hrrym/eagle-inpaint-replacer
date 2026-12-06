use crate::error::{AppError, Result};
use parking_lot::Mutex;
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zip::write::SimpleFileOptions;

const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CAPACITY: usize = 200 * 1024 * 1024;
const COUNT: usize = 64;

#[derive(Serialize)]
pub struct Batch {
    pub folder_id: String,
    pub item_id: String,
    pub path: PathBuf,
    pub sha256: String,
    pub created: f64,
    pub actual_anlas: u64,
    #[serde(skip)]
    pub images: Vec<Arc<[u8]>>,
}

impl Batch {
    fn size(&self) -> usize {
        self.images.iter().map(|image| image.len()).sum()
    }
}

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub struct Candidates {
    root: PathBuf,
    entries: Mutex<VecDeque<(String, Arc<Batch>)>>,
}

pub struct AddedBatch {
    pub ids: Vec<String>,
    pub archive_saved: Option<bool>,
}

impl Candidates {
    pub fn new(root: PathBuf) -> Self {
        if let Err(error) = clean_archives(&root) {
            warn_cleanup(&error);
        }
        Self {
            root,
            entries: Mutex::default(),
        }
    }

    fn expire(entries: &mut VecDeque<(String, Arc<Batch>)>) {
        let threshold = unix_now() - TTL.as_secs_f64();
        entries.retain(|(_, batch)| batch.created > threshold);
    }

    pub fn add(&self, batch: Batch, paid: bool) -> Result<AddedBatch> {
        if !(1..=4).contains(&batch.images.len()) || batch.size() > CAPACITY {
            return Err(AppError::new(
                502,
                "Generated candidates exceed cache capacity",
            ));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let archive_saved = paid.then(|| self.save_archive(&id, &batch).is_ok());
        let mut entries = self.entries.lock();
        Self::expire(&mut entries);
        let ids = (0..batch.images.len())
            .map(|index| format!("{id}-{index}"))
            .collect();
        entries.push_back((id, Arc::new(batch)));
        while entries.iter().map(|(_, b)| b.images.len()).sum::<usize>() > COUNT
            || entries.iter().map(|(_, b)| b.size()).sum::<usize>() > CAPACITY
        {
            entries.pop_front();
        }
        Ok(AddedBatch { ids, archive_saved })
    }

    fn save_archive(&self, id: &str, batch: &Batch) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        if let Err(error) = clean_archives(&self.root) {
            warn_cleanup(&error);
        }
        let mut staged = tempfile::Builder::new()
            .prefix(".eir-")
            .suffix(".tmp")
            .tempfile_in(&self.root)?;
        let mut archive = zip::ZipWriter::new(staged.as_file_mut());
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        archive
            .start_file("metadata.json", options)
            .map_err(|_| AppError::internal())?;
        let metadata = serde_json::to_vec(batch).map_err(|_| AppError::internal())?;
        archive.write_all(&metadata)?;
        for (index, image) in batch.images.iter().enumerate() {
            archive
                .start_file(index.to_string(), options)
                .map_err(|_| AppError::internal())?;
            archive.write_all(image)?;
        }
        archive
            .finish()
            .map_err(|_| AppError::internal())?
            .sync_all()?;
        staged
            .persist_noclobber(self.root.join(format!("{id}.zip")))
            .map_err(|e| AppError::from(e.error))?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<(Arc<Batch>, Arc<[u8]>)> {
        let mut entries = self.entries.lock();
        Self::expire(&mut entries);
        let missing = || {
            AppError::coded(
                410,
                "candidate_expired",
                "Candidate expired or is no longer available",
            )
        };
        let (key, index) = id.split_once('-').ok_or_else(missing)?;
        if !valid_batch_id(key) || !matches!(index, "0" | "1" | "2" | "3") {
            return Err(missing());
        }
        let index = index.parse::<usize>().map_err(|_| missing())?;
        let pos = entries
            .iter()
            .position(|(id, _)| id == key)
            .ok_or_else(missing)?;
        let image = entries[pos]
            .1
            .images
            .get(index)
            .cloned()
            .ok_or_else(missing)?;
        let entry = entries.remove(pos).ok_or_else(missing)?;
        let batch = entry.1.clone();
        entries.push_back(entry);
        Ok((batch, image))
    }

    pub fn discard_item(&self, batch: &Batch) {
        let mut removed = Vec::new();
        self.entries.lock().retain(|(id, old)| {
            if old.path == batch.path && old.sha256 == batch.sha256 {
                removed.push(id.clone());
                false
            } else {
                true
            }
        });
        for id in removed {
            let _ = fs::remove_file(self.root.join(format!("{id}.zip")));
        }
    }
}

fn clean_archives(root: &Path) -> std::io::Result<()> {
    let files = match fs::read_dir(root) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in files {
        if let Err(error) = entry.and_then(remove_expired_archive) {
            warn_cleanup(&error);
        }
    }
    Ok(())
}

fn warn_cleanup(error: &std::io::Error) {
    // Report the OS failure without exposing paths or other user data.
    let _ = writeln!(
        std::io::stderr().lock(),
        "Warning: NovelAI recovery cache cleanup failed ({:?})",
        error.kind()
    );
}

fn remove_expired_archive(entry: fs::DirEntry) -> std::io::Result<()> {
    let path = entry.path();
    let managed = path
        .file_stem()
        .and_then(|part| part.to_str())
        .is_some_and(|stem| match path.extension().and_then(|ext| ext.to_str()) {
            Some("zip" | "tmp") if valid_batch_id(stem) => true,
            Some("tmp") => stem.strip_prefix(".eir-").is_some_and(valid_temp_suffix),
            _ => path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(".tmp"))
                .is_some_and(valid_temp_suffix),
        });
    if managed
        && entry.file_type()?.is_file()
        && entry
            .metadata()?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age >= TTL)
    {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn valid_temp_suffix(suffix: &str) -> bool {
    suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn valid_batch_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
