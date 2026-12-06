use eir::{
    config::{ConfigStore, Credentials, TokenStore},
    eagle::Eagle,
    error::Result,
    nai::{InpaintBackend, NovelAIV5Backend},
    state::{AppState, GenerateArgs, InpaintArgs, ItemKey},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

pub const SOURCE: &[u8] = include_bytes!("../../../tests/fixtures/source.png");
pub const GENERATED: &[u8] = include_bytes!("../../../tests/fixtures/generated.png");
pub const MASK: &[u8] = include_bytes!("../../../tests/fixtures/mask.png");
pub const TOKEN: &str = "secret-local-mock-token";

pub struct HttpRequest {
    pub line: String,
    pub headers: String,
    pub body: Vec<u8>,
}

pub enum Reply {
    Drop,
    Send {
        code: u16,
        body: Vec<u8>,
        headers: &'static str,
        delay: Duration,
        drip: bool,
    },
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self::send(200, serde_json::to_vec(&value).unwrap())
    }

    pub fn send(code: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::Send {
            code,
            body: body.into(),
            headers: "",
            delay: Duration::ZERO,
            drip: false,
        }
    }

    async fn write(self, mut socket: TcpStream) -> std::io::Result<()> {
        let Self::Send {
            code,
            body,
            headers,
            delay,
            drip,
        } = self
        else {
            return Ok(());
        };
        let header = format!(
            "HTTP/1.1 {code} Mock\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        );
        socket.write_all(header.as_bytes()).await?;
        if drip {
            for byte in body {
                socket.write_all(&[byte]).await?;
                tokio::time::sleep(delay).await;
            }
        } else {
            tokio::time::sleep(delay).await;
            socket.write_all(&body).await?;
        }
        Ok(())
    }
}

async fn read(socket: &mut TcpStream) -> Option<HttpRequest> {
    use tokio::io::AsyncBufReadExt;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.ok()?;
    let mut headers = String::new();
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).await.ok()? == 0 || header == "\r\n" {
            break;
        }
        if let Some((key, value)) = header.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse().ok()?;
        }
        headers.push_str(&header);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.ok()?;
    Some(HttpRequest {
        line: line.trim_end().into(),
        headers,
        body,
    })
}

pub struct Server {
    pub origin: String,
    pub seen: Arc<Mutex<Vec<HttpRequest>>>,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn new(handler: impl Fn(&HttpRequest) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(vec![]));
        let record = seen.clone();
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let record = record.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Some(request) = read(&mut socket).await {
                        let reply = handler(&request);
                        record.lock().push(request);
                        let _ = reply.write(socket).await;
                    }
                });
            }
        });
        Self { origin, seen, task }
    }

    pub fn count(&self, part: &str) -> usize {
        self.seen
            .lock()
            .iter()
            .filter(|request| request.line.contains(part))
            .count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone, Default)]
pub struct MemoryToken(pub Arc<Mutex<Option<String>>>);

impl TokenStore for MemoryToken {
    fn read(&self) -> Result<Option<String>> {
        Ok(self.0.lock().clone())
    }
    fn save(&self, token: &str) -> Result<()> {
        *self.0.lock() = Some(token.into());
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        *self.0.lock() = None;
        Ok(())
    }
}

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub original: PathBuf,
    pub backup: PathBuf,
    pub library: PathBuf,
    pub eagle: Server,
    pub nai: Server,
    pub member: Arc<AtomicBool>,
    pub library_reads: Arc<AtomicUsize>,
    pub switch_at: Arc<AtomicUsize>,
    pub thumbnail_delay_ms: Arc<AtomicU64>,
    pub folder_delay_ms: Arc<AtomicU64>,
    pub generation: Arc<Mutex<VecDeque<Reply>>>,
    pub token: MemoryToken,
}

impl Fixture {
    pub async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("mock.library");
        let backup = root.path().join("backups");
        let original = place(&library, "item1", "Fixture.png", SOURCE);
        let other = root.path().join("other.library");
        place(&other, "item1", "Fixture.png", SOURCE);
        fs::create_dir(&backup).unwrap();
        let member = Arc::new(AtomicBool::new(true));
        let reads = Arc::new(AtomicUsize::new(0));
        let switch_at = Arc::new(AtomicUsize::new(usize::MAX));
        let thumbnail_delay_ms = Arc::new(AtomicU64::new(0));
        let folder_delay_ms = Arc::new(AtomicU64::new(0));
        let eagle = Server::new({
            let library = library.clone();
            let member = member.clone();
            let reads = reads.clone();
            let switch_at = switch_at.clone();
            let thumbnail_delay_ms = thumbnail_delay_ms.clone();
            let folder_delay_ms = folder_delay_ms.clone();
            move |request| {
                let data = if request.line.contains("/api/library/info") {
                    let count = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    let path = if count >= switch_at.load(Ordering::SeqCst) { &other } else { &library };
                    json!({"library":{"path":path}})
                } else if request.line.contains("/api/folder/list") {
                    json!([
                        {"id":"root","name":"Sets","imageCount":0,"children":[{"id":"folder","name":"progress","imageCount":1}]},
                        {"id":"different","name":"Different","imageCount":1}
                    ])
                } else if request.line.contains("/api/item/list") {
                    if !member.load(Ordering::SeqCst) { json!([]) }
                    else { json!([{"id":"item1","name":"Fixture","ext":"png","folders":["folder","different"],"width":64,"height":64}]) }
                } else {
                    return Reply::Send {
                        code: 200, body: br#"{"status":"success"}"#.to_vec(), headers: "",
                        delay: Duration::from_millis(thumbnail_delay_ms.load(Ordering::SeqCst)), drip: false,
                    };
                };
                let body = json!({"status":"success","data":data});
                if request.line.contains("/api/folder/list") {
                    return Reply::Send {
                        code: 200, body: serde_json::to_vec(&body).unwrap(), headers: "",
                        delay: Duration::from_millis(folder_delay_ms.load(Ordering::SeqCst)), drip: false,
                    };
                }
                Reply::json(body)
            }
        }).await;
        let generation = Arc::new(Mutex::<VecDeque<Reply>>::default());
        let nai = Server::new({
            let generation = generation.clone();
            move |request| {
                if request.line.contains("/user/subscription") {
                    Reply::json(json!({"trainingStepsLeft":100,"tier":3,"active":true,"usage":90}))
                } else {
                    generation
                        .lock()
                        .pop_front()
                        .unwrap_or_else(|| Reply::send(200, GENERATED))
                }
            }
        })
        .await;
        let token = MemoryToken::default();
        token.save(TOKEN).unwrap();
        Self {
            root,
            original,
            backup,
            library,
            eagle,
            nai,
            member,
            library_reads: reads,
            switch_at,
            thumbnail_delay_ms,
            folder_delay_ms,
            generation,
            token,
        }
    }

    pub fn state(&self, with_backup: bool) -> Arc<AppState> {
        let backend = Arc::new(
            NovelAIV5Backend::local_mock(
                &self.nai.origin,
                &self.nai.origin,
                Duration::from_secs(3),
            )
            .unwrap(),
        );
        self.state_with(backend, with_backup)
    }

    pub fn state_with(&self, backend: Arc<dyn InpaintBackend>, with_backup: bool) -> Arc<AppState> {
        let config = ConfigStore::open(self.root.path().join("config.json"), None).unwrap();
        if with_backup && config.get().backup_dir.is_none() {
            config
                .update(|cfg| cfg.backup_dir = Some(self.backup.clone()))
                .unwrap();
        }
        let credentials = Credentials::new(None, Box::new(self.token.clone())).unwrap();
        Arc::new(
            AppState::new(
                Eagle::new(&self.eagle.origin).unwrap(),
                backend,
                config,
                credentials,
                self.root.path().join("nai-cache"),
            )
            .unwrap(),
        )
    }

    pub fn key(&self) -> ItemKey {
        ItemKey {
            folder_id: "folder".into(),
            item_id: "item1".into(),
        }
    }

    pub fn generate(&self) -> GenerateArgs {
        use base64::{Engine, engine::general_purpose::STANDARD};
        GenerateArgs {
            args: InpaintArgs {
                key: self.key(),
                model: eir::nai::FULL.into(),
                steps: 14,
                scale: 4.0,
                sampler: Default::default(),
                n_samples: 1,
                inpaint_strength: 0.65,
                crop: false,
            },
            prompt: "\u{96ea}".into(),
            negative_prompt: "noise".into(),
            mask_png: STANDARD.encode(MASK),
            underpaint_png: None,
            expected_sha256: eir::replacer::digest(SOURCE),
            base_candidate_id: None,
            allow_paid: false,
            max_anlas: 0,
        }
    }
}

pub fn place(library: &Path, id: &str, name: &str, bytes: &[u8]) -> PathBuf {
    let directory = library.join("images").join(format!("{id}.info"));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(name);
    fs::write(&path, bytes).unwrap();
    path
}
