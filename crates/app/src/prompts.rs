//! Small modal questions: confirmations and one-line text prompts.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
	App, AppContext as _, FocusHandle, Focusable as _, IntoElement as _, ParentElement as _,
	SharedString, Styled as _, Subscription, Window, div, px,
};

/// How a confirmation button looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Choice {
	Primary,
	Danger,
	Normal,
}

/// Asks a question with buttons. `on_choice` gets the index of the button;
/// Escape closes the dialog without calling it. Enter picks the focused
/// button, which is the first one when the dialog opens: make it the choice
/// that loses nothing.
pub fn confirm(
	window: &mut Window,
	cx: &mut App,
	title: impl Into<SharedString>,
	message: impl Into<SharedString>,
	buttons: Vec<(&'static str, Choice)>,
	on_choice: impl Fn(usize, &mut Window, &mut App) + 'static,
) {
	let title: SharedString = title.into();
	let message: SharedString = message.into();
	let on_choice = Rc::new(on_choice);
	// One focus handle per button, made once: Enter goes to the dialog
	// before the button, so the dialog asks which button has the focus.
	let handles: Rc<Vec<FocusHandle>> =
		Rc::new(buttons.iter().map(|_| cx.focus_handle()).collect());
	window.open_dialog(cx, move |dialog, _, cx| {
		let footer =
			h_flex()
				.gap_2()
				.justify_end()
				.w_full()
				.children(buttons.iter().enumerate().map(|(index, (label, choice))| {
					let on_choice = on_choice.clone();
					let button = Button::new(("choice", index))
						.label(*label)
						.track_focus(&handles[index])
						.on_click(move |_, window, cx| {
							window.close_dialog(cx);
							on_choice(index, window, cx);
						});
					match choice {
						Choice::Primary => button.primary(),
						Choice::Danger => button.danger(),
						Choice::Normal => button.outline(),
					}
				}));
		let on_enter = on_choice.clone();
		let handles = handles.clone();
		dialog
			.title(title.clone())
			.on_ok(move |_, window, cx| {
				let index = handles
					.iter()
					.position(|handle| handle.is_focused(window))
					.unwrap_or(0);
				on_enter(index, window, cx);
				true
			})
			.w(px(460.))
			.close_button(false)
			.overlay_closable(false)
			.child(
				div()
					.text_sm()
					.text_color(cx.theme().muted_foreground)
					.child(message.clone()),
			)
			.footer(footer)
	});
}

/// Asks for one line of text. `on_submit` gets the text when the user
/// presses Enter or the OK button; it returns an error message to keep the
/// dialog open.
pub fn prompt_text(
	window: &mut Window,
	cx: &mut App,
	title: impl Into<SharedString>,
	initial: &str,
	select: Option<std::ops::Range<usize>>,
	on_submit: impl Fn(String, &mut Window, &mut App) -> Result<(), String> + 'static,
) {
	prompt(
		window,
		cx,
		title.into(),
		None,
		initial,
		select,
		false,
		on_submit,
	);
}

/// Asks for a password or passphrase: the text is hidden, and the input is
/// cleared once submitted.
pub fn prompt_secret(
	window: &mut Window,
	cx: &mut App,
	title: impl Into<SharedString>,
	message: impl Into<SharedString>,
	echo: bool,
	on_submit: impl Fn(String, &mut Window, &mut App) -> Result<(), String> + 'static,
) {
	prompt(
		window,
		cx,
		title.into(),
		Some(message.into()),
		"",
		None,
		!echo,
		on_submit,
	);
}

#[allow(clippy::too_many_arguments)]
fn prompt(
	window: &mut Window,
	cx: &mut App,
	title: SharedString,
	message: Option<SharedString>,
	initial: &str,
	select: Option<std::ops::Range<usize>>,
	masked: bool,
	on_submit: impl Fn(String, &mut Window, &mut App) -> Result<(), String> + 'static,
) {
	let input = cx.new(|cx| {
		InputState::new(window, cx)
			.masked(masked)
			.default_value(initial.to_string())
	});
	if let Some(range) = select {
		input.update(cx, |state, cx| state.set_selected_range(range, cx));
	}
	let error: Rc<RefCell<Option<SharedString>>> = Rc::default();
	let on_submit = Rc::new(on_submit);
	let submit = {
		let input = input.clone();
		let error = error.clone();
		let on_submit = on_submit.clone();
		Rc::new(move |window: &mut Window, cx: &mut App| {
			let text = input.read(cx).value().to_string();
			if masked {
				input.update(cx, |state, cx| state.set_value("", window, cx));
			}
			match on_submit(text, window, cx) {
				Ok(()) => window.close_dialog(cx),
				Err(message) => {
					*error.borrow_mut() = Some(message.into());
					window.refresh();
				}
			}
		})
	};
	let subscription: Rc<RefCell<Option<Subscription>>> = Rc::default();
	*subscription.borrow_mut() = Some(window.subscribe(&input, cx, {
		let submit = submit.clone();
		move |_, event: &InputEvent, window, cx| {
			if let InputEvent::PressEnter { .. } = event {
				submit(window, cx);
			}
		}
	}));
	let first = Cell::new(true);
	window.open_dialog(cx, move |dialog, window, cx| {
		let _keep = subscription.clone();
		if first.replace(false) {
			input.focus_handle(cx).focus(window, cx);
		}
		let submit = submit.clone();
		dialog
			.title(title.clone())
			.w(px(520.))
			.close_button(false)
			.child(
				v_flex()
					.gap_2()
					.children(message.clone().map(|message| {
						div()
							.text_sm()
							.text_color(cx.theme().muted_foreground)
							.child(message)
					}))
					.child(Input::new(&input))
					.children(error.borrow().clone().map(|message| {
						div().text_sm().text_color(cx.theme().danger).child(message)
					})),
			)
			.footer(
				h_flex()
					.gap_2()
					.justify_end()
					.w_full()
					.child(
						Button::new("cancel")
							.outline()
							.label("Cancel")
							.on_click(|_, window, cx| window.close_dialog(cx)),
					)
					.child(
						Button::new("ok")
							.primary()
							.label("OK")
							.on_click(move |_, window, cx| submit(window, cx)),
					)
					.into_any_element(),
			)
	});
}
