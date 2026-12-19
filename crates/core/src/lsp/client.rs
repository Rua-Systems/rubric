//! One running language server, spoken to over stdio.
//!
//! The process is started through the [`FileSystem`] of the host that holds
//! the files, so a server for a remote project runs on the remote machine.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use lsp_types::notification::Notification;
use lsp_types::request::Request;
use lsp_types::{ClientCapabilities, InitializeParams, InitializeResult, ServerCapabilities, Uri};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, BufReader};
use tokio::sync::{mpsc, oneshot, watch};

use super::position::Encoding;
use super::transport::{read_message, write_message};
use crate::completion::CancelToken;
use crate::fs::{CommandSpec, FileSystem, ProcessControl};

/// How long a request may take before it is given up.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Servers can be slow to start (indexing, `node` warming up).
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(90);
/// Kept from the end of the server's stderr, for error messages.
const STDERR_TAIL: usize = 4096;

/// What a server sends on its own.
#[derive(Clone, Debug)]
pub enum ServerMessage {
	Diagnostics(lsp_types::PublishDiagnosticsParams),
	/// `window/showMessage` of type error or warning.
	Message(String),
}

/// A request failed.
#[derive(Debug)]
pub enum RequestError {
	Cancelled,
	TimedOut,
	/// The server ended.
	Closed,
	Server {
		code: i64,
		message: String,
	},
}

impl std::error::Error for RequestError {}

impl std::fmt::Display for RequestError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Cancelled => f.write_str("the request was cancelled"),
			Self::TimedOut => f.write_str("the language server did not answer in time"),
			Self::Closed => f.write_str("the language server stopped"),
			Self::Server { code, message } => {
				write!(f, "the language server failed ({code}): {message}")
			}
		}
	}
}

type Pending = Mutex<HashMap<i64, oneshot::Sender<Result<Value, RequestError>>>>;

/// How the server process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
	pub code: Option<i32>,
	/// The end of what the server wrote to stderr.
	pub stderr: String,
}

pub struct StartOptions {
	pub name: String,
	pub command: CommandSpec,
	/// The folder the server works in, as the server's machine names it.
	pub root_uri: Uri,
	pub root_name: String,
	pub initialization_options: Option<Value>,
	/// Answers `workspace/configuration` and is sent with
	/// `workspace/didChangeConfiguration`.
	pub settings: Option<Value>,
}

pub struct LspClient {
	name: String,
	outgoing: mpsc::UnboundedSender<Value>,
	pending: Arc<Pending>,
	next_id: AtomicI64,
	capabilities: ServerCapabilities,
	encoding: Encoding,
	control: Arc<dyn ProcessControl>,
	exit: watch::Receiver<Option<Exit>>,
}

impl LspClient {
	/// Starts the server and completes the `initialize` handshake. Messages
	/// the server sends on its own go to `messages`.
	pub async fn start(
		fs: Arc<dyn FileSystem>,
		options: StartOptions,
		messages: mpsc::UnboundedSender<ServerMessage>,
	) -> anyhow::Result<Arc<Self>> {
		let mut process = fs
			.spawn(options.command.clone())
			.await
			.with_context(|| format!("cannot start {}", options.command.program))?;
		let control: Arc<dyn ProcessControl> = Arc::from(process.control);
		let stdin = process.stdin.take().context("the server has no stdin")?;
		let stdout = process.stdout.take().context("the server has no stdout")?;
		let stderr = process.stderr.take();

		let pending: Arc<Pending> = Arc::default();
		let (outgoing, mut queue) = mpsc::unbounded_channel::<Value>();
		let (exit_tx, exit) = watch::channel(None);
		let tail = Arc::new(Mutex::new(String::new()));
		let name = options.name.clone();

		// Writer.
		crate::runtime::handle().spawn(async move {
			let mut stdin = stdin;
			while let Some(message) = queue.recv().await {
				if write_message(&mut stdin, &message).await.is_err() {
					break;
				}
			}
		});

		// Stderr: logged and kept for error messages.
		if let Some(mut stderr) = stderr {
			let tail = tail.clone();
			let name = name.clone();
			crate::runtime::handle().spawn(async move {
				let mut buffer = [0u8; 4096];
				while let Ok(read) = stderr.read(&mut buffer).await {
					if read == 0 {
						break;
					}
					let text = String::from_utf8_lossy(&buffer[..read]);
					log::debug!("{name} stderr: {}", text.trim_end());
					let mut tail = tail.lock();
					tail.push_str(&text);
					if tail.len() > STDERR_TAIL {
						let cut = tail.ceil_char_boundary(tail.len() - STDERR_TAIL);
						tail.drain(..cut);
					}
				}
			});
		}

		// Reader: responses, server requests and notifications.
		{
			let pending = pending.clone();
			let outgoing = outgoing.clone();
			let settings = options.settings.clone();
			let root_uri = options.root_uri.clone();
			let root_name = options.root_name.clone();
			let name = name.clone();
			let control = control.clone();
			let tail = tail.clone();
			crate::runtime::handle().spawn(async move {
				let mut reader = BufReader::new(stdout);
				loop {
					match read_message(&mut reader).await {
						Ok(Some(message)) => dispatch(
							message,
							&pending,
							&outgoing,
							&messages,
							settings.as_ref(),
							&root_uri,
							&root_name,
							&name,
						),
						Ok(None) => break,
						Err(err) => {
							log::warn!("{name}: unreadable message: {err:#}");
							break;
						}
					}
				}
				// The output ended: the server is gone or broken.
				for (_, waiter) in pending.lock().drain() {
					let _ = waiter.send(Err(RequestError::Closed));
				}
				let code = tokio::time::timeout(Duration::from_secs(5), control.wait())
					.await
					.ok()
					.and_then(Result::ok)
					.flatten();
				let stderr = tail.lock().clone();
				let _ = exit_tx.send(Some(Exit { code, stderr }));
			});
		}

		let mut client = Self {
			name: options.name.clone(),
			outgoing,
			pending,
			next_id: AtomicI64::new(1),
			capabilities: ServerCapabilities::default(),
			encoding: Encoding::Utf16,
			control,
			exit,
		};
		let initialize = client.initialize(&options);
		let result = tokio::select! {
			result = tokio::time::timeout(INITIALIZE_TIMEOUT, initialize) => result,
			exit = wait_exit(client.exit.clone()) => {
				return Err(anyhow::anyhow!(StartFailure(exit)));
			}
		};
		let result = match result {
			Ok(Ok(result)) => result,
			Ok(Err(err)) => {
				let exit = client.exit.borrow().clone();
				client.control.kill_tree().await.ok();
				if let Some(exit) = exit {
					return Err(anyhow::anyhow!(StartFailure(exit)));
				}
				return Err(err.context(format!("{} did not start", options.name)));
			}
			Err(_) => {
				client.control.kill_tree().await.ok();
				anyhow::bail!("{} did not answer `initialize` in time", options.name);
			}
		};
		client.encoding = Encoding::from_lsp(result.capabilities.position_encoding.as_ref());
		client.capabilities = result.capabilities;
		client.notify::<lsp_types::notification::Initialized>(lsp_types::InitializedParams {});
		if let Some(settings) = options.settings {
			client.notify::<lsp_types::notification::DidChangeConfiguration>(
				lsp_types::DidChangeConfigurationParams { settings },
			);
		}
		Ok(Arc::new(client))
	}

	async fn initialize(&self, options: &StartOptions) -> anyhow::Result<InitializeResult> {
		#[allow(deprecated)]
		let params = InitializeParams {
			process_id: Some(std::process::id()),
			root_uri: Some(options.root_uri.clone()),
			initialization_options: options.initialization_options.clone(),
			capabilities: client_capabilities(),
			workspace_folders: Some(vec![lsp_types::WorkspaceFolder {
				uri: options.root_uri.clone(),
				name: options.root_name.clone(),
			}]),
			client_info: Some(lsp_types::ClientInfo {
				name: crate::APP_NAME.into(),
				version: Some(env!("CARGO_PKG_VERSION").into()),
			}),
			locale: None,
			..Default::default()
		};
		Ok(self
			.request::<lsp_types::request::Initialize>(params, None)
			.await?)
	}

	pub fn name(&self) -> &str {
		&self.name
	}

	pub fn capabilities(&self) -> &ServerCapabilities {
		&self.capabilities
	}

	pub fn encoding(&self) -> Encoding {
		self.encoding
	}

	/// The exit of the server process, once it has ended.
	pub fn exit(&self) -> watch::Receiver<Option<Exit>> {
		self.exit.clone()
	}

	pub fn is_running(&self) -> bool {
		self.exit.borrow().is_none()
	}

	pub fn notify<N: Notification>(&self, params: N::Params) {
		let message = json!({"jsonrpc": "2.0", "method": N::METHOD, "params": params});
		let _ = self.outgoing.send(message);
	}

	/// Sends a request and waits for its answer. Cancelling the token sends
	/// `$/cancelRequest` and returns at once.
	pub async fn request<R: Request>(
		&self,
		params: R::Params,
		cancel: Option<&CancelToken>,
	) -> Result<R::Result, RequestError> {
		let value = self
			.request_raw(
				R::METHOD,
				serde_json::to_value(params).unwrap_or(Value::Null),
				cancel,
			)
			.await?;
		serde_json::from_value(value).map_err(|err| RequestError::Server {
			code: 0,
			message: format!("unexpected answer to {}: {err}", R::METHOD),
		})
	}

	pub async fn request_raw(
		&self,
		method: &str,
		params: Value,
		cancel: Option<&CancelToken>,
	) -> Result<Value, RequestError> {
		if !self.is_running() {
			return Err(RequestError::Closed);
		}
		let id = self.next_id.fetch_add(1, Ordering::SeqCst);
		let (answer, reply) = oneshot::channel();
		self.pending.lock().insert(id, answer);
		let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
		if self.outgoing.send(message).is_err() {
			self.pending.lock().remove(&id);
			return Err(RequestError::Closed);
		}
		let cancelled = async {
			match cancel {
				Some(token) => token.cancelled().await,
				None => std::future::pending().await,
			}
		};
		tokio::select! {
			result = tokio::time::timeout(REQUEST_TIMEOUT, reply) => match result {
				Ok(Ok(answer)) => answer,
				Ok(Err(_)) => Err(RequestError::Closed),
				Err(_) => {
					self.forget(id);
					Err(RequestError::TimedOut)
				}
			},
			_ = cancelled => {
				self.forget(id);
				Err(RequestError::Cancelled)
			}
		}
	}

	fn forget(&self, id: i64) {
		if self.pending.lock().remove(&id).is_some() {
			self.notify::<lsp_types::notification::Cancel>(lsp_types::CancelParams {
				id: lsp_types::NumberOrString::Number(id as i32),
			});
		}
	}

	/// Asks the server to end, then makes sure it and its children are gone.
	pub async fn shutdown(&self) {
		if self.is_running() {
			let polite = async {
				let _ = self.request::<lsp_types::request::Shutdown>((), None).await;
				self.notify::<lsp_types::notification::Exit>(());
				wait_exit(self.exit.clone()).await;
			};
			let _ = tokio::time::timeout(Duration::from_secs(3), polite).await;
		}
		// Children of the server (such as tsserver) may outlive it.
		let _ = self.control.kill_tree().await;
	}
}

/// The server ended before it was ready.
#[derive(Debug)]
pub struct StartFailure(pub Exit);

impl std::fmt::Display for StartFailure {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self.0.code {
			Some(code) => write!(f, "the language server exited with code {code}")?,
			None => f.write_str("the language server stopped")?,
		}
		let stderr = self.0.stderr.trim();
		if !stderr.is_empty() {
			let last = stderr.lines().last().unwrap_or_default();
			write!(f, ": {last}")?;
		}
		Ok(())
	}
}

impl std::error::Error for StartFailure {}

async fn wait_exit(mut exit: watch::Receiver<Option<Exit>>) -> Exit {
	loop {
		if let Some(exit) = exit.borrow_and_update().clone() {
			return exit;
		}
		if exit.changed().await.is_err() {
			return Exit {
				code: None,
				stderr: String::new(),
			};
		}
	}
}

#[allow(clippy::too_many_arguments)]
fn dispatch(
	message: Value,
	pending: &Pending,
	outgoing: &mpsc::UnboundedSender<Value>,
	messages: &mpsc::UnboundedSender<ServerMessage>,
	settings: Option<&Value>,
	root_uri: &Uri,
	root_name: &str,
	name: &str,
) {
	let method = message.get("method").and_then(Value::as_str);
	let id = message.get("id").cloned();
	match (method, id) {
		// A response to one of our requests.
		(None, Some(id)) => {
			let Some(id) = id.as_i64() else {
				return;
			};
			let Some(waiter) = pending.lock().remove(&id) else {
				return;
			};
			let answer = if let Some(error) = message.get("error") {
				Err(RequestError::Server {
					code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
					message: error
						.get("message")
						.and_then(Value::as_str)
						.unwrap_or("")
						.to_string(),
				})
			} else {
				Ok(message.get("result").cloned().unwrap_or(Value::Null))
			};
			let _ = waiter.send(answer);
		}
		// A request from the server.
		(Some(method), Some(id)) => {
			let params = message.get("params").cloned().unwrap_or(Value::Null);
			let result = match method {
				"workspace/configuration" => {
					let items = params
						.get("items")
						.and_then(Value::as_array)
						.cloned()
						.unwrap_or_default();
					Ok(Value::Array(
						items
							.iter()
							.map(|item| {
								let section = item.get("section").and_then(Value::as_str);
								settings_section(settings, section)
							})
							.collect(),
					))
				}
				"workspace/workspaceFolders" => Ok(json!([{"uri": root_uri, "name": root_name}])),
				"client/registerCapability"
				| "client/unregisterCapability"
				| "window/workDoneProgress/create"
				| "window/showMessageRequest"
				| "workspace/semanticTokens/refresh"
				| "workspace/inlayHint/refresh"
				| "workspace/codeLens/refresh"
				| "workspace/diagnostic/refresh" => Ok(Value::Null),
				"workspace/applyEdit" => Ok(json!({"applied": false})),
				_ => Err(json!({"code": -32601, "message": format!("{method} is not supported")})),
			};
			let response = match result {
				Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
				Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
			};
			let _ = outgoing.send(response);
		}
		(Some(method), None) => match method {
			"textDocument/publishDiagnostics" => {
				if let Some(params) = message.get("params").cloned()
					&& let Ok(params) = serde_json::from_value(params)
				{
					let _ = messages.send(ServerMessage::Diagnostics(params));
				}
			}
			"window/showMessage" => {
				let params = message.get("params");
				let kind = params
					.and_then(|p| p.get("type"))
					.and_then(Value::as_i64)
					.unwrap_or(4);
				let text = params
					.and_then(|p| p.get("message"))
					.and_then(Value::as_str)
					.unwrap_or("");
				if kind <= 2 {
					let _ = messages.send(ServerMessage::Message(format!("{name}: {text}")));
				} else {
					log::info!("{name}: {text}");
				}
			}
			"window/logMessage" => {
				let text = message
					.pointer("/params/message")
					.and_then(Value::as_str)
					.unwrap_or("");
				log::debug!("{name}: {text}");
			}
			_ => {}
		},
		(None, None) => {}
	}
}

/// The part of the settings a `workspace/configuration` item asks for.
fn settings_section(settings: Option<&Value>, section: Option<&str>) -> Value {
	let Some(settings) = settings else {
		return Value::Null;
	};
	let Some(section) = section.filter(|section| !section.is_empty()) else {
		return settings.clone();
	};
	let mut current = settings;
	for part in section.split('.') {
		match current.get(part) {
			Some(next) => current = next,
			None => return Value::Null,
		}
	}
	current.clone()
}

fn client_capabilities() -> ClientCapabilities {
	serde_json::from_value(json!({
		"general": {"positionEncodings": ["utf-16"]},
		"workspace": {
			"configuration": true,
			"workspaceFolders": true,
			"didChangeConfiguration": {"dynamicRegistration": false}
		},
		"textDocument": {
			"synchronization": {"didSave": true, "dynamicRegistration": false},
			"completion": {
				"completionItem": {
					"snippetSupport": true,
					"insertReplaceSupport": false,
					"documentationFormat": ["markdown", "plaintext"],
					"resolveSupport": {"properties": []}
				},
				"contextSupport": true
			},
			"hover": {"contentFormat": ["markdown", "plaintext"]},
			"definition": {"linkSupport": true},
			"formatting": {"dynamicRegistration": false},
			"publishDiagnostics": {"relatedInformation": false, "versionSupport": true}
		},
		"window": {"workDoneProgress": false, "showDocument": {"support": false}}
	}))
	.expect("valid client capabilities")
}
