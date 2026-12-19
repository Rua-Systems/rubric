//! Profiles in the editor window: four stacks in one folder, switching with
//! the active file, server reuse, and the trust rule. Language servers are
//! the fake server from rubric-core's tests.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action, AppContext as _, Entity, TestAppContext, WindowHandle, px, size};
use rubric_app::actions::{RunProfileCommand, Save};
use rubric_app::output::RunState;
use rubric_app::workspace::{Startup, Workspace};
use rubric_core::config::{self, Config, LspServerConfig};
use rubric_core::location::Location;
use rubric_core::lsp::ServerStatus;

struct Setup {
	handle: WindowHandle<Root>,
	workspace: Entity<Workspace>,
	root: PathBuf,
	log: PathBuf,
	_dirs: (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir),
}

fn fake_server() -> String {
	Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("../core/tests/fixtures/fake-lsp.js")
		.canonicalize()
		.unwrap()
		.to_string_lossy()
		.into_owned()
}

fn copy_dir(from: &Path, to: &Path) {
	std::fs::create_dir_all(to).unwrap();
	for entry in std::fs::read_dir(from).unwrap() {
		let entry = entry.unwrap();
		let target = to.join(entry.file_name());
		if entry.file_type().unwrap().is_dir() {
			copy_dir(&entry.path(), &target);
		} else {
			std::fs::copy(entry.path(), target).unwrap();
		}
	}
}

/// Opens a copy of the four-stack fixture. With `user_server`, the user's
/// config has a fake language server for TypeScript.
fn open(cx: &mut TestAppContext, user_server: bool, project_profile: Option<&str>) -> Setup {
	cx.executor().allow_parking();
	cx.update(rubric_app::init);
	let project = tempfile::tempdir().unwrap();
	let root = project.path().join("çalışma alanı");
	copy_dir(
		&Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/stacks"),
		&root,
	);
	if let Some(profile) = project_profile {
		std::fs::create_dir_all(root.join(".rubric")).unwrap();
		std::fs::write(root.join(".rubric/angular.toml"), profile).unwrap();
	}
	let data = tempfile::tempdir().unwrap();
	let recovery = tempfile::tempdir().unwrap();
	let log = project.path().join("fake-lsp.jsonl");
	let mut config = Config::default();
	if user_server {
		let mut server = LspServerConfig {
			command: vec!["node".into(), fake_server()],
			languages: vec!["typescript".into(), "tsx".into()],
			..Default::default()
		};
		server
			.env
			.insert("FAKE_LSP_LOG".into(), log.to_string_lossy().into_owned());
		config.lsp.insert("fake".into(), server);
	}
	let loaded = config::Loaded {
		config,
		error: None,
	};
	let startup = Startup {
		path: Some(root.clone()),
		data_dir: Some(data.path().to_path_buf()),
	};
	let recovery_root = recovery.path().to_path_buf();
	let mut content = None;
	let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
		let view = cx.new(|cx| Workspace::new(startup, loaded, Some(recovery_root), window, cx));
		content = Some(view.clone());
		Root::new(view, window, cx)
	});
	cx.update_window(handle.into(), |_, window, cx| {
		window.activate_window();
		window.render_frame(cx);
	})
	.unwrap();
	cx.run_until_parked();
	Setup {
		handle,
		workspace: content.unwrap(),
		root,
		log,
		_dirs: (project, data, recovery),
	}
}

fn with_window<R>(
	s: &Setup,
	cx: &mut TestAppContext,
	f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> R,
) -> R {
	let result = cx
		.update_window(s.handle.into(), |_, window, cx| {
			window.render_frame(cx);
			f(window, cx)
		})
		.unwrap();
	cx.run_until_parked();
	result
}

fn wait_until(
	cx: &mut TestAppContext,
	what: &str,
	mut check: impl FnMut(&mut TestAppContext) -> bool,
) {
	let start = Instant::now();
	loop {
		cx.run_until_parked();
		if check(cx) {
			return;
		}
		assert!(
			start.elapsed() < Duration::from_secs(30),
			"timed out waiting for {what}"
		);
		std::thread::sleep(Duration::from_millis(20));
	}
}

fn open_file(s: &Setup, cx: &mut TestAppContext, relative: &str) {
	let location = Location::local(s.root.join(relative));
	with_window(s, cx, |window, cx| {
		s.workspace.update(cx, |workspace, cx| {
			workspace.open_location(location.clone(), window, cx)
		})
	});
	let name = Path::new(relative)
		.file_name()
		.unwrap()
		.to_string_lossy()
		.into_owned();
	wait_until(cx, "the file to open", |cx| {
		cx.update(|cx| {
			s.workspace
				.read(cx)
				.active()
				.is_some_and(|buffer| buffer.read(cx).title() == name)
		})
	});
}

fn profile(s: &Setup, cx: &mut TestAppContext) -> Option<String> {
	cx.update(|cx| s.workspace.read(cx).profile_name(cx))
}

fn wait_profile(s: &Setup, cx: &mut TestAppContext, name: Option<&str>) {
	wait_until(cx, &format!("profile {name:?}"), |cx| {
		profile(s, cx).as_deref() == name
	});
}

/// Running servers by name and folder name.
fn servers(s: &Setup, cx: &mut TestAppContext) -> Vec<(String, String)> {
	let mut list: Vec<_> = cx.update(|cx| {
		s.workspace
			.read(cx)
			.lsp_manager()
			.servers()
			.iter()
			.map(|server| {
				let key = server.key();
				let folder = Path::new(&key.root)
					.file_name()
					.unwrap()
					.to_string_lossy()
					.into_owned();
				(key.name.clone(), folder)
			})
			.collect()
	});
	list.sort();
	list
}

fn initialize_count(s: &Setup) -> usize {
	std::fs::read_to_string(&s.log)
		.unwrap_or_default()
		.lines()
		.filter(|line| line.contains("\"event\":\"initialize\""))
		.count()
}

fn activate_tab(s: &Setup, cx: &mut TestAppContext, title: &str) {
	let index = cx.update(|cx| {
		s.workspace
			.read(cx)
			.buffers()
			.iter()
			.position(|buffer| buffer.read(cx).title() == title)
			.unwrap()
	});
	// Tabs are switched with Ctrl+Tab until the wanted one is active.
	for _ in 0..10 {
		let active = cx.update(|cx| s.workspace.read(cx).active().unwrap().read(cx).title());
		if active == title {
			return;
		}
		with_window(s, cx, |window, cx| {
			window.dispatch_action(Box::new(rubric_app::actions::NextTab), cx)
		});
	}
	panic!("tab {index} did not activate");
}

#[gpui_kit::test]
fn an_empty_config_starts_no_language_server(cx: &mut TestAppContext) {
	let s = open(cx, false, None);
	open_file(&s, cx, "angular-app/src/app/app.component.ts");
	wait_profile(&s, cx, Some("Angular"));
	open_file(&s, cx, "react-app/src/App.tsx");
	wait_profile(&s, cx, Some("React"));
	std::thread::sleep(Duration::from_millis(300));
	cx.run_until_parked();
	assert!(servers(&s, cx).is_empty(), "{:?}", servers(&s, cx));
	assert_eq!(
		cx.update(|cx| s.workspace.read(cx).profile_trusted(cx)),
		Some(false)
	);
}

#[gpui_kit::test]
fn the_active_file_picks_the_profile_and_servers_stay_warm(cx: &mut TestAppContext) {
	let s = open(cx, true, None);
	open_file(&s, cx, "angular-app/src/app/app.component.ts");
	wait_profile(&s, cx, Some("Angular"));
	let commands = cx.update(|cx| s.workspace.read(cx).profile_command_names(cx));
	assert_eq!(commands, ["ng serve", "ng build", "ng test"]);

	open_file(&s, cx, "react-app/src/App.tsx");
	wait_profile(&s, cx, Some("React"));
	let commands = cx.update(|cx| s.workspace.read(cx).profile_command_names(cx));
	assert!(
		commands.contains(&"npm run dev".to_string()),
		"{commands:?}"
	);

	open_file(&s, cx, "node-api/lib/greet.ts");
	wait_profile(&s, cx, Some("Node.js"));
	open_file(&s, cx, "README.md");
	wait_profile(&s, cx, None);

	// Back to the Angular file: the profile follows at once.
	activate_tab(&s, cx, "app.component.ts");
	assert_eq!(profile(&s, cx).as_deref(), Some("Angular"));

	// One server per folder: the user's server, in each profile's folder.
	wait_until(cx, "three servers", |cx| servers(&s, cx).len() == 3);
	assert_eq!(
		servers(&s, cx),
		[
			("fake".to_string(), "angular-app".to_string()),
			("fake".to_string(), "node-api".to_string()),
			("fake".to_string(), "react-app".to_string()),
		]
	);
	// A second file in the same folder reuses its server.
	std::fs::write(
		s.root.join("angular-app/src/app/other.ts"),
		"export const bad = 1;\n",
	)
	.unwrap();
	open_file(&s, cx, "angular-app/src/app/other.ts");
	wait_until(cx, "the diagnostic of the second file", |cx| {
		cx.update(|cx| {
			s.workspace
				.read(cx)
				.active()
				.unwrap()
				.read(cx)
				.diagnostic_counts()
		}) == (1, 0)
	});
	assert_eq!(servers(&s, cx).len(), 3);
	assert_eq!(initialize_count(&s), 3);
	// Switching away stopped nothing.
	let statuses: Vec<ServerStatus> = cx.update(|cx| {
		s.workspace
			.read(cx)
			.lsp_manager()
			.servers()
			.iter()
			.map(|server| server.status())
			.collect()
	});
	assert!(
		statuses
			.iter()
			.all(|status| *status == ServerStatus::Running),
		"{statuses:?}"
	);
}

const PROJECT_PROFILE: &str = r#"
name = "Team Angular"

[detect]
files = ["angular.json"]

[lsp.team]
command = ["node", "FAKE"]
languages = ["typescript"]

[[commands]]
name = "hello"
command = ["node", "-e", "console.log('merhaba ğ')"]
"#;

#[gpui_kit::test]
fn project_tools_wait_for_trust_and_trust_is_asked_again_after_a_change(cx: &mut TestAppContext) {
	let fake = fake_server().replace('\\', "\\\\");
	let profile_text = PROJECT_PROFILE.replace("FAKE", &fake);
	let s = open(cx, false, Some(&profile_text));
	open_file(&s, cx, "angular-app/src/app/app.component.ts");
	wait_profile(&s, cx, Some("Team Angular"));
	assert_eq!(
		cx.update(|cx| s.workspace.read(cx).profile_trusted(cx)),
		Some(false)
	);
	std::thread::sleep(Duration::from_millis(300));
	cx.run_until_parked();
	assert!(
		servers(&s, cx).is_empty(),
		"nothing from the project runs before trust"
	);

	// Running a command asks for trust first and shows the exact command.
	with_window(&s, cx, |window, cx| {
		window.dispatch_action(
			RunProfileCommand {
				name: "hello".into(),
			}
			.boxed_clone(),
			cx,
		)
	});
	assert!(with_window(&s, cx, |window, cx| window.has_active_dialog(cx)));
	assert_eq!(
		cx.update(|cx| s.workspace.read(cx).output().read(cx).state().clone()),
		RunState::Idle
	);
	with_window(&s, cx, |window, cx| window.click(("choice", 1usize), cx));

	// Trusted: the project's server starts and the command runs.
	wait_until(cx, "the command output", |cx| {
		cx.update(|cx| {
			matches!(
				s.workspace.read(cx).output().read(cx).state(),
				RunState::Exited(_)
			)
		})
	});
	let (state, text) = cx.update(|cx| {
		let output = s.workspace.read(cx).output().read(cx);
		(output.state().clone(), output.text())
	});
	assert_eq!(state, RunState::Exited(Some(0)));
	assert!(text.contains("merhaba ğ"), "{text}");
	assert!(cx.update(|cx| s.workspace.read(cx).output_visible()));
	wait_until(cx, "the project server", |cx| {
		servers(&s, cx) == [("team".to_string(), "angular-app".to_string())]
	});
	assert_eq!(
		cx.update(|cx| s.workspace.read(cx).profile_trusted(cx)),
		Some(true)
	);

	// The team changes the command: trust is asked again.
	open_file(&s, cx, ".rubric/angular.toml");
	with_window(&s, cx, |window, cx| {
		let editor = cx.update_entity(&s.workspace, |workspace, cx| {
			workspace.active().unwrap().read(cx).editor.clone()
		});
		editor.update(cx, |state, cx| {
			let text = state
				.text()
				.to_string()
				.replace("merhaba ğ", "something else");
			state.set_value(text, window, cx);
		});
	});
	with_window(&s, cx, |window, cx| {
		window.dispatch_action(Box::new(Save), cx)
	});
	wait_until(cx, "the save", |_| {
		std::fs::read_to_string(s.root.join(".rubric/angular.toml"))
			.unwrap()
			.contains("something else")
	});
	activate_tab(&s, cx, "app.component.ts");
	wait_until(cx, "trust to be asked again", |cx| {
		cx.update(|cx| s.workspace.read(cx).profile_trusted(cx)) == Some(false)
	});
}

/// The fake server's log lines for one method, in order.
fn log_lines(s: &Setup, method: &str) -> Vec<(usize, String)> {
	let needle = format!("\"event\":\"{method}\"");
	std::fs::read_to_string(&s.log)
		.unwrap_or_default()
		.lines()
		.enumerate()
		.filter(|(_, line)| line.contains(&needle))
		.map(|(index, line)| (index, line.to_string()))
		.collect()
}

/// Typing a word asks the server about the text just typed (the server gets
/// the edit first), and the menu keeps only the items that match the word.
/// Enter takes the first one.
#[gpui_kit::test]
fn typing_opens_a_menu_of_matching_items(cx: &mut TestAppContext) {
	let s = open(cx, true, None);
	open_file(&s, cx, "node-api/lib/greet.ts");
	wait_until(cx, "the server to open the file", |_| {
		!log_lines(&s, "textDocument/didOpen").is_empty()
	});

	with_window(&s, cx, |window, cx| window.input("ğü", cx));
	// Each typed character asks again; the request after "ğü" is the one
	// that matters (UTF-16 column 2).
	let after_word = |s: &Setup| {
		log_lines(s, "textDocument/completion")
			.into_iter()
			.find(|(_, line)| line.contains("\"character\":2"))
	};
	wait_until(cx, "a completion request after the word", |_| {
		after_word(&s).is_some()
	});
	let (asked, _) = after_word(&s).unwrap();
	assert!(
		log_lines(&s, "textDocument/didChange")
			.iter()
			.any(|(index, line)| *index < asked && line.contains("\"text\":\"ğüexport")),
		"the server was asked before it had the typed text:\n{}",
		std::fs::read_to_string(&s.log).unwrap_or_default()
	);
	// The answer travels back from the server process.
	let start = Instant::now();
	while start.elapsed() < Duration::from_millis(500) {
		cx.run_until_parked();
		std::thread::sleep(Duration::from_millis(20));
	}
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	let text = cx.update(|cx| s.workspace.read(cx).active().unwrap().read(cx).text(cx));
	assert!(
		text.starts_with("ğüş()"),
		"the menu did not offer the matching item first: {text:?}"
	);
}

/// F12 goes to the definition the server names, from the keyboard alone.
#[gpui_kit::test]
fn f12_goes_to_the_definition(cx: &mut TestAppContext) {
	let s = open(cx, true, None);
	open_file(&s, cx, "node-api/lib/greet.ts");
	wait_until(cx, "the server to open the file", |_| {
		!log_lines(&s, "textDocument/didOpen").is_empty()
	});
	with_window(&s, cx, |window, cx| window.input("ğü target ", cx));
	let cursor = |cx: &mut TestAppContext| {
		cx.update(|cx| {
			let buffer = s.workspace.read(cx).active().unwrap().read(cx);
			buffer.editor.read(cx).cursor()
		})
	};
	assert_eq!(cursor(cx), "ğü target ".len());
	with_window(&s, cx, |window, cx| window.press("f12", cx));
	// The editor selects the name the server points at.
	wait_until(cx, "the definition to be selected", |cx| {
		cx.update(|cx| {
			let buffer = s.workspace.read(cx).active().unwrap().read(cx);
			buffer.editor.read(cx).selected_range()
		}) == ("ğü ".len().."ğü target".len())
	});
}
