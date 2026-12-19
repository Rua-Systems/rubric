//! AI completion in the editor window, against a local mock endpoint.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::input::ShowCompletions;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size};
use rubric_app::workspace::{Startup, Workspace};
use rubric_core::ai::testing::{MockServer, Reply};
use rubric_core::config::{self, AiConfig, Config, LspServerConfig};
use rubric_core::location::Location;

const DEBOUNCE_MS: u64 = 20;

struct Setup {
	handle: WindowHandle<Root>,
	workspace: Entity<Workspace>,
	root: PathBuf,
	_dirs: (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir),
}

fn open(cx: &mut TestAppContext, server: &MockServer, fake_lsp: bool) -> Setup {
	cx.executor().allow_parking();
	cx.update(rubric_app::init);
	let project = tempfile::tempdir().unwrap();
	let root = project.path().join("proje ğ");
	std::fs::create_dir_all(root.join(".git")).unwrap();
	std::fs::create_dir_all(root.join("src")).unwrap();
	std::fs::write(root.join(".gitignore"), "ignored.ts\n").unwrap();
	for name in [
		"src/main.ts",
		"src/ignored.ts",
		".env",
		"src/notes.private.ts",
	] {
		std::fs::write(root.join(name), "").unwrap();
	}
	let data = tempfile::tempdir().unwrap();
	let recovery = tempfile::tempdir().unwrap();
	let mut config = Config {
		ai: AiConfig {
			enabled: true,
			endpoint: server.url().to_string(),
			model: "coder".into(),
			debounce_ms: DEBOUNCE_MS,
			exclude: vec!["*.private.ts".into()],
			..AiConfig::default()
		},
		..Config::default()
	};
	if fake_lsp {
		let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
			.join("../core/tests/fixtures/fake-lsp.js")
			.canonicalize()
			.unwrap();
		config.lsp.insert(
			"fake".into(),
			LspServerConfig {
				command: vec!["node".into(), fake.to_string_lossy().into_owned()],
				languages: vec!["typescript".into()],
				..Default::default()
			},
		);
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
	let handle = cx.open_window(size(px(1000.), px(700.)), |window, cx| {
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
			start.elapsed() < Duration::from_secs(20),
			"timed out waiting for {what}"
		);
		std::thread::sleep(Duration::from_millis(20));
	}
}

/// Lets real time pass while the window keeps working.
fn settle(cx: &mut TestAppContext, duration: Duration) {
	let start = Instant::now();
	while start.elapsed() < duration {
		cx.run_until_parked();
		std::thread::sleep(Duration::from_millis(10));
	}
	cx.run_until_parked();
}

/// Opens a file, focuses its editor and waits for its tools to be set up.
fn open_file(s: &Setup, cx: &mut TestAppContext, relative: &str, ai: bool) {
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
	if ai {
		wait_until(cx, "AI to be ready for the file", |cx| {
			cx.update(|cx| s.workspace.read(cx).ai_active(cx))
		});
	} else {
		// Give the policy time to look, then make sure it said no.
		settle(cx, Duration::from_millis(200));
		assert!(
			!cx.update(|cx| s.workspace.read(cx).ai_active(cx)),
			"{relative} must not be sent"
		);
	}
	with_window(s, cx, |window, cx| {
		let editor = cx.update_entity(&s.workspace, |workspace, cx| {
			workspace.active().unwrap().read(cx).editor.clone()
		});
		editor.update(cx, |state, cx| state.focus(window, cx));
	});
}

fn text(s: &Setup, cx: &mut TestAppContext) -> String {
	cx.update(|cx| {
		s.workspace
			.read(cx)
			.active()
			.unwrap()
			.read(cx)
			.editor
			.read(cx)
			.text()
			.to_string()
	})
}

/// Types, lets the debounce pass and waits for request number `count`.
fn type_and_wait(
	s: &Setup,
	cx: &mut TestAppContext,
	server: &MockServer,
	typed: &str,
	count: usize,
) {
	with_window(s, cx, |window, cx| window.input(typed, cx));
	cx.background_executor
		.advance_clock(Duration::from_millis(DEBOUNCE_MS + 5));
	wait_until(cx, "the request", |_| server.received().len() >= count);
	// The answer travels back to the editor.
	settle(cx, Duration::from_millis(150));
}

#[gpui_kit::test]
fn ghost_text_is_accepted_with_tab_and_dismissed_with_escape(cx: &mut TestAppContext) {
	let server = MockServer::start(Reply::text("sum(ğ, ü);"));
	let s = open(cx, &server, false);
	open_file(&s, cx, "src/main.ts", true);

	type_and_wait(&s, cx, &server, "let total = ", 1);
	let sent = &server.received()[0];
	assert_eq!(sent.body["prompt"], "let total = ");
	assert_eq!(sent.body["model"], "coder");
	assert_eq!(
		text(&s, cx),
		"let total = ",
		"ghost text is not in the buffer"
	);
	with_window(&s, cx, |window, cx| window.press("tab", cx));
	assert_eq!(text(&s, cx), "let total = sum(ğ, ü);");

	server.reply_with(|_| Reply::text("never inserted"));
	type_and_wait(&s, cx, &server, "\nlet next = ", 2);
	with_window(&s, cx, |window, cx| window.press("escape", cx));
	assert_eq!(text(&s, cx), "let total = sum(ğ, ü);\nlet next = ");
}

#[gpui_kit::test]
fn env_files_gitignored_files_and_excluded_files_are_never_sent(cx: &mut TestAppContext) {
	let server = MockServer::start(Reply::text("leak"));
	let s = open(cx, &server, false);
	for file in [".env", "src/ignored.ts", "src/notes.private.ts"] {
		open_file(&s, cx, file, false);
		with_window(&s, cx, |window, cx| window.input("SECRET=", cx));
		cx.background_executor
			.advance_clock(Duration::from_millis(DEBOUNCE_MS + 5));
		settle(cx, Duration::from_millis(200));
	}
	assert!(server.received().is_empty(), "{:?}", server.received());

	// The same typing in a normal file is sent.
	open_file(&s, cx, "src/main.ts", true);
	type_and_wait(&s, cx, &server, "let a = ", 1);
	assert_eq!(server.received().len(), 1);
}

#[gpui_kit::test]
fn the_completion_menu_wins_over_ghost_text(cx: &mut TestAppContext) {
	let server = MockServer::start(Reply::text("ghost"));
	let s = open(cx, &server, true);
	open_file(&s, cx, "src/main.ts", true);
	// Wait for the language server, then open its menu.
	wait_until(cx, "the language server", |cx| {
		cx.update(|cx| {
			s.workspace
				.read(cx)
				.lsp_manager()
				.servers()
				.iter()
				.any(|server| server.client().is_some())
		})
	});
	with_window(&s, cx, |window, cx| {
		window.input("fa", cx);
		window.dispatch_action(Box::new(ShowCompletions), cx);
	});
	settle(cx, Duration::from_millis(300));
	cx.background_executor
		.advance_clock(Duration::from_millis(DEBOUNCE_MS + 5));
	settle(cx, Duration::from_millis(300));
	assert!(
		server.received().is_empty(),
		"no AI request while the menu is open"
	);
	// Accepting the menu item inserts the server's item, not ghost text.
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	let after = text(&s, cx);
	assert!(after.starts_with("fakeItem"), "{after:?}");
	assert!(!after.contains("ghost"));
}
