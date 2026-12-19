//! A remote folder in the editor window, against the in-process SSH server.
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size};
use rubric_app::actions::Save;
use rubric_app::workspace::{Startup, Workspace};
use rubric_core::config;
use rubric_core::location::{Host, Location};
use rubric_core::runtime;
use rubric_core::ssh::ConnectionState;
use rubric_core::ssh::testing::{TestServer, keys};

struct Setup {
	handle: WindowHandle<Root>,
	workspace: Entity<Workspace>,
	_recovery: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> Setup {
	cx.executor().allow_parking();
	cx.update(rubric_app::init);
	let recovery = tempfile::tempdir().unwrap();
	let recovery_root = recovery.path().to_path_buf();
	let loaded = config::Loaded {
		config: config::Config::default(),
		error: None,
	};
	let mut content = None;
	let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
		let view = cx
			.new(|cx| Workspace::new(Startup::default(), loaded, Some(recovery_root), window, cx));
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
		_recovery: recovery,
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
		std::thread::sleep(Duration::from_millis(10));
	}
}

fn has_dialog(s: &Setup, cx: &mut TestAppContext) -> bool {
	with_window(s, cx, |window, cx| window.has_active_dialog(cx))
}

#[gpui_kit::test]
fn a_remote_folder_opens_edits_and_saves(cx: &mut TestAppContext) {
	let server = runtime::handle().block_on(TestServer::start());
	let client = tempfile::tempdir().unwrap();
	let key = client.path().join("id_ed25519");
	std::fs::write(&key, keys::CLIENT).unwrap();
	let known_hosts = client.path().join("known_hosts");
	let project = server.root.join("çalışma alanı");
	std::fs::create_dir_all(project.join("src")).unwrap();
	std::fs::write(project.join("src/main.ts"), "let a = 1;\n").unwrap();
	let folder = format!("{}/çalışma alanı", server.home());

	let s = open(cx);
	let settings = server.settings(&known_hosts, Some(&key));
	with_window(&s, cx, |window, cx| {
		s.workspace.update(cx, |workspace, cx| {
			workspace.connect(settings, Some(folder.clone()), window, cx)
		})
	});

	// The unknown host key is shown first; nothing opens until it is trusted.
	wait_until(cx, "the host key question", |cx| has_dialog(&s, cx));
	assert!(cx.update(|cx| s.workspace.read(cx).root(cx)).is_none());
	with_window(&s, cx, |window, cx| window.click(("choice", 1usize), cx));

	let root = Location::new(Host::Ssh("test-server".into()), folder.clone());
	wait_until(cx, "the remote folder", |cx| {
		cx.update(|cx| s.workspace.read(cx).root(cx)) == Some(root.clone())
	});
	assert_eq!(
		cx.update(|cx| s.workspace.read(cx).host_state("test-server")),
		Some(ConnectionState::Connected)
	);
	assert!(
		std::fs::read_to_string(&known_hosts)
			.unwrap()
			.contains("ssh-ed25519")
	);

	// Open, edit and save a remote file.
	let file = Location::new(
		Host::Ssh("test-server".into()),
		format!("{folder}/src/main.ts"),
	);
	with_window(&s, cx, |window, cx| {
		s.workspace.update(cx, |workspace, cx| {
			workspace.open_location(file.clone(), window, cx)
		})
	});
	wait_until(cx, "the remote file", |cx| {
		cx.update(|cx| s.workspace.read(cx).buffers().len()) == 1
	});
	let text = cx.update(|cx| s.workspace.read(cx).active().unwrap().read(cx).text(cx));
	assert_eq!(text, "let a = 1;\n");
	with_window(&s, cx, |window, cx| window.input("// ğ\n", cx));
	with_window(&s, cx, |window, cx| {
		window.dispatch_action(Box::new(Save), cx)
	});
	wait_until(cx, "the remote save", |_| {
		std::fs::read_to_string(project.join("src/main.ts")).unwrap() == "// ğ\nlet a = 1;\n"
	});
	wait_until(cx, "the clean buffer", |cx| {
		!cx.update(|cx| s.workspace.read(cx).active().unwrap().read(cx).is_dirty())
	});

	// A dropped connection is shown and recovers on its own.
	server.disconnect_all();
	wait_until(cx, "the connection to come back", |cx| {
		cx.update(|cx| s.workspace.read(cx).host_state("test-server"))
			== Some(ConnectionState::Connected)
			&& cx
				.update(|cx| s.workspace.read(cx).notice().map(str::to_string))
				.is_some_and(|notice| notice.starts_with("Reconnected"))
	});
}
