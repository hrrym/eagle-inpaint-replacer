use crate::{
    candidates::{Batch, Candidates, unix_now},
    config::{ConfigStore, Credentials, MAX_REQUEST_ANLAS, MAX_SESSION_ANLAS},
    eagle::{
        self, Eagle, Folder, Item, MAX_SHELF_FOLDERS, item_path, item_path_in_library, validate_id,
    },
    error::{AppError, Result, redact, redact_json},
    imaging::{self, Prepared},
    nai::{self, InpaintBackend, Request, Subscription},
    replacer::{
        self, BackupIndex, FolderItems, Replacer, ReplacerRegistry, UndoMode, digest, validate_sha,
    },
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct FolderQuery {
    pub refresh: bool,
    pub query: String,
    pub limit: Option<usize>,
    pub offset: usize,
}

#[derive(Deserialize)]
pub struct ListItems {
    pub folder_id: String,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Deserialize)]
pub struct ItemKey {
    pub folder_id: String,
    pub item_id: String,
}

#[derive(Deserialize)]
pub struct ItemImage {
    #[serde(flatten)]
    pub key: ItemKey,
    #[serde(default)]
    pub thumb: bool,
}

#[derive(Deserialize)]
pub struct InpaintArgs {
    #[serde(flatten)]
    pub key: ItemKey,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "nai::default_steps")]
    pub steps: u32,
    #[serde(default = "nai::default_scale")]
    pub scale: f64,
    #[serde(default)]
    pub sampler: nai::Sampler,
    #[serde(default = "default_samples")]
    pub n_samples: u32,
    #[serde(default = "default_strength")]
    pub inpaint_strength: f64,
    #[serde(default)]
    pub crop: bool,
}
fn default_model() -> String {
    nai::FULL.into()
}
fn default_samples() -> u32 {
    1
}
fn default_strength() -> f64 {
    0.65
}

impl InpaintArgs {
    fn request(&self, size: (u32, u32)) -> Result<Request> {
        if !(1..=28).contains(&self.steps) {
            return Err(AppError::coded(
                400,
                "invalid_generation_settings",
                "Steps must be between 1 and 28",
            ));
        }
        Ok(Request {
            size,
            steps: self.steps,
            scale: self.scale,
            sampler: self.sampler,
            n_samples: self.n_samples,
            strength: self.inpaint_strength,
            model: self.model.clone(),
            prompt: String::new(),
            negative_prompt: String::new(),
            image: vec![],
            mask: vec![],
        })
    }
}

#[derive(Deserialize)]
pub struct EstimateArgs {
    #[serde(flatten)]
    pub args: InpaintArgs,
    pub mask_png: Option<String>,
}

#[derive(Deserialize)]
pub struct GenerateArgs {
    #[serde(flatten)]
    pub args: InpaintArgs,
    pub prompt: String,
    pub negative_prompt: String,
    pub mask_png: String,
    pub underpaint_png: Option<String>,
    pub expected_sha256: String,
    pub base_candidate_id: Option<String>,
    pub allow_paid: bool,
    pub max_anlas: u64,
}

#[derive(Deserialize)]
pub struct CandidateId {
    pub candidate_id: String,
}

#[derive(Deserialize)]
pub struct DiscardCandidates {
    pub candidate_ids: Vec<String>,
}

#[derive(Deserialize)]
pub struct ApplyArgs {
    #[serde(flatten)]
    pub key: ItemKey,
    pub candidate_id: String,
}

#[derive(Deserialize)]
pub struct UndoArgs {
    #[serde(flatten)]
    pub key: ItemKey,
    pub mode: UndoMode,
    pub expected_sha256: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettings {
    pub inpaint_dry_run: Option<bool>,
    pub allow_paid: Option<bool>,
    pub session_anlas_cap: Option<u64>,
    pub anlas_limits: Option<AnlasLimits>,
    #[serde(default)]
    pub confirm_anlas_increase: bool,
    pub eagle_url: Option<String>,
    pub unlock_cost_lock: Option<bool>,
    pub clear_pool_on_replace: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnlasLimits {
    pub request: u64,
    pub session: u64,
}

#[derive(Clone, Serialize)]
struct Settings {
    inpaint_dry_run: bool,
    allow_paid: bool,
    request_anlas_cap: u64,
    session_anlas_cap: u64,
    session_anlas_spent: u64,
    last_actual_anlas: Option<u64>,
    cost_locked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShelfMode {
    Cached,
    RefreshItems,
    RefreshTree,
}

struct Selected {
    library: PathBuf,
    item: Item,
    path: PathBuf,
}

#[derive(Default)]
struct Catalog {
    library: Option<PathBuf>,
    folders: Option<Arc<[Folder]>>,
    registry: ReplacerRegistry,
}

impl Catalog {
    fn observe(&mut self, library: &Path) {
        if self.library.as_deref() != Some(library) {
            *self = Self {
                library: Some(library.to_owned()),
                ..Self::default()
            };
        }
    }
}

pub struct AppState {
    eagle: Eagle,
    active_eagle_url: String,
    backend: Arc<dyn InpaintBackend>,
    config: ConfigStore,
    credentials: Credentials,
    backup_dir: Mutex<Option<PathBuf>>,
    catalog: AsyncMutex<Catalog>,
    library_ttl: AsyncMutex<Option<(Instant, PathBuf)>>,
    candidates: Arc<Candidates>,
    runtime: Mutex<Settings>,
    subscription: AsyncMutex<Option<(tokio::time::Instant, String, Subscription)>>,
    generation: AsyncMutex<()>,
    mutation: Arc<AsyncMutex<()>>,
}

fn as_json(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| AppError::internal())
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| AppError::internal())?
}

impl AppState {
    pub fn new(
        eagle: Eagle,
        backend: Arc<dyn InpaintBackend>,
        config: ConfigStore,
        credentials: Credentials,
        cache: PathBuf,
    ) -> Result<Self> {
        let cfg = config.get();
        Ok(Self {
            eagle,
            active_eagle_url: cfg.eagle_url,
            backend,
            config,
            credentials,
            backup_dir: Mutex::new(cfg.backup_dir),
            catalog: AsyncMutex::default(),
            library_ttl: AsyncMutex::default(),
            candidates: Arc::new(Candidates::new(cache)),
            runtime: Mutex::new(Settings {
                inpaint_dry_run: true,
                allow_paid: false,
                request_anlas_cap: cfg.request_anlas_cap,
                session_anlas_cap: cfg.session_anlas_cap,
                session_anlas_spent: 0,
                last_actual_anlas: None,
                cost_locked: cfg.cost_locked,
            }),
            subscription: AsyncMutex::default(),
            generation: AsyncMutex::default(),
            mutation: Arc::default(),
        })
    }

    pub fn token_for_redaction(&self) -> String {
        self.credentials.cached_token().unwrap_or_default()
    }

    pub fn redact_reply(&self, result: Result<Value>, previous: &str) -> Result<Value> {
        let token = self.token_for_redaction();
        result
            .map(|mut value| {
                redact_json(&mut value, previous);
                if token != previous {
                    redact_json(&mut value, &token);
                }
                value
            })
            .map_err(|mut error| {
                error.message = redact(&redact(&error.message, previous), &token);
                error
            })
    }

    async fn library(&self, thumb: bool) -> Result<PathBuf> {
        let mut cached = self.library_ttl.lock().await;
        if thumb
            && let Some((time, library)) = &*cached
            && time.elapsed() < Duration::from_secs(5)
        {
            return Ok(library.clone());
        }
        let library = self.eagle.library().await?;
        *cached = Some((Instant::now(), library.clone()));
        Ok(library)
    }

    async fn catalog_folders(
        &self,
        catalog: &mut Catalog,
        library: &Path,
        refresh: bool,
    ) -> Result<Arc<[Folder]>> {
        catalog.observe(library);
        if !refresh && let Some(folders) = &catalog.folders {
            return Ok(folders.clone());
        }
        let folders: Arc<[Folder]> = self.eagle.folder_tree().await?.into();
        if self.library(false).await? != library {
            *catalog = Catalog::default();
            return Err(AppError::conflict(
                "Eagle library changed during folder selection",
            ));
        }
        catalog.folders = Some(folders.clone());
        Ok(folders)
    }

    pub async fn get_folders(&self, query: FolderQuery) -> Result<Value> {
        let mut catalog = self.catalog.lock().await;
        let library = self.library(false).await?;
        let folders = self
            .catalog_folders(&mut catalog, &library, query.refresh)
            .await?;
        if query.refresh {
            catalog.registry.folders.clear();
        }
        let terms: Vec<_> = query
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let limit = query
            .limit
            .unwrap_or(if terms.is_empty() { 50 } else { 100 })
            .clamp(1, 500);
        let matched: Vec<_> = folders
            .iter()
            .filter(|folder| {
                if terms.is_empty() {
                    return true;
                }
                let path = folder.path.to_lowercase();
                let id = folder.id.to_lowercase();
                terms
                    .iter()
                    .all(|term| path.contains(term) || id.contains(term))
            })
            .collect();
        let start = query.offset.min(matched.len());
        let end = (start + limit).min(matched.len());
        Ok(json!({
            "ok": true, "total_folders": folders.len(), "matched_count": matched.len(),
            "offset": start, "truncated": end < matched.len(), "folders": &matched[start..end]
        }))
    }

    async fn shelf(
        &self,
        folder: &str,
        mode: ShelfMode,
        thumb: bool,
        estimate: bool,
    ) -> Result<FolderItems> {
        validate_id(folder)?;
        let mut catalog = self.catalog.lock().await;
        if estimate && let Some(cached) = catalog.registry.folders.get(folder) {
            return Ok(cached.clone());
        }
        let library = self.library(thumb).await?;
        catalog.observe(&library);
        if mode == ShelfMode::Cached
            && let Some(cached) = catalog.registry.folders.get(folder)
            && cached.library == library
        {
            return Ok(cached.clone());
        }
        let had_tree = catalog.folders.is_some() && mode != ShelfMode::RefreshTree;
        let mut folders = self
            .catalog_folders(&mut catalog, &library, !had_tree)
            .await?;
        let find = |folders: &[Folder]| folders.iter().position(|entry| entry.id == folder);
        let mut index = find(&folders);
        if index.is_none() && had_tree {
            folders = self.catalog_folders(&mut catalog, &library, true).await?;
            index = find(&folders);
        }
        let index = index.ok_or_else(|| AppError::new(404, "Eagle folder not found"))?;
        let subtree_end = folders[index].subtree_end;
        let end = subtree_end.min(index + MAX_SHELF_FOLDERS);
        let ids = folders[index..end]
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>();
        let items = self.eagle.items(&ids).await?.into();
        if self.library(false).await? != library {
            *catalog = Catalog::default();
            return Err(AppError::conflict(
                "Eagle library changed during item selection",
            ));
        }
        let snapshot = FolderItems {
            library,
            items,
            folders_truncated: end < subtree_end,
        };
        catalog
            .registry
            .folders
            .insert(folder.to_owned(), snapshot.clone());
        Ok(snapshot)
    }

    async fn select(
        &self,
        key: &ItemKey,
        refresh: bool,
        thumb: bool,
        estimate: bool,
    ) -> Result<Selected> {
        validate_id(&key.item_id)?;
        let mode = if refresh {
            ShelfMode::RefreshTree
        } else {
            ShelfMode::Cached
        };
        let snapshot = self.shelf(&key.folder_id, mode, thumb, estimate).await?;
        let selected = snapshot
            .items
            .iter()
            .find(|item| item.id == key.item_id)
            .cloned()
            .ok_or_else(|| AppError::new(404, "Item is not in the selected Eagle folder"))?;
        blocking(move || {
            let path = item_path(&snapshot.library, &selected, thumb)?;
            Ok(Selected {
                library: snapshot.library,
                item: selected,
                path,
            })
        })
        .await
    }

    pub async fn list_items(&self, query: ListItems) -> Result<Value> {
        let mode = if query.refresh {
            ShelfMode::RefreshItems
        } else {
            ShelfMode::Cached
        };
        let snapshot = self.shelf(&query.folder_id, mode, false, false).await?;
        let backup = self.backup_dir.lock().clone();
        blocking(move || {
            let library = dunce::canonicalize(&snapshot.library)?;
            let backups = backup.as_ref()
                .and_then(|root| BackupIndex::read(root, &library, &query.folder_id).ok());
            let mut rows = vec![];
            for item in snapshot.items.iter() {
                let Ok(target) = item_path_in_library(&library, item, false) else { continue; };
                let (has_backup, can_undo) = backups.as_ref()
                    .map_or((false, false), |index| index.revision_status(item, &target));
                rows.push(json!({"item_id":item.id, "name":item.name, "ext":item.ext, "width":item.width, "height":item.height,
                    "has_backup":has_backup,"can_undo_previous":can_undo,
                    "lossy_on_apply": matches!(item.ext.trim_start_matches('.').to_ascii_lowercase().as_str(), "jpg" | "jpeg")}));
            }
            Ok(json!({"ok":true, "folder_id":query.folder_id, "items":rows,
                "folders_truncated":snapshot.folders_truncated}))
        }).await
    }

    pub async fn get_item_image(&self, args: ItemImage) -> Result<Vec<u8>> {
        let selected = self.select(&args.key, false, args.thumb, false).await?;
        blocking(move || {
            let data = fs::read(&selected.path)?;
            if args.thumb && item_path(&selected.library, &selected.item, false)? == selected.path {
                let source = imaging::open(&data, false)?;
                return imaging::encode(&source.image.thumbnail(320, 320), None, None);
            }
            Ok(data)
        })
        .await
    }

    pub async fn get_item_metadata(&self, key: ItemKey) -> Result<Value> {
        let selected = self.select(&key, false, false, false).await?;
        blocking(move || {
            let data = fs::read(selected.path)?;
            let source = imaging::open(&data, false)?;
            let prompts = source.prompts();
            Ok(
                json!({"ok":true, "width":source.image.width(), "height":source.image.height(),
                "orig_prompt":source.parameters, "prompt":prompts.prompt,
                "negative_prompt":prompts.negative_prompt, "sha256":digest(&data)}),
            )
        })
        .await
    }

    async fn subscription(&self, fresh: bool) -> Result<Subscription> {
        let token = self.credentials.current()?.0.unwrap_or_default();
        self.subscription_for(fresh, &token).await
    }

    async fn subscription_for(&self, fresh: bool, token: &str) -> Result<Subscription> {
        let mut cache = self.subscription.lock().await;
        let fingerprint = digest(token.as_bytes());
        if !fresh
            && let Some((time, saved_fingerprint, value)) = &*cache
            && saved_fingerprint == &fingerprint
            && time.elapsed() < Duration::from_secs(30)
        {
            return Ok(value.clone());
        }
        *cache = None;
        let token = token.to_owned();
        let backend = self.backend.clone();
        let value = tokio::spawn(async move {
            backend.subscription(&token).await.map_err(|mut error| {
                error.message = redact(&error.message, &token);
                error
            })
        })
        .await
        .map_err(|_| {
            AppError::coded(502, "balance_unavailable", "NovelAI balance is unavailable")
        })??;
        *cache = Some((tokio::time::Instant::now(), fingerprint, value.clone()));
        Ok(value)
    }

    pub async fn get_nai_status(&self) -> Result<Value> {
        let status = self.subscription(false).await?;
        let mut value = as_json(&status)?;
        let fields = value.as_object_mut().ok_or_else(AppError::internal)?;
        let settings = as_json(self.runtime.lock().clone())?;
        fields.extend(settings.as_object().ok_or_else(AppError::internal)?.clone());
        fields.insert("ok".into(), json!(true));
        fields.insert("backend".into(), json!("NovelAIV5Backend"));
        fields.insert(
            "generating".into(),
            json!(self.generation.try_lock().is_err()),
        );
        fields.insert(
            "usage_low".into(),
            json!(
                status.is_opus
                    && (status.opus_quota_exhausted
                        || status.usage.is_some_and(|usage| usage <= 10.0))
            ),
        );
        Ok(value)
    }

    pub fn update_nai_settings(&self, args: UpdateSettings) -> Result<Value> {
        let _guard;
        if args.unlock_cost_lock == Some(true)
            || args.anlas_limits.is_some()
            || args.clear_pool_on_replace.is_some()
        {
            _guard = self.generation.try_lock().map_err(|_| AppError::busy())?;
        }
        if let Some(url) = &args.eagle_url {
            eagle::loopback(url)?;
        }
        let mut current = self.runtime.lock();
        let ceiling = args.anlas_limits.as_ref().map_or_else(
            || self.config.get().session_anlas_cap,
            |limits| limits.session,
        );
        if args.session_anlas_cap.is_some_and(|cap| cap > ceiling) {
            return Err(AppError::coded(
                400,
                "invalid_anlas_limits",
                "Session Anlas cap cannot exceed the configured ceiling",
            ));
        }
        if let Some(limits) = &args.anlas_limits {
            if limits.request > MAX_REQUEST_ANLAS || limits.session > MAX_SESSION_ANLAS {
                return Err(AppError::coded(
                    400,
                    "anlas_limits_too_high",
                    "Anlas limits exceed the allowed maximum",
                ));
            }
            if (limits.request > current.request_anlas_cap
                || limits.session > current.session_anlas_cap)
                && !args.confirm_anlas_increase
            {
                return Err(AppError::coded(
                    409,
                    "anlas_increase_confirmation_required",
                    "Confirm the Anlas limit increase before saving",
                ));
            }
        }
        if args.eagle_url.is_some()
            || args.anlas_limits.is_some()
            || args.unlock_cost_lock == Some(true)
            || args.clear_pool_on_replace.is_some()
        {
            self.config.update(|config| {
                if let Some(url) = args.eagle_url {
                    config.eagle_url = url;
                }
                if let Some(limits) = &args.anlas_limits {
                    config.request_anlas_cap = limits.request;
                    config.session_anlas_cap = limits.session;
                }
                if args.unlock_cost_lock == Some(true) {
                    config.cost_locked = false;
                }
                if let Some(value) = args.clear_pool_on_replace {
                    config.clear_pool_on_replace = value;
                }
            })?;
        }
        if let Some(limits) = args.anlas_limits {
            current.request_anlas_cap = limits.request;
            current.session_anlas_cap = limits.session;
        }
        if let Some(value) = args.inpaint_dry_run {
            current.inpaint_dry_run = value;
        }
        if let Some(value) = args.allow_paid {
            current.allow_paid = value;
        }
        if let Some(value) = args.session_anlas_cap {
            current.session_anlas_cap = value;
        }
        if args.unlock_cost_lock == Some(true) {
            current.cost_locked = false;
        }
        let mut json = as_json(&*current)?;
        json["ok"] = json!(true);
        let config = self.config.get();
        let eagle_url = config.eagle_url;
        json["clear_pool_on_replace"] = json!(config.clear_pool_on_replace);
        json["eagle_url_restart_required"] = json!(eagle_url != self.active_eagle_url);
        json["eagle_url"] = json!(eagle_url);
        Ok(json)
    }

    pub async fn estimate_inpaint(&self, input: EstimateArgs) -> Result<Value> {
        let selected = self.select(&input.args.key, false, false, true).await?;
        let crop = input.args.crop;
        let size = blocking(move || {
            let input_images = imaging::decode_inputs(input.mask_png.as_deref(), None)?;
            let source = imaging::open(&fs::read(selected.path)?, false)?;
            if crop {
                let mask = input_images.mask.ok_or_else(|| {
                    AppError::coded(400, "empty_mask", "Crop estimate requires a mask")
                })?;
                return Ok(Prepared::new(source, &mask, None, true)?.size());
            }
            Ok((source.image.width(), source.image.height()))
        })
        .await?;
        let request = input.args.request(size)?;
        nai::estimate(&request, &Subscription::default())?;
        let estimate = nai::estimate(&request, &self.subscription(false).await?)?;
        let mut value = as_json(&estimate)?;
        value["ok"] = json!(true);
        value["opus_free"] = json!(estimate.estimated_anlas == 0);
        value["width"] = json!(size.0);
        value["height"] = json!(size.1);
        Ok(value)
    }

    pub async fn generate_inpaint(&self, input: GenerateArgs) -> Result<Value> {
        let _guard = self.generation.try_lock().map_err(|_| AppError::busy())?;
        validate_sha(&input.expected_sha256)?;
        if [&input.prompt, &input.negative_prompt]
            .iter()
            .any(|text| text.chars().count() > 10_000)
        {
            return Err(AppError::coded(
                400,
                "prompt_too_long",
                "Prompt exceeds the supported length",
            ));
        }
        let selected = self.select(&input.args.key, true, false, false).await?;
        let previous = input
            .base_candidate_id
            .as_ref()
            .map(|id| self.candidates.get(id))
            .transpose()?;
        let path = selected.path.clone();
        let mut request = input.args.request((0, 0))?;
        request.prompt = input.prompt;
        request.negative_prompt = input.negative_prompt;
        let key = input.args.key;
        let folder = key.folder_id.clone();
        let item = key.item_id.clone();
        let source = blocking(move || {
            let original = fs::read(&path)?;
            let sha = digest(&original);
            if sha != input.expected_sha256 {
                return Err(AppError::conflict(
                    "Eagle image changed after it was opened",
                ));
            }
            let base = if let Some((batch, bytes)) = previous {
                if batch.folder_id != folder || batch.item_id != item || batch.path != path {
                    return Err(AppError::invalid(
                        "Base candidate does not belong to the selected Eagle item",
                    ));
                }
                if batch.sha256 != sha {
                    return Err(AppError::conflict(
                        "Eagle image changed after the base candidate was generated",
                    ));
                }
                bytes
            } else {
                Arc::from(original)
            };
            let source = imaging::open(&base, false)?;
            let input_images =
                imaging::decode_inputs(Some(&input.mask_png), input.underpaint_png.as_deref())?;
            let prepared = Prepared::new(
                source,
                &input_images.mask.expect("provided mask"),
                input_images.paint.as_deref(),
                input.args.crop,
            )?;
            request.size = prepared.size();
            nai::estimate(&request, &Subscription::default())?;
            (request.image, request.mask) = prepared.request_images()?;
            Ok((prepared, request, sha))
        })
        .await?;
        let (prepared, request, sha256) = source;
        let token = self.credentials.current()?.0.ok_or_else(|| {
            AppError::coded(400, "nai_token_required", "NAI_API_TOKEN is not configured")
        })?;
        let before = self.subscription_for(true, &token).await?;
        if !before.configured {
            return Err(AppError::coded(
                400,
                "nai_token_required",
                "NAI_API_TOKEN is not configured",
            ));
        }
        let balance = before.anlas_balance.ok_or_else(|| {
            AppError::coded(502, "balance_unavailable", "NovelAI balance is unavailable")
        })?;
        let cost = nai::estimate(&request, &before)?.estimated_anlas;
        let allowed = authorize(
            &self.runtime.lock(),
            cost,
            input.max_anlas,
            balance,
            input.allow_paid,
        )?;
        // Persist an in-flight charge marker so a process crash cannot bypass reconciliation.
        self.config.update(|config| config.cost_locked = true)?;
        let backend = self.backend.clone();
        let samples = request.n_samples;
        let request_token = token.clone();
        let generated = tokio::spawn(async move {
            backend
                .generate(&request_token, request)
                .await
                .map_err(|mut error| {
                    error.message = redact(&error.message, &request_token);
                    error
                })
        })
        .await
        .unwrap_or_else(|_| Err(AppError::new(502, "Image generation failed")));
        if generated
            .as_ref()
            .is_err_and(|error| matches!(error.status, 400 | 401 | 402 | 429))
        {
            self.clear_charge_marker()?;
            return Err(generated.unwrap_err());
        }
        let after = self
            .subscription_for(true, &token)
            .await
            .ok()
            .and_then(|status| status.anlas_balance);
        let timed_out = generated.as_ref().is_err_and(|error| error.status == 504);
        let actual = after.map(|after| balance.saturating_sub(after));
        let (charged, lock) = reconciliation(actual, timed_out, allowed, cost);
        {
            let mut settings = self.runtime.lock();
            settings.session_anlas_spent = settings.session_anlas_spent.saturating_add(charged);
            settings.last_actual_anlas = actual;
            settings.cost_locked |= lock;
        }
        if !lock {
            self.clear_charge_marker()?;
        }
        if timed_out {
            return Err(AppError::new(
                504,
                "Generation timed out and may have been charged",
            ));
        }
        let actual = actual.ok_or_else(|| {
            AppError::coded(
                502,
                "balance_reconciliation_failed",
                "Generation may have been charged. Balance verification failed",
            )
        })?;
        let images = generated?;
        if !(1..=samples as usize).contains(&images.len()) {
            return Err(AppError::new(502, "Invalid number of generated images"));
        }
        let candidates = self.candidates.clone();
        let added = blocking(move || {
            let images = images
                .iter()
                .map(|image| prepared.composite(image).map(Arc::from))
                .collect::<Result<Vec<_>>>()
                .map_err(|_| {
                    AppError::new(502, "Generated images do not match the requested canvas")
                })?;
            let batch = Batch {
                folder_id: key.folder_id,
                item_id: key.item_id,
                path: selected.path,
                sha256,
                created: unix_now(),
                actual_anlas: actual,
                images,
            };
            candidates.add_with_base(
                batch,
                actual > 0 || (allowed && cost > 0),
                input.base_candidate_id.as_deref(),
            )
        })
        .await?;
        let candidates: Vec<_> = added
            .ids
            .into_iter()
            .map(|id| json!({"candidate_id":id}))
            .collect();
        let mut response = json!({"ok":true, "estimated_anlas":cost,"actual_anlas":actual,"candidates":candidates});
        response["retained_candidate_ids"] = json!(added.retained_ids);
        if added.archive_saved == Some(false) {
            response["warning"] = json!({
                "code": "candidate_archive_failed",
                "message": "Could not save the paid recovery ZIP. The candidates are still available in memory."
            });
        }
        Ok(response)
    }

    pub fn get_candidate_image(&self, id: CandidateId) -> Result<Vec<u8>> {
        self.candidates
            .get(&id.candidate_id)
            .map(|(_, bytes)| bytes.to_vec())
    }

    pub async fn discard_candidates(&self, args: DiscardCandidates) -> Result<Value> {
        if args.candidate_ids.len() > 64 {
            return Err(AppError::invalid("Too many candidates to discard"));
        }
        self.candidates.discard(&args.candidate_ids);
        Ok(json!({"ok":true}))
    }

    fn clear_charge_marker(&self) -> Result<()> {
        self.config
            .update(|config| config.cost_locked = false)
            .inspect_err(|_| {
                self.runtime.lock().cost_locked = true;
            })
    }

    fn backup(&self) -> Result<PathBuf> {
        self.backup_dir.lock().clone().ok_or_else(|| {
            AppError::coded(
                400,
                "backup_dir_not_configured",
                "Select a backup directory before replacing or restoring images",
            )
        })
    }

    pub async fn apply_candidate(&self, args: ApplyArgs) -> Result<Value> {
        self.backup()?;
        let (batch, _) = self.candidates.get(&args.candidate_id)?;
        if batch.folder_id != args.key.folder_id || batch.item_id != args.key.item_id {
            return Err(AppError::invalid(
                "Candidate does not belong to the selected Eagle item",
            ));
        }
        let target = self.select(&args.key, true, false, false).await?;
        let _generation = self.generation.try_lock().map_err(|_| AppError::busy())?;
        let guard = self.mutation.clone().lock_owned().await;
        let backup = self.backup()?;
        let (batch, image) = self.candidates.get(&args.candidate_id)?;
        let dry_run = self.runtime.lock().inpaint_dry_run;
        let clear_pool = self.config.get().clear_pool_on_replace;
        let candidates = self.candidates.clone();
        let id = args.key.item_id;
        let record = blocking(move || {
            let _guard = guard;
            let path = item_path(&target.library, &target.item, false)?;
            let replacer = Replacer::new(
                &backup,
                &target.library,
                &args.key.folder_id,
                &target.item,
                &path,
            )?;
            let record = replacer.replace_direct(&image, &batch.path, &batch.sha256, dry_run)?;
            if let Some(sha256) = &record.installed_sha256 {
                if clear_pool {
                    candidates.discard_item(&batch);
                } else {
                    candidates.rebase_item(&batch, sha256);
                }
            }
            Ok(record)
        })
        .await?;
        let pool_cleared = !record.dry_run && clear_pool;
        let mut reply = self.finish_mutation(&id, record).await?;
        reply["pool_cleared"] = json!(pool_cleared);
        Ok(reply)
    }

    pub async fn undo_item(&self, args: UndoArgs) -> Result<Value> {
        self.backup()?;
        let target = self.select(&args.key, true, false, false).await?;
        let guard = self.mutation.clone().lock_owned().await;
        let backup = self.backup()?;
        let dry_run = self.runtime.lock().inpaint_dry_run;
        let id = args.key.item_id;
        let record = blocking(move || {
            let _guard = guard;
            let path = item_path(&target.library, &target.item, false)?;
            if path != target.path {
                return Err(AppError::conflict(
                    "Eagle item location changed before undo",
                ));
            }
            let replacer = Replacer::new(
                &backup,
                &target.library,
                &args.key.folder_id,
                &target.item,
                &path,
            )?;
            replacer.undo(args.mode, args.expected_sha256.as_deref(), dry_run)
        })
        .await?;
        self.finish_mutation(&id, record).await
    }

    async fn finish_mutation(&self, id: &str, mut record: replacer::Record) -> Result<Value> {
        if !record.dry_run && self.eagle.refresh_thumbnail(id).await.is_err() {
            record.thumbnail_refresh_failed = true;
        }
        Ok(json!({"ok":true, "record":record}))
    }

    pub fn get_app_config(&self) -> Result<Value> {
        let active = self.backup_dir.lock().clone();
        let cfg = self.config.get();
        let safety = self.runtime.lock().clone();
        let (token, source, token_store_error) = match self.credentials.current() {
            Ok((token, source)) => (token, source, None),
            Err(error) => (
                None,
                "none",
                Some(error.code.unwrap_or("token_store_error")),
            ),
        };
        Ok(
            json!({"ok":true,"token_configured":token.is_some(),"token_source":source,"token_store_error":token_store_error,
            "legacy_plaintext_token_present":self.config.legacy_plaintext_token_present(),
            "backup_dir_configured":active.is_some(),"backup_dir":cfg.backup_dir,
            "backup_dir_restart_required":cfg.backup_dir != active,
            "eagle_url":cfg.eagle_url, "eagle_url_restart_required":cfg.eagle_url != self.active_eagle_url,"request_anlas_cap":safety.request_anlas_cap,"session_anlas_cap":safety.session_anlas_cap,
            "inpaint_dry_run":safety.inpaint_dry_run,"allow_paid":safety.allow_paid,"cost_locked":safety.cost_locked,
            "clear_pool_on_replace":cfg.clear_pool_on_replace}),
        )
    }

    pub async fn set_backup_dir(&self, path: PathBuf) -> Result<Value> {
        let _generation = self.generation.try_lock().map_err(|_| AppError::busy())?;
        let library = self.library(false).await.ok();
        let _mutation = self
            .mutation
            .try_lock()
            .map_err(|_| AppError::coded(409, "mutation_busy", "An image write is in progress"))?;
        let path = replacer::validate_backup_root(&path, library.as_deref())?;
        self.config
            .update(|cfg| cfg.backup_dir = Some(path.clone()))?;
        let mut active = self.backup_dir.lock();
        if active.is_none() {
            *active = Some(path);
        }
        drop(active);
        self.get_app_config()
    }

    pub async fn set_nai_token(&self, token: Option<&str>) -> Result<Value> {
        let _guard = self.generation.try_lock().map_err(|_| AppError::busy())?;
        let mut cache = self.subscription.lock().await;
        self.credentials.change(token)?;
        *cache = None;
        self.get_app_config()
    }
}

fn authorize(
    settings: &Settings,
    cost: u64,
    maximum: u64,
    balance: u64,
    request_paid: bool,
) -> Result<bool> {
    if cost > maximum {
        return Err(AppError::coded(
            409,
            "estimate_increased",
            "Estimate increased. Check the current cost before generating again",
        ));
    }
    let allow_paid = settings.allow_paid && request_paid;
    if settings.cost_locked {
        return Err(AppError::coded(
            400,
            "cost_locked",
            "Generation is locked after an unexpected or unverifiable charge",
        ));
    }
    if cost > 0 && !allow_paid {
        return Err(AppError::coded(
            400,
            "paid_generation_required",
            "This request requires explicit paid generation permission",
        ));
    }
    if cost > settings.request_anlas_cap
        || cost
            > settings
                .session_anlas_cap
                .saturating_sub(settings.session_anlas_spent)
        || settings.session_anlas_spent > settings.session_anlas_cap
    {
        return Err(AppError::coded(
            400,
            "anlas_budget_exceeded",
            "Generation would exceed the Anlas budget",
        ));
    }
    if cost > balance {
        return Err(AppError::new(402, "Insufficient Anlas"));
    }
    Ok(allow_paid)
}

fn reconciliation(
    actual: Option<u64>,
    timed_out: bool,
    allowed: bool,
    estimated: u64,
) -> (u64, bool) {
    match actual {
        None => (estimated, true),
        Some(cost) if timed_out => (cost.max(estimated), true),
        Some(cost) => (cost, (cost > 0 && !allowed) || cost > estimated),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inpaint_args(overrides: Value) -> serde_json::Result<InpaintArgs> {
        let mut args = json!({ "folder_id": "folder", "item_id": "item" });
        args.as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        serde_json::from_value(args)
    }

    #[test]
    fn app_request_accepts_28_steps_and_rejects_29() {
        let valid = inpaint_args(json!({ "steps": 28 })).unwrap();
        assert_eq!(valid.request((64, 64)).unwrap().steps, 28);
        let invalid = inpaint_args(json!({ "steps": 29 })).unwrap();
        assert_eq!(
            invalid.request((64, 64)).err().unwrap().code,
            Some("invalid_generation_settings")
        );
    }

    #[test]
    fn scale_accepts_endpoints_and_rejects_out_of_range_values() {
        for scale in [0.0, 10.0] {
            let args = inpaint_args(json!({ "scale": scale })).unwrap();
            let request = args.request((64, 64)).unwrap();
            assert_eq!(request.scale, scale);
            assert!(nai::estimate(&request, &Subscription::default()).is_ok());
        }
        for scale in [-0.1, 10.1] {
            let args = inpaint_args(json!({ "scale": scale })).unwrap();
            let request = args.request((64, 64)).unwrap();
            assert_eq!(
                nai::estimate(&request, &Subscription::default())
                    .unwrap_err()
                    .code,
                Some("invalid_generation_settings")
            );
        }
    }

    #[test]
    fn multipart_uses_full_settings_and_medium_overrides() {
        for (model, steps, sampler) in [
            (nai::FULL, 28, "k_dpmpp_2m"),
            (nai::MEDIUM, 14, "k_euler_ancestral"),
        ] {
            let args = inpaint_args(json!({
                "model": model, "steps": 28, "sampler": "k_dpmpp_2m",
            }))
            .unwrap();
            let request = args.request((64, 64)).unwrap();
            let body = String::from_utf8(nai::multipart(&request, "test-boundary", 42)).unwrap();
            assert!(body.contains(&format!(r#""steps": {steps}"#)));
            assert!(body.contains(&format!(r#""sampler": "{sampler}""#)));
        }
        assert!(inpaint_args(json!({ "sampler": "unknown_sampler" })).is_err());
    }

    #[test]
    fn estimate_distinguishes_sample_count_and_per_image_cost_errors() {
        let args = inpaint_args(json!({ "n_samples": 5 })).unwrap();
        let request = args.request((64, 64)).unwrap();
        assert_eq!(
            nai::estimate(&request, &Subscription::default())
                .unwrap_err()
                .code,
            Some("invalid_sample_count")
        );
        let args = inpaint_args(json!({ "inpaint_strength": 1.0 })).unwrap();
        let mut request = args.request((1536, 2048)).unwrap();
        request.steps = 50;
        assert_eq!(
            nai::estimate(&request, &Subscription::default())
                .unwrap_err()
                .code,
            Some("per_image_cost_exceeded")
        );
    }
}
