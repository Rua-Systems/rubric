//! Language server tests against a fake server written in Node.js
//! (`tests/fixtures/fake-lsp.js`).
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lsp_types::Position;
use rubric_core::completion::CancelToken;
use rubric_core::config::LspServerConfig;
use rubric_core::fs::{FileSystem, LocalFs};
use rubric_core::location::{Host, Location};
use rubric_core::lsp::{
	Encoding, LineIndex, LspManager, ManagerEvent, RequestError, RestartPolicy, Server, ServerKey,
	ServerSpec, ServerStatus, to_uri,
};
use rubric_core::runtime;
use serde_json::Value;
use tokio::sync::mpsc;

fn fake_server() -> String {
	Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("tests/fixtures/fake-lsp.js")
		.to_string_lossy()
		.into_owned()
}

struct Fixture {
	dir: tempfile::TempDir,
	log: PathBuf,
}

impl Fixture {
	fn new() -> Self {
		let dir = tempfile::tempdir().unwrap();
		let log = dir.path().join("server-log.jsonl");
		Self { dir, log }
	}

	fn root(&self) -> String {
		self.dir
			.path()
			.join("çalışma alanı")
			.to_string_lossy()
			.into_owned()
	}

	fn spec(&self) -> ServerSpec {
		std::fs::create_dir_all(self.root()).unwrap();
		let mut config = LspServerConfig {
			command: vec!["node".into(), fake_server()],
			languages: vec!["typescript".into()],
			install: Some("npm install fake".into()),
			..Default::default()
		};
		config.env.insert(
			"FAKE_LSP_LOG".into(),
			self.log.to_string_lossy().into_owned(),
		);
		config.settings = Some(toml::from_str("[fake]\nanswer = 42\n").unwrap());
		ServerSpec {
			name: "fake".into(),
			config,
			extra_path: Vec::new(),
		}
	}

	fn key(&self) -> ServerKey {
		ServerKey {
			host: Host::Local,
			root: self.root(),
			name: "fake".into(),
		}
	}

	fn file(&self, name: &str) -> Location {
		Location::local(Path::new(&self.root()).join(name))
	}

	/// The server's log, one JSON object per line.
	fn entries(&self) -> Vec<Value> {
		std::fs::read_to_string(&self.log)
			.unwrap_or_default()
			.lines()
			.filter_map(|line| serde_json::from_str(line).ok())
			.collect()
	}

	fn count(&self, event: &str) -> usize {
		self.entries()
			.iter()
			.filter(|entry| entry["event"] == event)
			.count()
	}
}

fn fs() -> Arc<dyn FileSystem> {
	Arc::new(LocalFs::new())
}

fn fast_policy() -> RestartPolicy {
	RestartPolicy {
		attempts: 2,
		first_delay: Duration::from_millis(50),
		healthy_after: Duration::from_secs(600),
	}
}

async fn next_diagnostics(
	events: &mut mpsc::UnboundedReceiver<ManagerEvent>,
	version: i32,
) -> (Encoding, lsp_types::PublishDiagnosticsParams) {
	tokio::time::timeout(Duration::from_secs(20), async {
		loop {
			if let Some(ManagerEvent::Diagnostics {
				params, encoding, ..
			}) = events.recv().await
				&& params.version == Some(version)
			{
				return (encoding, params);
			}
		}
	})
	.await
	.expect("diagnostics arrived")
}

async fn wait_status(server: &Server, wanted: impl Fn(&ServerStatus) -> bool) -> ServerStatus {
	let mut status = server.status_watch();
	tokio::time::timeout(Duration::from_secs(30), async {
		loop {
			let current = status.borrow_and_update().clone();
			if wanted(&current) {
				return current;
			}
			status.changed().await.unwrap();
		}
	})
	.await
	.unwrap_or_else(|_| panic!("status not reached; it is {:?}", server.status()))
}

fn process_alive(pid: u64) -> bool {
	if cfg!(windows) {
		let output = std::process::Command::new("tasklist")
			.args(["/FI", &format!("PID eq {pid}"), "/NH"])
			.output()
			.unwrap();
		String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
	} else {
		std::process::Command::new("kill")
			.args(["-0", &pid.to_string()])
			.status()
			.is_ok_and(|status| status.success())
	}
}

#[test]
fn a_document_gets_diagnostics_completion_hover_definition_and_formatting() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, mut events) = LspManager::new(fast_policy());
		let server = manager.server(fixture.key(), fixture.spec(), fs());
		let file = fixture.file("ana dosya.ts");
		// An emoji counts as two UTF-16 units; Turkish letters as one.
		let text: Arc<str> = Arc::from("const ğ = \"😀\"; bad();\nlet target = 1;   \n");
		server.open(&file, "typescript", 1, text.clone());

		let (encoding, params) = next_diagnostics(&mut events, 1).await;
		assert_eq!(params.uri, to_uri(&file).unwrap());
		assert_eq!(params.diagnostics.len(), 1);
		let index = LineIndex::new(&text);
		let start = index.offset(params.diagnostics[0].range.start, encoding);
		assert_eq!(&text[start..start + 3], "bad");
		// The server counts the emoji as two units, the editor as one.
		assert_eq!(params.diagnostics[0].range.start, Position::new(0, 16));
		assert_eq!(
			index.to_chars(params.diagnostics[0].range.start, encoding),
			Position::new(0, 15)
		);

		// Edits reach the server before a request that follows them.
		let changed: Arc<str> = Arc::from("const ğ = 1;\nlet target = 1;   \n");
		server.change(&file, 2, changed.clone());
		let client = server.ready().await.expect("a running server");
		let (_, params) = next_diagnostics(&mut events, 2).await;
		assert!(params.diagnostics.is_empty());

		let uri = to_uri(&file).unwrap();
		let document = lsp_types::TextDocumentIdentifier { uri: uri.clone() };
		let position = lsp_types::TextDocumentPositionParams {
			text_document: document.clone(),
			position: Position::new(0, 6),
		};
		let completion = client
			.request::<lsp_types::request::Completion>(
				lsp_types::CompletionParams {
					text_document_position: position.clone(),
					work_done_progress_params: Default::default(),
					partial_result_params: Default::default(),
					context: None,
				},
				None,
			)
			.await
			.unwrap();
		let Some(lsp_types::CompletionResponse::List(list)) = completion else {
			panic!("a completion list");
		};
		assert_eq!(list.items[0].label, "fakeItem");
		assert_eq!(list.items[0].detail.as_deref(), Some("version 2"));
		assert_eq!(list.items[1].label, "ğüşItem");

		let hover = client
			.request::<lsp_types::request::HoverRequest>(
				lsp_types::HoverParams {
					text_document_position_params: position.clone(),
					work_done_progress_params: Default::default(),
				},
				None,
			)
			.await
			.unwrap()
			.unwrap();
		let lsp_types::HoverContents::Markup(markup) = hover.contents else {
			panic!("markdown");
		};
		assert_eq!(markup.value, "**fake** version 2 line 0");

		let definition = client
			.request::<lsp_types::request::GotoDefinition>(
				lsp_types::GotoDefinitionParams {
					text_document_position_params: position,
					work_done_progress_params: Default::default(),
					partial_result_params: Default::default(),
				},
				None,
			)
			.await
			.unwrap();
		let Some(lsp_types::GotoDefinitionResponse::Array(locations)) = definition else {
			panic!("locations");
		};
		assert_eq!(locations[0].range.start, Position::new(1, 4));

		let edits = client
			.request::<lsp_types::request::Formatting>(
				lsp_types::DocumentFormattingParams {
					text_document: document,
					options: lsp_types::FormattingOptions {
						tab_size: 4,
						insert_spaces: false,
						..Default::default()
					},
					work_done_progress_params: Default::default(),
				},
				None,
			)
			.await
			.unwrap()
			.unwrap();
		assert_eq!(edits.len(), 1);
		assert_eq!(edits[0].range.start, Position::new(1, 15));

		// The server asked for its settings and got the `fake` section.
		tokio::time::sleep(Duration::from_millis(200)).await;
		let answered = fixture
			.entries()
			.into_iter()
			.find(|entry| entry["event"] == "response")
			.expect("the configuration answer");
		assert_eq!(answered["result"], serde_json::json!([{"answer": 42}]));
		manager.shutdown_all().await;
	});
}

#[test]
fn a_slow_request_can_be_cancelled() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, _events) = LspManager::new(fast_policy());
		let server = manager.server(fixture.key(), fixture.spec(), fs());
		let file = fixture.file("slow.ts");
		server.open(&file, "typescript", 1, Arc::from("SLOW"));
		let client = server.ready().await.unwrap();
		let cancel = CancelToken::new();
		let request = client.request::<lsp_types::request::Completion>(
			lsp_types::CompletionParams {
				text_document_position: lsp_types::TextDocumentPositionParams {
					text_document: lsp_types::TextDocumentIdentifier {
						uri: to_uri(&file).unwrap(),
					},
					position: Position::new(0, 0),
				},
				work_done_progress_params: Default::default(),
				partial_result_params: Default::default(),
				context: None,
			},
			Some(&cancel),
		);
		let started = std::time::Instant::now();
		let cancel_soon = async {
			tokio::time::sleep(Duration::from_millis(100)).await;
			cancel.cancel();
		};
		let (result, ()) = tokio::join!(request, cancel_soon);
		assert!(matches!(result, Err(RequestError::Cancelled)), "{result:?}");
		assert!(started.elapsed() < Duration::from_secs(2));
		tokio::time::sleep(Duration::from_millis(200)).await;
		assert_eq!(fixture.count("$/cancelRequest"), 1);
		manager.shutdown_all().await;
	});
}

#[test]
fn one_server_per_host_folder_and_name() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, _events) = LspManager::new(fast_policy());
		let first = manager.server(fixture.key(), fixture.spec(), fs());
		let again = manager.server(fixture.key(), fixture.spec(), fs());
		assert!(Arc::ptr_eq(&first, &again));
		let mut other_key = fixture.key();
		other_key.root = format!("{}-other", fixture.root());
		std::fs::create_dir_all(&other_key.root).unwrap();
		let other = manager.server(other_key, fixture.spec(), fs());
		assert!(!Arc::ptr_eq(&first, &other));
		wait_status(&first, |status| *status == ServerStatus::Running).await;
		wait_status(&other, |status| *status == ServerStatus::Running).await;
		assert_eq!(fixture.count("initialize"), 2);
		manager.shutdown_all().await;
	});
}

#[test]
fn a_crashed_server_restarts_with_its_documents_then_gives_up() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, mut events) = LspManager::new(fast_policy());
		let server = manager.server(fixture.key(), fixture.spec(), fs());
		let file = fixture.file("a.ts");
		server.open(&file, "typescript", 1, Arc::from("bad"));
		next_diagnostics(&mut events, 1).await;

		// One crash: restarted, and the document is opened again.
		server.change(&file, 2, Arc::from("CRASH_NOW"));
		wait_status(&server, |status| {
			matches!(status, ServerStatus::Restarting { .. })
		})
		.await;
		server.change(&file, 3, Arc::from("bad bad"));
		let (_, params) = next_diagnostics(&mut events, 3).await;
		assert_eq!(
			params.diagnostics.len(),
			2,
			"the restarted server got the latest text"
		);
		assert_eq!(server.status(), ServerStatus::Running);

		// Crashing every time: it stops after the allowed attempts.
		server.change(&file, 4, Arc::from("CRASH_NOW"));
		let status = wait_status(&server, |status| matches!(status, ServerStatus::Failed(_))).await;
		let ServerStatus::Failed(message) = status else {
			unreachable!()
		};
		assert!(message.contains("stopped after crashing"), "{message}");
		assert!(message.contains("code 3"), "{message}");
		assert_eq!(fixture.count("crash"), 3);
		manager.shutdown_all().await;
	});
}

#[test]
fn a_missing_server_says_how_to_install_it() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, _events) = LspManager::new(fast_policy());
		let mut spec = fixture.spec();
		spec.config.command = vec!["rubric-no-such-language-server".into(), "--stdio".into()];
		let server = manager.server(fixture.key(), spec, fs());
		let status = wait_status(&server, |status| {
			matches!(status, ServerStatus::Missing { .. })
		})
		.await;
		assert_eq!(
			status,
			ServerStatus::Missing {
				program: "rubric-no-such-language-server".into(),
				install: Some("npm install fake".into()),
			}
		);
		manager.shutdown_all().await;
	});
}

#[test]
fn stopping_ends_the_server_and_its_children() {
	runtime::handle().block_on(async {
		let fixture = Fixture::new();
		let (manager, _events) = LspManager::new(fast_policy());
		let server = manager.server(fixture.key(), fixture.spec(), fs());
		wait_status(&server, |status| *status == ServerStatus::Running).await;
		let entries = fixture.entries();
		let child = entries
			.iter()
			.find(|entry| entry["event"] == "child")
			.and_then(|entry| entry["child"].as_u64())
			.expect("the child pid");
		let pid = entries[0]["pid"].as_u64().unwrap();
		assert!(process_alive(child));
		manager.shutdown_all().await;
		assert_eq!(server.status(), ServerStatus::Stopped);
		let deadline = std::time::Instant::now() + Duration::from_secs(10);
		while (process_alive(pid) || process_alive(child)) && std::time::Instant::now() < deadline {
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
		assert!(!process_alive(pid), "the server ended");
		assert!(!process_alive(child), "the server's child ended");
		assert_eq!(fixture.count("shutdown"), 1);
	});
}
