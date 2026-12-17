//! Driving a language server over stdio.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lsp_types::{
    CallHierarchyClientCapabilities, CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams,
    CallHierarchyItem, CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams,
    CallHierarchyPrepareParams, ClientCapabilities, DidCloseTextDocumentParams, DocumentHighlight,
    DocumentHighlightClientCapabilities, DocumentHighlightParams, DocumentSymbol,
    DocumentSymbolClientCapabilities, DocumentSymbolParams, DocumentSymbolResponse,
    GeneralClientCapabilities, GotoCapability, GotoDefinitionParams, GotoDefinitionResponse, Hover,
    HoverClientCapabilities, HoverParams, InitializeParams, InitializeResult, InitializedParams,
    Location, MarkupKind, OneOf, Position, PositionEncodingKind, PublishDiagnosticsParams,
    ReferenceContext, ReferenceParams, SymbolKind, TextDocumentClientCapabilities,
    TextDocumentIdentifier, TextDocumentPositionParams, Uri, WindowClientCapabilities,
    WorkDoneProgressParams, WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};

use crate::server::{ServerKind, ServerSpec, Status};
use crate::transport::{decode_bytes, decode_result, parse_header_block, Incoming};
use crate::Error;

/// How long a request that answers a glance waits: a hover, a definition,
/// the highlights in a file. A missing hover is not an error worth
/// surfacing; the tooltip simply does not appear.
pub const QUICK_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a request that fills a panel waits: references, implementations,
/// a call hierarchy's calls. A large crate still indexing can take this long
/// to answer them, and the panel says it is pending while it does.
pub const PANEL_TIMEOUT: Duration = Duration::from_secs(20);

/// How many workspace symbol matches Quick Open keeps per server.
const WORKSPACE_SYMBOL_LIMIT: usize = 1024;

/// Largest file read from disk to translate UTF-16/UTF-32 workspace columns.
const MAX_COLUMN_CONVERT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// How long the handshake and the shutdown wait.
const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a server told to exit has to go before it is killed. A JVM
/// takes a moment to wind down; a server that ignores the exit would
/// otherwise hold its workspace in memory for the rest of the session.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// How long a killed server is waited on to be gone.
const KILL_WAIT: Duration = Duration::from_secs(1);

/// How long a server that exits during its start is waited on to say why:
/// its error output is read for up to half a second once its output closes.
const EXIT_WAIT: Duration = Duration::from_secs(1);

/// What the client tells the caller about, outside of request replies.
#[derive(Debug, Clone)]
pub enum ServerEvent {
    Status(Status),
    /// The server says something is wrong that leaves it usable: some
    /// build scripts failed, say. Sent once per message, not on each
    /// repeat.
    Warning {
        message: String,
    },
    Diagnostics {
        uri: String,
        diagnostics: Vec<lsp_types::Diagnostic>,
    },
}

/// A request the caller can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Hover,
    Definition,
    TypeDefinition,
    Implementation,
    References,
    DocumentHighlight,
    /// The callers of the function at a position: `prepareCallHierarchy`,
    /// then `incomingCalls` on what it names.
    Callers,
    /// The functions the one at a position calls: `prepareCallHierarchy`,
    /// then `outgoingCalls`.
    Callees,
    /// The symbols in the workspace with a name like the one given.
    WorkspaceSymbols,
}

/// A symbol a workspace search named: what it is called, what kind of
/// thing it is, the type or trait it belongs to when it belongs to one,
/// and where it is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defined {
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub location: Location,
}

/// A name in a file, at the start of its selection range. As elsewhere in
/// the client, the column is a byte offset, even for UTF-16 servers.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub start: Position,
}

/// A workspace match that can be opened relative to this server's root.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSymbol {
    pub path: String,
    pub symbol: SymbolInfo,
}

#[derive(Default)]
pub struct DocumentOutline {
    pub blocks: Vec<(usize, usize)>,
    pub symbols: Vec<SymbolInfo>,
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>>;

pub struct Client {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    next_id: AtomicI64,
    spec: ServerSpec,
    root: PathBuf,
    /// Canonicalized `root` when it differs from `root` (e.g. a symlinked checkout).
    canonical_root: Option<PathBuf>,
    /// Where events go, and the status last sent there. One lock holds
    /// both, so a status told again lands in its place among the rest.
    told: std::sync::Mutex<(mpsc::UnboundedSender<ServerEvent>, Status)>,
    /// Holds the server's file texts steady while an ask temporarily swaps
    /// in a file's base text and puts back what was there before.
    /// Serializes base-side overlay swaps while allowing concurrent head-side
    /// requests (`overlay: None`) via read locks.
    overlay_gate: RwLock<()>,
    /// The files given to the server, by URI: the version each is at and
    /// the text it was given, which it reads in place of the disk's.
    documents: std::sync::Mutex<HashMap<String, (i32, Arc<str>)>>,
    /// The class files jdtls named, by the URI without its query, which is
    /// how Perch knows them, to the URI jdtls gave.
    class_files: std::sync::Mutex<HashMap<String, String>>,
    /// Cached source texts for `jdt://` class files fetched via
    /// `class_file_contents`, used to convert UTF-16/UTF-32 columns.
    /// Bounded to `CLASS_FILE_CACHE_LIMIT` entries (FIFO eviction).
    #[allow(clippy::type_complexity)]
    class_file_texts: std::sync::Mutex<(HashMap<String, Arc<str>>, VecDeque<(String, String)>)>,
    /// Position encoding negotiated during `initialize` (defaults to UTF-16).
    position_encoding: std::sync::OnceLock<PositionEncodingKind>,
    /// Why the server exited, from its error output, once it has.
    exited: std::sync::OnceLock<Option<String>>,
    /// Set once Perch asks the server to stop: its exit then is no failure.
    stopping: Arc<AtomicBool>,
    /// Tells the task that reaps the server process to kill it, and why,
    /// for its log.
    kill: mpsc::UnboundedSender<String>,
    /// True once the server process has ended and been reaped.
    ended: tokio::sync::watch::Receiver<bool>,
    /// True once the read loop is done: `exited` set, what was waiting
    /// failed, and the failure told unless stopping.
    read_ended: tokio::sync::watch::Receiver<bool>,
    /// The server process, for a bug report's memory and uptime.
    pid: Option<u32>,
    /// When it was started.
    started: std::time::Instant,
}

impl Client {
    /// Start a server rooted at `root` and drive its output into `events`.
    /// A server whose handshake fails is killed before the error comes
    /// back; one that exits during it fails with what it said.
    pub async fn start(
        spec: ServerSpec,
        root: &Path,
        events: mpsc::UnboundedSender<ServerEvent>,
    ) -> Result<Arc<Self>, Error> {
        let mut child = Command::new(&spec.binary)
            .args(&spec.args)
            .current_dir(root)
            // `cargo run` pins its own toolchain with RUSTUP_TOOLCHAIN and
            // CARGO, and rustup ranks the pin above the checkout's
            // rust-toolchain.toml: a server that inherited it would run the
            // checkout's cargo with a compiler its release may not know,
            // `cargo metadata` would fail, and every ask would be answered
            // with nothing. Perch's `main` drops both; this covers whatever
            // else starts a server, such as the hover example.
            .env_remove("RUSTUP_TOOLCHAIN")
            .env_remove("CARGO")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| Error::Spawn {
                binary: spec.binary.display().to_string(),
                source,
            })?;

        let stdin = child.stdin.take().ok_or(Error::Exited)?;
        let stdout = child.stdout.take().ok_or(Error::Exited)?;
        // What the server logs goes to Perch's log: a server that fails to
        // load a workspace says why there, and nowhere else says as much.
        // The last lines are kept for a server that exits: rustup's proxy
        // for a toolchain without rust-analyzer says why and quits.
        let stderr_tail = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let stderr_done = child.stderr.take().map(|stderr| {
            let server = spec_name(&spec);
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::warn!(server = %server, "{line}");
                    if let Ok(mut tail) = tail.lock() {
                        if tail.len() == STDERR_TAIL {
                            tail.pop_front();
                        }
                        tail.push_back(line);
                    }
                }
            })
        });
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let pid = child.id();
        let stopping = Arc::new(AtomicBool::new(false));
        let (kill, mut kill_asked) = mpsc::unbounded_channel::<String>();
        let (ended_tx, ended) = tokio::sync::watch::channel(false);
        let (read_ended_tx, read_ended) = tokio::sync::watch::channel(false);

        let canonical_root = std::fs::canonicalize(root)
            .ok()
            .filter(|canon| canon != root);
        let client = Arc::new(Self {
            stdin: Arc::new(Mutex::new(stdin)),
            pending: pending.clone(),
            next_id: AtomicI64::new(1),
            spec,
            root: root.to_path_buf(),
            canonical_root,
            told: std::sync::Mutex::new((events, Status::Starting)),
            overlay_gate: Default::default(),
            documents: Default::default(),
            class_files: Default::default(),
            class_file_texts: Default::default(),
            position_encoding: Default::default(),
            exited: Default::default(),
            stopping: stopping.clone(),
            kill,
            ended,
            read_ended,
            pid,
            started: std::time::Instant::now(),
        });

        client.tell(ServerEvent::Status(Status::Starting));

        // The read loop owns everything arriving from the server.
        {
            let client = client.clone();
            tokio::spawn(async move {
                let unreadable = read_loop(stdout, pending.clone(), client.clone()).await;
                // A server whose output cannot be read is of no use, and
                // left running it would hold its workspace unseen.
                if unreadable.is_some() {
                    let _ = client.kill.send("its output could not be read".into());
                }
                // Its error output closes as it goes; wait for the last of it.
                if let Some(done) = stderr_done {
                    let _ = tokio::time::timeout(Duration::from_millis(500), done).await;
                }
                let reason = unreadable.or_else(|| {
                    stderr_tail
                        .lock()
                        .ok()
                        .and_then(|tail| exit_reason(tail.iter().map(String::as_str)))
                });
                let _ = client.exited.set(reason);
                // Fail what is waiting now rather than at its timeout.
                pending.lock().await.clear();
                // A server stopped on purpose, kept too long or one too
                // many, may exit seconds later, after a new one for the
                // same worktree is on show: said, it would read as that
                // one failing.
                if !client.stopping.load(Ordering::Relaxed) {
                    client.tell(ServerEvent::Status(Status::Failed {
                        reason: client.exited_error().to_string(),
                    }));
                }
                let _ = read_ended_tx.send(true);
            });
        }

        // Reap the child so a crash does not leave a zombie, and say how
        // it ended, so a crash can be told from a stop. It is killed when
        // asked: held here until it ends, the child is not dropped alive,
        // so `kill_on_drop` only covers Perch quitting.
        let server = spec_name(&client.spec);
        tokio::spawn(async move {
            let (status, killed) = tokio::select! {
                status = child.wait() => (status, None),
                Some(why) = kill_asked.recv() => match child.try_wait() {
                    // Ended on its own just as the kill was asked for.
                    Ok(Some(status)) => (Ok(status), None),
                    _ => {
                        let _ = child.start_kill();
                        (child.wait().await, Some(why))
                    }
                },
            };
            let status = match &status {
                Ok(status) => status.to_string(),
                Err(error) => error.to_string(),
            };
            match killed {
                Some(why) => {
                    tracing::warn!(%server, ?pid, %status, "language server killed: {why}")
                }
                None if stopping.load(Ordering::Relaxed) => {
                    tracing::info!(%server, ?pid, %status, "language server exited when asked")
                }
                None => tracing::warn!(%server, ?pid, %status, "language server exited unasked"),
            }
            let _ = ended_tx.send(true);
        });

        if let Err(error) = client.initialize(root).await {
            // A server that exited on its own is told failed by the read
            // loop, with what it said on its way out, and that is the error
            // too: rustup's proxy quits at once, maybe before the handshake
            // reaches it, and a write that fails knows nothing of why. Any
            // other end is no failure of the server's own: the caller tells
            // why it did not start, and the read loop is not to tell a
            // vaguer failure over that.
            let error = match error {
                Error::Exited | Error::ExitedSaying(_) if client.exit_noted(EXIT_WAIT).await => {
                    client.exited_error()
                }
                error => {
                    client.stopping.store(true, Ordering::Relaxed);
                    error
                }
            };
            // Nothing holds a server whose start failed to stop it later,
            // and the tasks above keep it running. One already gone is
            // left as it is.
            let _ = client.kill.send(format!("its start failed: {error}"));
            client.ended(KILL_WAIT).await;
            return Err(error);
        }
        // A server that never says it is ready is ready once it answers.
        if !client.spec.kind.reports_readiness() {
            client.tell_if_starting(Status::Ready);
        }
        Ok(client)
    }

    async fn initialize(&self, root: &Path) -> Result<(), Error> {
        let uri = path_to_uri(root).ok_or_else(|| Error::Server("bad root path".into()))?;

        #[allow(deprecated)]
        let params = InitializeParams {
            root_uri: Some(uri.clone()),
            initialization_options: Some(self.spec.options.clone()).filter(|o| !o.is_null()),
            capabilities: client_capabilities(),
            ..Default::default()
        };

        let result = self
            .request(
                "initialize",
                serde_json::to_value(params).unwrap_or(Value::Null),
                self.spec.kind.initialize_timeout(),
            )
            .await?;
        let encoding = decode_result::<InitializeResult>(result)
            .and_then(|r| r.capabilities.position_encoding)
            .unwrap_or(PositionEncodingKind::UTF16);
        let _ = self.position_encoding.set(encoding.clone());
        if encoding != PositionEncodingKind::UTF8 {
            tracing::debug!(
                encoding = encoding.as_str(),
                "language server negotiated non-UTF-8 position encoding; converting columns"
            );
        }
        self.notify(
            "initialized",
            serde_json::to_value(InitializedParams {}).unwrap_or(Value::Null),
        )
        .await;
        Ok(())
    }

    /// The directory the server was started in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The server's binary.
    pub fn binary(&self) -> &Path {
        &self.spec.binary
    }

    /// Which server this is.
    pub fn kind(&self) -> ServerKind {
        self.spec.kind
    }

    /// The URI of a file as the server knows it: a path's `file://` URI,
    /// or for a class file jdtls named, the whole URI it gave.
    fn uri_for(&self, path: &Path) -> Option<Uri> {
        let text = path.to_str()?;
        if crate::server::is_class_file(text) {
            let full = self
                .class_files
                .lock()
                .ok()
                .and_then(|files| files.get(text).cloned())
                .unwrap_or_else(|| text.to_string());
            return full.parse().ok();
        }
        path_to_uri(path)
    }

    /// Keep a class file's `jdt://` URI, and say how Perch knows it: the
    /// URI without its query, which names the project and its classpath
    /// and would make a tab's name unreadable.
    pub fn remember_class_file(&self, uri: &str) -> String {
        let key = uri.split('?').next().unwrap_or(uri).to_string();
        if let Ok(mut files) = self.class_files.lock() {
            files.insert(key.clone(), uri.to_string());
        }
        key
    }

    /// The source of a class file jdtls named, decompiled when no source
    /// is attached, by its URI or the key `remember_class_file` gave.
    pub async fn class_file_contents(&self, uri: &str) -> Option<String> {
        let full = self
            .class_files
            .lock()
            .ok()
            .and_then(|files| files.get(uri).cloned())
            .unwrap_or_else(|| uri.to_string());
        let value = self
            .request(
                "java/classFileContents",
                json!({ "uri": full }),
                PANEL_TIMEOUT,
            )
            .await
            .ok()?;
        let text = decode_result::<String>(value).filter(|text| !text.is_empty());
        if let Some(ref content) = text {
            if let Ok(mut cache) = self.class_file_texts.lock() {
                const CLASS_FILE_CACHE_LIMIT: usize = 64;
                let (ref mut map, ref mut order) = *cache;
                let arc: Arc<str> = Arc::from(content.as_str());
                let key = full.split('?').next().unwrap_or(&full).to_string();
                let is_new = !map.contains_key(&full);
                map.insert(full.clone(), arc.clone());
                map.insert(key.clone(), arc);
                if is_new {
                    order.push_back((full, key));
                    while order.len() > CLASS_FILE_CACHE_LIMIT {
                        if let Some((old_full, old_key)) = order.pop_front() {
                            map.remove(&old_full);
                            map.remove(&old_key);
                        }
                    }
                }
            }
        }
        text
    }

    /// The server's process id, when the system gave one.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// How long ago the server was started.
    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    /// Whether the server has ended: crashed, say, or killed for output
    /// that could not be read. One whose output has closed answers nothing
    /// more, though its process may not be gone yet.
    pub fn has_ended(&self) -> bool {
        *self.ended.borrow() || self.exited.get().is_some()
    }

    /// The status last sent.
    pub fn status(&self) -> Status {
        self.told
            .lock()
            .map(|told| told.1.clone())
            .unwrap_or(Status::Starting)
    }

    /// Send `event` on, keeping it if it is a status.
    fn tell(&self, event: ServerEvent) {
        let Ok(mut told) = self.told.lock() else {
            return;
        };
        if let ServerEvent::Status(status) = &event {
            told.1 = status.clone();
        }
        let _ = told.0.send(event);
    }

    /// Tell `status` unless the server has already said something since
    /// it started.
    fn tell_if_starting(&self, status: Status) {
        let starting = self
            .told
            .lock()
            .is_ok_and(|told| told.1 == Status::Starting);
        if starting {
            self.tell(ServerEvent::Status(status));
        }
    }

    /// Send the status last sent again, for a view that has just taken
    /// the server up and missed it.
    pub fn tell_status_again(&self) {
        let Ok(told) = self.told.lock() else { return };
        let _ = told.0.send(ServerEvent::Status(told.1.clone()));
    }

    /// Tell the server about a file. Nothing here ever edits, but a file
    /// the server already has is sent again when its text differs, as a
    /// change: the server keeps the text it was given over the file on
    /// disk until the file is closed. The same text is not sent twice.
    pub async fn did_open(&self, path: &Path, text: &str) {
        self.did_open_inner(path, text, None).await;
    }

    /// Same as [`Self::did_open`], reusing an already-allocated `Arc<str>` so
    /// the document cache does not duplicate the file's text.
    pub async fn did_open_shared(&self, path: &Path, text: Arc<str>) {
        let s = text.clone();
        self.did_open_inner(path, &s, Some(text)).await;
    }

    async fn did_open_inner(&self, path: &Path, text: &str, shared: Option<Arc<str>>) {
        let Some(uri) = self.uri_for(path) else {
            return;
        };
        let uri_str = uri.to_string();
        let changed = {
            let Ok(mut documents) = self.documents.lock() else {
                return;
            };
            match documents.get_mut(&uri_str) {
                Some((_, given)) if **given == *text => return,
                Some((version, given)) => {
                    *version += 1;
                    *given = shared.unwrap_or_else(|| Arc::from(text));
                    Some(*version)
                }
                None => {
                    documents.insert(uri_str, (1, shared.unwrap_or_else(|| Arc::from(text))));
                    None
                }
            }
        };
        if let Some(version) = changed {
            #[derive(serde::Serialize)]
            struct DidChangeTextDoc<'a> {
                uri: &'a Uri,
                version: i32,
            }
            #[derive(serde::Serialize)]
            struct ContentChange<'a> {
                text: &'a str,
            }
            #[derive(serde::Serialize)]
            struct DidChangeParams<'a> {
                #[serde(rename = "textDocument")]
                text_document: DidChangeTextDoc<'a>,
                #[serde(rename = "contentChanges")]
                content_changes: [ContentChange<'a>; 1],
            }
            self.notify_typed(
                "textDocument/didChange",
                &DidChangeParams {
                    text_document: DidChangeTextDoc { uri: &uri, version },
                    content_changes: [ContentChange { text }],
                },
            )
            .await;
            return;
        }
        #[derive(serde::Serialize)]
        struct TextDocItem<'a> {
            uri: &'a Uri,
            #[serde(rename = "languageId")]
            language_id: &'a str,
            version: i32,
            text: &'a str,
        }
        #[derive(serde::Serialize)]
        struct DidOpenParams<'a> {
            #[serde(rename = "textDocument")]
            text_document: TextDocItem<'a>,
        }
        let language_id = path
            .to_str()
            .and_then(crate::server::language_id)
            .map_or("plaintext", |(_, id)| id);
        self.notify_typed(
            "textDocument/didOpen",
            &DidOpenParams {
                text_document: TextDocItem {
                    uri: &uri,
                    language_id,
                    version: 1,
                    text,
                },
            },
        )
        .await;
    }

    /// The text the server was given for a file, which its answers about
    /// the file count lines in. `None` for a file it reads from disk.
    pub fn given(&self, path: &Path) -> Option<Arc<str>> {
        let uri = self.uri_for(path)?;
        let documents = self.documents.lock().ok()?;
        documents
            .get(&uri.to_string())
            .map(|(_, text)| text.clone())
    }

    /// Tell the server a file it was given is gone: the text of a deleted
    /// file, handed over only to be outlined.
    pub async fn did_close(&self, path: &Path) {
        let Some(uri) = self.uri_for(path) else {
            return;
        };
        let given = self
            .documents
            .lock()
            .is_ok_and(|mut documents| documents.remove(&uri.to_string()).is_some());
        if given {
            self.close_uri(uri).await;
        }
    }

    /// Close every file the server was given, so it reads them from disk
    /// again: a server kept for later may outlive the text it was given.
    pub async fn close_documents(&self) {
        let _guard = self.overlay_gate.write().await;
        let given: Vec<String> = self
            .documents
            .lock()
            .map(|mut documents| documents.drain().map(|(uri, _)| uri).collect())
            .unwrap_or_default();
        if let Ok(mut cache) = self.class_file_texts.lock() {
            cache.0.clear();
            cache.1.clear();
        }
        for uri in given {
            if let Ok(uri) = uri.parse::<Uri>() {
                self.close_uri(uri).await;
            }
        }
    }

    /// Run `f` while `path` holds `overlay` (when `Some`), then put back
    /// whatever text the server had for `path` before, or close it again if
    /// the server had none. Every ask that reads or swaps a file's overlay
    /// takes the same gate, so a head ask never sees a base text mid-swap.
    pub async fn with_overlay<F, T>(&self, path: &Path, overlay: Option<&str>, f: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let Some(text) = overlay else {
            let _guard = self.overlay_gate.read().await;
            return f.await;
        };
        let _guard = self.overlay_gate.write().await;
        let previous = self.given(path);
        self.did_open(path, text).await;
        let out = f.await;
        match previous {
            Some(prev) => self.did_open(path, &prev).await,
            None => self.did_close(path).await,
        }
        out
    }

    async fn close_uri(&self, uri: Uri) {
        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
        };
        self.notify(
            "textDocument/didClose",
            serde_json::to_value(params).unwrap_or(Value::Null),
        )
        .await;
    }

    pub async fn hover(&self, path: &Path, line: u32, character: u32) -> Option<Hover> {
        let params = HoverParams {
            text_document_position_params: self.position(path, line, character)?,
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .clone();
        let value = self
            .request(
                "textDocument/hover",
                serde_json::to_value(params).ok()?,
                QUICK_TIMEOUT,
            )
            .await
            .ok()?;
        let mut hover: Hover = decode_result(value)?;
        if let Some(range) = hover.range.as_mut() {
            let mut cache = HashMap::new();
            self.convert_range_from_server(uri.as_str(), range, &mut cache);
        }
        Some(hover)
    }

    pub async fn definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>, Error> {
        self.goto(
            "textDocument/definition",
            path,
            line,
            character,
            QUICK_TIMEOUT,
        )
        .await
    }

    /// The type of the thing at a position: a binding's type, the struct
    /// behind a `Self`.
    pub async fn type_definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>, Error> {
        self.goto(
            "textDocument/typeDefinition",
            path,
            line,
            character,
            QUICK_TIMEOUT,
        )
        .await
    }

    /// The impls of the trait, or of the trait method, at a position. A
    /// search of the workspace, like references, so it waits as long.
    pub async fn implementation(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>, Error> {
        self.goto(
            "textDocument/implementation",
            path,
            line,
            character,
            PANEL_TIMEOUT,
        )
        .await
    }

    /// The three gotos are one request with three names: a position in,
    /// locations out, and a null reply is none. A reply that is an error,
    /// or none in time, is the error: the reader is told why nothing
    /// opened, where a hover that fails just does not show.
    async fn goto(
        &self,
        method: &str,
        path: &Path,
        line: u32,
        character: u32,
        timeout: Duration,
    ) -> Result<Vec<Location>, Error> {
        let Some(position) = self.position(path, line, character) else {
            return Ok(Vec::new());
        };
        let params = GotoDefinitionParams {
            text_document_position_params: position,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
        };
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let mut locations = self
            .ask_for_list(method, params, timeout, goto_locations)
            .await?;
        self.convert_locations_from_server(&mut locations);
        Ok(locations)
    }

    /// Ask for a list, read from the reply by `read`. A reply that is an
    /// error, or none in time, is the error.
    ///
    /// Asked while the server is loading, none is no answer yet:
    /// rust-analyzer answers with nothing until it has fetched the
    /// workspace, then holds each ask until it has indexed and fails it as
    /// "content modified". Such an ask is asked again if the server has
    /// settled since, and is `Error::Loading` if it has not.
    async fn ask_for_list<T>(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        read: fn(Value) -> Vec<T>,
    ) -> Result<Vec<T>, Error> {
        let loading = self.status().is_loading();
        let answer = self
            .request(method, params.clone(), timeout)
            .await
            .map(read);
        if !loading || answer.as_ref().is_ok_and(|found| !found.is_empty()) {
            return answer;
        }
        match self.status() {
            // Given longer: rust-analyzer's first answers once it has
            // settled took 2 to 5 seconds on slatedb.
            Status::Ready => self
                .request(method, params, timeout.max(PANEL_TIMEOUT))
                .await
                .map(read),
            status if status.is_loading() => Err(Error::Loading {
                server: self.spec.kind.name(),
            }),
            // Broken or gone since: the answer says what it can.
            _ => answer,
        }
    }

    /// Every use of the symbol under the cursor, its declaration among them.
    ///
    /// The declaration is asked for so the list reads whole: a reader looking
    /// for a symbol's uses wants the line that introduces it in the same list.
    pub async fn references(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>, Error> {
        let Some(position) = self.position(path, line, character) else {
            return Ok(Vec::new());
        };
        let params = ReferenceParams {
            text_document_position: position,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
            context: ReferenceContext {
                include_declaration: true,
            },
        };
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let mut locations = self
            .ask_for_list(
                "textDocument/references",
                params,
                PANEL_TIMEOUT,
                reference_locations,
            )
            .await?;
        self.convert_locations_from_server(&mut locations);
        Ok(locations)
    }

    /// Every use of the symbol at a position in its own file, as ranges,
    /// for tinting them while the caret rests on one.
    pub async fn document_highlight(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Vec<DocumentHighlight> {
        let Some(position) = self.position(path, line, character) else {
            return Vec::new();
        };
        let uri = position.text_document.uri.clone();
        let params = DocumentHighlightParams {
            text_document_position_params: position,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
        };
        let Ok(params) = serde_json::to_value(params) else {
            return Vec::new();
        };
        let Ok(value) = self
            .request("textDocument/documentHighlight", params, QUICK_TIMEOUT)
            .await
        else {
            return Vec::new();
        };
        let mut highlights: Vec<DocumentHighlight> = decode_result(value).unwrap_or_default();
        if !self.is_utf8() && !highlights.is_empty() {
            let mut cache = HashMap::new();
            for highlight in &mut highlights {
                self.convert_range_from_server(uri.as_str(), &mut highlight.range, &mut cache);
            }
        }
        highlights
    }

    /// One request serves both sticky scroll and Go to Symbol in File.
    pub async fn document_outline(&self, path: &Path, text: &str) -> DocumentOutline {
        let Some(uri) = self.uri_for(path) else {
            return DocumentOutline::default();
        };
        let params = DocumentSymbolParams {
            text_document: TextDocumentIdentifier { uri },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
        };
        let Ok(params) = serde_json::to_value(params) else {
            return DocumentOutline::default();
        };
        let Ok(value) = self
            .request("textDocument/documentSymbol", params, QUICK_TIMEOUT)
            .await
        else {
            return DocumentOutline::default();
        };
        decode_result::<DocumentSymbolResponse>(value)
            .map(|response| document_outline(response, text, &self.encoding()))
            .unwrap_or_default()
    }

    /// The call hierarchy items at a position: the function there, or none
    /// when the position is not on one. The item goes back to the server
    /// as it came, in `incoming_calls` and `outgoing_calls`.
    pub async fn prepare_call_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<CallHierarchyItem>, Error> {
        let Some(position) = self.position(path, line, character) else {
            return Ok(Vec::new());
        };
        let params = CallHierarchyPrepareParams {
            text_document_position_params: position,
            work_done_progress_params: WorkDoneProgressParams::default(),
        };
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let mut items: Vec<CallHierarchyItem> = self
            .ask_for_list(
                "textDocument/prepareCallHierarchy",
                params,
                PANEL_TIMEOUT,
                list,
            )
            .await?;
        if !self.is_utf8() && !items.is_empty() {
            let mut cache = HashMap::new();
            for item in &mut items {
                self.convert_call_hierarchy_item_from_server(item, &mut cache);
            }
        }
        Ok(items)
    }

    /// The callers of an item, each with where in the caller the call is.
    pub async fn incoming_calls(
        &self,
        mut item: CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyIncomingCall>, Error> {
        if !self.is_utf8() {
            let mut cache = HashMap::new();
            self.convert_call_hierarchy_item_to_server(&mut item, &mut cache);
        }
        let params = CallHierarchyIncomingCallsParams {
            item,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
        };
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let mut calls: Vec<CallHierarchyIncomingCall> = self
            .ask_for_list("callHierarchy/incomingCalls", params, PANEL_TIMEOUT, list)
            .await?;
        if !self.is_utf8() && !calls.is_empty() {
            let mut cache = HashMap::new();
            for call in &mut calls {
                self.convert_call_hierarchy_item_from_server(&mut call.from, &mut cache);
                let uri = call.from.uri.as_str().to_string();
                for range in &mut call.from_ranges {
                    self.convert_range_from_server(&uri, range, &mut cache);
                }
            }
        }
        Ok(calls)
    }

    /// The functions an item calls, each with where in the item the call is.
    pub async fn outgoing_calls(
        &self,
        mut item: CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyOutgoingCall>, Error> {
        let origin_uri = item.uri.as_str().to_string();
        if !self.is_utf8() {
            let mut cache = HashMap::new();
            self.convert_call_hierarchy_item_to_server(&mut item, &mut cache);
        }
        let params = CallHierarchyOutgoingCallsParams {
            item,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: Default::default(),
        };
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        let mut calls: Vec<CallHierarchyOutgoingCall> = self
            .ask_for_list("callHierarchy/outgoingCalls", params, PANEL_TIMEOUT, list)
            .await?;
        if !self.is_utf8() && !calls.is_empty() {
            let mut cache = HashMap::new();
            for call in &mut calls {
                self.convert_call_hierarchy_item_from_server(&mut call.to, &mut cache);
                for range in &mut call.from_ranges {
                    self.convert_range_from_server(&origin_uri, range, &mut cache);
                }
            }
        }
        Ok(calls)
    }

    /// All symbol kinds, with positions still in the server's encoding.
    async fn search_symbols(&self, query: &str) -> Vec<Defined> {
        let params = WorkspaceSymbolParams {
            partial_result_params: Default::default(),
            work_done_progress_params: WorkDoneProgressParams::default(),
            // Rust-analyzer only returns types unless asked for more.
            query: match self.kind() {
                ServerKind::RustAnalyzer if !query.contains('#') => format!("{query}#"),
                _ => query.to_string(),
            },
        };
        let Ok(params) = serde_json::to_value(params) else {
            return Vec::new();
        };
        let Ok(value) = self
            .request("workspace/symbol", params, QUICK_TIMEOUT)
            .await
        else {
            return Vec::new();
        };
        workspace_symbols(value)
    }

    /// The full definitions a name in prose may link to, including ones
    /// outside the checkout.
    pub async fn workspace_symbols(&self, query: &str) -> Vec<Defined> {
        let mut symbols = self.search_symbols(query).await;
        if !self.is_utf8() && !symbols.is_empty() {
            let mut cache = HashMap::new();
            for defined in &mut symbols {
                let uri = defined.location.uri.as_str().to_string();
                self.convert_range_from_server(&uri, &mut defined.location.range, &mut cache);
            }
        }
        symbols
    }

    /// Quick Open only needs the start of each location in this checkout.
    /// Deduplicates and prioritizes exact/prefix matches before capping broad
    /// queries, and converts non-UTF-8 columns off the async executor.
    pub async fn workspace_symbol_picks(&self, query: &str) -> Vec<WorkspaceSymbol> {
        self.workspace_symbol_picks_until(query, || false).await
    }

    /// Like `workspace_symbol_picks`, stopping early when `cancelled()` turns true.
    pub async fn workspace_symbol_picks_until(
        &self,
        query: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Vec<WorkspaceSymbol> {
        let cancelled = Arc::new(cancelled);
        if cancelled() {
            return Vec::new();
        }
        let raw = self.search_symbols(query).await;
        if cancelled() || raw.is_empty() {
            return Vec::new();
        }
        let mut picks: Vec<(WorkspaceSymbol, PathBuf, String)> = raw
            .into_iter()
            .filter_map(|defined| {
                let uri = defined.location.uri.as_str().to_string();
                let target = uri_to_path(&uri)?;
                let relative = self
                    .relative_checkout_path(&target)?
                    .to_string_lossy()
                    .into_owned();
                Some((
                    WorkspaceSymbol {
                        path: relative,
                        symbol: SymbolInfo {
                            name: defined.name,
                            kind: defined.kind,
                            container: defined.container,
                            start: defined.location.range.start,
                        },
                    },
                    target,
                    uri,
                ))
            })
            .collect();
        picks.sort_unstable_by(|(a, _, _), (b, _, _)| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.symbol.start.cmp(&b.symbol.start))
                .then_with(|| a.symbol.name.cmp(&b.symbol.name))
        });
        picks.dedup_by(|(a, _, _), (b, _, _)| {
            a.path == b.path && a.symbol.start == b.symbol.start && a.symbol.name == b.symbol.name
        });
        if picks.len() > WORKSPACE_SYMBOL_LIMIT {
            let needle = query.trim().to_lowercase();
            if !needle.is_empty() {
                let mut scored: Vec<(u8, usize, (WorkspaceSymbol, PathBuf, String))> = picks
                    .into_iter()
                    .map(|item| {
                        let name_lower = item.0.symbol.name.to_lowercase();
                        let tier = if name_lower == needle {
                            0
                        } else if name_lower.starts_with(&needle) {
                            1
                        } else if name_lower.contains(&needle) {
                            2
                        } else {
                            3
                        };
                        let len = item.0.symbol.name.len();
                        (tier, len, item)
                    })
                    .collect();
                scored.select_nth_unstable_by_key(WORKSPACE_SYMBOL_LIMIT - 1, |&(tier, len, _)| {
                    (tier, len)
                });
                scored.truncate(WORKSPACE_SYMBOL_LIMIT);
                picks = scored.into_iter().map(|(_, _, item)| item).collect();
            } else {
                picks.truncate(WORKSPACE_SYMBOL_LIMIT);
            }
        }
        if !self.is_utf8() && !picks.is_empty() && !cancelled() {
            let encoding = self.encoding();
            let mut by_file: HashMap<PathBuf, Vec<(usize, u32, u32)>> = HashMap::new();
            {
                let docs = self.documents.lock().ok();
                for (index, (pick, target, uri)) in picks.iter_mut().enumerate() {
                    let pos = &mut pick.symbol.start;
                    if pos.character == 0 {
                        continue;
                    }
                    if let Some(text) = docs
                        .as_ref()
                        .and_then(|docs| docs.get(uri).map(|(_, text)| text))
                    {
                        if let Some(line) = nth_line(text, pos.line) {
                            pos.character = encoding_col_to_utf8(line, pos.character, &encoding);
                        }
                    } else {
                        by_file.entry(target.clone()).or_default().push((
                            index,
                            pos.line,
                            pos.character,
                        ));
                    }
                }
            }
            if !by_file.is_empty() && !cancelled() {
                let is_cancelled = cancelled.clone();
                let updates = tokio::task::spawn_blocking(move || {
                    convert_columns_from_disk(by_file, &encoding, &*is_cancelled)
                })
                .await
                .unwrap_or_default();
                if cancelled() {
                    return Vec::new();
                }
                for (index, column) in updates {
                    picks[index].0.symbol.start.character = column;
                }
            }
        }
        picks.into_iter().map(|(pick, _, _)| pick).collect()
    }

    fn relative_checkout_path<'a>(&self, target: &'a Path) -> Option<&'a Path> {
        let path = target.strip_prefix(&self.root).ok().or_else(|| {
            self.canonical_root
                .as_deref()
                .and_then(|canon| target.strip_prefix(canon).ok())
        })?;
        (!path.as_os_str().is_empty()
            && path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))))
        .then_some(path)
    }

    fn encoding(&self) -> PositionEncodingKind {
        self.position_encoding
            .get()
            .cloned()
            .unwrap_or(PositionEncodingKind::UTF16)
    }

    fn is_utf8(&self) -> bool {
        self.encoding() == PositionEncodingKind::UTF8
    }

    fn indexed_text_for_uri<'a>(
        &self,
        uri: &str,
        cache: &'a mut HashMap<String, Option<IndexedText>>,
    ) -> Option<&'a IndexedText> {
        if !cache.contains_key(uri) {
            let text =
                self.documents
                    .lock()
                    .ok()
                    .and_then(|docs| docs.get(uri).map(|(_, text)| text.clone()))
                    .or_else(|| {
                        let key = uri.split('?').next().unwrap_or(uri);
                        self.class_file_texts.lock().ok().and_then(|cache| {
                            cache.0.get(uri).or_else(|| cache.0.get(key)).cloned()
                        })
                    })
                    .or_else(|| {
                        let path = uri_to_path(uri)?;
                        std::fs::read_to_string(path).ok().map(Arc::from)
                    });
            cache.insert(uri.to_string(), text.map(IndexedText::new));
        }
        cache.get(uri).and_then(Option::as_ref)
    }

    fn convert_position_to_server(
        &self,
        uri: &str,
        pos: &mut Position,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        if self.is_utf8() {
            return;
        }
        if let Some(indexed) = self.indexed_text_for_uri(uri, cache) {
            if let Some(line) = indexed.line(pos.line) {
                pos.character = utf8_col_to_encoding(line, pos.character, &self.encoding());
            }
        }
    }

    fn convert_position_from_server(
        &self,
        uri: &str,
        pos: &mut Position,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        if self.is_utf8() {
            return;
        }
        if let Some(indexed) = self.indexed_text_for_uri(uri, cache) {
            if let Some(line) = indexed.line(pos.line) {
                pos.character = encoding_col_to_utf8(line, pos.character, &self.encoding());
            }
        }
    }

    fn convert_range_to_server(
        &self,
        uri: &str,
        range: &mut lsp_types::Range,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        self.convert_position_to_server(uri, &mut range.start, cache);
        self.convert_position_to_server(uri, &mut range.end, cache);
    }

    fn convert_range_from_server(
        &self,
        uri: &str,
        range: &mut lsp_types::Range,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        self.convert_position_from_server(uri, &mut range.start, cache);
        self.convert_position_from_server(uri, &mut range.end, cache);
    }

    fn convert_locations_from_server(&self, locations: &mut [Location]) {
        if self.is_utf8() || locations.is_empty() {
            return;
        }
        let mut cache = HashMap::new();
        for loc in locations {
            let uri = loc.uri.as_str().to_string();
            self.convert_range_from_server(&uri, &mut loc.range, &mut cache);
        }
    }

    fn convert_call_hierarchy_item_from_server(
        &self,
        item: &mut CallHierarchyItem,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        let uri = item.uri.as_str().to_string();
        self.convert_range_from_server(&uri, &mut item.range, cache);
        self.convert_range_from_server(&uri, &mut item.selection_range, cache);
    }

    fn convert_call_hierarchy_item_to_server(
        &self,
        item: &mut CallHierarchyItem,
        cache: &mut HashMap<String, Option<IndexedText>>,
    ) {
        let uri = item.uri.as_str().to_string();
        self.convert_range_to_server(&uri, &mut item.range, cache);
        self.convert_range_to_server(&uri, &mut item.selection_range, cache);
    }

    fn position(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Option<TextDocumentPositionParams> {
        let uri = self.uri_for(path)?;
        let mut position = Position { line, character };
        if !self.is_utf8() {
            let mut cache = HashMap::new();
            self.convert_position_to_server(uri.as_str(), &mut position, &mut cache);
        }
        Some(TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri },
            position,
        })
    }

    /// What a request to a server that has exited fails with.
    fn exited_error(&self) -> Error {
        match self.exited.get() {
            Some(Some(reason)) => Error::ExitedSaying(reason.clone()),
            _ => Error::Exited,
        }
    }

    /// Send a request and wait `timeout` for its answer.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        if self.exited.get().is_some() {
            return Err(self.exited_error());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let body = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string();
        if self.write(&body).await.is_err() {
            self.pending.lock().await.remove(&id);
            return Err(self.exited_error());
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(Error::Server(message)),
            Ok(Err(_)) => Err(self.exited_error()),
            Err(_) => {
                // Do not leak the slot when nothing ever answers.
                self.pending.lock().await.remove(&id);
                Err(Error::Timeout)
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) {
        self.notify_typed(method, &params).await;
    }

    async fn notify_typed<T: serde::Serialize>(&self, method: &str, params: &T) {
        #[derive(serde::Serialize)]
        struct Notification<'a, T> {
            jsonrpc: &'static str,
            method: &'a str,
            params: &'a T,
        }
        if let Ok(body) = serde_json::to_vec(&Notification {
            jsonrpc: "2.0",
            method,
            params,
        }) {
            let _ = self.write_bytes(&body).await;
        }
    }

    /// Answer a request the server made of us.
    async fn reply(&self, id: Value, result: Value) {
        let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
        let _ = self.write(&body).await;
    }

    async fn write(&self, body: &str) -> std::io::Result<()> {
        self.write_bytes(body.as_bytes()).await
    }

    async fn write_bytes(&self, body: &[u8]) -> std::io::Result<()> {
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(header.as_bytes()).await?;
        stdin.write_all(body).await?;
        stdin.flush().await
    }

    /// Stop the server. Its exit is not told as a failure. A server that
    /// does not answer the shutdown, or does not exit once told to, is
    /// killed. Callers wait on this: it takes at most the shutdown's wait
    /// and the exit's grace, and a kill's.
    pub async fn shutdown(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let asked = async {
            let hung = matches!(
                self.request("shutdown", Value::Null, LIFECYCLE_TIMEOUT)
                    .await,
                Err(Error::Timeout)
            );
            self.notify("exit", Value::Null).await;
            // One that could not answer in time is not waited on again.
            !hung && self.ended(EXIT_GRACE).await
        };
        // Bounded whole: a server that stopped reading can leave a write
        // to it blocked on a full pipe.
        let exited = tokio::time::timeout(LIFECYCLE_TIMEOUT + EXIT_GRACE, asked)
            .await
            .unwrap_or(false);
        if !exited {
            let _ = self.kill.send("it did not exit when asked".into());
            self.ended(KILL_WAIT).await;
        }
    }

    /// Wait up to `wait` for the server process to end, and say whether
    /// it has.
    async fn ended(&self, wait: Duration) -> bool {
        let mut ended = self.ended.clone();
        // An error is the reaping task gone, and the process with it.
        let waited = tokio::time::timeout(wait, ended.wait_for(|ended| *ended)).await;
        waited.is_ok()
    }

    /// Wait up to `wait` for the read loop to note that the server has
    /// exited, and why, and say whether it has.
    async fn exit_noted(&self, wait: Duration) -> bool {
        let mut noted = self.read_ended.clone();
        let _ = tokio::time::timeout(wait, noted.wait_for(|noted| *noted)).await;
        self.exited.get().is_some()
    }
}

/// The name of a server's binary, as its log lines are tagged.
fn spec_name(spec: &ServerSpec) -> String {
    spec.binary
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn convert_columns_from_disk(
    by_file: HashMap<PathBuf, Vec<(usize, u32, u32)>>,
    encoding: &PositionEncodingKind,
    cancelled: &dyn Fn() -> bool,
) -> Vec<(usize, u32)> {
    use std::io::BufRead;

    let mut updates = Vec::new();
    let mut buf = String::new();
    for (path, mut targets) in by_file {
        if cancelled() {
            break;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        if file
            .metadata()
            .is_ok_and(|meta| meta.len() > MAX_COLUMN_CONVERT_FILE_BYTES)
        {
            continue;
        }
        targets.sort_unstable_by_key(|&(_, line, _)| line);
        let mut reader = std::io::BufReader::new(file);
        let mut target_idx = 0;
        let mut current_line = 0u32;
        while target_idx < targets.len() {
            buf.clear();
            let Ok(read) = reader.read_line(&mut buf) else {
                break;
            };
            if read == 0 {
                break;
            }
            if targets[target_idx].1 == current_line {
                let line = buf.trim_end_matches('\n');
                let line = line.strip_suffix('\r').unwrap_or(line);
                while target_idx < targets.len() && targets[target_idx].1 == current_line {
                    let (pick_idx, _, col) = targets[target_idx];
                    updates.push((pick_idx, encoding_col_to_utf8(line, col, encoding)));
                    target_idx += 1;
                }
            }
            let Some(next) = current_line.checked_add(1) else {
                break;
            };
            current_line = next;
        }
    }
    updates
}

/// Pre-indexed file text for O(1) line lookups when translating UTF-16/UTF-32
/// LSP coordinates across many diagnostics, symbols, or references.
struct IndexedText {
    text: Arc<str>,
    line_starts: Vec<usize>,
}

impl IndexedText {
    fn new(text: Arc<str>) -> Self {
        let mut line_starts = Vec::with_capacity((text.len() / 32).max(2));
        line_starts.push(0);
        for (i, &b) in text.as_bytes().iter().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { text, line_starts }
    }

    fn line(&self, line: u32) -> Option<&str> {
        let idx = line as usize;
        let &start = self.line_starts.get(idx)?;
        let end = self
            .line_starts
            .get(idx + 1)
            .map_or(self.text.len(), |&next| next - 1);
        let slice = &self.text[start..end];
        Some(slice.strip_suffix('\r').unwrap_or(slice))
    }
}

fn nth_line(text: &str, line: u32) -> Option<&str> {
    text.split('\n')
        .nth(line as usize)
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
}

fn utf8_col_to_encoding(line: &str, byte_col: u32, encoding: &PositionEncodingKind) -> u32 {
    if *encoding == PositionEncodingKind::UTF8 {
        return byte_col;
    }
    let mut target = (byte_col as usize).min(line.len());
    while target > 0 && !line.is_char_boundary(target) {
        target -= 1;
    }
    let prefix = &line[..target];
    if *encoding == PositionEncodingKind::UTF32 {
        prefix.chars().count() as u32
    } else {
        prefix.encode_utf16().count() as u32
    }
}

fn encoding_col_to_utf8(line: &str, col: u32, encoding: &PositionEncodingKind) -> u32 {
    if *encoding == PositionEncodingKind::UTF8 {
        return col;
    }
    let target = col as usize;
    if *encoding == PositionEncodingKind::UTF32 {
        line.char_indices()
            .nth(target)
            .map_or(line.len(), |(idx, _)| idx) as u32
    } else {
        let mut units = 0usize;
        for (idx, ch) in line.char_indices() {
            let next = units + ch.len_utf16();
            if units >= target || target < next {
                return idx as u32;
            }
            units = next;
        }
        line.len() as u32
    }
}

/// How many lines of a server's error output are kept to say why it exited.
const STDERR_TAIL: usize = 20;

/// Why a server exited, from the last lines of its error output: the line
/// that says it is an error, else the last line. rustup's proxy for a
/// toolchain without rust-analyzer writes
/// `error: unknown binary 'rust-analyzer' in toolchain '1.98.1-…'`.
pub(crate) fn exit_reason<'a>(
    lines: impl DoubleEndedIterator<Item = &'a str> + Clone,
) -> Option<String> {
    let lines = lines.map(str::trim).filter(|line| !line.is_empty());
    let error = lines.clone().find_map(|line| {
        line.strip_prefix("error:")
            .or_else(|| line.strip_prefix("Error:"))
            .map(str::trim)
    });
    error
        .or_else(|| lines.clone().next_back())
        .map(str::to_string)
}

/// Read what the server sends until its output closes. What comes back is
/// why reading stopped while the output was still open: a message whose
/// end could not be found, past which no message can be told apart.
async fn read_loop(
    stdout: tokio::process::ChildStdout,
    pending: Pending,
    client: Arc<Client>,
) -> Option<String> {
    let unframed = |reason: &str| {
        tracing::warn!(
            server = %spec_name(&client.spec),
            "the language server's output can no longer be read: {reason}"
        );
        Some(reason.to_string())
    };
    let mut reader = BufReader::with_capacity(64 * 1024, stdout);
    let mut headers = Vec::new();
    let mut reported = Reported {
        // rust-analyzer says how it is with its server status; the others
        // only say it in a message.
        hears_messages: client.kind() != ServerKind::RustAnalyzer,
        ..Default::default()
    };

    loop {
        headers.clear();
        // Headers end at a blank line (`\r\n`). Reading line-by-line via
        // `read_until(b'\n')` avoids per-byte async loop overhead while never
        // over-consuming into the binary-length body that follows.
        loop {
            let before = headers.len();
            match reader.read_until(b'\n', &mut headers).await {
                Ok(0) => return None,
                Ok(_) => {}
                Err(_) => return None,
            }
            if headers.len() > 8192 {
                return unframed("it sent headers with no end");
            }
            if &headers[before..] == b"\r\n" {
                break;
            }
        }

        // Without a length the body cannot be told from the headers of the
        // message after it: guessed at, every later message is misread.
        let header_text = String::from_utf8_lossy(&headers);
        let Some(length) = parse_header_block(header_text.trim_end()) else {
            return unframed("it sent a message without a Content-Length");
        };

        let mut body = vec![0u8; length];
        if reader.read_exact(&mut body).await.is_err() {
            return None;
        }

        match decode_bytes(&body) {
            Incoming::Response { id, result } => {
                if let Some(tx) = pending.lock().await.remove(&id) {
                    let _ = tx.send(result);
                }
            }
            Incoming::Notification { method, params } => {
                for mut event in handle_notification(&method, params, &mut reported) {
                    if !client.is_utf8() {
                        if let ServerEvent::Diagnostics { uri, diagnostics } = &mut event {
                            let mut cache = HashMap::new();
                            for diag in diagnostics {
                                client.convert_range_from_server(uri, &mut diag.range, &mut cache);
                                if let Some(related) = diag.related_information.as_mut() {
                                    for info in related {
                                        let rel_uri = info.location.uri.as_str().to_string();
                                        client.convert_range_from_server(
                                            &rel_uri,
                                            &mut info.location.range,
                                            &mut cache,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    client.tell(event);
                }
            }
            Incoming::Request { id, method, params } => {
                // rust-analyzer waits on these; an unanswered one stalls it.
                let result = match method.as_str() {
                    "workspace/configuration" => {
                        let count = params
                            .get("items")
                            .and_then(Value::as_array)
                            .map_or(1, Vec::len);
                        Value::Array(vec![json!({}); count])
                    }
                    _ => Value::Null,
                };
                let client = client.clone();
                tokio::spawn(async move {
                    client.reply(id, result).await;
                });
            }
            Incoming::Other => {}
        }
    }
}

/// What a notification tells the caller, if anything.
fn handle_notification(method: &str, params: Value, reported: &mut Reported) -> Vec<ServerEvent> {
    match method {
        "textDocument/publishDiagnostics" => {
            serde_json::from_value::<PublishDiagnosticsParams>(params)
                .map(|p| ServerEvent::Diagnostics {
                    uri: p.uri.to_string(),
                    diagnostics: p.diagnostics,
                })
                .into_iter()
                .collect()
        }
        "$/progress" => match progress_status(&params) {
            Some(status) => reported.progress(status).into_iter().collect(),
            None => Vec::new(),
        },
        "experimental/serverStatus" => {
            if let Some(quiescent) = params.get("quiescent").and_then(Value::as_bool) {
                reported.quiescent = Some(quiescent);
            }
            match server_health(&params) {
                Some(health) => reported.health(health),
                None => reported.tell().into_iter().collect(),
            }
        }
        "window/showMessage" if reported.hears_messages => match message_health(&params) {
            Some(health) => reported.health(health),
            None => Vec::new(),
        },
        // jdtls's own: starting, importing, started, or broken.
        "language/status" => match params.get("type").and_then(Value::as_str) {
            Some("Starting") => reported
                .progress(Status::Indexing { percent: None })
                .into_iter()
                .collect(),
            Some("Started" | "ServiceReady") => {
                reported.progress(Status::Ready).into_iter().collect()
            }
            Some("Error") => {
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("jdtls reported an error");
                reported.health(Health::Error(message.to_string()))
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// What a `window/showMessage` says of a server's health: an error leaves
/// it unable to work, a warning leaves it usable, and anything else is
/// news nobody needs.
fn message_health(params: &Value) -> Option<Health> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())?
        .to_string();
    match params.get("type").and_then(Value::as_u64)? {
        1 => Some(Health::Error(message)),
        2 => Some(Health::Warning(message)),
        _ => None,
    }
}

/// How rust-analyzer says it is, in `experimental/serverStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Health {
    Ok,
    Warning(String),
    Error(String),
}

/// Read an `experimental/serverStatus` notification. Its message can run
/// to several lines, each problem on its own; they are kept as they are.
fn server_health(params: &Value) -> Option<Health> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    match params.get("health").and_then(Value::as_str)? {
        "ok" => Some(Health::Ok),
        "warning" => Some(Health::Warning(
            message
                .unwrap_or("the language server reported a problem")
                .to_string(),
        )),
        "error" => Some(Health::Error(
            message
                .unwrap_or("the language server reported an error")
                .to_string(),
        )),
        _ => None,
    }
}

/// The status told so far, put together from two sources: `$/progress`
/// says whether the server is indexing, and rust-analyzer's server status
/// whether it is well and whether it is still loading. A server whose
/// workspace failed to load ends its progress all the same, so an error
/// outranks the progress until a later status clears it. Each status and
/// each warning is told once, not on every repeat: rust-analyzer sends
/// its status again whenever it goes quiet or busy.
#[derive(Debug, Default)]
struct Reported {
    /// Whether `window/showMessage` says how the server is.
    hears_messages: bool,
    progress: Option<Status>,
    health: Option<Health>,
    /// rust-analyzer's `quiescent`: false from its start until it has
    /// fetched the workspace, built its scripts, loaded its proc macros
    /// and primed its caches. Its progress ends a dozen times on the way,
    /// the first within a second of starting, and what it answers before
    /// it is quiescent is nothing, or "content modified". `None` from a
    /// server that has not said.
    quiescent: Option<bool>,
    told: Option<Status>,
    warned: Option<String>,
}

impl Reported {
    fn progress(&mut self, status: Status) -> Option<ServerEvent> {
        self.progress = Some(status);
        self.tell()
    }

    fn health(&mut self, health: Health) -> Vec<ServerEvent> {
        let warning = match &health {
            Health::Warning(message) if self.warned.as_ref() != Some(message) => {
                self.warned = Some(message.clone());
                Some(ServerEvent::Warning {
                    message: message.clone(),
                })
            }
            Health::Warning(_) => None,
            // Well again, or failing outright: a warning that comes back
            // later is news again.
            Health::Ok | Health::Error(_) => {
                self.warned = None;
                None
            }
        };
        self.health = Some(health);
        self.tell().into_iter().chain(warning).collect()
    }

    fn tell(&mut self) -> Option<ServerEvent> {
        let status = match (&self.health, self.quiescent) {
            (Some(Health::Error(message)), _) => Status::Unhealthy {
                message: message.clone(),
            },
            // Loading until it says it is quiescent, whatever its progress
            // says; the progress gives the percentage when it has one.
            (_, Some(false)) => match &self.progress {
                Some(indexing @ Status::Indexing { .. }) => indexing.clone(),
                _ => Status::Indexing { percent: None },
            },
            // And ready once it is, though a `cargo check` it runs reports
            // progress of its own: it answers all the same.
            (_, Some(true)) => Status::Ready,
            (_, None) => self.progress.clone()?,
        };
        if self.told.as_ref() == Some(&status) {
            return None;
        }
        self.told = Some(status.clone());
        Some(ServerEvent::Status(status))
    }
}

/// What the client can take, sent with `initialize`.
fn client_capabilities() -> ClientCapabilities {
    ClientCapabilities {
        text_document: Some(TextDocumentClientCapabilities {
            hover: Some(HoverClientCapabilities {
                // Markdown first: the tooltip renders it, with the
                // signature's fenced block in the code font. Plain
                // text second for a server that has no markdown.
                content_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                ..Default::default()
            }),
            // Every goto answers with plain `Location`s: a link's
            // origin range is nothing the caller draws.
            definition: Some(plain_goto()),
            type_definition: Some(plain_goto()),
            implementation: Some(plain_goto()),
            call_hierarchy: Some(CallHierarchyClientCapabilities::default()),
            document_highlight: Some(DocumentHighlightClientCapabilities::default()),
            // Nested symbols, so a function's range and its name's
            // line come with it, inside its impl's.
            document_symbol: Some(DocumentSymbolClientCapabilities {
                hierarchical_document_symbol_support: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }),
        window: Some(WindowClientCapabilities {
            work_done_progress: Some(true),
            ..Default::default()
        }),
        // Columns are byte offsets on both sides here: the caller
        // counts bytes, and so does what it reads back. The protocol
        // defaults to UTF-16 code units, which agree only on ASCII,
        // so UTF-8 is asked for first. rust-analyzer grants it.
        general: Some(GeneralClientCapabilities {
            position_encodings: Some(vec![
                PositionEncodingKind::UTF8,
                PositionEncodingKind::UTF16,
            ]),
            ..Default::default()
        }),
        // rust-analyzer's own `experimental/serverStatus`, which says
        // whether it could load the workspace. Its progress reports
        // end the same either way.
        experimental: Some(json!({"serverStatusNotification": true})),
        ..Default::default()
    }
}

/// A goto capability that asks for locations and not links.
fn plain_goto() -> GotoCapability {
    GotoCapability {
        dynamic_registration: None,
        link_support: Some(false),
    }
}

/// The locations in a goto reply, whichever of the protocol's three shapes
/// it took. A link is reduced to where it points; a null reply is none.
fn goto_locations(value: Value) -> Vec<Location> {
    match decode_result::<GotoDefinitionResponse>(value) {
        Some(GotoDefinitionResponse::Scalar(l)) => vec![l],
        Some(GotoDefinitionResponse::Array(v)) => v,
        Some(GotoDefinitionResponse::Link(links)) => links
            .into_iter()
            .map(|l| Location {
                uri: l.target_uri,
                range: l.target_selection_range,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// The locations in a `textDocument/references` reply.
///
/// The protocol answers null when there are none, and a symbol with no
/// references is an ordinary thing to ask about, so null is an empty list
/// rather than a failure.
fn reference_locations(value: Value) -> Vec<Location> {
    decode_result::<Vec<Location>>(value).unwrap_or_default()
}

/// A reply that is a list, as a call hierarchy's are. Null is none.
fn list<T: serde::de::DeserializeOwned>(value: Value) -> Vec<T> {
    decode_result(value).unwrap_or_default()
}

/// The symbols in a `workspace/symbol` reply, in either of its shapes,
/// in the order the server gave them. Null is none.
fn workspace_symbols(value: Value) -> Vec<Defined> {
    match decode_result::<WorkspaceSymbolResponse>(value) {
        Some(WorkspaceSymbolResponse::Flat(symbols)) => symbols
            .into_iter()
            .map(|s| Defined {
                name: s.name,
                kind: s.kind,
                container: s.container_name,
                location: s.location,
            })
            .collect(),
        Some(WorkspaceSymbolResponse::Nested(symbols)) => symbols
            .into_iter()
            .filter_map(|s| match s.location {
                OneOf::Left(location) => Some(Defined {
                    name: s.name,
                    kind: s.kind,
                    container: s.container_name,
                    location,
                }),
                OneOf::Right(_) => None,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Turn a `$/progress` notification into something the status line can show.
fn progress_status(params: &Value) -> Option<Status> {
    let value = params.get("value")?;
    match value.get("kind").and_then(Value::as_str)? {
        "begin" => Some(Status::Indexing {
            percent: value
                .get("percentage")
                .and_then(Value::as_u64)
                .map(|p| p as u8),
        }),
        "report" => Some(Status::Indexing {
            percent: value
                .get("percentage")
                .and_then(Value::as_u64)
                .map(|p| p as u8),
        }),
        "end" => Some(Status::Ready),
        _ => None,
    }
}

/// A filesystem path as a `file://` URI.
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let mut encoded = String::from("file://");
    for component in path.to_str()?.split('/') {
        if component.is_empty() {
            continue;
        }
        encoded.push('/');
        for byte in component.bytes() {
            // Percent-encode anything outside the unreserved set, so a path
            // with a space or a hash still round-trips.
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                encoded.push(byte as char);
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    encoded.parse().ok()
}

/// The path behind a `file://` URI, for a definition that lands in a file.
///
/// Percent-escapes decode to bytes, and the bytes are read as UTF-8 once
/// they are all in: a character encoded as several escapes is one
/// character again, not one per escape.
pub fn uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let mut out = Vec::with_capacity(rest.len());
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(byte) = rest
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(std::path::PathBuf::from(
        String::from_utf8_lossy(&out).into_owned(),
    ))
}

/// Include one-line symbols in the picker. Sticky scroll needs only
/// multi-line blocks, starting at the name (after any documentation) and
/// ending before the exclusive end of the range.
fn document_outline(
    response: DocumentSymbolResponse,
    text: &str,
    encoding: &PositionEncodingKind,
) -> DocumentOutline {
    fn walk(symbols: Vec<DocumentSymbol>, parent: Option<&str>, out: &mut DocumentOutline) {
        for symbol in symbols {
            let name = symbol.name;
            out.push(
                name.clone(),
                symbol.kind,
                parent.map(str::to_owned),
                symbol.selection_range.start,
                symbol.range.end,
            );
            if let Some(children) = symbol.children {
                walk(children, Some(&name), out);
            }
        }
    }

    let mut out = DocumentOutline::default();
    match response {
        DocumentSymbolResponse::Nested(symbols) => walk(symbols, None, &mut out),
        DocumentSymbolResponse::Flat(symbols) => {
            for symbol in symbols {
                let range = symbol.location.range;
                out.push(
                    symbol.name,
                    symbol.kind,
                    symbol.container_name,
                    range.start,
                    range.end,
                );
            }
        }
    }
    out.blocks
        .sort_by_key(|&(first, last)| (first, std::cmp::Reverse(last)));
    out.blocks.dedup();
    out.symbols.sort_by_key(|s| s.start);
    if *encoding != PositionEncodingKind::UTF8 && !out.symbols.is_empty() {
        let lines: Vec<_> = text.lines().collect();
        for symbol in &mut out.symbols {
            if let Some(line) = lines.get(symbol.start.line as usize) {
                symbol.start.character =
                    encoding_col_to_utf8(line, symbol.start.character, encoding);
            }
        }
    }
    out
}

impl DocumentOutline {
    fn push(
        &mut self,
        name: String,
        kind: SymbolKind,
        container: Option<String>,
        start: Position,
        end: Position,
    ) {
        let last = end.line.saturating_sub(u32::from(end.character == 0));
        if last > start.line {
            self.blocks.push((start.line as usize, last as usize));
        }
        self.symbols.push(SymbolInfo {
            name,
            kind,
            container,
            start,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_is_explained_by_the_error_line_else_the_last() {
        assert_eq!(
            exit_reason(
                [
                    "warn: auto-installation is deprecated",
                    "error: unknown binary 'rust-analyzer' in toolchain '1.98.1'",
                    "",
                ]
                .into_iter()
            )
            .as_deref(),
            Some("unknown binary 'rust-analyzer' in toolchain '1.98.1'")
        );
        assert_eq!(
            exit_reason(["starting", "thread 'main' panicked", "  "].into_iter()).as_deref(),
            Some("thread 'main' panicked")
        );
        assert_eq!(exit_reason([" "].into_iter()), None);
    }

    /// A server that exits before it answers fails the start at once, with
    /// what it said, rather than at the handshake's timeout.
    #[tokio::test]
    async fn a_server_that_exits_fails_its_start_with_its_reason() {
        let spec = ServerSpec {
            binary: PathBuf::from("sh"),
            args: vec![
                "-c".into(),
                "echo \"error: unknown binary 'rust-analyzer'\" >&2; exit 1".into(),
            ],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let started = std::time::Instant::now();
        let error = Client::start(spec, &std::env::temp_dir(), tx)
            .await
            .err()
            .expect("the start fails");
        assert!(
            started.elapsed() < LIFECYCLE_TIMEOUT,
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            error.to_string(),
            "the language server exited: unknown binary 'rust-analyzer'"
        );
        let mut statuses = Vec::new();
        while let Ok(ServerEvent::Status(status)) = rx.try_recv() {
            statuses.push(status);
        }
        assert_eq!(
            statuses.last(),
            Some(&Status::Failed {
                reason: error.to_string()
            })
        );
    }

    /// A server that stops reading before the handshake reaches it fails
    /// the start with what it says on its way out, not with the failed
    /// write's bare exit, and is told failed with it.
    #[tokio::test]
    async fn a_server_that_exits_before_the_handshake_reaches_it_fails_with_its_reason() {
        let spec = ServerSpec {
            binary: PathBuf::from("sh"),
            args: vec![
                "-c".into(),
                "exec 0<&-; sleep 0.2; echo \"error: unknown binary 'rust-analyzer'\" >&2; exit 1"
                    .into(),
            ],
            kind: ServerKind::RustAnalyzer,
            // Too big for the pipe: the handshake is still being written
            // when the server closes its input, and the write fails.
            options: json!({ "padding": "x".repeat(1 << 20) }),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let started = std::time::Instant::now();
        let error = Client::start(spec, &std::env::temp_dir(), tx)
            .await
            .err()
            .expect("the start fails");
        assert!(
            started.elapsed() < LIFECYCLE_TIMEOUT,
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            error.to_string(),
            "the language server exited: unknown binary 'rust-analyzer'"
        );
        let mut statuses = Vec::new();
        while let Ok(ServerEvent::Status(status)) = rx.try_recv() {
            statuses.push(status);
        }
        assert_eq!(
            statuses.last(),
            Some(&Status::Failed {
                reason: error.to_string()
            })
        );
    }

    /// A server that answers the lifecycle requests and writes down the
    /// method of everything it is sent, one to a line.
    const RECORDING_SERVER: &str = r#"
import json, sys
log = open(sys.argv[1], "a")
while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode().partition(":")
        if name.lower() == "content-length":
            length = int(value)
    message = json.loads(sys.stdin.buffer.read(length))
    log.write(message["method"] + "\n")
    log.flush()
    if message["method"] == "exit":
        sys.exit(0)
    if "id" in message:
        result = {"capabilities": {}} if message["method"] == "initialize" else None
        body = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}).encode()
        sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        sys.stdout.buffer.flush()
"#;

    /// A file is given once, sent again only as a change when its text
    /// differs, and closed only while given; a status is told again on ask.
    #[tokio::test]
    async fn a_file_is_given_once_and_changed_only_when_its_text_differs() {
        let dir = std::env::temp_dir().join(format!("perch-lsp-recording-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("server.py");
        let log = dir.join("methods");
        std::fs::write(&script, RECORDING_SERVER).unwrap();
        let _ = std::fs::remove_file(&log);
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string(), log.display().to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, &dir, tx).await.unwrap();
        assert_eq!(client.root(), dir.as_path());
        assert_eq!(client.binary(), Path::new("python3"));

        let file = dir.join("lib.rs");
        assert_eq!(client.given(&file), None, "read from disk until given");
        client.did_open(&file, "one").await;
        client.did_open(&file, "one").await;
        client.did_open(&file, "two").await;
        assert_eq!(
            client.given(&file).as_deref(),
            Some("two"),
            "the text it was last given"
        );
        client.close_documents().await;
        assert_eq!(
            client.given(&file),
            None,
            "read from disk again once closed"
        );
        client.did_close(&file).await;
        client.did_open(&file, "two").await;
        assert_eq!(client.given(&file).as_deref(), Some("two"));
        client.tell_status_again();
        client.shutdown().await;

        let mut methods = String::new();
        for _ in 0..50 {
            methods = std::fs::read_to_string(&log).unwrap_or_default();
            if methods.ends_with("exit\n") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            [
                "initialize",
                "initialized",
                "textDocument/didOpen",
                "textDocument/didChange",
                "textDocument/didClose",
                "textDocument/didOpen",
                "shutdown",
                "exit",
            ]
        );
        let mut statuses = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let ServerEvent::Status(status) = event {
                statuses.push(status);
            }
        }
        assert_eq!(statuses[..2], [Status::Starting, Status::Starting]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server Perch stops exits without its exit told as a failure: a
    /// kept server stopped for one too many exits after a new one for its
    /// worktree may be on show.
    #[tokio::test]
    async fn a_server_stopped_on_purpose_does_not_fail() {
        let dir = std::env::temp_dir().join(format!("perch-lsp-stopped-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("server.py");
        std::fs::write(&script, RECORDING_SERVER).unwrap();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![
                script.display().to_string(),
                dir.join("methods").display().to_string(),
            ],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, &dir, tx).await.unwrap();
        client.shutdown().await;
        for _ in 0..100 {
            if client.exited.get().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(client.exited.get().is_some(), "the server exited");
        // What follows the exit is told just after it is noted.
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(event) = rx.try_recv() {
            if let ServerEvent::Status(status) = event {
                assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server that answers what it is sent until it is sent the method
    /// named by its argument, and then stops and sleeps: told `exit`, it
    /// stays running; asked `shutdown`, it never answers.
    const IGNORING_SERVER: &str = r#"
import json, sys, time
while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode().partition(":")
        if name.lower() == "content-length":
            length = int(value)
    message = json.loads(sys.stdin.buffer.read(length))
    if message.get("method") == sys.argv[1]:
        time.sleep(600)
    if "id" not in message:
        continue
    result = {"capabilities": {}} if message["method"] == "initialize" else None
    body = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
"#;

    /// Whether a process is running, as `kill -0` finds it.
    fn alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Start `IGNORING_SERVER` ignoring `method`, stop it, and say how
    /// long the stop took. The server is gone once the stop returns, and
    /// its end is not told as a failure.
    async fn stop_a_server_ignoring(method: &str) -> Duration {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, IGNORING_SERVER).unwrap();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string(), method.to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, dir.path(), tx).await.unwrap();
        let pid = client.pid().unwrap();
        assert!(alive(pid), "running once started");
        let started = std::time::Instant::now();
        client.shutdown().await;
        let took = started.elapsed();
        assert!(!alive(pid), "gone once stopped");
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(event) = rx.try_recv() {
            if let ServerEvent::Status(status) = event {
                assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
            }
        }
        took
    }

    /// A server that answers the shutdown but ignores the exit is killed
    /// once it has had a moment to go, rather than left running.
    #[tokio::test]
    async fn a_server_that_ignores_the_exit_is_killed() {
        let took = stop_a_server_ignoring("exit").await;
        assert!(took >= EXIT_GRACE, "given its moment: {took:?}");
        assert!(
            took < EXIT_GRACE + KILL_WAIT + Duration::from_secs(1),
            "{took:?}"
        );
    }

    /// A server that never answers the shutdown is killed once the ask
    /// times out, without the exit's grace on top.
    #[tokio::test]
    async fn a_server_that_does_not_answer_the_shutdown_is_killed() {
        let took = stop_a_server_ignoring("shutdown").await;
        assert!(took >= LIFECYCLE_TIMEOUT, "{took:?}");
        assert!(
            took < LIFECYCLE_TIMEOUT + KILL_WAIT + Duration::from_secs(1),
            "{took:?}"
        );
    }

    /// A server that writes its process id to the file named by its
    /// argument and then answers nothing.
    const SILENT_SERVER: &str = r#"
import os, sys, time
with open(sys.argv[1], "w") as file:
    file.write(str(os.getpid()))
time.sleep(600)
"#;

    /// A server that never answers the handshake fails its start once the
    /// ask times out, and is killed rather than left running with nothing
    /// to stop it. Its end is not told as a failure: the caller tells why
    /// the start failed.
    #[tokio::test]
    async fn a_server_that_does_not_answer_the_handshake_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, SILENT_SERVER).unwrap();
        let pid_file = dir.path().join("pid");
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string(), pid_file.display().to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let started = std::time::Instant::now();
        let error = Client::start(spec, dir.path(), tx)
            .await
            .err()
            .expect("the start fails");
        let took = started.elapsed();
        assert!(matches!(error, Error::Timeout), "{error}");
        let timeout = ServerKind::RustAnalyzer.initialize_timeout();
        assert!(took >= timeout, "{took:?}");
        assert!(
            took < timeout + KILL_WAIT + Duration::from_secs(1),
            "{took:?}"
        );
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        assert!(!alive(pid), "gone once the start failed");
        // Once nothing holds the client its events end, so this also says
        // the tasks it started let it go.
        let statuses = tokio::time::timeout(LIFECYCLE_TIMEOUT, async {
            let mut statuses = Vec::new();
            while let Some(event) = rx.recv().await {
                if let ServerEvent::Status(status) = event {
                    statuses.push(status);
                }
            }
            statuses
        })
        .await
        .expect("the client is let go");
        assert_eq!(statuses, [Status::Starting]);
    }

    /// A server that answers the handshake after a stray line, which is
    /// skipped, then sends a message with no length and sleeps.
    const UNFRAMED_SERVER: &str = r#"
import json, sys, time
length = None
while True:
    line = sys.stdin.buffer.readline()
    if not line:
        sys.exit(0)
    if line in (b"\r\n", b"\n"):
        break
    name, _, value = line.decode().partition(":")
    if name.lower() == "content-length":
        length = int(value)
message = json.loads(sys.stdin.buffer.read(length))
body = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"capabilities": {}}}).encode()
sys.stdout.buffer.write(b"starting up\r\nContent-Length: %d\r\n\r\n" % len(body) + body)
body = json.dumps({"jsonrpc": "2.0", "method": "window/logMessage", "params": {}}).encode()
sys.stdout.buffer.write(b"Content-Type: x\r\n\r\n" + body)
sys.stdout.buffer.flush()
time.sleep(600)
"#;

    /// A message without a length leaves nothing after it readable: the
    /// server is failed with why and killed, not misread from then on.
    #[tokio::test]
    async fn a_server_that_sends_a_message_without_a_length_fails_and_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, UNFRAMED_SERVER).unwrap();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, dir.path(), tx).await.unwrap();
        let failed = tokio::time::timeout(LIFECYCLE_TIMEOUT, async {
            while let Some(event) = rx.recv().await {
                if let ServerEvent::Status(Status::Failed { reason }) = event {
                    return Some(reason);
                }
            }
            None
        });
        let reason = "the language server exited: it sent a message without a Content-Length";
        assert_eq!(failed.await.ok().flatten().as_deref(), Some(reason));
        assert!(client.ended(LIFECYCLE_TIMEOUT).await, "killed");
        assert!(!alive(client.pid().unwrap()));
        let error = client
            .definition(&dir.path().join("lib.rs"), 0, 0)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), reason);
    }

    /// A server that answers a class file's contents with the URI it was
    /// asked about.
    const CLASS_FILE_SERVER: &str = r#"
import json, sys
while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode().partition(":")
        if name.lower() == "content-length":
            length = int(value)
    message = json.loads(sys.stdin.buffer.read(length))
    if message.get("method") == "exit":
        sys.exit(0)
    if "id" not in message:
        continue
    result = None
    if message["method"] == "initialize":
        result = {"capabilities": {}}
    elif message["method"] == "java/classFileContents":
        result = "// " + message["params"]["uri"]
    body = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
"#;

    /// A class file is known by its URI without the query, and asked about
    /// with the whole URI jdtls gave.
    #[tokio::test]
    async fn a_class_file_is_asked_for_by_the_uri_jdtls_gave() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, CLASS_FILE_SERVER).unwrap();
        let spec = ServerSpec {
            kind: ServerKind::Jdtls,
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string()],
            options: Value::Null,
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, dir.path(), tx).await.unwrap();
        let uri = "jdt://contents/guava-33.3.1-jre.jar/com.google.common.collect/ImmutableList.class?=demo/%5C/Users%5C/me%5C/.m2";
        let key = client.remember_class_file(uri);
        assert_eq!(
            key,
            "jdt://contents/guava-33.3.1-jre.jar/com.google.common.collect/ImmutableList.class"
        );
        assert_eq!(
            client.class_file_contents(&key).await,
            Some(format!("// {uri}"))
        );
        assert_eq!(
            client.uri_for(Path::new(&key)).map(|u| u.to_string()),
            Some(uri.to_string())
        );
        client.shutdown().await;
    }

    /// A server that never reports progress is ready once it answers the
    /// handshake; rust-analyzer waits to say so itself.
    #[tokio::test]
    async fn a_server_without_progress_is_ready_once_initialized() {
        let dir = std::env::temp_dir().join(format!("perch-lsp-ready-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("server.py");
        std::fs::write(&script, RECORDING_SERVER).unwrap();
        let spec = ServerSpec {
            kind: ServerKind::Gopls,
            binary: PathBuf::from("python3"),
            args: vec![
                script.display().to_string(),
                dir.join("methods").display().to_string(),
            ],
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, &dir, tx).await.unwrap();
        let mut statuses = Vec::new();
        while let Ok(ServerEvent::Status(status)) = rx.try_recv() {
            statuses.push(status);
        }
        assert_eq!(statuses, [Status::Starting, Status::Ready]);
        client.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_start_at_the_name_and_nest_outer_first() {
        let range = |a: u32, b: u32| json!({"start": {"line": a, "character": 0}, "end": {"line": b, "character": 1}});
        // An impl on lines 0 to 20 holding a function whose doc comment
        // starts on line 2 and whose name is on line 4, a one-line
        // constant, and a struct after it.
        let response: DocumentSymbolResponse = serde_json::from_value(json!([
            {"name": "impl Default for X", "kind": 19, "range": range(0, 20), "selectionRange": range(0, 0),
             "children": [
                {"name": "default", "kind": 12, "range": range(2, 10), "selectionRange": range(4, 4)},
                {"name": "N", "kind": 14, "range": range(12, 12), "selectionRange": range(12, 12)},
             ]},
            {"name": "Y", "kind": 23, "range": range(22, 25), "selectionRange": range(22, 22)},
        ]))
        .unwrap();
        let outline = document_outline(response, "", &PositionEncodingKind::UTF8);
        assert_eq!(outline.blocks, vec![(0, 20), (4, 10), (22, 25)]);
        assert_eq!(outline.symbols.len(), 4);
        assert_eq!(
            outline.symbols[1].container.as_deref(),
            Some("impl Default for X")
        );
        assert_eq!(outline.symbols[1].start.line, 4);
        assert_eq!(outline.symbols[2].name, "N");
        assert_eq!(outline.symbols[2].kind, SymbolKind::CONSTANT);
    }

    #[test]
    fn blocks_end_before_a_range_ending_at_the_next_lines_start() {
        let range = |a, b| json!({"start": {"line": a, "character": 0}, "end": {"line": b, "character": 0}});
        let nested = json!([
            {"name": "f", "kind": 12, "range": range(2, 5), "selectionRange": range(2, 2)},
            {"name": "N", "kind": 14, "range": range(5, 6), "selectionRange": range(5, 5)},
        ]);
        let flat = json!([
            {"name": "f", "kind": 12, "location": {"uri": "file:///src", "range": range(2, 5)}},
            {"name": "N", "kind": 14, "location": {"uri": "file:///src", "range": range(5, 6)}},
        ]);
        for response in [nested, flat] {
            let outline = document_outline(
                serde_json::from_value(response).unwrap(),
                "",
                &PositionEncodingKind::UTF8,
            );
            assert_eq!(outline.blocks, [(2, 4)]);
            assert_eq!(outline.symbols[1].name, "N");
        }
    }

    #[test]
    fn a_flat_outline_keeps_the_container_and_converts_the_name_to_bytes() {
        let response = serde_json::from_value(json!([{
            "name": "run", "kind": 6, "containerName": "Worker",
            "location": {"uri": "file:///src", "range": {
                "start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}
            }}
        }]))
        .unwrap();
        let outline = document_outline(response, "class\n🦀 run\n", &PositionEncodingKind::UTF16);
        assert!(outline.blocks.is_empty());
        assert_eq!(outline.symbols[0].container.as_deref(), Some("Worker"));
        assert_eq!(outline.symbols[0].start, Position::new(1, 5));
    }

    #[test]
    fn paths_round_trip_through_a_file_uri() {
        let path = Path::new("/Users/someone/code/src/main.rs");
        let uri = path_to_uri(path).unwrap();
        assert_eq!(uri.to_string(), "file:///Users/someone/code/src/main.rs");
        assert_eq!(uri_to_path(&uri.to_string()).as_deref(), Some(path));
    }

    #[test]
    fn a_path_with_a_space_survives_the_round_trip() {
        // The worktree lives under "Application Support", so this is the
        // normal case rather than an edge one.
        let path = Path::new("/Users/a/Application Support/perch/src/x.rs");
        let uri = path_to_uri(path).unwrap();
        assert!(uri.to_string().contains("%20"), "{uri:?}");
        assert_eq!(uri_to_path(&uri.to_string()).as_deref(), Some(path));
    }

    #[test]
    fn a_path_with_a_multi_byte_character_survives_the_round_trip() {
        // "é" is two bytes, so two escapes; decoded one at a time they
        // would read as two Latin-1 characters.
        let path = Path::new("/Users/rené/code/src/main.rs");
        let uri = path_to_uri(path).unwrap();
        assert!(uri.to_string().contains("ren%C3%A9"), "{uri:?}");
        assert_eq!(uri_to_path(&uri.to_string()).as_deref(), Some(path));
        // An escape cut off by the end of the string is left as it is.
        assert_eq!(
            uri_to_path("file:///a/b%4").as_deref(),
            Some(Path::new("/a/b%4"))
        );
    }

    #[test]
    fn progress_begin_and_report_read_as_indexing() {
        let begin = json!({"value":{"kind":"begin","percentage":0}});
        assert_eq!(
            progress_status(&begin),
            Some(Status::Indexing { percent: Some(0) })
        );

        let report = json!({"value":{"kind":"report","percentage":42}});
        assert_eq!(
            progress_status(&report),
            Some(Status::Indexing { percent: Some(42) })
        );
    }

    #[test]
    fn progress_end_means_ready() {
        let end = json!({"value":{"kind":"end"}});
        assert_eq!(progress_status(&end), Some(Status::Ready));
    }

    #[test]
    fn progress_without_a_percentage_still_reports_indexing() {
        let begin = json!({"value":{"kind":"begin"}});
        assert_eq!(
            progress_status(&begin),
            Some(Status::Indexing { percent: None })
        );
    }

    #[test]
    fn an_unrecognised_progress_shape_is_ignored() {
        assert_eq!(progress_status(&json!({})), None);
        assert_eq!(progress_status(&json!({"value":{"kind":"other"}})), None);
    }

    #[test]
    fn the_server_status_notification_is_asked_for() {
        let experimental = client_capabilities().experimental.unwrap_or_default();
        assert_eq!(experimental["serverStatusNotification"], json!(true));
    }

    #[test]
    fn a_server_status_is_read_with_its_message() {
        let failed = json!({
            "health":"error","quiescent":true,
            "message":"Failed to load workspaces.\n\nFailed to read Cargo metadata\n"
        });
        assert_eq!(
            server_health(&failed),
            Some(Health::Error(
                "Failed to load workspaces.\n\nFailed to read Cargo metadata".into()
            ))
        );
        assert_eq!(
            server_health(&json!({"health":"warning","quiescent":true})),
            Some(Health::Warning(
                "the language server reported a problem".into()
            ))
        );
        assert_eq!(
            server_health(&json!({"health":"ok","quiescent":false})),
            Some(Health::Ok)
        );
        assert_eq!(server_health(&json!({"quiescent":true})), None);
    }

    /// The statuses a run of notifications tells, in order.
    fn told(reported: &mut Reported, notifications: &[(&str, Value)]) -> Vec<String> {
        notifications
            .iter()
            .flat_map(|(method, params)| handle_notification(method, params.clone(), reported))
            .map(|event| match event {
                ServerEvent::Status(status) => status.describe(ServerKind::RustAnalyzer),
                ServerEvent::Warning { message } => format!("warning: {message}"),
                ServerEvent::Diagnostics { .. } => "diagnostics".into(),
            })
            .collect()
    }

    #[test]
    fn a_workspace_that_failed_to_load_is_unhealthy_however_its_progress_ends() {
        // rust-analyzer 2025-08-25 under cargo 1.97: the fetch ends, and the
        // status says the metadata could not be read.
        let error = json!({
            "health":"error","quiescent":true,"message":"Failed to read Cargo metadata"
        });
        let mut reported = Reported::default();
        let events = told(
            &mut reported,
            &[
                ("$/progress", json!({"value":{"kind":"begin"}})),
                (
                    "experimental/serverStatus",
                    json!({"health":"ok","quiescent":false}),
                ),
                ("$/progress", json!({"value":{"kind":"end"}})),
                ("experimental/serverStatus", error.clone()),
                // Told again whenever it goes quiet or busy, and a progress
                // that ends after it: none of it is news.
                ("experimental/serverStatus", error.clone()),
                ("$/progress", json!({"value":{"kind":"end"}})),
                ("experimental/serverStatus", error),
            ],
        );
        // Never ready on the way: the fetch's end came while it was busy.
        assert_eq!(
            events,
            vec![
                "rust-analyzer indexing",
                "rust-analyzer: Failed to read Cargo metadata"
            ]
        );

        // Loaded after all.
        let events = told(
            &mut reported,
            &[(
                "experimental/serverStatus",
                json!({"health":"ok","quiescent":true}),
            )],
        );
        assert_eq!(events, vec!["rust-analyzer ready"]);
    }

    /// rust-analyzer 1.91.1 on slatedb, its progress cut short: the fetch
    /// ends within a second, the caches are primed for ten more, and only
    /// then is it quiescent, and only then does it answer.
    #[test]
    fn rust_analyzer_is_ready_once_it_is_quiescent_and_not_before() {
        let progress = |token: &str, kind: &str, percentage: Option<u64>| {
            let mut value = json!({"kind": kind});
            if let Some(p) = percentage {
                value["percentage"] = json!(p);
            }
            ("$/progress", json!({"token": token, "value": value}))
        };
        let status = |quiescent: bool| {
            (
                "experimental/serverStatus",
                json!({"health":"ok","quiescent":quiescent}),
            )
        };
        let mut reported = Reported::default();
        let events = told(
            &mut reported,
            &[
                status(false),
                progress("rustAnalyzer/Fetching", "begin", None),
                progress("rustAnalyzer/Fetching", "end", None),
                progress("rustAnalyzer/Roots Scanned", "begin", Some(0)),
                progress("rustAnalyzer/Roots Scanned", "end", None),
                progress("rustAnalyzer/Loading proc-macros", "begin", None),
                progress("rustAnalyzer/Loading proc-macros", "end", None),
                progress("rustAnalyzer/cachePriming", "begin", Some(0)),
                progress("rust-analyzer/flycheck/0", "begin", None),
                progress("rust-analyzer/flycheck/0", "end", None),
                progress("rustAnalyzer/cachePriming", "report", Some(50)),
                progress("rustAnalyzer/cachePriming", "end", None),
                status(true),
                // A check once it is ready leaves it ready.
                progress("rust-analyzer/flycheck/0", "begin", None),
                progress("rust-analyzer/flycheck/0", "end", None),
            ],
        );
        assert_eq!(
            events,
            vec![
                "rust-analyzer indexing",
                "rust-analyzer indexing 0%",
                "rust-analyzer indexing",
                "rust-analyzer indexing 0%",
                "rust-analyzer indexing",
                "rust-analyzer indexing 50%",
                "rust-analyzer indexing",
                "rust-analyzer ready",
            ]
        );

        // Busy again, a Cargo.toml changed, say: loading again.
        let events = told(
            &mut reported,
            &[
                status(false),
                progress("rustAnalyzer/Fetching", "begin", None),
                progress("rustAnalyzer/Fetching", "end", None),
                status(true),
            ],
        );
        assert_eq!(
            events,
            vec!["rust-analyzer indexing", "rust-analyzer ready"]
        );
    }

    /// A server that says it is loading as it starts and answers a
    /// definition with nothing; then, asked again, settles while it is
    /// asked and fails the ask as rust-analyzer does; then answers with a
    /// location, and then with nothing again.
    const LOADING_SERVER: &str = r#"
import json, sys
def send(message):
    body = json.dumps(message).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def status(quiescent):
    send({"jsonrpc": "2.0", "method": "experimental/serverStatus",
          "params": {"health": "ok", "quiescent": quiescent}})
asked = 0
while True:
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode().partition(":")
        if name.lower() == "content-length":
            length = int(value)
    message = json.loads(sys.stdin.buffer.read(length))
    if message.get("method") == "exit":
        sys.exit(0)
    if "id" not in message:
        continue
    result = None
    if message["method"] == "initialize":
        send({"jsonrpc": "2.0", "id": message["id"], "result": {"capabilities": {}}})
        status(False)
        continue
    if message["method"] == "textDocument/definition":
        asked += 1
        if asked == 2:
            status(True)
            send({"jsonrpc": "2.0", "id": message["id"],
                  "error": {"code": -32801, "message": "content modified"}})
            continue
        if asked == 3:
            point = {"line": 3, "character": 4}
            result = [{"uri": "file:///a/src/lib.rs", "range": {"start": point, "end": point}}]
    send({"jsonrpc": "2.0", "id": message["id"], "result": result})
"#;

    /// A goto asked while the server loads is no answer yet: said to be
    /// loading while it still is, asked again once it has settled, and a
    /// miss only when asked of a server that was ready.
    #[tokio::test]
    async fn a_goto_asked_while_the_server_loads_is_no_answer_yet() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(&script, LOADING_SERVER).unwrap();
        let spec = ServerSpec {
            kind: ServerKind::RustAnalyzer,
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string()],
            options: Value::Null,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, dir.path(), tx).await.unwrap();
        let loading = tokio::time::timeout(LIFECYCLE_TIMEOUT, async {
            while let Some(event) = rx.recv().await {
                if let ServerEvent::Status(status @ Status::Indexing { .. }) = event {
                    return Some(status);
                }
            }
            None
        });
        assert_eq!(
            loading.await.ok().flatten(),
            Some(Status::Indexing { percent: None })
        );

        let file = dir.path().join("lib.rs");
        let error = client.definition(&file, 0, 0).await.unwrap_err();
        assert_eq!(error.to_string(), "rust-analyzer is still loading");
        // The lists the panels show are asked the same way.
        let loading = |e: Error| e.to_string() == "rust-analyzer is still loading";
        assert!(client.references(&file, 0, 0).await.is_err_and(loading));
        assert!(client
            .prepare_call_hierarchy(&file, 0, 0)
            .await
            .is_err_and(loading));

        let found = client.definition(&file, 0, 0).await.unwrap();
        assert_eq!(client.status(), Status::Ready);
        assert_eq!(found.len(), 1, "asked again once it settled");
        assert_eq!(found[0].range.start.line, 3);

        assert_eq!(client.definition(&file, 0, 0).await.unwrap(), Vec::new());
        assert_eq!(client.references(&file, 0, 0).await.unwrap(), Vec::new());
        client.shutdown().await;
    }

    /// A server with no status of its own says how it is in a message: an
    /// error makes it unhealthy, a warning is told once. rust-analyzer's
    /// messages leave its status alone.
    #[test]
    fn a_message_says_how_a_server_without_a_status_is() {
        let message =
            |kind: u64, text: &str| ("window/showMessage", json!({"type": kind, "message": text}));
        let mut reported = Reported {
            hears_messages: true,
            ..Default::default()
        };
        let events = told(
            &mut reported,
            &[
                ("$/progress", json!({"value":{"kind":"end"}})),
                message(2, "go.work is out of date"),
                message(2, "go.work is out of date"),
                message(3, "an info line"),
                message(1, "Error loading workspace: go command required"),
            ],
        );
        assert_eq!(
            events,
            vec![
                "rust-analyzer ready",
                "warning: go.work is out of date",
                "rust-analyzer: Error loading workspace: go command required",
            ]
        );
        let mut deaf = Reported::default();
        assert_eq!(
            told(&mut deaf, &[message(1, "anything")]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn jdtls_says_how_it_is_with_its_language_status() {
        let status = |kind: &str, message: &str| {
            ("language/status", json!({"type": kind, "message": message}))
        };
        let mut reported = Reported::default();
        let events = told(
            &mut reported,
            &[
                status("Starting", "Init..."),
                status("Starting", "Importing Maven projects"),
                status("ProjectStatus", "OK"),
                status("Started", "Ready"),
                status("ServiceReady", "ServiceReady"),
                status("Error", "Initialization failed"),
            ],
        );
        assert_eq!(
            events,
            vec![
                "rust-analyzer indexing",
                "rust-analyzer ready",
                "rust-analyzer: Initialization failed",
            ]
        );
    }

    #[test]
    fn a_warning_is_told_once_and_leaves_the_status_alone() {
        let warning = json!({
            "health":"warning","quiescent":true,"message":"Failed to run build scripts"
        });
        let mut reported = Reported::default();
        let events = told(
            &mut reported,
            &[
                ("$/progress", json!({"value":{"kind":"end"}})),
                ("experimental/serverStatus", warning.clone()),
                ("experimental/serverStatus", warning.clone()),
            ],
        );
        assert_eq!(
            events,
            vec![
                "rust-analyzer ready",
                "warning: Failed to run build scripts"
            ]
        );

        // Well, then the same warning again: news again.
        let events = told(
            &mut reported,
            &[
                (
                    "experimental/serverStatus",
                    json!({"health":"ok","quiescent":true}),
                ),
                ("experimental/serverStatus", warning),
            ],
        );
        assert_eq!(events, vec!["warning: Failed to run build scripts"]);
    }

    #[test]
    fn a_null_references_reply_is_an_empty_list() {
        assert!(reference_locations(Value::Null).is_empty());
    }

    #[test]
    fn a_references_reply_lists_each_location() {
        let reply = json!([
            {"uri":"file:///a/src/lib.rs","range":{"start":{"line":3,"character":4},"end":{"line":3,"character":9}}},
            {"uri":"file:///a/src/main.rs","range":{"start":{"line":10,"character":0},"end":{"line":10,"character":5}}}
        ]);
        let locations = reference_locations(reply);
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].uri.to_string(), "file:///a/src/lib.rs");
        assert_eq!(locations[0].range.start.line, 3);
        assert_eq!(locations[1].uri.to_string(), "file:///a/src/main.rs");
        assert_eq!(locations[1].range.start.character, 0);
    }

    #[test]
    fn a_malformed_references_reply_is_empty_rather_than_fatal() {
        assert!(reference_locations(json!({"not":"a list"})).is_empty());
        assert!(reference_locations(json!([{"uri":"file:///a"}])).is_empty());
    }

    #[test]
    fn a_goto_reply_is_read_in_each_of_its_shapes() {
        let range = json!({"start":{"line":3,"character":4},"end":{"line":3,"character":9}});
        let one = json!({"uri":"file:///a/src/lib.rs","range":range});
        assert_eq!(goto_locations(one.clone()).len(), 1, "one location");
        assert_eq!(
            goto_locations(json!([one.clone(), one.clone()])).len(),
            2,
            "a list"
        );

        // A link, which the capabilities say not to send, still lands where
        // it points if a server sends one anyway.
        let link = json!([{
            "targetUri":"file:///a/src/lib.rs",
            "targetRange":{"start":{"line":0,"character":0},"end":{"line":9,"character":0}},
            "targetSelectionRange":range
        }]);
        let located = goto_locations(link);
        assert_eq!(located.len(), 1);
        assert_eq!(located[0].range.start.line, 3);
        assert_eq!(located[0].range.start.character, 4);

        assert!(goto_locations(Value::Null).is_empty(), "null is none");
        assert!(goto_locations(json!({"not":"a location"})).is_empty());
    }

    #[test]
    fn a_null_highlight_or_hierarchy_reply_is_an_empty_list() {
        assert!(decode_result::<Vec<DocumentHighlight>>(Value::Null)
            .unwrap_or_default()
            .is_empty());
        assert!(decode_result::<Vec<CallHierarchyItem>>(Value::Null)
            .unwrap_or_default()
            .is_empty());
        let calls = json!([{
            "from":{
                "name":"run","kind":12,"uri":"file:///a/src/main.rs",
                "range":{"start":{"line":1,"character":0},"end":{"line":9,"character":1}},
                "selectionRange":{"start":{"line":1,"character":3},"end":{"line":1,"character":6}}
            },
            "fromRanges":[{"start":{"line":4,"character":8},"end":{"line":4,"character":13}}]
        }]);
        let calls: Vec<CallHierarchyIncomingCall> = decode_result(calls).unwrap_or_default();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].from.name, "run");
        assert_eq!(calls[0].from_ranges[0].start.line, 4);
    }

    #[test]
    fn the_gotos_ask_for_locations_and_not_links() {
        assert_eq!(plain_goto().link_support, Some(false));
    }

    #[test]
    fn a_workspace_symbol_reply_is_read_in_either_shape() {
        let range = json!({"start":{"line":39,"character":18},"end":{"line":39,"character":30}});
        // rust-analyzer's own shape: symbols with a container and a location
        // that may lack its range.
        let nested = json!([
            {"name":"SlateDbWalGc","kind":23,"location":{"uri":"file:///a/src/gc.rs","range":range}},
            {"name":"open","kind":12,"containerName":"Db","location":{"uri":"file:///a/src/db.rs","range":range}},
            {"name":"lazy","kind":12,"location":{"uri":"file:///a/src/lazy.rs"}}
        ]);
        let found = workspace_symbols(nested);
        assert_eq!(
            found.len(),
            2,
            "the one with no range is left out: {found:?}"
        );
        assert_eq!(found[0].name, "SlateDbWalGc");
        assert_eq!(found[0].kind, SymbolKind::STRUCT);
        assert_eq!(found[0].container, None);
        assert_eq!(found[1].container.as_deref(), Some("Db"));
        assert_eq!(found[1].location.range.start.line, 39);

        // The older shape, every symbol with a full location.
        let flat = json!([
            {"name":"open","kind":12,"containerName":"Db","location":{"uri":"file:///a/src/db.rs","range":range}}
        ]);
        assert_eq!(workspace_symbols(flat)[0].container.as_deref(), Some("Db"));
        assert!(workspace_symbols(Value::Null).is_empty(), "null is none");
    }

    #[test]
    fn rust_analyzer_is_asked_for_more_matches_and_no_re_exports() {
        let spec = ServerSpec {
            binary: "rust-analyzer".into(),
            args: Vec::new(),
            kind: ServerKind::RustAnalyzer,
            options: crate::server::rust_analyzer_options(),
        };
        let search = &spec.options["workspace"]["symbol"]["search"];
        assert!(search["limit"].as_u64().unwrap_or(0) > 128, "{search}");
        assert_eq!(search["excludeImports"], json!(true));
    }

    #[tokio::test]
    async fn an_overlay_swaps_in_for_its_future_and_restores_what_was_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let script = root.join("server.py");
        let log = root.join("methods");
        std::fs::write(&script, RECORDING_SERVER).unwrap();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string(), log.display().to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, &root, tx).await.unwrap();
        let file = root.join("lib.rs");

        // Unopened before: opened for the overlay, closed again after.
        let during_closed = client
            .with_overlay(&file, Some("base"), async { client.given(&file) })
            .await;
        assert_eq!(during_closed.as_deref(), Some("base"));
        assert_eq!(client.given(&file), None);

        // Given "head" before: changed to "base" for the overlay, restored
        // to "head" after.
        client.did_open(&file, "head").await;
        let during_open = client
            .with_overlay(&file, Some("base"), async { client.given(&file) })
            .await;
        assert_eq!(during_open.as_deref(), Some("base"));
        assert_eq!(client.given(&file).as_deref(), Some("head"));

        client.shutdown().await;
    }

    #[test]
    fn position_encoding_conversions_handle_multibyte_and_surrogates() {
        let line = "// café 🚀 target()";
        let target_utf8 = line.find("target").unwrap() as u32;
        let target_utf16 = line[..target_utf8 as usize].encode_utf16().count() as u32;
        assert_ne!(target_utf8, target_utf16);
        assert_eq!(
            utf8_col_to_encoding(line, target_utf8, &PositionEncodingKind::UTF16),
            target_utf16
        );
        assert_eq!(
            encoding_col_to_utf8(line, target_utf16, &PositionEncodingKind::UTF16),
            target_utf8
        );
        // Mid-surrogate UTF-16 offset snaps to the emoji's UTF-8 start boundary.
        let rocket_utf8 = line.find('🚀').unwrap() as u32;
        let rocket_utf16 = line[..rocket_utf8 as usize].encode_utf16().count() as u32;
        assert_eq!(
            encoding_col_to_utf8(line, rocket_utf16 + 1, &PositionEncodingKind::UTF16),
            rocket_utf8
        );
    }

    #[tokio::test]
    async fn utf16_server_converts_positions_and_configuration_returns_item_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let script = root.join("utf16_server.py");
        let log = root.join("log.json");
        std::fs::write(
            &script,
            r#"
import json, sys
log_path = sys.argv[1]
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def recv():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, _, v = line.decode().partition(":")
        if k.lower() == "content-length":
            length = int(v)
    return json.loads(sys.stdin.buffer.read(length))

recorded = {}
while True:
    msg = recv()
    if msg is None:
        break
    m = msg.get("method")
    if m is None and msg.get("id") == 99:
        recorded["config_reply"] = msg["result"]
    elif m == "initialize":
        # Default UTF-16 encoding (omitted positionEncoding)
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {}}})
    elif m == "initialized":
        # Ask client for 3 configuration items
        send({"jsonrpc": "2.0", "id": 99, "method": "workspace/configuration", "params": {"items": [{}, {}, {}]}})
    elif m == "textDocument/definition":
        pos = msg["params"]["position"]
        recorded["def_pos"] = pos
        uri = msg["params"]["textDocument"]["uri"]
        send({"jsonrpc": "2.0", "id": msg["id"], "result": [{
            "uri": uri,
            "range": {
                "start": {"line": pos["line"], "character": pos["character"]},
                "end": {"line": pos["line"], "character": pos["character"] + 6}
            }
        }]})
    elif m == "shutdown":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif m == "exit":
        break
open(log_path, "w").write(json.dumps(recorded))
"#,
        )
        .unwrap();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![script.display().to_string(), log.display().to_string()],
            kind: ServerKind::RustAnalyzer,
            options: Value::Null,
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let client = Client::start(spec, &root, tx).await.unwrap();
        let file = root.join("main.ts");
        let line = "// café 🚀 target()";
        let target_utf8 = line.find("target").unwrap() as u32;
        let target_utf16 = line[..target_utf8 as usize].encode_utf16().count() as u32;
        client.did_open(&file, line).await;

        let locs = client.definition(&file, 0, target_utf8).await.unwrap();
        assert_eq!(locs.len(), 1);
        assert_eq!(locs[0].range.start.character, target_utf8);
        assert_eq!(locs[0].range.end.character, target_utf8 + 6);

        client.shutdown().await;
        let recorded: Value =
            serde_json::from_str(&std::fs::read_to_string(&log).unwrap()).unwrap();
        assert_eq!(recorded["config_reply"], json!([{}, {}, {}]));
        assert_eq!(recorded["def_pos"]["character"], json!(target_utf16));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_symbol_picks_handles_symlinks_utf16_disk_reads_and_prioritization() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let real_canon = std::fs::canonicalize(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real_canon, &link).unwrap();

        let src_dir = real_canon.join("src");
        std::fs::create_dir(&src_dir).unwrap();
        let line = "// café 🚀 target()";
        let target_utf8 = line.find("target").unwrap() as u32;
        let target_utf16 = line[..target_utf8 as usize].encode_utf16().count() as u32;
        assert_ne!(target_utf8, target_utf16);
        let file = src_dir.join("main.ts");
        std::fs::write(&file, format!("// first\n{line}\n")).unwrap();

        let script = dir.path().join("utf16_ws.py");
        std::fs::write(
            &script,
            r#"
import json, sys
file_uri = sys.argv[1]
target_col = int(sys.argv[2])
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def recv():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, _, v = line.decode().partition(":")
        if k.lower() == "content-length":
            length = int(v)
    return json.loads(sys.stdin.buffer.read(length))

while True:
    msg = recv()
    if msg is None:
        break
    m = msg.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {}}})
    elif m == "workspace/symbol":
        out = [
            {
                "name": f"zz_filler_{i}",
                "kind": 12,
                "location": {
                    "uri": file_uri,
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 0, "character": 1},
                    },
                },
            }
            for i in range(1100)
        ]
        out.append({
            "name": "target",
            "kind": 12,
            "containerName": "App",
            "location": {
                "uri": file_uri,
                "range": {
                    "start": {"line": 1, "character": target_col},
                    "end": {"line": 1, "character": target_col + 6},
                },
            },
        })
        send({"jsonrpc": "2.0", "id": msg["id"], "result": out})
    elif m == "shutdown":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif m == "exit":
        break
"#,
        )
        .unwrap();

        let file_uri = path_to_uri(&file).unwrap().to_string();
        let spec = ServerSpec {
            binary: PathBuf::from("python3"),
            args: vec![
                script.display().to_string(),
                file_uri,
                target_utf16.to_string(),
            ],
            kind: ServerKind::TypescriptLanguageServer,
            options: Value::Null,
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        // Start rooted at the symlink while the server replies with canonical URIs.
        let client = Client::start(spec, &link, tx).await.unwrap();

        let picks = client.workspace_symbol_picks("target").await;
        assert_eq!(picks.len(), WORKSPACE_SYMBOL_LIMIT);
        let found = picks
            .iter()
            .find(|p| p.symbol.name == "target")
            .expect("exact match kept despite appearing after >1024 filler entries");
        assert_eq!(found.path, "src/main.ts");
        assert_eq!(found.symbol.container.as_deref(), Some("App"));
        assert_eq!(found.symbol.start, Position::new(1, target_utf8));

        let cancelled = client.workspace_symbol_picks_until("target", || true).await;
        assert!(cancelled.is_empty());

        client.shutdown().await;
    }
}
