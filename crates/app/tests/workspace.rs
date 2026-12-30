//! Workspace tests: the editor window, driven in headless test windows with
//! real files in temporary folders.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action, AppContext as _, Entity, TestAppContext, WindowHandle, px, size};
use rubric_app::actions::{
	CloseTab, CommandPalette, FindInFile, FindInProject, QuickOpen, Save, ToggleComment,
};
use rubric_app::file_tree::TreeEvent;
use rubric_app::prompts::Choice;
use rubric_app::workspace::{Startup, Workspace};
use rubric_core::location::Location;
use rubric_core::{config, recovery};

struct Setup {
	handle: WindowHandle<Root>,
	workspace: Entity<Workspace>,
	_recovery: tempfile::TempDir,
}

fn defaults() -> config::Loaded {
	config::Loaded {
		config: config::Config::default(),
		error: None,
	}
}

fn open(cx: &mut TestAppContext, path: Option<&Path>, loaded: config::Loaded) -> Setup {
	open_in(cx, path, loaded, tempfile::tempdir().unwrap())
}

/// Like [`open`], with a recovery folder that may hold earlier sessions.
fn open_in(
	cx: &mut TestAppContext,
	path: Option<&Path>,
	loaded: config::Loaded,
	recovery: tempfile::TempDir,
) -> Setup {
	cx.executor().allow_parking();
	cx.update(rubric_app::init);
	let recovery_root = recovery.path().to_path_buf();
	let startup = Startup {
		path: path.map(Path::to_path_buf),
		..Startup::default()
	};
	let mut content = None;
	let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
		let view = cx.new(|cx| Workspace::new(startup, loaded, Some(recovery_root), window, cx));
		content = Some(view.clone());
		Root::new(view, window, cx)
	});
	let workspace = content.expect("window built");
	cx.update_window(handle.into(), |_, window, cx| {
		window.activate_window();
		window.render_frame(cx);
	})
	.unwrap();
	cx.run_until_parked();
	Setup {
		handle,
		workspace,
		_recovery: recovery,
	}
}

/// Runs the app until `check` holds. File work runs on a separate runtime,
/// so the test waits for it in real time.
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
			start.elapsed() < Duration::from_secs(15),
			"timed out waiting for {what}"
		);
		std::thread::sleep(Duration::from_millis(10));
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

fn dispatch(s: &Setup, cx: &mut TestAppContext, action: impl Action) {
	with_window(s, cx, |window, cx| {
		window.dispatch_action(Box::new(action), cx)
	});
}

fn buffer_count(s: &Setup, cx: &mut TestAppContext) -> usize {
	cx.update(|cx| s.workspace.read(cx).buffers().len())
}

fn active_text(s: &Setup, cx: &mut TestAppContext) -> String {
	cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		workspace
			.active()
			.expect("an open buffer")
			.read(cx)
			.text(cx)
	})
}

fn active_dirty(s: &Setup, cx: &mut TestAppContext) -> bool {
	cx.update(|cx| s.workspace.read(cx).active().unwrap().read(cx).is_dirty())
}

fn has_dialog(s: &Setup, cx: &mut TestAppContext) -> bool {
	with_window(s, cx, |window, cx| window.has_active_dialog(cx))
}

fn wait_for_buffer(s: &Setup, cx: &mut TestAppContext, count: usize) {
	wait_until(cx, "the file to open", |cx| buffer_count(s, cx) == count);
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> PathBuf {
	if let Some(parent) = path.parent() {
		std::fs::create_dir_all(parent).unwrap();
	}
	std::fs::write(path, bytes).unwrap();
	path.to_path_buf()
}

#[gpui_kit::test]
fn saving_keeps_bom_crlf_and_missing_final_newline(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	// A path with a space and Turkish characters.
	let file = write(
		&dir.path().join("çalışma dizini").join("ğüş.rs"),
		"\u{feff}fn a() {}\r\nfn b() {}",
	);
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);
	assert_eq!(active_text(&s, cx), "fn a() {}\nfn b() {}");
	assert!(!active_dirty(&s, cx));

	with_window(&s, cx, |window, cx| window.input("// İ\n", cx));
	assert!(active_dirty(&s, cx));
	dispatch(&s, cx, Save);
	wait_until(cx, "the save", |cx| !active_dirty(&s, cx));
	assert_eq!(
		std::fs::read(&file).unwrap(),
		"\u{feff}// İ\r\nfn a() {}\r\nfn b() {}".as_bytes()
	);
}

/// Explorer's menu passes folders this way (`tools/explorer-menu.ps1`).
#[gpui_kit::test]
fn a_folder_path_ending_in_a_dot_is_the_folder(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let folder = dir.path().join("iş klasörü");
	std::fs::create_dir(&folder).unwrap();
	let s = open(cx, Some(&folder.join(".")), defaults());
	let root = cx.update(|cx| s.workspace.read(cx).root(cx)).unwrap();
	assert_eq!(root, Location::local(&folder));
}

/// A drive's own path ends with a backslash, so the menu passes `D:\\.`.
#[cfg(windows)]
#[gpui_kit::test]
fn a_drive_path_ending_in_a_dot_is_the_drive(cx: &mut TestAppContext) {
	let drive = std::env::var("SystemDrive").unwrap();
	let path = PathBuf::from(format!("{drive}\\\\."));
	let s = open(cx, Some(&path), defaults());
	let root = cx.update(|cx| s.workspace.read(cx).root(cx)).unwrap();
	assert_eq!(root, Location::local(Path::new(&format!("{drive}\\"))));
}

#[gpui_kit::test]
fn binary_files_are_not_opened(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("image.bin"), [0u8, 1, 2, 3, 0, 255, 0, 7]);
	let s = open(cx, Some(&file), defaults());
	wait_until(cx, "the notice", |cx| {
		s.workspace
			.read_with(cx, |workspace, _| workspace.notice().is_some())
	});
	let notice = cx.update(|cx| s.workspace.read(cx).notice().unwrap().to_string());
	assert!(notice.contains("binary"), "{notice}");
	assert_eq!(buffer_count(&s, cx), 0);
}

#[gpui_kit::test]
fn invalid_utf8_opens_read_only(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("broken.txt"), b"caf\xe9 \xff\xfe ok\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);
	let read_only = cx.update(|cx| {
		s.workspace
			.read(cx)
			.active()
			.unwrap()
			.read(cx)
			.read_only
			.clone()
	});
	assert!(read_only.is_some(), "a file that is not UTF-8 is read-only");
	let editable = cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		let editor = workspace.active().unwrap().read(cx).editor.clone();
		editor.read(cx).is_editable()
	});
	assert!(!editable, "the editor itself is read-only");
	let before = active_text(&s, cx);
	with_window(&s, cx, |window, cx| window.input("x", cx));
	assert_eq!(active_text(&s, cx), before, "typing must not change it");
	assert!(!active_dirty(&s, cx));
}

#[gpui_kit::test]
fn saving_over_an_external_change_asks_first(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("notes.md"), "one\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);

	std::fs::write(&file, "changed elsewhere\n").unwrap();
	with_window(&s, cx, |window, cx| window.input("zero\n", cx));
	dispatch(&s, cx, Save);
	wait_until(cx, "the conflict dialog", |cx| has_dialog(&s, cx));
	assert_eq!(
		std::fs::read_to_string(&file).unwrap(),
		"changed elsewhere\n"
	);
	assert!(active_dirty(&s, cx), "the edit is kept");
}

#[gpui_kit::test]
fn closing_a_tab_with_unsaved_work_asks_first(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("a.txt"), "a\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);

	with_window(&s, cx, |window, cx| window.input("b", cx));
	dispatch(&s, cx, CloseTab);
	assert!(has_dialog(&s, cx));
	assert_eq!(buffer_count(&s, cx), 1);

	// Undo makes it clean again, and then it closes without asking.
	with_window(&s, cx, |window, cx| window.close_dialog(cx));
	with_window(&s, cx, |window, cx| {
		let editor = cx.update_entity(&s.workspace, |workspace, cx| {
			workspace.active().unwrap().read(cx).editor.clone()
		});
		editor.update(cx, |state, cx| state.focus(window, cx));
	});
	with_window(&s, cx, |window, cx| window.press("ctrl-z", cx));
	assert!(!active_dirty(&s, cx));
	dispatch(&s, cx, CloseTab);
	assert!(!has_dialog(&s, cx));
	assert_eq!(buffer_count(&s, cx), 0);
}

#[gpui_kit::test]
fn toggle_comment_comments_and_uncomments(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("lib.rs"), "fn a() {}\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);

	dispatch(&s, cx, ToggleComment);
	assert_eq!(active_text(&s, cx), "// fn a() {}\n");
	dispatch(&s, cx, ToggleComment);
	assert_eq!(active_text(&s, cx), "fn a() {}\n");
}

#[gpui_kit::test]
fn find_supports_regex_and_whole_word(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("words.txt"), "foo fooo fo şoför\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);

	dispatch(&s, cx, FindInFile);
	with_window(&s, cx, |window, cx| window.input("fo+", cx));
	let bar = cx.update(|cx| s.workspace.read(cx).find_bar().clone());
	let count = |cx: &mut TestAppContext| bar.read_with(cx, |bar, _| bar.match_count());
	assert_eq!(count(cx), 0, "plain text: no literal 'fo+'");

	bar.update(cx, |bar, cx| bar.set_options(false, false, true, cx));
	// foo, fooo and fo; the "fö" in "şoför" is not a match.
	assert_eq!(count(cx), 3);

	// Whole word, literal: only "foo" itself.
	with_window(&s, cx, |window, cx| {
		bar.update(cx, |bar, cx| {
			bar.find
				.update(cx, |input, cx| input.set_value("foo", window, cx));
		});
	});
	bar.update(cx, |bar, cx| bar.set_options(false, true, false, cx));
	assert_eq!(count(cx), 1);
}

#[gpui_kit::test]
fn quick_open_finds_and_opens_a_file(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	write(&dir.path().join("src").join("main.rs"), "fn main() {}\n");
	write(&dir.path().join("src").join("lib.rs"), "\n");
	write(&dir.path().join("README.md"), "# hi\n");
	let s = open(cx, Some(dir.path()), defaults());
	let root = cx.update(|cx| s.workspace.read(cx).root(cx));
	assert!(root.is_some(), "a folder argument opens the folder");

	dispatch(&s, cx, QuickOpen);
	assert!(has_dialog(&s, cx));
	with_window(&s, cx, |window, cx| window.input("smain", cx));
	// The list loads in the background; Enter picks the best match.
	let start = Instant::now();
	loop {
		with_window(&s, cx, |window, cx| window.press("enter", cx));
		if buffer_count(&s, cx) == 1 {
			break;
		}
		assert!(
			start.elapsed() < Duration::from_secs(15),
			"quick open did not open the file"
		);
		std::thread::sleep(Duration::from_millis(20));
	}
	assert_eq!(active_text(&s, cx), "fn main() {}\n");
	assert!(!has_dialog(&s, cx));
}

#[gpui_kit::test]
fn the_command_palette_runs_a_command(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let s = open(cx, Some(dir.path()), defaults());
	assert!(cx.update(|cx| s.workspace.read(cx).sidebar_visible()));

	dispatch(&s, cx, CommandPalette);
	assert!(has_dialog(&s, cx));
	with_window(&s, cx, |window, cx| window.input("toggle sidebar", cx));
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	assert!(!has_dialog(&s, cx));
	assert!(!cx.update(|cx| s.workspace.read(cx).sidebar_visible()));
}

#[gpui_kit::test]
fn find_in_project_respects_gitignore(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	// The ignore rules apply inside a git repository.
	std::fs::create_dir(dir.path().join(".git")).unwrap();
	write(&dir.path().join(".gitignore"), "build/\n");
	write(&dir.path().join("src").join("a.ts"), "const needle = 1;\n");
	write(
		&dir.path().join("src").join("b ğ.ts"),
		"// needle\nneedle();\n",
	);
	write(&dir.path().join("build").join("out.js"), "needle\n");
	let s = open(cx, Some(dir.path()), defaults());

	dispatch(&s, cx, FindInProject);
	with_window(&s, cx, |window, cx| {
		window.input("needle", cx);
		window.press("enter", cx);
	});
	let search = cx.update(|cx| s.workspace.read(cx).project_search().clone());
	wait_until(cx, "the search results", |cx| {
		search.read_with(cx, |search, _| search.result_count() > 0)
	});
	assert_eq!(search.read_with(cx, |search, _| search.result_count()), 3);
}

#[gpui_kit::test]
fn a_broken_config_shows_the_line_and_uses_defaults(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let path = write(
		&dir.path().join("config.toml"),
		"[editor]\nfont_size = \"large\"\n",
	);
	let loaded = config::load(&path);
	let s = open(cx, None, loaded);
	cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		let error = workspace.config_error().expect("the error is shown");
		assert_eq!(error.line, Some(2));
		assert_eq!(workspace.config.editor.font_size, 14.0);
	});
}

#[gpui_kit::test]
fn unsaved_edits_reach_the_recovery_folder(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("draft.txt"), "a\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);
	with_window(&s, cx, |window, cx| window.input("unsaved ğ", cx));
	cx.executor().advance_clock(Duration::from_secs(3));
	let root = s._recovery.path().to_path_buf();
	let stored = || {
		walk(&root)
			.into_iter()
			.filter(|path| path.extension().is_some_and(|ext| ext == "json"))
			.filter_map(|path| std::fs::read_to_string(path).ok())
			.any(|text| text.contains("unsaved ğ"))
	};
	wait_until(cx, "the recovery file", |_| stored());
}

fn walk(dir: &Path) -> Vec<PathBuf> {
	let mut found = Vec::new();
	if let Ok(read) = std::fs::read_dir(dir) {
		for entry in read.flatten() {
			let path = entry.path();
			if path.is_dir() {
				found.extend(walk(&path));
			} else {
				found.push(path);
			}
		}
	}
	found
}

/// Undo and Redo with nothing to replay used to bounce between the editor and
/// the workspace forever, freezing the window. They must do nothing, whether
/// they come from the keyboard in the editor or from the menu or palette.
#[gpui_kit::test]
fn undo_and_redo_with_nothing_to_replay_do_nothing(cx: &mut TestAppContext) {
	// A loop never parks, so fail the run instead of hanging it.
	let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
	let watched = done.clone();
	std::thread::spawn(move || {
		std::thread::sleep(Duration::from_secs(30));
		if !watched.load(std::sync::atomic::Ordering::SeqCst) {
			eprintln!("undo or redo with nothing to replay did not finish: an action loop");
			std::process::exit(1);
		}
	});

	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("notes.txt"), "a\n");
	let s = open(cx, Some(&file), defaults());
	wait_for_buffer(&s, cx, 1);

	with_window(&s, cx, |window, cx| window.press("ctrl-z", cx));
	with_window(&s, cx, |window, cx| window.press("ctrl-y", cx));
	dispatch(&s, cx, Undo);
	dispatch(&s, cx, Redo);
	assert_eq!(active_text(&s, cx), "a\n");

	with_window(&s, cx, |window, cx| window.input("b", cx));
	assert_eq!(active_text(&s, cx), "ba\n");
	dispatch(&s, cx, Undo);
	assert_eq!(active_text(&s, cx), "a\n");
	dispatch(&s, cx, Undo);
	assert_eq!(active_text(&s, cx), "a\n");
	dispatch(&s, cx, Redo);
	assert_eq!(active_text(&s, cx), "ba\n");
	dispatch(&s, cx, Redo);
	assert_eq!(active_text(&s, cx), "ba\n");

	// From the command palette, which holds the focus until it closes.
	let palette = |s: &Setup, cx: &mut TestAppContext, command: &str| {
		dispatch(s, cx, CommandPalette);
		assert!(has_dialog(s, cx));
		with_window(s, cx, |window, cx| window.input(command, cx));
		with_window(s, cx, |window, cx| window.press("enter", cx));
		assert!(!has_dialog(s, cx));
	};
	palette(&s, cx, "edit: undo");
	assert_eq!(active_text(&s, cx), "a\n");
	palette(&s, cx, "edit: undo");
	assert_eq!(active_text(&s, cx), "a\n");
	palette(&s, cx, "edit: redo");
	assert_eq!(active_text(&s, cx), "ba\n");
	palette(&s, cx, "edit: redo");
	assert_eq!(active_text(&s, cx), "ba\n");
	done.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Unsaved work of instances that ended without closing comes back. Enter
/// restores it (the choice that loses nothing), and a file kept by two such
/// instances comes back once, with the newer text.
#[gpui_kit::test]
fn enter_restores_the_unsaved_work_of_a_crashed_instance(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("notes.txt"), "saved\n");
	let location = Location::local(file.clone());
	let kept = tempfile::tempdir().unwrap();
	for text in ["older ğ\n", "newer ş\n"] {
		let session = recovery::Session::start(kept.path()).unwrap();
		let entry = recovery::Entry::for_location(Some(&location), "notes.txt", text.into());
		session.store("buffer-1", &entry).unwrap();
		// Dropped without finishing, as when the process is killed.
		drop(session);
		std::thread::sleep(Duration::from_millis(5));
	}
	let kept_path = kept.path().to_path_buf();
	let s = open_in(cx, Some(dir.path()), defaults(), kept);
	wait_until(cx, "the recovery question", |cx| has_dialog(&s, cx));
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	wait_for_buffer(&s, cx, 1);
	assert_eq!(active_text(&s, cx), "newer ş\n");
	assert!(active_dirty(&s, cx));
	assert!(!has_dialog(&s, cx));
	std::thread::sleep(Duration::from_millis(200));
	cx.run_until_parked();
	assert_eq!(buffer_count(&s, cx), 1);
	assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved\n");
	assert!(recovery::find_orphans(&kept_path).is_empty());
}

/// Deleting a folder from the tree closes the tabs of its files that have no
/// unsaved changes and keeps the others, so no typing is lost.
#[gpui_kit::test]
fn deleting_a_folder_closes_its_clean_tabs(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let clean = write(&dir.path().join("eski").join("a.txt"), "a\n");
	let edited = write(&dir.path().join("eski").join("b.txt"), "b\n");
	let other = write(&dir.path().join("c.txt"), "c\n");
	let s = open(cx, Some(dir.path()), defaults());
	let open_file = |cx: &mut TestAppContext, path: &Path, count: usize| {
		let path = path.to_path_buf();
		with_window(&s, cx, |window, cx| {
			s.workspace
				.update(cx, |workspace, cx| workspace.open_path(path, window, cx))
		});
		wait_for_buffer(&s, cx, count);
	};
	open_file(cx, &clean, 1);
	open_file(cx, &edited, 2);
	with_window(&s, cx, |window, cx| window.input("değişti ", cx));
	assert!(active_dirty(&s, cx));
	open_file(cx, &other, 3);

	std::fs::remove_dir_all(dir.path().join("eski")).unwrap();
	let folder = Location::local(dir.path().join("eski"));
	with_window(&s, cx, |_, cx| {
		let tree = s.workspace.read(cx).tree().clone();
		tree.update(cx, |_, cx| cx.emit(TreeEvent::Deleted(folder)));
	});
	let open: Vec<String> = cx.update(|cx| {
		s.workspace
			.read(cx)
			.buffers()
			.iter()
			.map(|buffer| buffer.read(cx).title())
			.collect()
	});
	assert_eq!(open, ["b.txt", "c.txt"]);
}

/// In a question, Enter takes the focused button: the first one at first,
/// another after Tab. Escape takes none.
#[gpui_kit::test]
fn enter_takes_the_focused_button_of_a_question(cx: &mut TestAppContext) {
	let s = open(cx, None, defaults());
	let chosen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
	let ask = |cx: &mut TestAppContext| {
		let chosen = chosen.clone();
		with_window(&s, cx, |window, cx| {
			rubric_app::prompts::confirm(
				window,
				cx,
				"Delete",
				"Move it to the trash?",
				vec![
					("Cancel", Choice::Normal),
					("Move to Trash", Choice::Danger),
				],
				move |choice, _, _| chosen.borrow_mut().push(choice),
			)
		});
		assert!(has_dialog(&s, cx));
	};
	ask(cx);
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	ask(cx);
	with_window(&s, cx, |window, cx| window.press("tab", cx));
	with_window(&s, cx, |window, cx| window.press("enter", cx));
	ask(cx);
	with_window(&s, cx, |window, cx| window.press("escape", cx));
	assert!(!has_dialog(&s, cx));
	assert_eq!(*chosen.borrow(), [0, 1]);
}
