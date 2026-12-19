//! The output panel: a profile's named command runs here, read-only, with a
//! button that stops the whole process tree.
use std::collections::VecDeque;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
	Context, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
	ScrollStrategy, SharedString, Styled as _, Task, UniformListScrollHandle, Window, div,
	prelude::FluentBuilder as _, px, uniform_list,
};
use rubric_core::fs::{CommandSpec, FileSystem, ProcessControl};
use rubric_core::runtime;
use tokio::io::AsyncBufReadExt as _;
use tokio::sync::mpsc;

/// Lines kept; older ones are dropped.
const MAX_LINES: usize = 10_000;

pub enum OutputEvent {
	Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
	Idle,
	Running,
	Exited(Option<i32>),
	Stopped,
	Failed(String),
}

pub struct OutputPanel {
	title: SharedString,
	lines: VecDeque<SharedString>,
	state: RunState,
	control: Option<Arc<dyn ProcessControl>>,
	scroll: UniformListScrollHandle,
	_task: Option<Task<()>>,
}

impl EventEmitter<OutputEvent> for OutputPanel {}

enum Chunk {
	Line(String),
	Done(Option<i32>),
	Failed(String),
}

impl OutputPanel {
	pub fn new() -> Self {
		Self {
			title: SharedString::default(),
			lines: VecDeque::new(),
			state: RunState::Idle,
			control: None,
			scroll: UniformListScrollHandle::new(),
			_task: None,
		}
	}

	pub fn state(&self) -> &RunState {
		&self.state
	}

	pub fn text(&self) -> String {
		self.lines
			.iter()
			.map(|line| line.as_ref())
			.collect::<Vec<_>>()
			.join("\n")
	}

	pub fn is_running(&self) -> bool {
		self.state == RunState::Running
	}

	fn push(&mut self, line: impl Into<SharedString>) {
		if self.lines.len() == MAX_LINES {
			self.lines.pop_front();
		}
		self.lines.push_back(line.into());
	}

	/// Runs a command, replacing what the panel showed. A command still
	/// running is stopped first.
	pub fn run(
		&mut self,
		title: String,
		fs: Arc<dyn FileSystem>,
		command: CommandSpec,
		cx: &mut Context<Self>,
	) {
		self.stop(cx);
		self.title = title.into();
		self.lines.clear();
		self.push(format!("$ {} {}", command.program, command.args.join(" ")));
		self.state = RunState::Running;
		let (sender, mut receiver) = mpsc::unbounded_channel::<Chunk>();
		let (control_tx, control_rx) = tokio::sync::oneshot::channel();
		runtime::handle().spawn(async move {
			let mut process = match fs.spawn(command).await {
				Ok(process) => process,
				Err(err) => {
					let _ = sender.send(Chunk::Failed(format!("{err:#}")));
					return;
				}
			};
			let control: Arc<dyn ProcessControl> = Arc::from(process.control);
			let _ = control_tx.send(control.clone());
			// The command reads nothing.
			drop(process.stdin.take());
			let mut readers = Vec::new();
			for stream in [process.stdout.take(), process.stderr.take()]
				.into_iter()
				.flatten()
			{
				let sender = sender.clone();
				readers.push(tokio::spawn(async move {
					let mut lines = tokio::io::BufReader::new(stream).lines();
					while let Ok(Some(line)) = lines.next_line().await {
						if sender.send(Chunk::Line(line)).is_err() {
							break;
						}
					}
				}));
			}
			for reader in readers {
				let _ = reader.await;
			}
			let code = control.wait().await.ok().flatten();
			let _ = sender.send(Chunk::Done(code));
		});
		self._task = Some(cx.spawn(async move |this, cx| {
			let control = control_rx.await.ok();
			if let Some(control) = control {
				this.update(cx, |this, _| {
					if this.state == RunState::Running {
						this.control = Some(control);
					}
				})
				.ok();
			}
			while let Some(chunk) = receiver.recv().await {
				let alive = this.update(cx, |this, cx| {
					match chunk {
						Chunk::Line(line) => this.push(strip_ansi(&line)),
						Chunk::Done(code) => {
							if this.state == RunState::Running {
								this.state = RunState::Exited(code);
							}
							this.control = None;
						}
						Chunk::Failed(message) => {
							this.push(message.clone());
							this.state = RunState::Failed(message);
						}
					}
					let last = this.lines.len().saturating_sub(1);
					this.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
					cx.notify();
				});
				if alive.is_err() {
					break;
				}
			}
		}));
		cx.notify();
	}

	/// Stops the running command and everything it started.
	pub fn stop(&mut self, cx: &mut Context<Self>) {
		if let Some(control) = self.control.take() {
			runtime::handle().spawn(async move {
				let _ = control.kill_tree().await;
			});
		}
		if self.state == RunState::Running {
			self.state = RunState::Stopped;
			self.push("Stopped.");
		}
		cx.notify();
	}
}

impl Default for OutputPanel {
	fn default() -> Self {
		Self::new()
	}
}

/// Drops terminal color codes; the panel shows plain text.
fn strip_ansi(line: &str) -> String {
	let mut out = String::with_capacity(line.len());
	let mut chars = line.chars().peekable();
	while let Some(c) = chars.next() {
		if c == '\u{1b}' {
			if chars.peek() == Some(&'[') {
				chars.next();
				for c in chars.by_ref() {
					if c.is_ascii_alphabetic() {
						break;
					}
				}
			}
			continue;
		}
		if c != '\r' {
			out.push(c);
		}
	}
	out
}

impl Render for OutputPanel {
	fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme().clone();
		let status: SharedString = match &self.state {
			RunState::Idle => "".into(),
			RunState::Running => "Running".into(),
			RunState::Exited(Some(code)) => format!("Exited with code {code}").into(),
			RunState::Exited(None) => "Ended".into(),
			RunState::Stopped => "Stopped".into(),
			RunState::Failed(_) => "Could not start".into(),
		};
		let view = cx.entity();
		let count = self.lines.len();
		v_flex()
			.id("output-panel")
			.size_full()
			.bg(theme.background)
			.child(
				h_flex()
					.h(px(30.))
					.flex_none()
					.px_2()
					.gap_2()
					.items_center()
					.border_b_1()
					.border_color(theme.border)
					.text_sm()
					.child(
						div()
							.font_weight(gpui_kit::FontWeight::SEMIBOLD)
							.child(self.title.clone()),
					)
					.child(div().text_color(theme.muted_foreground).child(status))
					.child(div().flex_1())
					.when(self.is_running(), |this| {
						this.child(
							Button::new("output-stop")
								.danger()
								.xsmall()
								.label("Stop")
								.on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
						)
					})
					.child(
						Button::new("output-close")
							.ghost()
							.xsmall()
							.label("Close")
							.on_click(cx.listener(|_, _, _, cx| cx.emit(OutputEvent::Close))),
					),
			)
			.child(
				div()
					.flex_1()
					.min_h_0()
					.px_2()
					.font_family(theme.mono_font_family.clone())
					.text_xs()
					.child(
						uniform_list("output-lines", count, move |range, _, cx| {
							let panel = view.read(cx);
							range
								.filter_map(|index| panel.lines.get(index).cloned())
								.map(|line| div().h(px(18.)).whitespace_nowrap().child(line))
								.collect::<Vec<_>>()
						})
						.track_scroll(&self.scroll)
						.size_full(),
					),
			)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn color_codes_are_dropped() {
		assert_eq!(strip_ansi("\u{1b}[32m✓ ok\u{1b}[0m\r"), "✓ ok");
	}
}
