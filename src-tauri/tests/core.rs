#[path = "support/revisions.rs"]
mod revisions;
mod support;
#[path = "support/transport.rs"]
mod transport;

use async_trait::async_trait;
use eir::{
    config::{ConfigStore, Credentials, TokenStore},
    eagle::Eagle,
    error::{AppError, Result},
    nai::{InpaintBackend, Request, Subscription},
    replacer::{UndoMode, digest},
    state::{
        ApplyArgs, CandidateId, EstimateArgs, FolderQuery, ItemImage, ListItems, UndoArgs,
        UpdateSettings,
    },
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::{Fixture, GENERATED, MemoryToken, Reply, SOURCE, Server, TOKEN};
use tokio::sync::Notify;

#[tokio::test]
async fn paid_archive_failure_returns_visible_candidate_and_warning() {
    let fixture = Fixture::new().await;
    let cache = fixture.root.path().join("nai-cache");
    fs::write(&cache, b"blocks cache directory creation").unwrap();
    let backend = Scripted::new([Ok(subscription(100, false)), Ok(subscription(98, false))]);
    let state = fixture.state_with(backend.clone(), true);
    state
        .update_nai_settings(UpdateSettings {
            allow_paid: Some(true),
            ..Default::default()
        })
        .unwrap();
    let mut args = fixture.generate();
    args.allow_paid = true;
    args.max_anlas = 2;
    let result = state.generate_inpaint(args).await.unwrap();
    assert_eq!(result["actual_anlas"], 2);
    assert_eq!(result["warning"]["code"], "candidate_archive_failed");
    let id = candidate(&result);
    assert!(
        !state
            .get_candidate_image(CandidateId { candidate_id: id })
            .unwrap()
            .is_empty()
    );
    assert_eq!(backend.posts.load(Ordering::SeqCst), 1);
}

#[cfg(windows)]
#[test]
fn locked_archive_cleanup_still_cleans_other_managed_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let temporary = tempfile::tempdir().unwrap();
    let age = std::time::SystemTime::now() - Duration::from_secs(86_401);
    let make_old = |name: &str| {
        let path = temporary.path().join(name);
        fs::File::create(&path).unwrap().set_modified(age).unwrap();
        path
    };
    let locked = make_old("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.zip");
    let expired = make_old("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.zip");
    let old_temp = make_old(".tmpabc123");
    let new_temp = make_old(".eir-abc123.tmp");
    let unrelated = make_old(".tmpnotes");
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&locked)
        .unwrap();
    eir::candidates::Candidates::new(temporary.path().to_owned());
    assert!(locked.exists());
    assert!(unrelated.exists());
    assert!(!expired.exists() && !old_temp.exists() && !new_temp.exists());
    drop(handle);
    eir::candidates::Candidates::new(temporary.path().to_owned());
    assert!(!locked.exists());
}

#[test]
fn token_reads_use_one_snapshot_and_follow_successful_writes() {
    struct CountingStore {
        reads: Arc<AtomicUsize>,
        store: MemoryToken,
    }
    impl TokenStore for CountingStore {
        fn read(&self) -> Result<Option<String>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.store.read()
        }
        fn save(&self, token: &str) -> Result<()> {
            self.store.save(token)
        }
        fn clear(&self) -> Result<()> {
            self.store.clear()
        }
    }
    let reads = Arc::new(AtomicUsize::new(0));
    let store = MemoryToken::default();
    store.save(TOKEN).unwrap();
    let make_store = || {
        Box::new(CountingStore {
            reads: reads.clone(),
            store: store.clone(),
        })
    };
    let credentials = Credentials::new(None, make_store()).unwrap();
    for _ in 0..100 {
        assert_eq!(credentials.current().unwrap().0.as_deref(), Some(TOKEN));
    }
    credentials.change(Some("rotated")).unwrap();
    assert_eq!(credentials.current().unwrap().0.as_deref(), Some("rotated"));
    assert_eq!(
        credentials.change(Some("with\ta-tab")).unwrap_err().status,
        400
    );
    assert_eq!(credentials.current().unwrap().0.as_deref(), Some("rotated"));
    credentials.change(None).unwrap();
    assert_eq!(credentials.current().unwrap().0, None);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let env = Credentials::new(Some("dotenv".into()), make_store()).unwrap();
    assert_eq!(env.current().unwrap().1, "env");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn session_cap_can_be_lowered_but_not_raised_past_the_configured_ceiling() {
    let fixture = Fixture::new().await;
    let config = ConfigStore::open(fixture.root.path().join("config.json"), None).unwrap();
    config.update(|cfg| cfg.session_anlas_cap = 12).unwrap();
    let state = fixture.state(true);
    let rejected = state.update_nai_settings(UpdateSettings {
        session_anlas_cap: Some(13),
        inpaint_dry_run: Some(false),
        ..Default::default()
    });
    assert_eq!(rejected.unwrap_err().status, 400);
    let old = state.get_nai_status().await.unwrap();
    assert_eq!(old["inpaint_dry_run"], true);
    assert_eq!(old["session_anlas_cap"], 12);
    for cap in [0, 12] {
        let update = state
            .update_nai_settings(UpdateSettings {
                session_anlas_cap: Some(cap),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(update["session_anlas_cap"], cap);
    }
}

#[tokio::test]
async fn eagle_membership_lookup_does_not_hold_the_mutation_lock() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let id = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    fixture.folder_delay_ms.store(1_000, Ordering::SeqCst);
    let key = fixture.key();
    let apply = tokio::spawn({
        let state = state.clone();
        async move {
            state
                .apply_candidate(ApplyArgs {
                    key,
                    candidate_id: id,
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.eagle.count("/api/folder/list") < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(state.set_backup_dir(fixture.backup.clone()).await.is_ok());
    assert!(!apply.is_finished());
    assert!(apply.await.unwrap().is_ok());
}

#[tokio::test]
async fn subscription_cache_expires_at_30_seconds_and_coalesces_callers() {
    let fixture = Fixture::new().await;
    let backend = Scripted::new([Ok(subscription(100, true)), Ok(subscription(96, true))]);
    let state = fixture.state_with(backend.clone(), true);
    tokio::time::pause();
    let (left, right) = tokio::join!(state.get_nai_status(), state.get_nai_status());
    assert_eq!(left.unwrap()["anlas_balance"], 100);
    assert_eq!(right.unwrap()["anlas_balance"], 100);
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(state.get_nai_status().await.unwrap()["anlas_balance"], 100);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(state.get_nai_status().await.unwrap()["anlas_balance"], 96);
    assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn http_timeout_reconciles_with_one_post_and_persists_lock() {
    let fixture = Fixture::new().await;
    fixture.generation.lock().push_back(Reply::Send {
        code: 200,
        body: GENERATED.to_vec(),
        headers: "",
        delay: Duration::from_secs(1),
        drip: false,
    });
    let backend = eir::nai::NovelAIV5Backend::local_mock(
        &fixture.nai.origin,
        &fixture.nai.origin,
        Duration::from_millis(180),
    )
    .unwrap();
    let state = fixture.state_with(Arc::new(backend), true);
    assert_eq!(
        state
            .generate_inpaint(fixture.generate())
            .await
            .unwrap_err()
            .status,
        504
    );
    assert_eq!(fixture.nai.count("POST /ai/generate-image"), 1);
    assert_eq!(fixture.nai.count("GET /user/subscription"), 2);
    let status = state.get_nai_status().await.unwrap();
    assert_eq!(status["last_actual_anlas"], 0);
    assert_eq!(status["cost_locked"], true);
    assert_eq!(
        fixture.state(true).get_nai_status().await.unwrap()["cost_locked"],
        true
    );
}

#[tokio::test]
async fn thumbnail_refresh_releases_mutation_lock_before_http() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let id = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    state
        .update_nai_settings(UpdateSettings {
            inpaint_dry_run: Some(false),
            ..Default::default()
        })
        .unwrap();
    fixture.thumbnail_delay_ms.store(2_000, Ordering::SeqCst);
    let first = tokio::spawn({
        let state = state.clone();
        let key = fixture.key();
        async move {
            state
                .apply_candidate(ApplyArgs {
                    key,
                    candidate_id: id,
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.eagle.count("refreshThumbnail") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    fixture.thumbnail_delay_ms.store(0, Ordering::SeqCst);
    let undo = state.undo_item(UndoArgs {
        key: fixture.key(),
        mode: UndoMode::Original,
        expected_sha256: None,
    });
    let result = tokio::time::timeout(Duration::from_secs(1), undo)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["record"]["status"], "undone");
    assert!(!first.is_finished());
    assert_eq!(fs::read(&fixture.original).unwrap(), SOURCE);
    assert!(first.await.unwrap().is_ok());
}

#[tokio::test]
async fn token_store_failure_uses_explicit_error_or_environment_fallback() {
    struct Unavailable;
    impl TokenStore for Unavailable {
        fn read(&self) -> Result<Option<String>> {
            Err(AppError::new(500, "keyring unavailable"))
        }
        fn save(&self, _: &str) -> Result<()> {
            Err(AppError::new(500, "keyring unavailable"))
        }
        fn clear(&self) -> Result<()> {
            Err(AppError::new(500, "keyring unavailable"))
        }
    }
    let absent = Credentials::new(None, Box::new(Unavailable)).unwrap();
    assert_eq!(absent.current().unwrap_err().status, 500);
    assert_eq!(absent.change(Some(TOKEN)).unwrap_err().status, 500);
    let fallback = Credentials::new(Some(TOKEN.into()), Box::new(Unavailable)).unwrap();
    assert_eq!(fallback.current().unwrap(), (Some(TOKEN.into()), "env"));
    let fixture = Fixture::new().await;
    let first = fixture.state(true);
    first
        .set_nai_token(Some("mock-reopen-token"))
        .await
        .unwrap();
    drop(first);
    assert_eq!(
        fixture.state(true).get_app_config().unwrap()["token_source"],
        "keyring"
    );
    assert_eq!(
        fixture.token.read().unwrap(),
        Some("mock-reopen-token".into())
    );
}

#[test]
fn token_store_retries_after_transient_startup_read_error() {
    struct FlakyStore {
        reads: Arc<AtomicUsize>,
        fail_until: usize,
    }
    impl TokenStore for FlakyStore {
        fn read(&self) -> Result<Option<String>> {
            let attempt = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt <= self.fail_until {
                return Err(AppError::new(500, "temporary keyring failure"));
            }
            Ok(Some(TOKEN.into()))
        }
        fn save(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn clear(&self) -> Result<()> {
            Ok(())
        }
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let credentials = Credentials::new(
        None,
        Box::new(FlakyStore {
            reads: reads.clone(),
            fail_until: 2,
        }),
    )
    .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // cached_token must not trigger extra keyring reads while failed.
    assert_eq!(credentials.cached_token(), None);
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // Second attempt still fails; error is not permanently cached.
    assert_eq!(credentials.current().unwrap_err().status, 500);
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // Third attempt succeeds and caches the token for subsequent reads.
    assert_eq!(
        credentials.current().unwrap(),
        (Some(TOKEN.into()), "keyring")
    );
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert_eq!(credentials.cached_token().as_deref(), Some(TOKEN));
    for _ in 0..10 {
        assert_eq!(
            credentials.current().unwrap(),
            (Some(TOKEN.into()), "keyring")
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 3);
}

#[test]
fn candidate_pool_caps_each_item_and_evicts_individual_unpinned_images() {
    use eir::candidates::{Batch, Candidates, unix_now};
    let temp = tempfile::tempdir().unwrap();
    let store = Candidates::new(temp.path().join("cache"));
    let batch = |item: &str, count| Batch {
        folder_id: "folder".into(),
        item_id: item.into(),
        path: temp.path().join(item),
        sha256: digest(SOURCE),
        created: unix_now(),
        actual_anlas: 0,
        images: vec![Arc::from(&b"image"[..]); count],
    };
    let old = store.add(batch("first", 2), false).unwrap().ids;
    let other = store.add(batch("second", 1), false).unwrap().ids;
    for _ in 0..5 {
        store.add(batch("first", 4), false).unwrap();
    }
    let recent = store
        .add_with_base(batch("first", 3), false, Some(&old[0]))
        .unwrap();
    assert_eq!(recent.retained_ids.len(), 24);
    assert!(recent.ids.iter().all(|id| recent.retained_ids.contains(id)));
    assert!(store.get(&old[0]).is_ok());
    assert_eq!(store.get(&old[1]).err().unwrap().status, 410);
    assert!(store.get(&other[0]).is_ok());
    store.discard(&recent.ids[..1]);
    assert_eq!(store.get(&recent.ids[0]).err().unwrap().status, 410);
    assert!(store.get(&recent.ids[1]).is_ok());
    assert!(!temp.path().join("cache").exists());
}

#[test]
fn candidate_lru_keeps_paid_recovery_zip_without_automatic_restore() {
    use eir::candidates::{Batch, Candidates, unix_now};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("cache");
    let store = Candidates::new(root.clone());
    let batch = |n: usize, created: f64| Batch {
        folder_id: "folder".into(),
        item_id: format!("item{n}"),
        path: temp.path().join(format!("{n}.png")),
        sha256: digest(SOURCE),
        created,
        actual_anlas: 4,
        images: vec![Arc::from(GENERATED)],
    };
    let paid = store.add(batch(0, unix_now()), true).unwrap().ids.remove(0);
    let expired = store
        .add(batch(1, unix_now() - 86_401.0), false)
        .unwrap()
        .ids
        .remove(0);
    let expired_error = store.get(&expired).err().unwrap();
    assert_eq!(
        (expired_error.status, expired_error.code),
        (410, Some("candidate_expired"))
    );
    let keep = store
        .add(batch(2, unix_now()), false)
        .unwrap()
        .ids
        .remove(0);
    let evict = store
        .add(batch(3, unix_now()), false)
        .unwrap()
        .ids
        .remove(0);
    for n in 4..65 {
        store.add(batch(n, unix_now()), false).unwrap();
    }
    store.get(&keep).unwrap();
    store.get(&paid).unwrap();
    store.add(batch(65, unix_now()), false).unwrap();
    store.add(batch(66, unix_now()), false).unwrap();
    assert!(store.get(&keep).is_ok());
    assert_eq!(store.get(&evict).err().unwrap().status, 410);
    let disk = root.join(format!("{}.zip", paid.split_once('-').unwrap().0));
    let mut archive = zip::ZipArchive::new(fs::File::open(disk.clone()).unwrap()).unwrap();
    let meta: Value = serde_json::from_reader(archive.by_name("metadata.json").unwrap()).unwrap();
    assert_eq!(meta["actual_anlas"], 4);
    drop(archive);
    assert_eq!(
        Candidates::new(root.clone())
            .get(&paid)
            .err()
            .unwrap()
            .status,
        410
    );
    assert!(disk.is_file());
    fs::File::options()
        .write(true)
        .open(&disk)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(86_401))
        .unwrap();
    Candidates::new(root);
    assert!(!disk.exists());
}

#[test]
fn capability_navigation_and_origin_are_confined() {
    let app: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let capabilities: Value =
        serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    assert_eq!(app["app"]["withGlobalTauri"], true);
    assert_eq!(app["app"]["security"]["capabilities"], json!(["main"]));
    assert_eq!(capabilities["windows"], json!(["main"]));
    let permissions = capabilities["permissions"].as_array().unwrap();
    let core_permissions: Vec<_> = permissions
        .iter()
        .filter_map(Value::as_str)
        .filter(|permission| !permission.starts_with("allow-"))
        .collect();
    assert_eq!(permissions.len(), 19);
    assert!(permissions.contains(&json!("allow-discard-candidates")));
    assert_eq!(
        core_permissions,
        ["core:event:allow-listen", "core:window:allow-destroy"]
    );
    let csp = app["app"]["security"]["csp"].as_str().unwrap();
    assert!(csp.contains("connect-src 'self' ipc: http://ipc.localhost blob:"));
    for rejected in [
        "https://example.com",
        "http://tauri.localhost.evil",
        "http://a@tauri.localhost",
        "http://tauri.localhost:5555",
        "file:///C:/elsewhere",
    ] {
        assert!(!eir::app_navigation(&url::Url::parse(rejected).unwrap()));
    }
    assert!(eir::app_navigation(
        &url::Url::parse("http://tauri.localhost/").unwrap()
    ));
    for rejected in [
        "https://localhost",
        "http://example.com",
        "http://127.0.0.2",
        "http://localhost/path",
        "http://localhost?token=123",
        "http://user@localhost",
    ] {
        assert_eq!(eir::eagle::loopback(rejected).unwrap_err().status, 400);
    }
}

struct Scripted {
    balances: Mutex<VecDeque<Result<Subscription>>>,
    calls: AtomicUsize,
    posts: AtomicUsize,
    result: Mutex<Option<Result<Vec<Vec<u8>>>>>,
    gate: Option<(Notify, Notify)>,
}

fn subscription(balance: u64, opus: bool) -> Subscription {
    Subscription {
        configured: true,
        anlas_balance: Some(balance),
        usage: Some(50.0),
        is_opus: opus,
        opus_quota_exhausted: false,
    }
}

impl Scripted {
    fn new(balances: impl IntoIterator<Item = Result<Subscription>>) -> Arc<Self> {
        Arc::new(Self {
            balances: Mutex::new(balances.into_iter().collect()),
            calls: 0.into(),
            posts: 0.into(),
            result: Mutex::new(None),
            gate: None,
        })
    }

    fn error(&self, status: u16) {
        *self.result.lock() = Some(Err(AppError::new(
            status,
            format!("remote failure {TOKEN}"),
        )));
    }
}

#[async_trait]
impl InpaintBackend for Scripted {
    async fn subscription(&self, token: &str) -> Result<Subscription> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if token.is_empty() {
            return Ok(Subscription::default());
        }
        self.balances
            .lock()
            .pop_front()
            .unwrap_or_else(|| Ok(subscription(100, true)))
    }

    async fn generate(&self, _: &str, _: Request) -> Result<Vec<Vec<u8>>> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        if let Some((started, release)) = &self.gate {
            started.notify_one();
            release.notified().await;
        }
        self.result
            .lock()
            .take()
            .unwrap_or_else(|| Ok(vec![GENERATED.to_vec()]))
    }
}

fn candidate(response: &Value) -> String {
    response["candidates"][0]["candidate_id"]
        .as_str()
        .unwrap()
        .into()
}

#[tokio::test]
async fn keep_pool_setting_persists_and_retained_candidates_can_replace_the_new_image() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    assert_eq!(
        state.get_app_config().unwrap()["clear_pool_on_replace"],
        true
    );
    let updated = state
        .update_nai_settings(UpdateSettings {
            clear_pool_on_replace: Some(false),
            inpaint_dry_run: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(updated["clear_pool_on_replace"], false);
    assert_eq!(
        fixture.state(true).get_app_config().unwrap()["clear_pool_on_replace"],
        false
    );

    let first = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    let second_reply = state.generate_inpaint(fixture.generate()).await.unwrap();
    let second = candidate(&second_reply);
    assert_eq!(
        second_reply["retained_candidate_ids"],
        json!([first, second])
    );
    let expected = state
        .get_candidate_image(CandidateId {
            candidate_id: second.clone(),
        })
        .unwrap();
    let first_apply = state
        .apply_candidate(ApplyArgs {
            key: fixture.key(),
            candidate_id: first,
        })
        .await
        .unwrap();
    assert_eq!(first_apply["pool_cleared"], false);
    assert_ne!(fs::read(&fixture.original).unwrap(), SOURCE);
    state
        .apply_candidate(ApplyArgs {
            key: fixture.key(),
            candidate_id: second,
        })
        .await
        .unwrap();
    assert_eq!(fs::read(&fixture.original).unwrap(), expected);
    assert_eq!(fixture.nai.count("POST /ai/generate-image"), 2);
    assert_eq!(fixture.eagle.count("refreshThumbnail"), 2);
}

#[tokio::test]
async fn generate_candidate_dry_run_apply_commit_and_undo_refresh() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let metadata = state.get_item_metadata(fixture.key()).await.unwrap();
    assert_eq!(metadata["sha256"], digest(SOURCE));
    assert_eq!(metadata["prompt"], metadata["orig_prompt"]);
    assert_eq!(metadata["negative_prompt"], "");
    assert_eq!(
        metadata["orig_prompt"],
        "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30d7}\u{30ed}\u{30f3}\u{30d7}\u{30c8} ☀"
    );
    let response = state.generate_inpaint(fixture.generate()).await.unwrap();
    assert_eq!(fixture.nai.count("GET /user/subscription"), 2);
    assert_eq!(fixture.nai.count("POST /ai/generate-image"), 1);
    let id = candidate(&response);
    let png = state
        .get_candidate_image(CandidateId {
            candidate_id: id.clone(),
        })
        .unwrap();
    let trial = state
        .apply_candidate(ApplyArgs {
            key: fixture.key(),
            candidate_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(trial["record"]["dry_run"], true);
    assert_eq!(trial["pool_cleared"], false);
    assert_eq!(fs::read(&fixture.original).unwrap(), SOURCE);
    assert_eq!(fs::read_dir(&fixture.backup).unwrap().count(), 0);
    assert_eq!(fixture.eagle.count("refreshThumbnail"), 0);

    state
        .update_nai_settings(UpdateSettings {
            inpaint_dry_run: Some(false),
            ..Default::default()
        })
        .unwrap();
    let applied = state
        .apply_candidate(ApplyArgs {
            key: fixture.key(),
            candidate_id: id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(applied["record"]["status"], "replaced");
    assert_eq!(applied["pool_cleared"], true);
    assert_eq!(fs::read(&fixture.original).unwrap(), png);
    assert_eq!(
        state
            .get_candidate_image(CandidateId { candidate_id: id })
            .unwrap_err()
            .status,
        410
    );
    assert_eq!(fixture.eagle.count("refreshThumbnail"), 1);
    let restored = state
        .undo_item(UndoArgs {
            key: fixture.key(),
            mode: UndoMode::Original,
            expected_sha256: None,
        })
        .await
        .unwrap();
    assert_eq!(restored["record"]["status"], "undone");
    assert_eq!(fs::read(&fixture.original).unwrap(), SOURCE);
    assert_eq!(fixture.eagle.count("refreshThumbnail"), 2);
    let seen = fixture.eagle.seen.lock();
    assert_eq!(
        serde_json::from_slice::<Value>(
            &seen
                .iter()
                .find(|r| r.line.contains("refreshThumbnail"))
                .unwrap()
                .body
        )
        .unwrap(),
        json!({"id":"item1"})
    );
}

#[tokio::test]
async fn crop_passes_keep_both_edits_and_apply_one_mutation() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, GenericImageView, Rgba, RgbaImage};
    let fixture = Fixture::new().await;
    let source = eir::imaging::encode(&DynamicImage::new_rgb8(768, 384), None, None).unwrap();
    fs::write(&fixture.original, &source).unwrap();
    let mut masks = Vec::new();
    for (x0, x1) in [(15, 58), (685, 728)] {
        let mask = RgbaImage::from_fn(768, 384, |x, y| {
            if (x0..x1).contains(&x) && (80..135).contains(&y) {
                Rgba([0, 0, 0, 255])
            } else {
                Rgba([0; 4])
            }
        });
        masks
            .push(STANDARD.encode(
                eir::imaging::encode(&DynamicImage::ImageRgba8(mask), None, None).unwrap(),
            ));
    }
    struct CropPaint(AtomicUsize);
    #[async_trait]
    impl InpaintBackend for CropPaint {
        async fn subscription(&self, _: &str) -> Result<Subscription> {
            Ok(subscription(100, true))
        }
        async fn generate(&self, _: &str, req: Request) -> Result<Vec<Vec<u8>>> {
            let col = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 220, 0])
            };
            let output = image::RgbImage::from_pixel(req.size.0, req.size.1, col);
            Ok(vec![eir::imaging::encode(
                &DynamicImage::ImageRgb8(output),
                None,
                None,
            )?])
        }
    }
    let state = fixture.state_with(Arc::new(CropPaint(0.into())), true);
    let mut first = fixture.generate();
    first.args.crop = true;
    first.mask_png = masks[0].clone();
    first.expected_sha256 = digest(&source);
    let first = candidate(&state.generate_inpaint(first).await.unwrap());
    let mut second = fixture.generate();
    second.args.crop = true;
    second.mask_png = masks[1].clone();
    second.expected_sha256 = digest(&source);
    second.base_candidate_id = Some(first);
    let second = candidate(&state.generate_inpaint(second).await.unwrap());
    let data = state
        .get_candidate_image(CandidateId {
            candidate_id: second.clone(),
        })
        .unwrap();
    let pixels = eir::imaging::open(&data, true).unwrap().image;
    assert_eq!(pixels.get_pixel(34, 103).0[..3], [255, 0, 0]);
    assert_eq!(pixels.get_pixel(700, 103).0[..3], [0, 220, 0]);
    assert_eq!(pixels.get_pixel(400, 103).0[..3], [0, 0, 0]);
    assert_eq!(fs::read(&fixture.original).unwrap(), source);
    state
        .update_nai_settings(UpdateSettings {
            inpaint_dry_run: Some(false),
            ..Default::default()
        })
        .unwrap();
    state
        .apply_candidate(ApplyArgs {
            key: fixture.key(),
            candidate_id: second,
        })
        .await
        .unwrap();
    assert_eq!(fs::read(&fixture.original).unwrap(), data);
    assert_eq!(fixture.eagle.count("refreshThumbnail"), 1);
    state
        .undo_item(UndoArgs {
            key: fixture.key(),
            mode: UndoMode::Previous,
            expected_sha256: None,
        })
        .await
        .unwrap();
    assert_eq!(fs::read(&fixture.original).unwrap(), source);
}

#[tokio::test]
async fn stale_candidate_source_and_cross_folder_binding() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let id = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    let mut cross = fixture.generate();
    cross.args.key.folder_id = "different".into();
    cross.base_candidate_id = Some(id.clone());
    assert_eq!(state.generate_inpaint(cross).await.unwrap_err().status, 400);
    let mut key = fixture.key();
    key.folder_id = "different".into();
    assert_eq!(
        state
            .apply_candidate(ApplyArgs {
                key,
                candidate_id: id.clone()
            })
            .await
            .unwrap_err()
            .status,
        400
    );
    fs::write(&fixture.original, GENERATED).unwrap();
    let mut stale = fixture.generate();
    stale.expected_sha256 = digest(GENERATED);
    stale.base_candidate_id = Some(id.clone());
    assert_eq!(
        state.generate_inpaint(stale).await.unwrap_err().code,
        Some("image_conflict")
    );
    assert_eq!(
        state
            .apply_candidate(ApplyArgs {
                key: fixture.key(),
                candidate_id: id
            })
            .await
            .unwrap_err()
            .code,
        Some("image_conflict")
    );
    assert_eq!(fixture.nai.count("POST "), 1);
}

#[tokio::test]
async fn membership_rechecked_after_cache_for_generate_apply_and_undo() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let id = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    fixture.member.store(false, Ordering::SeqCst);
    assert_eq!(
        state
            .generate_inpaint(fixture.generate())
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        state
            .apply_candidate(ApplyArgs {
                key: fixture.key(),
                candidate_id: id
            })
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        state
            .undo_item(UndoArgs {
                key: fixture.key(),
                mode: UndoMode::Previous,
                expected_sha256: None
            })
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(fixture.nai.count("POST "), 1);
}

#[tokio::test]
async fn library_switch_during_load_rejected_and_new_library_reloaded() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    fixture.switch_at.store(2, Ordering::SeqCst);
    assert_eq!(
        state
            .list_items(ListItems {
                folder_id: "folder".into(),
                refresh: true
            })
            .await
            .unwrap_err()
            .code,
        Some("image_conflict")
    );
    let after = state
        .list_items(ListItems {
            folder_id: "folder".into(),
            refresh: true,
        })
        .await
        .unwrap();
    assert_eq!(after["items"][0]["item_id"], "item1");
    assert!(fixture.library_reads.load(Ordering::SeqCst) >= 4);
}

#[tokio::test]
async fn thumbnail_fallback_uses_ttl_while_original_revalidates() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let first = state
        .get_item_image(ItemImage {
            key: fixture.key(),
            thumb: true,
        })
        .await
        .unwrap();
    assert!(first.starts_with(eir::imaging::PNG_MAGIC));
    let reads = fixture.library_reads.load(Ordering::SeqCst);
    assert_eq!(
        state
            .get_item_image(ItemImage {
                key: fixture.key(),
                thumb: true
            })
            .await
            .unwrap(),
        first
    );
    assert_eq!(fixture.library_reads.load(Ordering::SeqCst), reads);
    assert_eq!(
        state
            .get_item_image(ItemImage {
                key: fixture.key(),
                thumb: false
            })
            .await
            .unwrap(),
        SOURCE
    );
    assert!(fixture.library_reads.load(Ordering::SeqCst) > reads);
    let thumbnail = fixture.original.with_file_name("Fixture_thumbnail.png");
    fs::write(thumbnail, GENERATED).unwrap();
    assert_eq!(
        state
            .get_item_image(ItemImage {
                key: fixture.key(),
                thumb: true
            })
            .await
            .unwrap(),
        GENERATED
    );
}

#[tokio::test]
async fn configuration_requires_explicit_backup_confirmation_protects_library_and_stages_changes() {
    let fixture = Fixture::new().await;
    let state = fixture.state(false);
    assert_eq!(
        state
            .undo_item(UndoArgs {
                key: fixture.key(),
                mode: UndoMode::Original,
                expected_sha256: None
            })
            .await
            .unwrap_err()
            .code,
        Some("backup_dir_not_configured")
    );
    let candidate = candidate(&state.generate_inpaint(fixture.generate()).await.unwrap());
    assert_eq!(
        state
            .apply_candidate(ApplyArgs {
                key: fixture.key(),
                candidate_id: candidate.clone()
            })
            .await
            .unwrap_err()
            .code,
        Some("backup_dir_not_configured")
    );
    assert_eq!(
        state
            .set_backup_dir(fixture.library.clone())
            .await
            .unwrap_err()
            .status,
        403
    );
    assert_eq!(
        state.get_app_config().unwrap()["backup_dir_configured"],
        false
    );
    let view = state.set_backup_dir(fixture.backup.clone()).await.unwrap();
    assert_eq!(view["backup_dir_configured"], true);
    assert_eq!(view["backup_dir_restart_required"], false);
    assert!(
        state
            .apply_candidate(ApplyArgs {
                key: fixture.key(),
                candidate_id: candidate
            })
            .await
            .is_ok()
    );
    let new = fixture.root.path().join("new");
    fs::create_dir(&new).unwrap();
    assert_eq!(
        state.set_backup_dir(new).await.unwrap()["backup_dir_restart_required"],
        true
    );
    assert_eq!(
        fixture.state(false).get_app_config().unwrap()["backup_dir_restart_required"],
        false
    );
}

#[tokio::test]
async fn legacy_configuration_relative_directory_migrates_without_plaintext_token() {
    let fixture = Fixture::new().await;
    let old = fixture.root.path().join("legacy");
    fs::create_dir_all(old.join("backups")).unwrap();
    let file = old.join("config.json");
    fs::write(
        &file,
        json!({"backup_dir":"backups","nai_api_token":TOKEN}).to_string(),
    )
    .unwrap();
    let dest = fixture.root.path().join("tauri.config.json");
    let store = ConfigStore::open(dest.clone(), Some(&file)).unwrap();
    assert_eq!(
        store.get().backup_dir,
        Some(dunce::canonicalize(old.join("backups")).unwrap())
    );
    assert!(!fs::read_to_string(dest).unwrap().contains(TOKEN));
    assert!(fs::read_to_string(file).unwrap().contains(TOKEN));
}

#[tokio::test]
async fn token_lifecycle_cache_invalidation_and_environment_override() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    for _ in 0..2 {
        assert_eq!(
            state.get_nai_status().await.unwrap()["nai_configured"],
            true
        );
    }
    assert_eq!(fixture.nai.count("/user/subscription"), 1);
    let view = state
        .set_nai_token(Some(" rotated-test-token "))
        .await
        .unwrap();
    assert_eq!(view["token_source"], "keyring");
    assert!(!view.to_string().contains("rotated-test-token"));
    assert_eq!(
        fixture.token.read().unwrap().as_deref(),
        Some("rotated-test-token")
    );
    assert_eq!(
        state
            .set_nai_token(Some("bad\r\nInjected: x"))
            .await
            .unwrap_err()
            .status,
        400
    );
    state.get_nai_status().await.unwrap();
    assert_eq!(fixture.nai.count("/user/subscription"), 2);
    assert_eq!(
        state.set_nai_token(None).await.unwrap()["token_source"],
        "none"
    );
    assert_eq!(
        state.get_nai_status().await.unwrap()["nai_configured"],
        false
    );
    assert_eq!(fixture.nai.count("/user/subscription"), 2);
    let env = Credentials::new(Some("env-token".into()), Box::new(MemoryToken::default())).unwrap();
    assert_eq!(env.current().unwrap(), (Some("env-token".into()), "env"));
    assert_eq!(env.change(Some("foo")).unwrap_err().status, 409);
    assert_eq!(env.change(None).unwrap_err().status, 409);
}

#[tokio::test]
async fn status_estimate_use_one_cache_and_generation_fetches_both_balances() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    state.get_nai_status().await.unwrap();
    let input = fixture.generate();
    let estimate = state
        .estimate_inpaint(EstimateArgs {
            args: input.args,
            mask_png: None,
        })
        .await
        .unwrap();
    assert_eq!(estimate["estimated_anlas"], 0);
    assert_eq!(fixture.nai.count("GET /user/subscription"), 1);
    let folder_fetches = fixture.eagle.count("/api/folder/list");
    state
        .estimate_inpaint(EstimateArgs {
            args: fixture.generate().args,
            mask_png: None,
        })
        .await
        .unwrap();
    assert_eq!(fixture.eagle.count("/api/folder/list"), folder_fetches);
    state.generate_inpaint(fixture.generate()).await.unwrap();
    assert_eq!(fixture.nai.count("GET /user/subscription"), 3);
}

#[tokio::test]
async fn quote_increase_paid_permissions_caps_balance_and_lock_all_block_post() {
    let fixture = Fixture::new().await;
    let backend =
        Scripted::new((0..7).map(|i| Ok(subscription(if i == 5 { 0 } else { 100 }, false))));
    let state = fixture.state_with(backend.clone(), true);
    assert_eq!(
        state
            .generate_inpaint(fixture.generate())
            .await
            .unwrap_err()
            .code,
        Some("estimate_increased")
    );
    let mut input = fixture.generate();
    input.max_anlas = 100;
    input.allow_paid = true;
    let error = state.generate_inpaint(input).await.unwrap_err();
    assert_eq!(
        (error.status, error.code),
        (400, Some("paid_generation_required"))
    );
    state
        .update_nai_settings(UpdateSettings {
            allow_paid: Some(true),
            ..Default::default()
        })
        .unwrap();
    let mut input = fixture.generate();
    input.max_anlas = 100;
    let error = state.generate_inpaint(input).await.unwrap_err();
    assert_eq!(
        (error.status, error.code),
        (400, Some("paid_generation_required"))
    );
    state
        .update_nai_settings(UpdateSettings {
            session_anlas_cap: Some(0),
            ..Default::default()
        })
        .unwrap();
    let mut input = fixture.generate();
    input.max_anlas = 100;
    input.allow_paid = true;
    let error = state.generate_inpaint(input).await.unwrap_err();
    assert_eq!(
        (error.status, error.code),
        (400, Some("anlas_budget_exceeded"))
    );
    state
        .update_nai_settings(UpdateSettings {
            session_anlas_cap: Some(500),
            ..Default::default()
        })
        .unwrap();
    let mut input = fixture.generate();
    input.max_anlas = 100;
    input.allow_paid = true;
    input.args.n_samples = 4;
    // Dedicated request cap coverage uses a persisted zero cap on a new instance.
    let config = ConfigStore::open(fixture.root.path().join("config.json"), None).unwrap();
    config.update(|v| v.request_anlas_cap = 0).unwrap();
    let capped = fixture.state_with(backend.clone(), true);
    capped
        .update_nai_settings(UpdateSettings {
            allow_paid: Some(true),
            ..Default::default()
        })
        .unwrap();
    let error = capped.generate_inpaint(input).await.unwrap_err();
    assert_eq!(
        (error.status, error.code),
        (400, Some("anlas_budget_exceeded"))
    );
    let mut input = fixture.generate();
    input.max_anlas = 100;
    input.allow_paid = true;
    assert_eq!(state.generate_inpaint(input).await.unwrap_err().status, 402);
    config
        .update(|v| {
            v.cost_locked = true;
            v.request_anlas_cap = 100;
        })
        .unwrap();
    let locked = fixture.state_with(backend.clone(), true);
    let mut input = fixture.generate();
    input.max_anlas = 100;
    let error = locked.generate_inpaint(input).await.unwrap_err();
    assert_eq!((error.status, error.code), (400, Some("cost_locked")));
    assert_eq!(backend.posts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unexpected_charge_success_locks_and_persists_across_restart() {
    let fixture = Fixture::new().await;
    let backend = Scripted::new([Ok(subscription(100, true)), Ok(subscription(97, true))]);
    let state = fixture.state_with(backend.clone(), true);
    let generated = state.generate_inpaint(fixture.generate()).await.unwrap();
    assert_eq!(generated["actual_anlas"], 3);
    let status = state.get_nai_status().await.unwrap();
    assert_eq!(status["cost_locked"], true);
    assert_eq!(status["session_anlas_spent"], 3);
    assert_eq!(status["last_actual_anlas"], 3);
    let restarted = fixture.state_with(backend, true);
    let status = restarted.get_nai_status().await.unwrap();
    assert_eq!(status["cost_locked"], true);
    assert_eq!(status["inpaint_dry_run"], true);
    assert_eq!(status["allow_paid"], false);
    restarted
        .update_nai_settings(UpdateSettings {
            unlock_cost_lock: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        fixture.state(true).get_nai_status().await.unwrap()["cost_locked"],
        false
    );
}

#[tokio::test]
async fn reconciliation_decision_table() {
    struct Row {
        generated: Option<u16>,
        after: Option<u64>,
        outcome: u16,
        spent: u64,
        lock: bool,
        actual: Option<u64>,
    }
    let rows = [
        Row {
            generated: None,
            after: Some(99),
            outcome: 200,
            spent: 1,
            lock: false,
            actual: Some(1),
        },
        Row {
            generated: None,
            after: None,
            outcome: 502,
            spent: 2,
            lock: true,
            actual: None,
        },
        Row {
            generated: Some(504),
            after: Some(99),
            outcome: 504,
            spent: 2,
            lock: true,
            actual: Some(1),
        },
        Row {
            generated: Some(504),
            after: None,
            outcome: 504,
            spent: 2,
            lock: true,
            actual: None,
        },
        Row {
            generated: Some(502),
            after: Some(99),
            outcome: 502,
            spent: 1,
            lock: false,
            actual: Some(1),
        },
        Row {
            generated: Some(502),
            after: None,
            outcome: 502,
            spent: 2,
            lock: true,
            actual: None,
        },
        Row {
            generated: Some(400),
            after: Some(0),
            outcome: 400,
            spent: 0,
            lock: false,
            actual: None,
        },
        Row {
            generated: Some(401),
            after: Some(0),
            outcome: 401,
            spent: 0,
            lock: false,
            actual: None,
        },
        Row {
            generated: Some(402),
            after: Some(0),
            outcome: 402,
            spent: 0,
            lock: false,
            actual: None,
        },
        Row {
            generated: Some(429),
            after: Some(0),
            outcome: 429,
            spent: 0,
            lock: false,
            actual: None,
        },
    ];
    for row in rows {
        let fixture = Fixture::new().await;
        let after = row
            .after
            .map(|n| subscription(n, false))
            .ok_or_else(|| AppError::new(502, "unavailable"));
        let backend = Scripted::new([Ok(subscription(100, false)), after]);
        if let Some(code) = row.generated {
            backend.error(code);
        }
        let state = fixture.state_with(backend.clone(), true);
        state
            .update_nai_settings(UpdateSettings {
                allow_paid: Some(true),
                ..Default::default()
            })
            .unwrap();
        let mut input = fixture.generate();
        input.allow_paid = true;
        input.max_anlas = 2;
        let result = state.generate_inpaint(input).await;
        assert_eq!(
            result.as_ref().map_or_else(|e| e.status, |_| 200),
            row.outcome
        );
        if let Err(error) = result {
            assert!(!error.message.contains(TOKEN));
        }
        let definitive = matches!(row.outcome, 400 | 401 | 402 | 429);
        assert_eq!(
            backend.calls.load(Ordering::SeqCst),
            if definitive { 1 } else { 2 }
        );
        let status = state.get_nai_status().await.unwrap();
        assert_eq!(status["session_anlas_spent"], row.spent);
        assert_eq!(status["cost_locked"], row.lock);
        assert_eq!(status["last_actual_anlas"], json!(row.actual));
        assert_eq!(backend.posts.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn generation_busy_does_not_hold_catalog_and_mutation_locks() {
    let fixture = Fixture::new().await;
    let mut backend = Scripted::new([]);
    Arc::get_mut(&mut backend).unwrap().gate = Some((Notify::new(), Notify::new()));
    let gate = backend.gate.as_ref().unwrap();
    let state = fixture.state_with(backend.clone(), true);
    let task = tokio::spawn({
        let state = state.clone();
        let args = fixture.generate();
        async move { state.generate_inpaint(args).await }
    });
    tokio::time::timeout(Duration::from_secs(3), gate.0.notified())
        .await
        .unwrap();
    assert_eq!(
        state
            .generate_inpaint(fixture.generate())
            .await
            .unwrap_err()
            .code,
        Some("generation_busy")
    );
    assert_eq!(
        state.set_nai_token(None).await.unwrap_err().code,
        Some("generation_busy")
    );
    assert_eq!(
        state
            .set_backup_dir(fixture.backup.clone())
            .await
            .unwrap_err()
            .code,
        Some("generation_busy")
    );
    assert_eq!(
        state
            .update_nai_settings(UpdateSettings {
                unlock_cost_lock: Some(true),
                ..Default::default()
            })
            .unwrap_err()
            .code,
        Some("generation_busy")
    );
    assert_eq!(state.get_app_config().unwrap()["token_configured"], true);
    assert_eq!(state.get_nai_status().await.unwrap()["generating"], true);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        state.list_items(ListItems {
            folder_id: "folder".into(),
            refresh: false,
        }),
    )
    .await;
    assert!(result.unwrap().is_ok());
    assert_eq!(
        state
            .undo_item(UndoArgs {
                key: fixture.key(),
                mode: UndoMode::Previous,
                expected_sha256: None
            })
            .await
            .unwrap_err()
            .status,
        404
    );
    gate.1.notify_one();
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test]
async fn settings_persist_limits_and_require_a_local_eagle_url() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let previous = state.get_app_config().unwrap();
    let rejected = serde_json::from_value(json!({
        "anlas_limits": {"request": 2, "session": 6}, "eagle_url": "https://example.com"
    }))
    .unwrap();
    assert_eq!(
        state.update_nai_settings(rejected).unwrap_err().code,
        Some("invalid_eagle_url")
    );
    assert_eq!(state.get_app_config().unwrap(), previous);

    let update = serde_json::from_value(json!({
        "anlas_limits": {"request": 2, "session": 6}, "eagle_url": "http://127.0.0.1:41600"
    }))
    .unwrap();
    let state_settings = state.update_nai_settings(update).unwrap();
    assert_eq!(state_settings["request_anlas_cap"], 2);
    assert_eq!(state_settings["session_anlas_cap"], 6);
    assert_eq!(state_settings["session_anlas_spent"], 0);
    assert_eq!(state_settings["allow_paid"], false);
    assert_eq!(state_settings["inpaint_dry_run"], true);
    assert_eq!(
        state.get_app_config().unwrap()["eagle_url_restart_required"],
        true
    );
    let persisted = ConfigStore::open(fixture.root.path().join("config.json"), None)
        .unwrap()
        .get();
    assert_eq!(
        (persisted.request_anlas_cap, persisted.session_anlas_cap),
        (2, 6)
    );
    assert_eq!(persisted.eagle_url, "http://127.0.0.1:41600");
}

#[tokio::test]
async fn persistent_anlas_increases_require_confirmation_and_respect_hard_caps() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let before = state.get_app_config().unwrap();
    let update = |request, session, confirm| {
        state.update_nai_settings(UpdateSettings {
            anlas_limits: Some(eir::state::AnlasLimits { request, session }),
            confirm_anlas_increase: confirm,
            ..Default::default()
        })
    };
    for limits in [(101, 500), (100, 501)] {
        assert_eq!(
            update(limits.0, limits.1, false).unwrap_err().code,
            Some("anlas_increase_confirmation_required")
        );
    }
    for limits in [(501, 2_000), (500, 2_001)] {
        assert_eq!(
            update(limits.0, limits.1, true).unwrap_err().code,
            Some("anlas_limits_too_high")
        );
    }
    assert_eq!(state.get_app_config().unwrap(), before);
    let settings = update(500, 2_000, true).unwrap();
    assert_eq!(settings["request_anlas_cap"], 500);
    assert_eq!(settings["session_anlas_cap"], 2_000);
    let reopened = fixture.state(true).get_app_config().unwrap();
    assert_eq!(reopened["request_anlas_cap"], 500);
    assert_eq!(reopened["session_anlas_cap"], 2_000);
    assert!(update(500, 2_000, false).is_ok());
    assert!(update(100, 500, false).is_ok());
}

#[tokio::test]
async fn oversized_prompt_is_rejected_before_generation() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let mut input = fixture.generate();
    input.prompt = "x".repeat(10_001);
    assert_eq!(
        state.generate_inpaint(input).await.unwrap_err().code,
        Some("prompt_too_long")
    );
    assert_eq!(fixture.nai.count("POST "), 0);
}

#[tokio::test]
async fn all_folders_are_searchable_and_pageable() {
    let tree: Vec<_> = (0..18_250)
        .map(|i| {
            let name = if i == 7 {
                "progress".into()
            } else {
                format!("Folder {i}")
            };
            json!({"id": format!("f{i}"), "name": name, "imageCount": i})
        })
        .collect();
    let fixture = Fixture::new().await;
    let library = fixture.library.clone();
    let server = Server::new(move |request| {
        let data = if request.line.contains("/api/library/info") {
            json!({"path": library})
        } else {
            json!(tree)
        };
        Reply::json(json!({"data": data}))
    })
    .await;
    let state = eir::state::AppState::new(
        Eagle::new(&server.origin).unwrap(),
        Scripted::new([]),
        ConfigStore::open(fixture.root.path().join("standalone.json"), None).unwrap(),
        Credentials::new(None, Box::new(MemoryToken::default())).unwrap(),
        fixture.root.path().join("cache"),
    )
    .unwrap();
    let page = state.get_folders(FolderQuery::default()).await.unwrap();
    assert_eq!(page["total_folders"], 18_250);
    assert_eq!(page["matched_count"], 18_250);
    assert_eq!(page["truncated"], true);
    assert_eq!(page["folders"][0]["id"], "f0");
    assert_eq!(page["folders"][7]["path"], "progress");
    assert_eq!(page["folders"][7]["total_item_count"], 7);
    assert!(page["folders"][7].get("descendant_ids").is_none());
    let next = state
        .get_folders(FolderQuery {
            offset: 50,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(next["folders"][0]["id"], "f50");
    let found = state
        .get_folders(FolderQuery {
            query: "FOLDER 18249".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(found["matched_count"], 1);
    assert_eq!(found["folders"][0]["id"], "f18249");
    assert_eq!(server.count("/api/folder/list"), 1);
    assert_eq!(server.count("/api/item/list"), 0);
}

#[tokio::test]
async fn refresh_reuses_the_folder_tree_and_queries_only_the_selected_subtree() {
    let fixture = Fixture::new().await;
    let state = fixture.state(false);
    state.get_folders(FolderQuery::default()).await.unwrap();
    state
        .list_items(ListItems {
            folder_id: "root".into(),
            refresh: false,
        })
        .await
        .unwrap();
    fixture.eagle.seen.lock().clear();
    fixture.member.store(false, Ordering::SeqCst);

    state
        .get_folders(FolderQuery {
            refresh: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let items = state
        .list_items(ListItems {
            folder_id: "root".into(),
            refresh: true,
        })
        .await
        .unwrap();
    assert_eq!(items["items"], json!([]));
    assert_eq!(items["folders_truncated"], false);
    assert_eq!(fixture.eagle.count("/api/folder/list"), 1);
    assert_eq!(fixture.eagle.count("/api/item/list"), 1);
    assert_eq!(fixture.eagle.count("folders=root%2Cfolder "), 1);
}

#[tokio::test]
async fn oversized_subtree_uses_at_most_four_folder_filters() {
    let fixture = Fixture::new().await;
    let library = fixture.library.clone();
    let children: Vec<_> = (0..500)
        .map(|i| json!({"id":format!("f{i}"),"name":format!("Folder {i}")}))
        .collect();
    let tree = json!([{"id":"parent","name":"Parent","children":children}]);
    let server = Server::new(move |request| {
        let data = if request.line.contains("/api/library/info") {
            json!({"path": library})
        } else if request.line.contains("/api/folder/list") {
            tree.clone()
        } else {
            json!([{"id":"item1","name":"Fixture","ext":"png","folders":["parent"]}])
        };
        Reply::json(json!({"data":data}))
    })
    .await;
    let state = eir::state::AppState::new(
        Eagle::new(&server.origin).unwrap(),
        Scripted::new([]),
        ConfigStore::open(fixture.root.path().join("standalone.json"), None).unwrap(),
        Credentials::new(None, Box::new(MemoryToken::default())).unwrap(),
        fixture.root.path().join("cache"),
    )
    .unwrap();
    let list = state
        .list_items(ListItems {
            folder_id: "parent".into(),
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(list["folders_truncated"], true);
    assert_eq!(list["items"][0]["item_id"], "item1");
    assert_eq!(server.count("/api/item/list"), 4);
    assert_eq!(server.count("folders=parent%2Cf0"), 1);
    assert_eq!(server.count("%2Cf198 "), 1);
    assert_eq!(server.count("%2Cf199"), 0);
    let child = state
        .list_items(ListItems {
            folder_id: "f499".into(),
            refresh: false,
        })
        .await
        .unwrap();
    assert_eq!(child["folders_truncated"], false);
    assert_eq!(server.count("folders=f499 "), 1);
}

#[tokio::test]
async fn manually_edited_config_is_clamped_on_load() {
    let fixture = Fixture::new().await;
    let path = fixture.root.path().join("config.json");
    fs::write(
        &path,
        br#"{"request_anlas_cap":501,"session_anlas_cap":2001}"#,
    )
    .unwrap();
    let config = ConfigStore::open(path, None).unwrap().get();
    assert_eq!(config.request_anlas_cap, 500);
    assert_eq!(config.session_anlas_cap, 2_000);

    let state = fixture.state(false);
    let config = state.get_app_config().unwrap();
    assert_eq!(config["request_anlas_cap"], 500);
    assert_eq!(config["session_anlas_cap"], 2_000);
    assert!(
        state
            .update_nai_settings(UpdateSettings {
                session_anlas_cap: Some(2_001),
                ..Default::default()
            })
            .is_err()
    );
}

#[tokio::test]
async fn shelf_backup_index_matches_legacy_and_checkpoint_status() {
    let fixture = Fixture::new().await;
    let state = fixture.state(true);
    let folder = fixture.backup.join("folder");
    fs::create_dir(&folder).unwrap();
    let previous = "item1_Fixture_20260102_030405_2.PNG";
    fs::write(folder.join(previous), SOURCE).unwrap();
    fs::write(folder.join("other_Fixture_orig.png"), SOURCE).unwrap();
    fs::write(
        folder.join("item1_Fixture_20260102_030405_invalid.png"),
        SOURCE,
    )
    .unwrap();
    let query = || ListItems {
        folder_id: "folder".into(),
        refresh: false,
    };

    let listed = state.list_items(query()).await.unwrap();
    assert_eq!(listed["items"][0]["has_backup"], true);
    assert_eq!(listed["items"][0]["can_undo_previous"], true);

    let checkpoint = folder.join("item1_Fixture_orig.undo.json");
    fs::write(
        &checkpoint,
        serde_json::to_vec(&json!({
            "path": dunce::canonicalize(&fixture.original).unwrap(),
            "sha256": digest(SOURCE),
            "previous": [previous],
            "original_pending": false,
        }))
        .unwrap(),
    )
    .unwrap();
    let listed = state.list_items(query()).await.unwrap();
    assert_eq!(listed["items"][0]["can_undo_previous"], true);

    fs::write(&checkpoint, b"invalid checkpoint").unwrap();
    let listed = state.list_items(query()).await.unwrap();
    assert_eq!(listed["items"][0]["has_backup"], true);
    assert_eq!(listed["items"][0]["can_undo_previous"], false);

    fs::remove_file(folder.join(previous)).unwrap();
    let listed = state.list_items(query()).await.unwrap();
    assert_eq!(listed["items"][0]["has_backup"], false);
    assert_eq!(listed["items"][0]["can_undo_previous"], false);
}
