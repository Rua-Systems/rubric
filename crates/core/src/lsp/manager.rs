//! Language servers by host, project folder and server name. A server starts
//! when the first file it handles opens and stays running, even when the
//! user switches to files it does not handle.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lsp_types::Uri;
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

use super::client::{LspClient, ServerMessage, StartFailure, StartOptions};
use super::position::Encoding;
use super::uri::to_uri;
use crate::config::LspServerConfig;
use crate::fs::{CommandSpec, FileSystem};
use crate::location::{Host, Location};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerKey {
	pub host: Host,
	/// The project folder the server works in.
	pub root: String,
	pub name: String,
}

/// What to start.
#[derive(Clone, Debug)]
pub struct ServerSpec {
	pub name: String,
	pub config: LspServerConfig,
	/// Extra folders searched for the program, such as a trusted project's
	/// `node_modules/.bin`.
	pub extra_path: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
	Starting,
	Running,
	/// Restarting after a crash.
	Restarting {
		attempt: u32,
	},
	/// The program is not installed.
	Missing {
		program: String,
		install: Option<String>,
	},
	/// Gave up after crashing too often, or could not start.
	Failed(String),
	Stopped,
}

#[derive(Clone, Debug)]
pub enum ManagerEvent {
	Diagnostics {
		host: Host,
		server: String,
		encoding: Encoding,
		params: lsp_types::PublishDiagnosticsParams,
	},
	Status {
		key: ServerKey,
		status: ServerStatus,
	},
	Message(String),
}

/// How crashed servers are restarted.
#[derive(Clone, Copy, Debug)]
pub struct RestartPolicy {
	/// Restarts after crashes before giving up.
	pub attempts: u32,
	/// The wait before the first restart; it doubles after each.
	pub first_delay: Duration,
	/// A server that ran this long gets its attempts back.
	pub healthy_after: Duration,
}

impl Default for RestartPolicy {
	fn default() -> Self {
		Self {
			attempts: 3,
			first_delay: Duration::from_secs(1),
			healthy_after: Duration::from_secs(120),
		}
	}
}

pub struct LspManager {
	servers: Mutex<HashMap<ServerKey, Arc<Server>>>,
	events: mpsc::UnboundedSender<ManagerEvent>,
	policy: RestartPolicy,
}

impl LspManager {
	pub fn new(policy: RestartPolicy) -> (Arc<Self>, mpsc::UnboundedReceiver<ManagerEvent>) {
		let (events, receiver) = mpsc::unbounded_channel();
		(
			Arc::new(Self {
				servers: Mutex::new(HashMap::new()),
				events,
				policy,
			}),
			receiver,
		)
	}

	/// The server for `key`, started if it is not running yet.
	pub fn server(&self, key: ServerKey, spec: ServerSpec, fs: Arc<dyn FileSystem>) -> Arc<Server> {
		let mut servers = self.servers.lock();
		if let Some(server) = servers.get(&key) {
			return server.clone();
		}
		let server = Server::start(key.clone(), spec, fs, self.events.clone(), self.policy);
		servers.insert(key, server.clone());
		server
	}

	/// The server for `key`, if it was started.
	pub fn get(&self, key: &ServerKey) -> Option<Arc<Server>> {
		self.servers.lock().get(key).cloned()
	}

	pub fn servers(&self) -> Vec<Arc<Server>> {
		self.servers.lock().values().cloned().collect()
	}

	/// Stops every server and the processes they started.
	pub async fn shutdown_all(&self) {
		let servers: Vec<_> = self
			.servers
			.lock()
			.drain()
			.map(|(_, server)| server)
			.collect();
		let stops = servers.iter().map(|server| server.shutdown());
		futures_join_all(stops).await;
	}

	/// Stops the servers of one host, when it is disconnected for good.
	pub async fn shutdown_host(&self, host: &Host) {
		let servers: Vec<_> = {
			let mut map = self.servers.lock();
			let keys: Vec<_> = map
				.keys()
				.filter(|key| &key.host == host)
				.cloned()
				.collect();
			keys.into_iter()
				.filter_map(|key| map.remove(&key))
				.collect()
		};
		futures_join_all(servers.iter().map(|server| server.shutdown())).await;
	}
}

async fn futures_join_all<F: Future<Output = ()>>(futures: impl IntoIterator<Item = F>) {
	let mut set = Vec::new();
	for future in futures {
		set.push(Box::pin(future));
	}
	for future in set {
		future.await;
	}
}

enum Op {
	Open {
		uri: Uri,
		language_id: String,
		version: i32,
		text: Arc<str>,
	},
	Change {
		uri: Uri,
		version: i32,
		text: Arc<str>,
	},
	Save {
		uri: Uri,
	},
	Close {
		uri: Uri,
	},
	Flush(oneshot::Sender<()>),
	Shutdown(oneshot::Sender<()>),
}

struct Doc {
	uri: Uri,
	language_id: String,
	version: i32,
	text: Arc<str>,
}

/// One server: documents are kept here so a restarted server gets them
/// back.
pub struct Server {
	key: ServerKey,
	ops: mpsc::UnboundedSender<Op>,
	status: watch::Receiver<ServerStatus>,
	client: watch::Receiver<Option<Arc<LspClient>>>,
}

impl Server {
	fn start(
		key: ServerKey,
		spec: ServerSpec,
		fs: Arc<dyn FileSystem>,
		events: mpsc::UnboundedSender<ManagerEvent>,
		policy: RestartPolicy,
	) -> Arc<Self> {
		let (ops, receiver) = mpsc::unbounded_channel();
		let (status_tx, status) = watch::channel(ServerStatus::Starting);
		let (client_tx, client) = watch::channel(None);
		let actor = Actor {
			key: key.clone(),
			spec,
			fs,
			events,
			policy,
			status: status_tx,
			client: client_tx,
			docs: HashMap::new(),
			waiting: Vec::new(),
		};
		crate::runtime::handle().spawn(actor.run(receiver));
		Arc::new(Self {
			key,
			ops,
			status,
			client,
		})
	}

	pub fn key(&self) -> &ServerKey {
		&self.key
	}

	pub fn status(&self) -> ServerStatus {
		self.status.borrow().clone()
	}

	pub fn status_watch(&self) -> watch::Receiver<ServerStatus> {
		self.status.clone()
	}

	pub fn open(&self, location: &Location, language_id: &str, version: i32, text: Arc<str>) {
		if let Ok(uri) = to_uri(location) {
			let _ = self.ops.send(Op::Open {
				uri,
				language_id: language_id.to_string(),
				version,
				text,
			});
		}
	}

	pub fn change(&self, location: &Location, version: i32, text: Arc<str>) {
		if let Ok(uri) = to_uri(location) {
			let _ = self.ops.send(Op::Change { uri, version, text });
		}
	}

	pub fn save(&self, location: &Location) {
		if let Ok(uri) = to_uri(location) {
			let _ = self.ops.send(Op::Save { uri });
		}
	}

	pub fn close(&self, location: &Location) {
		if let Ok(uri) = to_uri(location) {
			let _ = self.ops.send(Op::Close { uri });
		}
	}

	/// The running client, once every document change sent before this call
	/// has reached it. `None` if the server is not running (yet).
	pub async fn ready(&self) -> Option<Arc<LspClient>> {
		let (done, wait) = oneshot::channel();
		self.ops.send(Op::Flush(done)).ok()?;
		wait.await.ok()?;
		self.client.borrow().clone()
	}

	/// The running client, without waiting.
	pub fn client(&self) -> Option<Arc<LspClient>> {
		self.client.borrow().clone()
	}

	pub async fn shutdown(&self) {
		let (done, wait) = oneshot::channel();
		if self.ops.send(Op::Shutdown(done)).is_ok() {
			let _ = wait.await;
		}
	}
}

struct Actor {
	key: ServerKey,
	spec: ServerSpec,
	fs: Arc<dyn FileSystem>,
	events: mpsc::UnboundedSender<ManagerEvent>,
	policy: RestartPolicy,
	status: watch::Sender<ServerStatus>,
	client: watch::Sender<Option<Arc<LspClient>>>,
	docs: HashMap<String, Doc>,
	/// Flushes that arrived while no server was ready.
	waiting: Vec<oneshot::Sender<()>>,
}

/// What the actor does next.
enum Next {
	Continue,
	Stop(Option<oneshot::Sender<()>>),
}

impl Actor {
	fn set_status(&self, status: ServerStatus) {
		self.status.send_replace(status.clone());
		let _ = self.events.send(ManagerEvent::Status {
			key: self.key.clone(),
			status,
		});
	}

	fn options(&self) -> StartOptions {
		let config = &self.spec.config;
		let mut command = CommandSpec::new(config.command[0].clone())
			.args(config.command[1..].iter().cloned())
			.cwd(self.key.root.clone());
		command.env = config
			.env
			.iter()
			.map(|(k, v)| (k.clone(), v.clone()))
			.collect();
		command.extra_path = self.spec.extra_path.clone();
		let root = Location::new(self.key.host.clone(), self.key.root.clone());
		StartOptions {
			name: self.spec.name.clone(),
			command,
			root_uri: to_uri(&root).unwrap_or_else(|_| "file:///".parse().expect("valid URI")),
			root_name: root.file_name().unwrap_or("project").to_string(),
			initialization_options: config.initialization_options.as_ref().map(toml_to_json),
			settings: config.settings.as_ref().map(toml_to_json),
		}
	}

	/// Records a document change; with a client, also sends it.
	fn apply(&mut self, op: Op, client: Option<&LspClient>) -> Next {
		use lsp_types::notification as n;
		match op {
			Op::Open {
				uri,
				language_id,
				version,
				text,
			} => {
				if let Some(client) = client {
					client.notify::<n::DidOpenTextDocument>(lsp_types::DidOpenTextDocumentParams {
						text_document: lsp_types::TextDocumentItem {
							uri: uri.clone(),
							language_id: language_id.clone(),
							version,
							text: text.to_string(),
						},
					});
				}
				self.docs.insert(
					uri.as_str().to_string(),
					Doc {
						uri,
						language_id,
						version,
						text,
					},
				);
			}
			Op::Change { uri, version, text } => {
				let Some(doc) = self.docs.get_mut(uri.as_str()) else {
					return Next::Continue;
				};
				doc.version = version;
				doc.text = text.clone();
				if let Some(client) = client {
					client.notify::<n::DidChangeTextDocument>(
						lsp_types::DidChangeTextDocumentParams {
							text_document: lsp_types::VersionedTextDocumentIdentifier {
								uri,
								version,
							},
							content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
								range: None,
								range_length: None,
								text: text.to_string(),
							}],
						},
					);
				}
			}
			Op::Save { uri } => {
				if let Some(client) = client
					&& self.docs.contains_key(uri.as_str())
				{
					client.notify::<n::DidSaveTextDocument>(lsp_types::DidSaveTextDocumentParams {
						text_document: lsp_types::TextDocumentIdentifier { uri },
						text: None,
					});
				}
			}
			Op::Close { uri } => {
				if self.docs.remove(uri.as_str()).is_some()
					&& let Some(client) = client
				{
					client.notify::<n::DidCloseTextDocument>(
						lsp_types::DidCloseTextDocumentParams {
							text_document: lsp_types::TextDocumentIdentifier { uri },
						},
					);
				}
			}
			Op::Flush(done) => {
				if client.is_some() {
					let _ = done.send(());
				} else {
					self.waiting.push(done);
				}
			}
			Op::Shutdown(done) => return Next::Stop(Some(done)),
		}
		Next::Continue
	}

	fn release_waiting(&mut self) {
		for done in self.waiting.drain(..) {
			let _ = done.send(());
		}
	}

	/// Waits for `delay` while still keeping documents up to date.
	async fn pause(&mut self, delay: Duration, ops: &mut mpsc::UnboundedReceiver<Op>) -> Next {
		let sleep = tokio::time::sleep(delay);
		tokio::pin!(sleep);
		loop {
			tokio::select! {
				_ = &mut sleep => return Next::Continue,
				op = ops.recv() => match op {
					Some(op) => {
						if let Next::Stop(done) = self.apply(op, None) {
							return Next::Stop(done);
						}
					}
					None => return Next::Stop(None),
				},
			}
		}
	}

	/// After giving up: keep answering until shut down.
	async fn idle(mut self, mut ops: mpsc::UnboundedReceiver<Op>) {
		self.release_waiting();
		while let Some(op) = ops.recv().await {
			match op {
				Op::Flush(done) => {
					let _ = done.send(());
				}
				Op::Shutdown(done) => {
					self.set_status(ServerStatus::Stopped);
					let _ = done.send(());
					return;
				}
				other => {
					self.apply(other, None);
				}
			}
		}
	}

	async fn run(mut self, mut ops: mpsc::UnboundedReceiver<Op>) {
		let (messages_tx, mut messages) = mpsc::unbounded_channel::<ServerMessage>();
		let mut crashes = 0u32;
		loop {
			// Start the server while documents keep arriving.
			let start = LspClient::start(self.fs.clone(), self.options(), messages_tx.clone());
			tokio::pin!(start);
			let started = loop {
				tokio::select! {
					result = &mut start => break result,
					op = ops.recv() => match op {
						Some(op) => {
							if let Next::Stop(done) = self.apply(op, None) {
								self.set_status(ServerStatus::Stopped);
								self.release_waiting();
								if let Some(done) = done {
									let _ = done.send(());
								}
								// The start future is dropped; a half started
								// process ends with its pipes.
								return;
							}
						}
						None => return,
					},
				}
			};
			let client = match started {
				Ok(client) => client,
				Err(err) => {
					if let Some(program) = self.missing_program(&err) {
						log::info!("{}: {program} is not installed", self.spec.name);
						self.set_status(ServerStatus::Missing {
							program,
							install: self.spec.config.install.clone(),
						});
						self.idle(ops).await;
						return;
					}
					crashes += 1;
					if crashes > self.policy.attempts {
						self.give_up(format!("{} could not start: {err:#}", self.spec.name));
						self.idle(ops).await;
						return;
					}
					self.set_status(ServerStatus::Restarting { attempt: crashes });
					let delay = self.policy.first_delay * 2u32.pow(crashes - 1);
					if let Next::Stop(done) = self.pause(delay, &mut ops).await {
						self.finish(done);
						return;
					}
					continue;
				}
			};

			// Running: send the open documents and follow changes.
			let started_at = Instant::now();
			self.client.send_replace(Some(client.clone()));
			self.set_status(ServerStatus::Running);
			for doc in self.docs.values() {
				client.notify::<lsp_types::notification::DidOpenTextDocument>(
					lsp_types::DidOpenTextDocumentParams {
						text_document: lsp_types::TextDocumentItem {
							uri: doc.uri.clone(),
							language_id: doc.language_id.clone(),
							version: doc.version,
							text: doc.text.to_string(),
						},
					},
				);
			}
			self.release_waiting();
			let mut exit = client.exit();
			let crashed = loop {
				tokio::select! {
					op = ops.recv() => match op {
						Some(op) => {
							if let Next::Stop(done) = self.apply(op, Some(&client)) {
								client.shutdown().await;
								self.client.send_replace(None);
								self.finish(done);
								return;
							}
						}
						None => {
							client.shutdown().await;
							return;
						}
					},
					message = messages.recv() => {
						if let Some(message) = message {
							self.forward(message, client.encoding());
						}
					}
					changed = exit.changed() => {
						if changed.is_err() || exit.borrow().is_some() {
							break exit.borrow().clone();
						}
					}
				}
			};
			self.client.send_replace(None);
			// Its children may still run.
			client.shutdown().await;
			if started_at.elapsed() >= self.policy.healthy_after {
				crashes = 0;
			}
			crashes += 1;
			let reason = match &crashed {
				Some(exit) => StartFailure(exit.clone()).to_string(),
				None => "the language server stopped".into(),
			};
			log::warn!("{} crashed: {reason}", self.spec.name);
			if crashes > self.policy.attempts {
				self.give_up(format!(
					"{} stopped after crashing {} times ({reason}). Reopen the folder to try again.",
					self.spec.name, crashes
				));
				self.idle(ops).await;
				return;
			}
			self.set_status(ServerStatus::Restarting { attempt: crashes });
			let delay = self.policy.first_delay * 2u32.pow(crashes - 1);
			if let Next::Stop(done) = self.pause(delay, &mut ops).await {
				self.finish(done);
				return;
			}
		}
	}

	fn finish(&mut self, done: Option<oneshot::Sender<()>>) {
		self.set_status(ServerStatus::Stopped);
		self.release_waiting();
		if let Some(done) = done {
			let _ = done.send(());
		}
	}

	fn give_up(&self, message: String) {
		log::warn!("{message}");
		self.set_status(ServerStatus::Failed(message.clone()));
		let _ = self.events.send(ManagerEvent::Message(message));
	}

	fn forward(&self, message: ServerMessage, encoding: Encoding) {
		let event = match message {
			ServerMessage::Diagnostics(params) => ManagerEvent::Diagnostics {
				host: self.key.host.clone(),
				server: self.spec.name.clone(),
				encoding,
				params,
			},
			ServerMessage::Message(text) => ManagerEvent::Message(text),
		};
		let _ = self.events.send(event);
	}

	/// The program, when starting failed because it is not installed.
	fn missing_program(&self, error: &anyhow::Error) -> Option<String> {
		let program = self.spec.config.command.first()?.clone();
		let text = format!("{error:#}");
		let missing = text.contains("was not found on PATH")
			|| text.contains("command not found")
			|| text.contains(": not found")
			|| text.contains("is not recognized")
			|| error
				.downcast_ref::<StartFailure>()
				.is_some_and(|failure| failure.0.code == Some(127));
		missing.then_some(program)
	}
}

fn toml_to_json(value: &toml::Value) -> Value {
	serde_json::to_value(value).unwrap_or(Value::Null)
}
