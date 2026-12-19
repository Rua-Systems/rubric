//! The built-in profiles with their real language servers, one test per
//! profile, on the four-stack fixture.
//!
//! The servers are installed in `tests/servers` (never globally):
//! `npm ci --prefix crates/core/tests/servers`.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rubric_core::fs::{FileSystem, LocalFs};
use rubric_core::location::{Host, Location};
use rubric_core::lsp::{
	self, LspManager, ManagerEvent, RestartPolicy, ServerKey, ServerSpec, ServerStatus,
};
use rubric_core::profile::{self, Profile};
use rubric_core::runtime;
use tokio::sync::mpsc;

fn servers_bin() -> String {
	let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/servers/node_modules/.bin");
	assert!(
		bin.join("typescript-language-server").exists(),
		"the test language servers are not installed; run: npm ci --prefix crates/core/tests/servers"
	);
	bin.to_string_lossy().into_owned()
}

fn servers_modules() -> String {
	Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("tests/servers/node_modules")
		.to_string_lossy()
		.into_owned()
}

fn stacks() -> PathBuf {
	Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stacks")
}

fn profile(id: &str) -> Arc<Profile> {
	profile::merge(Vec::new(), Vec::new(), profile::built_in())
		.into_iter()
		.find(|profile| profile.id == id)
		.unwrap()
}

/// Starts one of the profile's servers in `folder` and opens `file`;
/// returns the diagnostics' messages.
fn diagnostics_from(
	profile_id: &str,
	server: &str,
	folder: &str,
	file: &str,
	language: &str,
) -> Vec<String> {
	let profile = profile(profile_id);
	let mut config = profile.file.lsp[server].clone();
	// The Angular server looks for TypeScript and the Angular language
	// service in these folders; the profile uses the project's own.
	for arg in config.command.iter_mut() {
		if arg == "." {
			*arg = servers_modules();
		}
	}
	let spec = ServerSpec {
		name: server.into(),
		config,
		extra_path: vec![servers_bin()],
	};
	let folder = Location::local(stacks().join(folder));
	let file = folder.join(file);
	let text: Arc<str> = Arc::from(std::fs::read_to_string(file.path()).unwrap().as_str());
	runtime::handle().block_on(async {
		let (manager, mut events) = LspManager::new(RestartPolicy::default());
		let fs: Arc<dyn FileSystem> = Arc::new(LocalFs::new());
		let key = ServerKey {
			host: Host::Local,
			root: folder.path().to_string(),
			name: server.into(),
		};
		let handle = manager.server(key, spec, fs);
		let language_id = lsp::language_id(language, file.file_name().unwrap());
		handle.open(&file, &language_id, 1, text);
		let messages = wait_for_errors(&mut events, &file).await;
		assert_eq!(handle.status(), ServerStatus::Running);
		manager.shutdown_all().await;
		messages
	})
}

async fn wait_for_errors(
	events: &mut mpsc::UnboundedReceiver<ManagerEvent>,
	file: &Location,
) -> Vec<String> {
	tokio::time::timeout(Duration::from_secs(90), async {
		loop {
			match events.recv().await {
				Some(ManagerEvent::Diagnostics { params, host, .. }) => {
					let Some(location) = lsp::from_uri(&params.uri, &host) else {
						continue;
					};
					if lsp::same_file(&location, file) && !params.diagnostics.is_empty() {
						return params.diagnostics.into_iter().map(|d| d.message).collect();
					}
				}
				Some(ManagerEvent::Status {
					status: ServerStatus::Failed(message),
					..
				}) => panic!("{message}"),
				Some(ManagerEvent::Status {
					status: ServerStatus::Missing { program, .. },
					..
				}) => {
					panic!("{program} is missing")
				}
				Some(_) => {}
				None => panic!("the manager stopped"),
			}
		}
	})
	.await
	.expect("diagnostics from the real server")
}

fn has_type_error(messages: &[String], from: &str, to: &str) -> bool {
	messages.iter().any(|message| {
		message.contains(&format!("'{from}'")) && message.contains(&format!("'{to}'"))
	})
}

#[test]
fn angular_profile_typescript_and_angular_servers() {
	let messages = diagnostics_from(
		"angular",
		"typescript",
		"angular-app",
		"src/app/app.component.ts",
		"typescript",
	);
	assert!(
		has_type_error(&messages, "string", "number"),
		"{messages:?}"
	);
	// The Angular server itself starts and answers on the template.
	let profile = profile("angular");
	let mut config = profile.file.lsp["angular"].clone();
	for arg in config.command.iter_mut() {
		if arg == "." {
			*arg = servers_modules();
		}
	}
	runtime::handle().block_on(async {
		let (manager, _events) = LspManager::new(RestartPolicy::default());
		let folder = Location::local(stacks().join("angular-app"));
		let server = manager.server(
			ServerKey {
				host: Host::Local,
				root: folder.path().to_string(),
				name: "angular".into(),
			},
			ServerSpec {
				name: "angular".into(),
				config,
				extra_path: vec![servers_bin()],
			},
			Arc::new(LocalFs::new()),
		);
		let file = folder.join("src/app/app.component.html");
		server.open(&file, "html", 1, Arc::from("<h1>{{ title }}</h1>\n"));
		let client = tokio::time::timeout(Duration::from_secs(90), server.ready())
			.await
			.expect("the Angular server started")
			.expect("the Angular server is running");
		assert!(client.capabilities().completion_provider.is_some());
		manager.shutdown_all().await;
	});
}

#[test]
fn react_profile_typescript_server() {
	let messages = diagnostics_from("react", "typescript", "react-app", "src/App.tsx", "tsx");
	assert!(
		has_type_error(&messages, "number", "string"),
		"{messages:?}"
	);
}

#[test]
fn sveltekit_profile_svelte_server() {
	let messages = diagnostics_from(
		"sveltekit",
		"svelte",
		"svelte-app",
		"src/routes/+page.svelte",
		"svelte",
	);
	assert!(
		has_type_error(&messages, "number", "string"),
		"{messages:?}"
	);
}

#[test]
fn node_profile_typescript_server() {
	let messages = diagnostics_from(
		"node",
		"typescript",
		"node-api",
		"lib/greet.ts",
		"typescript",
	);
	assert!(
		has_type_error(&messages, "string", "number"),
		"{messages:?}"
	);
}
