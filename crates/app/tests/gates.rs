//! Phase 1 gate tests, run against the real `gpui-kit` editor in headless windows.
//! They guard the foundation the app is built on: input, clipboard, completion.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::component::input::{
	CompletionProvider, Editor, EditorState, InputEvent, Rope, RopeExt, ShowCompletions,
};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
	App, AppContext, ClipboardItem, Context, Entity, KeyBinding, KeyDownEvent, Keystroke,
	Modifiers, PlatformInput, Result, Subscription, Task, TestAppContext, Window, WindowHandle,
	actions, base::Root, div, prelude::*, px, size,
};
use lsp_types::{
	CompletionContext, CompletionItem, CompletionResponse, InlineCompletionContext,
	InlineCompletionItem, InlineCompletionResponse,
};

actions!(gate_test, [Probe]);

struct Fixture {
	editor: Entity<EditorState>,
	probes: Rc<Cell<usize>>,
}

impl Render for Fixture {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let probes = self.probes.clone();
		div()
			.id("root")
			.size_full()
			.on_action(cx.listener(move |_, _: &Probe, _, _| probes.set(probes.get() + 1)))
			.child(Editor::new(&self.editor).size_full())
	}
}

struct Setup {
	handle: WindowHandle<Root>,
	editor: Entity<EditorState>,
	probes: Rc<Cell<usize>>,
	_changes: Subscription,
}

fn setup(cx: &mut TestAppContext, value: &'static str) -> Setup {
	cx.update(gpui_kit::init);
	let probes = Rc::new(Cell::new(0));
	let mut content = None;
	let handle = cx.open_window(size(px(800.), px(480.)), |window, cx| {
		let view = cx.new(|cx| Fixture {
			editor: cx.new(|cx| {
				EditorState::new(window, cx)
					.language("rust")
					.default_value(value)
			}),
			probes: probes.clone(),
		});
		content = Some(view.clone());
		Root::new(view, window, cx)
	});
	let view = content.expect("window built");
	let editor = cx.update(|cx| view.read(cx).editor.clone());
	let changes = cx.update(|cx| cx.subscribe(&editor, |_, _: &InputEvent, _| {}));
	cx.update_window(handle.into(), |_, window, _| window.activate_window())
		.unwrap();
	cx.run_until_parked();
	cx.update_window(handle.into(), |_, window, cx| {
		window.render_frame(cx);
		window.click(("input", editor.entity_id()), cx);
	})
	.unwrap();
	cx.run_until_parked();
	Setup {
		handle,
		editor,
		probes,
		_changes: changes,
	}
}

fn text(setup: &Setup, cx: &mut TestAppContext) -> String {
	cx.update(|cx| setup.editor.read(cx).text().to_string())
}

const TURKISH: &str = "ğ ü ş ı ö ç Ğ Ü Ş İ Ö Ç";
const ALTGR: &str = "@ # { } [ ] \\ |";

#[gpui_kit::test]
fn gate3_typing_turkish_and_altgr_characters(cx: &mut TestAppContext) {
	let s = setup(cx, "");
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.input(TURKISH, cx);
		window.press("enter", cx);
		window.input(ALTGR, cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), format!("{TURKISH}\n{ALTGR}"));
	// Lowercase dotted and dotless i stay distinct after a round trip.
	assert!(text(&s, cx).contains('ı') && text(&s, cx).contains('İ'));
}

/// On Windows, AltGr arrives as Ctrl+Alt. GPUI marks such key downs as
/// `prefer_character_input` when they produce a character, so a Ctrl+Alt
/// binding must not swallow the character.
#[gpui_kit::test]
fn gate3_altgr_keydown_does_not_trigger_ctrl_alt_bindings(cx: &mut TestAppContext) {
	let s = setup(cx, "");
	// Turkish Q layout: AltGr+Q types '@'. Bind the same chord to a probe action.
	cx.update(|cx| cx.bind_keys([KeyBinding::new("ctrl-alt-q", Probe, None)]));
	let altgr_q = |prefer_character_input| {
		PlatformInput::KeyDown(KeyDownEvent {
			keystroke: Keystroke {
				modifiers: Modifiers {
					control: true,
					alt: true,
					..Default::default()
				},
				key: "q".into(),
				key_char: Some("@".into()),
			},
			is_held: false,
			prefer_character_input,
		})
	};
	cx.update_window(s.handle.into(), |_, window, cx| {
		// AltGr+Q: the platform prefers character input.
		let result = window.dispatch_event(altgr_q(true), cx);
		assert!(result.propagate, "AltGr key down must reach text input");
		// The platform then delivers the character (WM_CHAR on Windows).
		window.input("@", cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(s.probes.get(), 0, "AltGr must not fire a Ctrl+Alt binding");
	assert_eq!(text(&s, cx), "@");

	// A real Ctrl+Alt+Q chord (no character) still reaches the binding.
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.dispatch_event(altgr_q(false), cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(s.probes.get(), 1);
	assert_eq!(text(&s, cx), "@");
}

#[gpui_kit::test]
fn gate4_copy_paste_undo_with_non_ascii_text(cx: &mut TestAppContext) {
	let s = setup(cx, "");
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.input("şeker ğ İ", cx);
		// Select "ğ İ" (3 characters) and copy it.
		for _ in 0..3 {
			window.press("shift-left", cx);
		}
		window.press("secondary-c", cx);
		assert_eq!(
			cx.read_from_clipboard()
				.and_then(|item| item.text())
				.as_deref(),
			Some("ğ İ")
		);
		window.press("end", cx);
		window.press("secondary-v", cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), "şeker ğ İğ İ");

	cx.update_window(s.handle.into(), |_, window, cx| {
		window.press("secondary-z", cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), "şeker ğ İ", "undo removes the paste");

	cx.update_window(s.handle.into(), |_, window, cx| {
		window.press("secondary-y", cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), "şeker ğ İğ İ", "redo restores the paste");

	// Paste text that came from outside the editor, with CRLF and emoji.
	cx.update_window(s.handle.into(), |_, window, cx| {
		cx.write_to_clipboard(ClipboardItem::new_string("çay ☕\nöğle".into()));
		window.press("secondary-a", cx);
		window.press("secondary-v", cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), "çay ☕\nöğle");
	cx.update(|cx| assert_eq!(s.editor.read(cx).text().lines_len(), 2));
}

/// A custom completion source: a menu completion and an inline (ghost text)
/// suggestion, both coming from our own provider.
#[derive(Default)]
struct CustomSource {
	menu_requests: RefCell<Vec<usize>>,
	inline_requests: RefCell<Vec<(String, usize)>>,
}

impl CompletionProvider for CustomSource {
	fn completions(
		&self,
		_: &Rope,
		offset: usize,
		_: CompletionContext,
		_: &mut Window,
		_: &mut App,
	) -> Task<Result<CompletionResponse>> {
		self.menu_requests.borrow_mut().push(offset);
		Task::ready(Ok(CompletionResponse::Array(vec![CompletionItem {
			label: "println!".into(),
			insert_text: Some("println!".into()),
			..Default::default()
		}])))
	}

	fn is_completion_trigger(&self, _: usize, _: &str, _: &mut App) -> bool {
		false
	}

	fn inline_completion_debounce(&self) -> std::time::Duration {
		std::time::Duration::from_millis(1)
	}

	fn inline_completion(
		&self,
		text: &Rope,
		offset: usize,
		_: InlineCompletionContext,
		_: &mut Window,
		_: &mut App,
	) -> Task<Result<InlineCompletionResponse>> {
		self.inline_requests
			.borrow_mut()
			.push((text.to_string(), offset));
		Task::ready(Ok(InlineCompletionResponse::Array(vec![
			InlineCompletionItem {
				insert_text: "rintln!(\"ğ\");".into(),
				filter_text: None,
				range: None,
				command: None,
				insert_text_format: None,
			},
		])))
	}
}

#[gpui_kit::test]
fn gate5_custom_source_ghost_text_accept_and_dismiss(cx: &mut TestAppContext) {
	let s = setup(cx, "");
	let source = Rc::new(CustomSource::default());
	s.editor.update(cx, |state, _| {
		state.lsp_mut().completion_provider = Some(source.clone());
	});

	// Type, wait for the debounce, then accept the ghost text with Tab.
	cx.update_window(s.handle.into(), |_, window, cx| window.input("p", cx))
		.unwrap();
	cx.background_executor
		.advance_clock(std::time::Duration::from_millis(5));
	cx.run_until_parked();
	assert_eq!(*source.inline_requests.borrow(), vec![("p".into(), 1)]);
	assert_eq!(text(&s, cx), "p", "ghost text is not part of the buffer");
	cx.update_window(s.handle.into(), |_, window, cx| window.press("tab", cx))
		.unwrap();
	cx.run_until_parked();
	assert_eq!(text(&s, cx), "println!(\"ğ\");");

	// A new suggestion dismissed with Escape leaves the buffer alone.
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.press("enter", cx);
		window.input("p", cx);
	})
	.unwrap();
	cx.background_executor
		.advance_clock(std::time::Duration::from_millis(5));
	cx.run_until_parked();
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.press("escape", cx);
		window.press("tab", cx);
	})
	.unwrap();
	cx.run_until_parked();
	let after = text(&s, cx);
	assert!(after.starts_with("println!(\"ğ\");\np"), "{after:?}");
	assert!(
		!after.contains("p println"),
		"dismissed ghost text was inserted"
	);
	assert_eq!(source.inline_requests.borrow().len(), 2);
}

#[gpui_kit::test]
fn gate5_custom_source_menu_completion(cx: &mut TestAppContext) {
	let s = setup(cx, "");
	let source = Rc::new(CustomSource::default());
	s.editor.update(cx, |state, _| {
		state.lsp_mut().completion_provider = Some(source.clone());
	});
	cx.update_window(s.handle.into(), |_, window, cx| {
		window.input("pr", cx);
		// Explicit completion request. The editor has no default binding for
		// it, so the app dispatches the action (Rubric binds Ctrl+Space).
		window.dispatch_action(Box::new(ShowCompletions), cx);
	})
	.unwrap();
	cx.run_until_parked();
	assert_eq!(*source.menu_requests.borrow(), vec![2]);
}
