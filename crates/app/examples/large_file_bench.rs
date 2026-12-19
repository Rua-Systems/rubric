//! The Phase 1 large file benchmark, kept so the numbers in
//! `docs/PHASE1-GATES.md` can be measured again.
//!
//! `cargo run --release -p rubric-app --example large_file_bench` opens a
//! small editor window. With `--bench` it opens a 100,000 line file, scrolls
//! through it and types into it, measuring frame intervals, then prints the
//! numbers and quits. With `--clipboard` it checks the real OS clipboard.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{
	Copy, Editor, EditorState, Paste, Position, RopeExt, SelectAll, TabSize, Undo,
};
use gpui_kit::*;

/// Generates `lines` lines of Rust-like source with some non-ASCII text.
fn generate_source(lines: usize) -> String {
	let mut text = String::with_capacity(lines * 64);
	for i in 0..lines {
		match i % 4 {
			0 => text.push_str(&format!("fn function_{i}(value: u32) -> u32 {{\n")),
			1 => text.push_str(&format!("\tlet name = \"ğüşıöç {i}\"; // Türkçe yorum\n")),
			2 => text.push_str(&format!("\tvalue.wrapping_mul({i}) + name.len() as u32\n")),
			_ => text.push_str("}\n"),
		}
	}
	text
}

struct Spike {
	editor: Entity<EditorState>,
}

impl Spike {
	fn new(text: String, language: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
		let editor = cx.new(|cx| {
			EditorState::new(window, cx)
				.language(language)
				.line_number(true)
				.tab_size(TabSize {
					tab_size: 4,
					hard_tabs: true,
				})
				.soft_wrap(false)
				.folding(!std::env::args().any(|arg| arg == "--no-folding"))
				.default_value(text)
		});
		let focus = editor.focus_handle(cx);
		window.defer(cx, move |window, cx| focus.focus(window, cx));
		Self { editor }
	}
}

impl Render for Spike {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		div().size_full().child(
			Editor::new(&self.editor)
				.bordered(false)
				.p_0()
				.h(relative(1.))
				.font_family(cx.theme().mono_font_family.clone())
				.text_size(cx.theme().mono_font_size),
		)
	}
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
	Settle,
	ScrollJump,
	ScrollSmooth,
	Typing,
	Done,
}

struct Bench {
	editor: Entity<EditorState>,
	stage: Stage,
	step: usize,
	last_frame: Instant,
	intervals: Vec<(Stage, Duration)>,
	/// CPU time of the update plus one full synchronous frame (layout,
	/// prepaint, paint), measured in the real window.
	work: Vec<(Stage, Duration)>,
	/// CPU time of the edit call alone while typing.
	edits: Vec<Duration>,
	content_height: f64,
}

fn summarize(name: &str, mut samples: Vec<Duration>) {
	if samples.is_empty() {
		println!("{name}: no samples");
		return;
	}
	samples.sort();
	let ms = |d: Duration| d.as_secs_f64() * 1000.0;
	let p = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
	println!(
		"{name}: frames={} p50={:.1}ms p95={:.1}ms max={:.1}ms",
		samples.len(),
		ms(p(0.5)),
		ms(p(0.95)),
		ms(*samples.last().unwrap())
	);
}

fn b_lines_mid(state: &EditorState) -> u32 {
	(state.text().lines_len() / 2) as u32
}

fn bench_frame(bench: Rc<RefCell<Bench>>, window: &mut Window, cx: &mut App) {
	let now = Instant::now();
	let mut b = bench.borrow_mut();
	let interval = now - b.last_frame;
	b.last_frame = now;
	let stage = b.stage;
	if stage != Stage::Settle {
		b.intervals.push((stage, interval));
	}
	let editor = b.editor.clone();
	b.step += 1;
	let step = b.step;
	let work_started = Instant::now();
	match stage {
		Stage::Settle => {
			if step >= 30 {
				b.content_height = editor.read(cx).content_height_f64();
				b.stage = Stage::ScrollJump;
				b.step = 0;
			}
		}
		Stage::ScrollJump => {
			// Jump through the whole file in 300 frames.
			let y = -(b.content_height * step as f64 / 300.0);
			editor.update(cx, |state, cx| state.set_scroll_y_f64(y, cx));
			if step >= 300 {
				b.stage = Stage::ScrollSmooth;
				b.step = 0;
			}
		}
		Stage::ScrollSmooth => {
			// Wheel-like scrolling, 3 lines per frame, from the middle.
			let start = -(b.content_height / 2.0);
			editor.update(cx, |state, cx| {
				state.set_scroll_y_f64(start - 60.0 * step as f64, cx)
			});
			if step >= 240 {
				b.stage = Stage::Typing;
				b.step = 0;
				editor.update(cx, |state, cx| {
					state.set_cursor_position(Position::new(b_lines_mid(state), 1), window, cx)
				});
			}
		}
		Stage::Typing => {
			let ch = ['ğ', 'ü', 'ş', 'ı', '{', '}', 'x'][step % 7];
			let edit_started = Instant::now();
			editor.update(cx, |state, cx| state.insert(ch.to_string(), window, cx));
			b.edits.push(edit_started.elapsed());
			if step >= 240 {
				b.stage = Stage::Done;
			}
		}
		Stage::Done => {}
	}
	if stage != Stage::Settle {
		window.refresh();
		window.draw(cx).clear(cx);
		b.work.push((stage, work_started.elapsed()));
	}
	if b.stage == Stage::Done {
		let intervals = std::mem::take(&mut b.intervals);
		let work = std::mem::take(&mut b.work);
		let edits = std::mem::take(&mut b.edits);
		let value = editor.read(cx).text().lines_len();
		drop(b);
		for (stage, name) in [
			(Stage::ScrollJump, "scroll (jump through file)"),
			(Stage::ScrollSmooth, "scroll (3 lines per frame)"),
			(Stage::Typing, "typing in the middle line"),
		] {
			let pick = |samples: &[(Stage, Duration)]| {
				samples
					.iter()
					.filter(|(s, _)| *s == stage)
					.map(|(_, d)| *d)
					.collect::<Vec<_>>()
			};
			summarize(&format!("{name}, work per frame"), pick(&work));
			summarize(&format!("{name}, frame interval"), pick(&intervals));
		}
		summarize("typing, edit call alone", edits);
		println!("lines after typing: {value}");
		cx.quit();
		return;
	}
	drop(b);
	window.on_next_frame(move |window, cx| bench_frame(bench, window, cx));
}

/// Exercises copy, paste and undo against the real OS clipboard.
fn clipboard_check(editor: Entity<EditorState>, step: usize, window: &mut Window, cx: &mut App) {
	let text = |cx: &App| editor.read(cx).text().to_string();
	match step {
		0 => {
			cx.write_to_clipboard(ClipboardItem::new_string("çay ☕\r\nöğle İı".into()));
			window.dispatch_action(Box::new(SelectAll), cx);
			window.dispatch_action(Box::new(Paste), cx);
		}
		1 => {
			println!("after paste: {:?}", text(cx));
			window.dispatch_action(Box::new(Undo), cx);
		}
		2 => {
			println!("after undo: {:?}", text(cx));
			window.dispatch_action(Box::new(SelectAll), cx);
			window.dispatch_action(Box::new(Copy), cx);
		}
		_ => {
			let clip = cx.read_from_clipboard().and_then(|item| item.text());
			println!("clipboard after copy: {clip:?}");
			cx.quit();
			return;
		}
	}
	window.on_next_frame(move |window, cx| clipboard_check(editor, step + 1, window, cx));
}

fn main() {
	let started = Instant::now();
	let args: Vec<String> = std::env::args().collect();
	let bench_mode = args.iter().any(|arg| arg == "--bench");
	let clipboard_mode = args.iter().any(|arg| arg == "--clipboard");
	let lines = args
		.iter()
		.position(|arg| arg == "--lines")
		.and_then(|i| args.get(i + 1))
		.and_then(|n| n.parse().ok())
		.unwrap_or(100_000);
	let language = args
		.iter()
		.position(|arg| arg == "--language")
		.and_then(|i| args.get(i + 1))
		.cloned()
		.unwrap_or_else(|| "rust".to_string());
	let text = if bench_mode {
		generate_source(lines)
	} else {
		"fn main() {\n\tprintln!(\"merhaba dünya: ğüşıöç ĞÜŞİÖÇ\");\n}\n".to_string()
	};
	if bench_mode {
		println!(
			"generated {} lines, {} bytes in {:?}",
			text.lines().count(),
			text.len(),
			started.elapsed()
		);
	}

	gpui_kit::application()
		.with_assets(gpui_kit::assets::Assets)
		.run(move |cx| {
			gpui_kit::init(cx);
			let options = WindowOptions {
				window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
					None,
					size(px(1200.), px(800.)),
					cx,
				))),
				..Default::default()
			};
			gpui_kit::open_window(options, cx, move |window, cx| {
				let view = cx.new(|cx| Spike::new(text, language, window, cx));
				if clipboard_mode {
					let editor = view.read(cx).editor.clone();
					window.on_next_frame(move |window, _| {
						window
							.on_next_frame(move |window, cx| clipboard_check(editor, 0, window, cx))
					});
				}
				if bench_mode {
					let editor = view.read(cx).editor.clone();
					window.on_next_frame(move |window, cx| {
						println!("first frame after {:?}", started.elapsed());
						let bench = Rc::new(RefCell::new(Bench {
							editor,
							stage: Stage::Settle,
							step: 0,
							last_frame: Instant::now(),
							intervals: Vec::new(),
							work: Vec::new(),
							edits: Vec::new(),
							content_height: 0.0,
						}));
						bench_frame(bench, window, cx);
					});
				}
				view
			})
			.detach_and_log_err(cx);
		});
}
