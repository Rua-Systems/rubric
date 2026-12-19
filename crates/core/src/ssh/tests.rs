//! SSH tests against the in-process server in `testing`.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::known_hosts;
use super::testing::{self, ScriptedPrompter, TestServer, keys};
use super::{ConnectionState, SecretRequest, SshFs, SshHost, SshOptions};
use crate::document::{self, Opened, SaveResult};
use crate::fs::{CommandSpec, FileSystem};
use crate::search::SearchQuery;

fn options() -> SshOptions {
	SshOptions {
		keepalive: Duration::from_secs(1),
		connect_timeout: Duration::from_secs(5),
		backoff_start: Duration::from_millis(50),
		backoff_max: Duration::from_millis(200),
	}
}

struct Client {
	_dir: tempfile::TempDir,
	known_hosts: PathBuf,
	key: PathBuf,
	encrypted_key: PathBuf,
}

fn client_files() -> Client {
	let dir = tempfile::tempdir().unwrap();
	let key = dir.path().join("id_ed25519");
	std::fs::write(&key, keys::CLIENT).unwrap();
	let encrypted_key = dir.path().join("id_encrypted");
	std::fs::write(&encrypted_key, keys::CLIENT_ENCRYPTED).unwrap();
	Client {
		known_hosts: dir.path().join("known_hosts"),
		key,
		encrypted_key,
		_dir: dir,
	}
}

/// Connects with the unencrypted key and trusts the host key.
async fn connect(server: &TestServer, client: &Client) -> (Arc<SshHost>, Arc<dyn FileSystem>) {
	let prompter = ScriptedPrompter::new(true, vec![]);
	let settings = server.settings(&client.known_hosts, Some(&client.key));
	let host = SshHost::connect(settings, prompter, options())
		.await
		.unwrap();
	let fs: Arc<dyn FileSystem> = Arc::new(SshFs::new(host.clone()));
	(host, fs)
}

async fn wait_for_state(
	host: &SshHost,
	wanted: impl Fn(&ConnectionState) -> bool,
) -> ConnectionState {
	let mut state = host.state();
	tokio::time::timeout(Duration::from_secs(20), async {
		loop {
			let current = state.borrow_and_update().clone();
			if wanted(&current) {
				return current;
			}
			state.changed().await.unwrap();
		}
	})
	.await
	.expect("the connection state did not arrive")
}

fn remote(server: &TestServer, relative: &str) -> String {
	format!("{}/{relative}", server.home())
}

fn local(server: &TestServer, relative: &str) -> PathBuf {
	server.root.join(relative)
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_host_key_is_asked_once_and_saved() {
	let server = TestServer::start().await;
	let client = client_files();
	let prompter = ScriptedPrompter::new(true, vec![]);
	let settings = server.settings(&client.known_hosts, Some(&client.key));
	let host = SshHost::connect(settings.clone(), prompter.clone(), options())
		.await
		.unwrap();
	{
		let questions = prompter.host_questions.lock();
		assert_eq!(questions.len(), 1);
		assert_eq!(questions[0].address, format!("[127.0.0.1]:{}", server.port));
		assert_eq!(questions[0].algorithm, "ssh-ed25519");
		assert_eq!(
			questions[0].fingerprint,
			known_hosts::fingerprint(&server.host_public_key())
		);
	}
	assert_eq!(host.current_state(), ConnectionState::Connected);
	host.close().await;

	// Now the key is known: no question.
	let again = ScriptedPrompter::new(false, vec![]);
	let host = SshHost::connect(settings, again.clone(), options())
		.await
		.unwrap();
	assert!(again.host_questions.lock().is_empty());
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refusing_an_unknown_host_key_stops_the_connection() {
	let server = TestServer::start().await;
	let client = client_files();
	let prompter = ScriptedPrompter::new(false, vec![]);
	let settings = server.settings(&client.known_hosts, Some(&client.key));
	let error = SshHost::connect(settings, prompter, options())
		.await
		.err()
		.unwrap();
	assert!(format!("{error:#}").contains("not trusted"), "{error:#}");
	assert!(!client.known_hosts.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_host_key_blocks_without_asking() {
	let server = TestServer::start().await;
	let client = client_files();
	// The recorded key is another one.
	let other = keys::host_b().public_key().clone();
	known_hosts::learn(
		"127.0.0.1",
		server.port,
		&other,
		std::slice::from_ref(&client.known_hosts),
	)
	.unwrap();
	let prompter = ScriptedPrompter::new(true, vec![]);
	let settings = server.settings(&client.known_hosts, Some(&client.key));
	let error = SshHost::connect(settings, prompter.clone(), options())
		.await
		.err()
		.unwrap();
	let text = format!("{error:#}");
	assert!(text.contains("has changed"), "{text}");
	assert!(text.contains("line 1"), "{text}");
	assert!(
		prompter.host_questions.lock().is_empty(),
		"a changed key is never offered"
	);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_key_asks_for_its_passphrase() {
	let server = TestServer::start().await;
	let client = client_files();
	let prompter = ScriptedPrompter::new(true, vec![Some("wrong"), Some(keys::CLIENT_PASSPHRASE)]);
	let settings = server.settings(&client.known_hosts, Some(&client.encrypted_key));
	let host = SshHost::connect(settings, prompter.clone(), options())
		.await
		.unwrap();
	let requests = prompter.secret_requests.lock().clone();
	assert_eq!(
		requests,
		vec![
			SecretRequest::Passphrase {
				key: client.encrypted_key.clone()
			};
			2
		]
	);
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn password_login_retries_after_a_wrong_password() {
	let server = TestServer::start().await;
	let client = client_files();
	let prompter = ScriptedPrompter::new(true, vec![Some("nope"), Some(testing::PASSWORD)]);
	let settings = server.settings(&client.known_hosts, None);
	let host = SshHost::connect(settings, prompter.clone(), options())
		.await
		.unwrap();
	let passwords = prompter
		.secret_requests
		.lock()
		.iter()
		.filter(|request| matches!(request, SecretRequest::Password { .. }))
		.count();
	assert_eq!(passwords, 2);
	host.close().await;

	// The same password through a keyboard-interactive prompt.
	server.keyboard_interactive(true);
	let prompter = ScriptedPrompter::new(true, vec![Some(testing::PASSWORD)]);
	let settings = server.settings(&client.known_hosts, None);
	let host = SshHost::connect(settings, prompter.clone(), options())
		.await
		.unwrap();
	let requests = prompter.secret_requests.lock().clone();
	assert!(
		matches!(&requests[..], [SecretRequest::Challenge { prompt, echo: false, .. }] if prompt == "Parola: "),
		"{requests:?}"
	);
	host.close().await;
	server.keyboard_interactive(false);

	// Cancelling the prompt ends the attempt with a clear message.
	let cancel = ScriptedPrompter::new(true, vec![None]);
	let settings = server.settings(&client.known_hosts, None);
	let error = SshHost::connect(settings, cancel, options())
		.await
		.err()
		.unwrap();
	assert!(format!("{error:#}").contains("cancelled"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_round_trip_with_spaces_turkish_names_and_permissions() {
	let server = TestServer::start().await;
	let client = client_files();
	let (host, fs) = connect(&server, &client).await;

	std::fs::create_dir_all(local(&server, "proje dizini")).unwrap();
	std::fs::write(
		local(&server, "proje dizini/şehir ğ.txt"),
		"satır bir\r\nsatır iki\r\n",
	)
	.unwrap();
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		std::fs::set_permissions(
			local(&server, "proje dizini/şehir ğ.txt"),
			std::fs::Permissions::from_mode(0o750),
		)
		.unwrap();
	}
	let path = remote(&server, "proje dizini/şehir ğ.txt");

	let entries = fs.list(&remote(&server, "proje dizini")).await.unwrap();
	assert_eq!(entries.len(), 1);
	assert_eq!(entries[0].name, "şehir ğ.txt");
	assert_eq!(entries[0].path, path);

	let Opened::Text(opened) = document::open(fs.clone(), path.clone()).await.unwrap() else {
		panic!("a text file");
	};
	assert_eq!(opened.text, "satır bir\nsatır iki\n");
	let saved = document::save(
		fs.clone(),
		path.clone(),
		"satır bir\nsatır iki\nüç\n".into(),
		opened.format.clone(),
		Some(opened.disk.clone()),
	)
	.await
	.unwrap();
	let SaveResult::Saved { disk, in_place } = saved else {
		panic!("no conflict expected");
	};
	assert!(!in_place, "saved through a temporary file and a rename");
	assert_eq!(
		std::fs::read_to_string(local(&server, "proje dizini/şehir ğ.txt")).unwrap(),
		"satır bir\r\nsatır iki\r\nüç\r\n"
	);
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		let mode = std::fs::metadata(local(&server, "proje dizini/şehir ğ.txt"))
			.unwrap()
			.permissions()
			.mode();
		assert_eq!(mode & 0o777, 0o750, "permissions are kept");
	}
	// No temporary files are left behind.
	assert_eq!(
		fs.list(&remote(&server, "proje dizini"))
			.await
			.unwrap()
			.len(),
		1
	);

	// A change on the server is noticed before the next save.
	std::fs::write(
		local(&server, "proje dizini/şehir ğ.txt"),
		"changed on the server\n",
	)
	.unwrap();
	let result = document::save(
		fs.clone(),
		path.clone(),
		"mine\n".into(),
		opened.format.clone(),
		Some(disk),
	)
	.await
	.unwrap();
	assert!(matches!(result, SaveResult::Conflict(_)));

	// Create, rename and delete.
	let folder = remote(&server, "yeni klasör");
	fs.create_dir(&folder).await.unwrap();
	fs.create_file(&format!("{folder}/boş.ts")).await.unwrap();
	assert!(
		fs.create_file(&format!("{folder}/boş.ts")).await.is_err(),
		"exists"
	);
	fs.rename(&format!("{folder}/boş.ts"), &format!("{folder}/dolu.ts"))
		.await
		.unwrap();
	assert!(fs.exists(&format!("{folder}/dolu.ts")).await.unwrap());
	assert!(fs.stat(&folder).await.unwrap().is_dir);
	fs.delete(&folder).await.unwrap();
	assert!(!local(&server, "yeni klasör").exists());
	assert!(
		fs.delete(&server.home()).await.is_err(),
		"the home folder is never deleted"
	);
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disconnect_during_save_keeps_the_file_and_reconnects() {
	let server = TestServer::start().await;
	let client = client_files();
	let (host, fs) = connect(&server, &client).await;
	std::fs::write(local(&server, "notes.md"), "original\n").unwrap();
	let path = remote(&server, "notes.md");

	server.stall_writes(true);
	let stalled = server.write_stalled();
	let save = {
		let fs = fs.clone();
		let path = path.clone();
		tokio::spawn(async move { fs.write(&path, b"half written\n".to_vec()).await })
	};
	tokio::time::timeout(Duration::from_secs(10), stalled)
		.await
		.unwrap();
	server.disconnect_all();
	server.stall_writes(false);

	let result = tokio::time::timeout(Duration::from_secs(20), save)
		.await
		.unwrap()
		.unwrap();
	assert!(result.is_err(), "the save reports the failure");
	assert_eq!(
		std::fs::read_to_string(local(&server, "notes.md")).unwrap(),
		"original\n"
	);

	// The host reconnects on its own and the next save works.
	let state = wait_for_state(&host, |state| *state == ConnectionState::Connected).await;
	assert_eq!(state, ConnectionState::Connected);
	let mut saved = None;
	for _ in 0..50 {
		match fs.write(&path, b"second try\n".to_vec()).await {
			Ok(outcome) => {
				saved = Some(outcome);
				break;
			}
			Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
		}
	}
	assert!(saved.is_some(), "saving works after the reconnect");
	assert_eq!(
		std::fs::read_to_string(local(&server, "notes.md")).unwrap(),
		"second try\n"
	);
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_restart_with_a_new_key_stops_reconnecting() {
	let server = TestServer::start().await;
	let client = client_files();
	let (host, _fs) = connect(&server, &client).await;

	// The same address comes back with a different host key.
	let (root, port, dir) = server.stop();
	let server = TestServer::start_with(root, keys::host_b(), Some(port), dir).await;
	let state = wait_for_state(&host, |state| matches!(state, ConnectionState::Failed(_))).await;
	let ConnectionState::Failed(reason) = state else {
		unreachable!()
	};
	assert!(reason.contains("has changed"), "{reason}");
	drop(server);
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_and_file_lists_run_on_the_remote_host() {
	assert!(
		testing::find_sh().is_some(),
		"the test server runs commands with sh; on Windows install Git for Windows"
	);
	let server = TestServer::start().await;
	let client = client_files();
	let (host, fs) = connect(&server, &client).await;
	let write = |relative: &str, text: &str| {
		let path = local(&server, relative);
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		std::fs::write(path, text).unwrap();
	};
	// rg and git grep skip node_modules only through ignore files (as the
	// local search does); grep and find skip it by name. With the ignore
	// file all three give the same result.
	write("app/.gitignore", "node_modules/\n");
	write("app/src/a.ts", "const needle = 1;\nneedle();\n");
	write("app/src/b ğ.ts", "// Needle here\n");
	write("app/node_modules/x/index.js", "needle\n");
	write("app/.hidden/c.ts", "needle\n");

	let root = remote(&server, "app");
	let mut query = SearchQuery::literal("needle");
	query.case_sensitive = true;
	let results = fs.search(&root, query.clone()).await.unwrap();
	let found: Vec<(String, u32, usize)> = results
		.iter()
		.map(|found| (found.path.clone(), found.line, found.column))
		.collect();
	assert!(found.contains(&("src/a.ts".into(), 0, 6)), "{found:?}");
	assert!(found.contains(&("src/a.ts".into(), 1, 0)), "{found:?}");
	assert!(
		!found
			.iter()
			.any(|(path, _, _)| path.starts_with("node_modules")),
		"{found:?}"
	);
	assert!(
		!found.iter().any(|(path, _, _)| path == "src/b ğ.ts"),
		"case sensitive"
	);

	query.case_sensitive = false;
	query.regex = true;
	query.pattern = r"Need\w+".into();
	let results = fs.search(&root, query).await.unwrap();
	assert!(
		results.iter().any(|found| found.path == "src/b ğ.ts"),
		"{results:?}"
	);

	let files = fs.files(&root, 1000).await.unwrap();
	assert!(files.contains(&"src/a.ts".to_string()), "{files:?}");
	assert!(files.contains(&"src/b ğ.ts".to_string()), "{files:?}");
	assert!(
		!files.iter().any(|file| file.starts_with("node_modules")),
		"{files:?}"
	);
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_processes_stream_output_and_can_be_stopped() {
	assert!(testing::find_sh().is_some(), "the test server needs sh");
	let server = TestServer::start().await;
	let client = client_files();
	let (host, fs) = connect(&server, &client).await;

	let spec = CommandSpec::new("sh")
		.args([
			"-c",
			"echo \"hello $1\"; echo oops >&2; exit 3",
			"sh",
			"dünya ğ",
		])
		.cwd(server.home());
	let mut process = fs.spawn(spec).await.unwrap();
	let mut stdout = String::new();
	let mut stderr = String::new();
	use tokio::io::AsyncReadExt as _;
	process
		.stdout
		.take()
		.unwrap()
		.read_to_string(&mut stdout)
		.await
		.unwrap();
	process
		.stderr
		.take()
		.unwrap()
		.read_to_string(&mut stderr)
		.await
		.unwrap();
	assert_eq!(stdout, "hello dünya ğ\n");
	assert_eq!(stderr, "oops\n");
	assert_eq!(process.control.wait().await.unwrap(), Some(3));

	// A long command stops when asked.
	let spec = CommandSpec::new("sh").args(["-c", "sleep 60"]);
	let process = fs.spawn(spec).await.unwrap();
	tokio::time::sleep(Duration::from_millis(300)).await;
	process.control.kill_tree().await.unwrap();
	let code = tokio::time::timeout(Duration::from_secs(15), process.control.wait())
		.await
		.expect("the process stopped")
		.unwrap();
	assert_ne!(code, Some(0));
	host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_jump_reaches_a_host_through_another() {
	let jump = TestServer::start().await;
	let target = TestServer::start_with(
		{
			let dir = jump.root.join("behind");
			std::fs::create_dir_all(&dir).unwrap();
			dir.canonicalize().unwrap()
		},
		keys::host_b(),
		None,
		None,
	)
	.await;
	let client = client_files();
	let mut settings = target.settings(&client.known_hosts, Some(&client.key));
	settings.proxy_jump = vec![jump.settings(&client.known_hosts, Some(&client.key))];
	let prompter = ScriptedPrompter::new(true, vec![]);
	let host = SshHost::connect(settings, prompter.clone(), options())
		.await
		.unwrap();
	assert_eq!(
		prompter.host_questions.lock().len(),
		2,
		"both host keys are checked"
	);
	let fs = SshFs::new(host.clone());
	assert_eq!(fs.home_dir().await.unwrap(), target.home());
	host.close().await;
}

#[test]
fn remote_paths_map_to_local_ones() {
	if cfg!(windows) {
		assert_eq!(
			testing::remote_path(Path::new(r"C:\Users\a b\ğ")),
			"/c/Users/a b/ğ"
		);
		assert_eq!(
			testing::local_path("/c/Users/a b/ğ"),
			PathBuf::from("C:/Users/a b/ğ")
		);
	} else {
		assert_eq!(testing::remote_path(Path::new("/tmp/a b")), "/tmp/a b");
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_dropped_connection_is_noticed_and_restored() {
	let server = TestServer::start().await;
	let client = client_files();
	let (host, fs) = connect(&server, &client).await;
	assert_eq!(host.connections(), 1);
	server.disconnect_all();
	// No file operation runs: the loss is noticed on its own.
	tokio::time::timeout(Duration::from_secs(20), async {
		while host.connections() < 2 {
			tokio::time::sleep(Duration::from_millis(20)).await;
		}
	})
	.await
	.expect("the host reconnected without any file operation");
	assert_eq!(host.current_state(), ConnectionState::Connected);
	assert!(fs.exists(&server.home()).await.unwrap());
	host.close().await;
}
