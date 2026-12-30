//! The Markdown preview, driven in headless test windows.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::input::Undo;
use gpui_kit::component::text::CaretAffinity;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action, AppContext as _, Entity, Focusable as _, TestAppContext, WindowHandle};
use gpui_kit::{
	MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point, px, size,
};
use rubric_app::actions::{FindInFile, GoToHeading, TogglePreview, TogglePreviewToSide};
use rubric_app::preview::{Mode, Preview};
use rubric_app::workspace::{Startup, Workspace};
use rubric_core::config::{self, Config, PreviewOpen};

struct Setup {
	handle: WindowHandle<Root>,
	workspace: Entity<Workspace>,
	_recovery: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, path: &Path, config: Config) -> Setup {
	cx.executor().allow_parking();
	cx.update(rubric_app::init);
	let recovery = tempfile::tempdir().unwrap();
	let root = recovery.path().to_path_buf();
	let startup = Startup {
		path: Some(path.to_path_buf()),
		..Startup::default()
	};
	let loaded = config::Loaded {
		config,
		error: None,
	};
	let mut content = None;
	let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
		let view = cx.new(|cx| Workspace::new(startup, loaded, Some(root), window, cx));
		content = Some(view.clone());
		Root::new(view, window, cx)
	});
	let s = Setup {
		handle,
		workspace: content.expect("window built"),
		_recovery: recovery,
	};
	cx.update_window(s.handle.into(), |_, window, _| window.activate_window())
		.unwrap();
	wait_until(&s, cx, "the file to open", |s, cx| {
		cx.update(|cx| !s.workspace.read(cx).buffers().is_empty())
	});
	s
}

/// Draws a frame and lets everything it started settle.
fn frame(s: &Setup, cx: &mut TestAppContext) {
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.render_frame(cx);
	})
	.unwrap();
	cx.run_until_parked();
}

/// Draws frames until `check` holds. Files are read on another runtime, so
/// this waits in real time; the app's timers advance with it.
fn wait_until(
	s: &Setup,
	cx: &mut TestAppContext,
	what: &str,
	mut check: impl FnMut(&Setup, &mut TestAppContext) -> bool,
) {
	let start = Instant::now();
	loop {
		frame(s, cx);
		if check(s, cx) {
			return;
		}
		assert!(
			start.elapsed() < Duration::from_secs(15),
			"timed out waiting for {what}"
		);
		cx.executor().advance_clock(Duration::from_millis(20));
		std::thread::sleep(Duration::from_millis(5));
	}
}

fn settle(s: &Setup, cx: &mut TestAppContext) {
	for _ in 0..30 {
		frame(s, cx);
		cx.executor().advance_clock(Duration::from_millis(20));
	}
}

fn dispatch(s: &Setup, cx: &mut TestAppContext, action: impl Action) {
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.render_frame(cx);
		window.dispatch_action(Box::new(action), cx);
	})
	.unwrap();
	cx.run_until_parked();
}

fn mode(s: &Setup, cx: &mut TestAppContext) -> Mode {
	cx.update(|cx| s.workspace.read(cx).preview_mode(cx))
}

fn preview(s: &Setup, cx: &mut TestAppContext) -> Entity<Preview> {
	cx.update(|cx| s.workspace.read(cx).preview(cx).cloned())
		.expect("a preview")
}

fn text(s: &Setup, cx: &mut TestAppContext) -> String {
	cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		workspace.active().unwrap().read(cx).text(cx)
	})
}

fn rendered(s: &Setup, cx: &mut TestAppContext) -> String {
	let preview = preview(s, cx);
	cx.update(|cx| {
		let state = preview.read(cx).text_state().clone();
		state.read(cx).rendered_text().as_str().to_string()
	})
}

/// Waits until the preview shows the editor's text.
fn wait_shown(s: &Setup, cx: &mut TestAppContext) {
	wait_until(s, cx, "the preview", |s, cx| {
		let current = text(s, cx);
		let preview = preview(s, cx);
		cx.update(|cx| {
			let preview = preview.read(cx);
			preview.shown() == Some(current.as_str()) && !preview.text_state().read(cx).is_parsing()
		})
	});
}

fn notice(s: &Setup, cx: &mut TestAppContext) -> String {
	cx.update(|cx| {
		s.workspace
			.read(cx)
			.notice()
			.unwrap_or_default()
			.to_string()
	})
}

/// Clicks the rendered text at a source offset.
fn click_source(s: &Setup, cx: &mut TestAppContext, offset: usize, shift: f32) {
	let preview = preview(s, cx);
	let bounds = cx
		.update(|cx| {
			let state = preview.read(cx).text_state().clone();
			state
				.read(cx)
				.bounds_for_source_offset(offset, CaretAffinity::Downstream)
		})
		.expect("the place is on screen");
	let position = point(bounds.left() + px(shift), bounds.center().y);
	cx.update_window(s.handle.into(), |_, window, cx| {
		let button = MouseButton::Left;
		for event in [
			PlatformInput::MouseMove(MouseMoveEvent {
				position,
				..Default::default()
			}),
			PlatformInput::MouseDown(MouseDownEvent {
				button,
				position,
				click_count: 1,
				..Default::default()
			}),
			PlatformInput::MouseUp(MouseUpEvent {
				button,
				position,
				click_count: 1,
				..Default::default()
			}),
		] {
			window.dispatch_event(event, cx);
			window.render_frame(cx);
		}
	})
	.unwrap();
	cx.run_until_parked();
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> PathBuf {
	std::fs::create_dir_all(path.parent().unwrap()).unwrap();
	std::fs::write(path, bytes).unwrap();
	path.to_path_buf()
}

fn config_open(open: PreviewOpen) -> Config {
	let mut config = Config::default();
	config.preview.open = open;
	config
}

#[gpui_kit::test]
fn the_preview_follows_the_editor(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("a.md"), "# Başlık\n\n**bold** text\n");
	let s = open(cx, &file, Config::default());
	assert_eq!(mode(&s, cx), Mode::Editor);

	dispatch(&s, cx, TogglePreviewToSide);
	assert_eq!(mode(&s, cx), Mode::Side);
	wait_shown(&s, cx);
	assert_eq!(rendered(&s, cx).trim(), "Başlık\nbold text");

	// The editor keeps the focus and typing arrives in the preview.
	cx.update_window(s.handle.into(), |_, window, cx| window.input("x", cx))
		.unwrap();
	wait_shown(&s, cx);
	assert!(text(&s, cx).starts_with("x# Başlık"));
	assert!(rendered(&s, cx).contains("x# Başlık"));

	dispatch(&s, cx, TogglePreview);
	assert_eq!(mode(&s, cx), Mode::Full);
	frame(&s, cx);
	// The hidden editor gets no input, and shortcuts still work.
	let view = preview(&s, cx);
	cx.update_window(s.handle.into(), |_, window, cx| {
		assert!(view.focus_handle(cx).contains_focused(window, cx));
	})
	.unwrap();
	dispatch(&s, cx, FindInFile);
	assert_eq!(mode(&s, cx), Mode::Side, "searching needs the editor");
	dispatch(&s, cx, TogglePreviewToSide);
	assert_eq!(mode(&s, cx), Mode::Editor);
}

#[gpui_kit::test]
fn other_files_have_no_preview(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("a.rs"), "fn main() {}\n");
	let s = open(cx, &file, config_open(PreviewOpen::Side));
	assert_eq!(mode(&s, cx), Mode::Editor);
	dispatch(&s, cx, TogglePreview);
	assert_eq!(mode(&s, cx), Mode::Editor);
	assert!(notice(&s, cx).contains("Markdown"));
}

#[gpui_kit::test]
fn formulas_diagrams_and_extras_are_drawn(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let source = "---\ntitle: Test\n---\n\n# Math $x^2$\n\nCosts $5 and $10.\n\n$$\n\\frac{a}{b}\n$$\n\n$$c$$\n\n\
		```mermaid\nflowchart TD\n A --> B\n```\n\n```mermaid\nnonsense\n```\n\n$\\frac{$\n\n\
		> [!WARNING]\n> Careful\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [ ] todo\n\nNote[^1]\n\n[^1]: Foot\n\n\
		<details><summary>More</summary>hidden</details>\n\n```rust\nfn main() {}\n```\n";
	let file = write(&dir.path().join("a.md"), source);
	let s = open(cx, &file, config_open(PreviewOpen::Preview));
	assert_eq!(mode(&s, cx), Mode::Full);
	wait_shown(&s, cx);
	settle(&s, cx);
	let view = preview(&s, cx);
	assert_eq!(cx.update(|cx| view.read(cx).drawing_counts()), (4, 2));
	let shown = rendered(&s, cx);
	assert!(shown.contains("Costs $5 and $10."), "{shown}");
	assert!(shown.contains("Careful") && !shown.contains("[!WARNING]"));
	assert!(shown.contains("Foot"), "{shown}");

	// Drawings that are gone are forgotten.
	cx.update(|cx| {
		let editor = s
			.workspace
			.read(cx)
			.active()
			.unwrap()
			.read(cx)
			.editor
			.clone();
		cx.update_window(s.handle.into(), |_, window, cx| {
			editor.update(cx, |state, cx| {
				state.set_selected_range(0..source.len(), cx);
				state.replace("$y$", window, cx);
			})
		})
		.unwrap();
	});
	wait_shown(&s, cx);
	assert_eq!(cx.update(|cx| view.read(cx).drawing_counts()), (1, 0));
}

#[gpui_kit::test]
fn images_come_from_the_folder_and_not_from_the_web(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"/>"#;
	write(&dir.path().join("img/a b.svg"), svg);
	write(&dir.path().join("secret.txt"), "secret");
	let file = write(
		&dir.path().join("a.md"),
		"![a](img/a%20b.svg)\n\n![b](https://127.0.0.1:9/b.png)\n\n![c](missing.png)\n\n![d](secret.txt)\n\n![e](file:///etc/passwd)\n\n<img src=\"img/a%20b.svg\" width=\"10\">\n\n<img src=\"https://127.0.0.1:9/html.png\">\n\ntext <img src=\"https://127.0.0.1:9/inline.png\"> text\n",
	);
	let s = open(cx, &file, config_open(PreviewOpen::Preview));
	let status = |s: &Setup, cx: &mut TestAppContext, url: &str| {
		let view = preview(s, cx);
		cx.update(|cx| view.read(cx).image_status(url))
			.unwrap_or_default()
	};
	wait_until(&s, cx, "the images", |s, cx| {
		status(s, cx, "img/a%20b.svg") == "ready"
			&& status(s, cx, "https://127.0.0.1:9/b.png") == "blocked"
			&& status(s, cx, "https://127.0.0.1:9/html.png") == "blocked"
			&& status(s, cx, "https://127.0.0.1:9/inline.png") == "blocked"
			&& !matches!(status(s, cx, "missing.png").as_str(), "" | "loading")
			&& !matches!(status(s, cx, "secret.txt").as_str(), "" | "loading")
	});
	assert_eq!(status(&s, cx, "secret.txt"), "not an image file");
	assert!(status(&s, cx, "file:///etc/passwd").contains("not opened"));
}

#[gpui_kit::test]
fn a_task_click_edits_the_text_once(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("a.md"), "# T\n\n- [ ] one\n- [x] two\n");
	let s = open(cx, &file, config_open(PreviewOpen::Preview));
	wait_shown(&s, cx);
	settle(&s, cx);
	let offset = text(&s, cx).find("one").unwrap();
	click_source(&s, cx, offset, -16.);
	assert_eq!(text(&s, cx), "# T\n\n- [x] one\n- [x] two\n");
	wait_shown(&s, cx);

	// Undo shows the editor, which holds the history.
	dispatch(&s, cx, Undo);
	settle(&s, cx);
	assert_eq!(mode(&s, cx), Mode::Side);
	assert_eq!(text(&s, cx), "# T\n\n- [ ] one\n- [x] two\n");
}

#[gpui_kit::test]
fn a_read_only_file_keeps_its_tasks(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let file = write(&dir.path().join("a.md"), b"- [ ] one \xff\n");
	let s = open(cx, &file, config_open(PreviewOpen::Preview));
	wait_shown(&s, cx);
	settle(&s, cx);
	let before = text(&s, cx);
	click_source(&s, cx, before.find("one").unwrap(), -16.);
	assert_eq!(text(&s, cx), before);
	assert!(notice(&s, cx).contains("read-only"));
}

#[gpui_kit::test]
fn links_open_files_and_headings(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let filler = "word\n\n".repeat(120);
	write(
		&dir.path().join("docs/b.md"),
		format!("# B\n\n{filler}## Son Bölüm\n\n{filler}"),
	);
	let file = write(
		&dir.path().join("a.md"),
		"[next](docs/b.md#son-bölüm)\n\n[bad](javascript:alert)\n",
	);
	let s = open(cx, &file, config_open(PreviewOpen::Preview));
	wait_shown(&s, cx);
	settle(&s, cx);
	let bad = text(&s, cx).find("bad").unwrap();
	click_source(&s, cx, bad, 6.);
	assert!(notice(&s, cx).contains("javascript"), "{}", notice(&s, cx));

	click_source(&s, cx, 1, 6.);
	wait_until(&s, cx, "the linked file", |s, cx| {
		cx.update(|cx| s.workspace.read(cx).buffers().len() == 2)
	});
	assert_eq!(mode(&s, cx), Mode::Full, "reading goes on");
	wait_shown(&s, cx);
	settle(&s, cx);
	let heading = text(&s, cx).find("Son Bölüm").unwrap();
	let view = preview(&s, cx);
	let (top, viewport) = cx.update(|cx| {
		let state = view.read(cx).text_state().read(cx);
		let place = state.bounds_for_source_offset(heading, CaretAffinity::Downstream);
		(
			place.expect("the heading is shown").top(),
			state.list_state().viewport_bounds().top(),
		)
	});
	assert!((top - viewport).abs() < px(30.), "{top} {viewport}");
}

#[gpui_kit::test]
fn the_heading_list_jumps_to_the_chosen_one(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let filler = "word\n\n".repeat(80);
	// Two headings share a text; the list is filtered while typing.
	let source =
		format!("# Start\n\n{filler}## Same\n\n{filler}## Other\n\n{filler}## Same\n\n{filler}");
	let file = write(&dir.path().join("a.md"), &source);
	let s = open(cx, &file, config_open(PreviewOpen::Side));
	wait_shown(&s, cx);
	settle(&s, cx);
	let second = source.rfind("## Same").unwrap();
	let pick = |cx: &mut TestAppContext, keys: &str| {
		dispatch(&s, cx, GoToHeading);
		settle(&s, cx);
		cx.update_window(s.handle.into(), |_, window, cx| window.input("same", cx))
			.unwrap();
		settle(&s, cx);
		cx.simulate_keystrokes(s.handle.into(), keys);
		settle(&s, cx);
	};

	pick(cx, "down enter");
	let row = cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		let editor = workspace.active().unwrap().read(cx).editor.clone();
		editor.read(cx).cursor_position().line as usize
	});
	assert_eq!(row, source[..second].matches('\n').count());

	dispatch(&s, cx, TogglePreview);
	assert_eq!(mode(&s, cx), Mode::Full);
	settle(&s, cx);
	pick(cx, "enter");
	assert_eq!(mode(&s, cx), Mode::Full, "reading goes on");
	let first = source.find("Same").unwrap();
	let view = preview(&s, cx);
	let (top, viewport) = cx.update(|cx| {
		let state = view.read(cx).text_state().read(cx);
		let place = state.bounds_for_source_offset(first, CaretAffinity::Downstream);
		(
			place.expect("the heading is shown").top(),
			state.list_state().viewport_bounds().top(),
		)
	});
	assert!((top - viewport).abs() < px(30.), "{top} {viewport}");
}

#[gpui_kit::test]
fn both_sides_scroll_together(cx: &mut TestAppContext) {
	let dir = tempfile::tempdir().unwrap();
	let source: String = (0..200)
		.map(|n| format!("## Heading {n}\n\nSome text for {n}.\n\n"))
		.collect();
	let file = write(&dir.path().join("a.md"), &source);
	let s = open(cx, &file, config_open(PreviewOpen::Side));
	wait_shown(&s, cx);
	settle(&s, cx);
	let view = preview(&s, cx);
	let editor = cx.update(|cx| {
		let workspace = s.workspace.read(cx);
		workspace.active().unwrap().read(cx).editor.clone()
	});
	let preview_row = |cx: &mut TestAppContext| {
		cx.update(|cx| {
			let state = view.read(cx).text_state().read(cx);
			let corner = state.list_state().viewport_bounds().origin + point(px(30.), px(8.));
			let hit = state.source_offset_for_point(corner).expect("text on top");
			source[..hit.offset()].matches('\n').count()
		})
	};
	let editor_row = |cx: &mut TestAppContext| {
		cx.update(|cx| {
			let state = editor.read(cx);
			(-state.scroll_y_f64() / f64::from(state.line_height().unwrap())).round() as usize
		})
	};

	cx.update(|cx| {
		editor.update(cx, |state, cx| {
			let line = f64::from(state.line_height().unwrap());
			state.set_scroll_y_f64(-400. * line, cx);
		})
	});
	settle(&s, cx);
	assert_eq!(editor_row(cx), 400, "the editor stays where it was put");
	assert!(preview_row(cx).abs_diff(400) <= 2, "{}", preview_row(cx));

	cx.update(|cx| {
		view.update(cx, |view, cx| {
			let state = view.text_state().clone();
			state.read(cx).list_state().scroll_by(px(1500.));
			cx.notify();
		})
	});
	settle(&s, cx);
	let (left, right) = (editor_row(cx), preview_row(cx));
	assert!(right > 410, "{right}");
	assert!(left.abs_diff(right) <= 2, "{left} {right}");

	// A new block above must not throw the reader back to the top.
	cx.update_window(s.handle.into(), |_, window, cx| {
		editor.update(cx, |state, cx| {
			let scroll = state.scroll_y_f64();
			let end = state.text().len();
			state.set_selected_range(end..end, cx);
			state.replace("\n\nnew block\n", window, cx);
			state.set_scroll_y_f64(scroll, cx);
		})
	})
	.unwrap();
	wait_shown(&s, cx);
	settle(&s, cx);
	assert!(preview_row(cx).abs_diff(right) <= 2, "{}", preview_row(cx));
}
