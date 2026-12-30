//! LaTeX formulas and Mermaid diagrams as SVG.
//!
//! Documents come from anywhere, so drawing runs on its own thread with a
//! large stack, inputs are bounded, a panic becomes an error message, and
//! the caller stops waiting after a time limit.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mermaid_rs_renderer::{RenderOptions, Theme, render_strict};
use ratex_layout::{LayoutOptions, layout, to_display_list};
use ratex_svg::{SvgOptions, render_to_svg};
use ratex_types::color::Color;
use ratex_types::math_style::MathStyle;

use super::image;

/// Longest formula and diagram drawn, in bytes.
const MAX_MATH: usize = 20_000;
const MAX_DIAGRAM: usize = 50_000;
/// How long one update waits for its drawings.
const TIME_LIMIT: Duration = Duration::from_secs(5);
const STACK: usize = 32 * 1024 * 1024;
/// Space around a formula, so strokes at the edge are not cut.
const MATH_PADDING: f64 = 1.0;
const DIAGRAM_FONTS: &str = "Segoe UI, Noto Sans, DejaVu Sans, Liberation Sans, Arial, sans-serif";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
	InlineMath,
	BlockMath,
	Diagram,
}

/// One formula or diagram as written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
	pub kind: Kind,
	pub text: String,
}

/// The colors, as `#rrggbb`, and the formula size.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
	/// Font size of formulas, in pixels.
	pub math_size: f32,
	pub text: String,
	pub background: String,
	/// Boxes and other filled shapes.
	pub surface: String,
	/// Groups of boxes.
	pub group: String,
	pub border: String,
	pub line: String,
	pub note: String,
	/// Pie slices, in order.
	pub series: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
	pub svg: String,
	pub width: f32,
	pub height: f32,
	/// From the top edge to the text baseline (formulas).
	pub baseline: f32,
}

pub type Drawn = Result<Drawing, String>;

/// Draws all sources, in order. Blocks; call it from a background thread.
pub fn draw_all(sources: Vec<Source>, style: Style) -> Vec<Drawn> {
	if sources.is_empty() {
		return Vec::new();
	}
	let count = sources.len();
	let (sender, receiver) = mpsc::channel();
	let worker = std::thread::Builder::new()
		.name("rubric-drawing".into())
		.stack_size(STACK)
		.spawn(move || {
			for source in sources {
				let drawn = catch_unwind(AssertUnwindSafe(|| draw(&source, &style)))
					.unwrap_or_else(|_| Err("The renderer failed on this input.".into()));
				// The caller stopped waiting.
				if sender.send(drawn).is_err() {
					return;
				}
			}
		});
	let mut drawn = Vec::with_capacity(count);
	if worker.is_ok() {
		let deadline = Instant::now() + TIME_LIMIT;
		while drawn.len() < count {
			let left = deadline.saturating_duration_since(Instant::now());
			match receiver.recv_timeout(left) {
				Ok(result) => drawn.push(result),
				Err(_) => break,
			}
		}
	}
	drawn.resize(count, Err("Drawing took too long.".into()));
	drawn
}

fn draw(source: &Source, style: &Style) -> Drawn {
	match source.kind {
		Kind::InlineMath => draw_math(&source.text, MathStyle::Text, style),
		Kind::BlockMath => draw_math(&source.text, MathStyle::Display, style),
		Kind::Diagram => draw_diagram(&source.text, style),
	}
}

fn draw_math(tex: &str, math_style: MathStyle, style: &Style) -> Drawn {
	if tex.len() > MAX_MATH {
		return Err("The formula is too long.".into());
	}
	let nodes = ratex_parser::parser::parse(tex).map_err(|err| {
		let message = err.to_string();
		message
			.strip_prefix("ParseError: ")
			.or_else(|| message.strip_prefix("ParseError "))
			.unwrap_or(&message)
			.to_string()
	})?;
	let options = LayoutOptions::default()
		.with_style(math_style)
		.with_color(color(&style.text));
	let list = to_display_list(&layout(&nodes, &options));
	let size = f64::from(style.math_size);
	let svg = render_to_svg(
		&list,
		&SvgOptions {
			font_size: size,
			padding: MATH_PADDING,
			stroke_width: size * 0.04,
			embed_glyphs: true,
			font_dir: String::new(),
		},
	);
	finish(svg, (list.height * size + MATH_PADDING) as f32)
}

fn draw_diagram(source: &str, style: &Style) -> Drawn {
	if source.len() > MAX_DIAGRAM {
		return Err("The diagram is too long.".into());
	}
	let options = RenderOptions {
		theme: theme(style),
		..RenderOptions::modern()
	};
	let svg = render_strict(source, options).map_err(|err| err.to_string())?;
	finish(svg, 0.0)
}

/// Checks the result as if it were a foreign image: labels come from the
/// document.
fn finish(svg: String, baseline: f32) -> Drawn {
	let (width, height) = image::check_svg(&svg)?;
	Ok(Drawing {
		svg,
		width,
		height,
		baseline,
	})
}

fn color(hex: &str) -> Color {
	let channel = |index: usize| {
		hex.get(index..index + 2)
			.and_then(|part| u8::from_str_radix(part, 16).ok())
			.map_or(0.0, |value| f32::from(value) / 255.0)
	};
	Color::new(channel(1), channel(3), channel(5), 1.0)
}

fn theme(style: &Style) -> Theme {
	let mut theme = Theme::modern();
	let text = || style.text.clone();
	theme.font_family = DIAGRAM_FONTS.into();
	theme.background = "none".into();
	theme.text_color = text();
	theme.primary_color = style.surface.clone();
	theme.primary_text_color = text();
	theme.primary_border_color = style.border.clone();
	theme.secondary_color = style.group.clone();
	theme.tertiary_color = style.group.clone();
	theme.line_color = style.line.clone();
	theme.edge_label_background = style.background.clone();
	theme.cluster_background = style.group.clone();
	theme.cluster_border = style.border.clone();
	theme.sequence_actor_fill = style.surface.clone();
	theme.sequence_actor_border = style.border.clone();
	theme.sequence_actor_line = style.border.clone();
	theme.sequence_note_fill = style.note.clone();
	theme.sequence_note_border = style.border.clone();
	theme.sequence_activation_fill = style.border.clone();
	theme.sequence_activation_border = style.line.clone();
	theme.git_commit_label_color = text();
	theme.git_commit_label_background = style.surface.clone();
	theme.git_tag_label_color = text();
	theme.git_tag_label_background = style.surface.clone();
	theme.git_tag_label_border = style.border.clone();
	theme.pie_title_text_color = text();
	theme.pie_legend_text_color = text();
	theme.pie_section_text_color = "#ffffff".into();
	theme.pie_stroke_color = style.background.clone();
	theme.pie_outer_stroke_color = style.background.clone();
	theme.pie_opacity = 1.0;
	if !style.series.is_empty() {
		for (index, slot) in theme.pie_colors.iter_mut().enumerate() {
			*slot = style.series[index % style.series.len()].clone();
		}
	}
	theme
}

#[cfg(test)]
mod tests {
	use super::*;

	fn style() -> Style {
		Style {
			math_size: 16.0,
			text: "#d4d7de".into(),
			background: "#1b1d23".into(),
			surface: "#262931".into(),
			group: "#16181d".into(),
			border: "#4a4f5c".into(),
			line: "#7d8390".into(),
			note: "#3a3626".into(),
			series: vec!["#4b74b8".into(), "#3f8f6b".into()],
		}
	}

	fn draw_one(kind: Kind, text: &str) -> Drawn {
		draw_all(
			vec![Source {
				kind,
				text: text.into(),
			}],
			style(),
		)
		.remove(0)
	}

	#[test]
	fn formulas_have_a_size_and_a_baseline() {
		let inline = draw_one(Kind::InlineMath, r"\frac{a}{b} + \text{ığüş}").unwrap();
		assert!(inline.width > 10.0 && inline.height > 10.0);
		assert!(inline.baseline > 0.0 && inline.baseline < inline.height);
		// Glyphs are outlines, so no font has to be installed.
		assert!(inline.svg.contains("<path") && !inline.svg.contains("<text"));
		let block = draw_one(Kind::BlockMath, r"\sum_{n=0}^\infty x^n").unwrap();
		let small = draw_one(Kind::InlineMath, r"\sum_{n=0}^\infty x^n").unwrap();
		assert!(block.height > small.height, "display style is larger");
	}

	#[test]
	fn every_common_diagram_type_draws() {
		for source in [
			"flowchart TD\n A[Başla] --> B{Karar?}\n B -->|Evet| C",
			"sequenceDiagram\n A->>B: İstek\n B-->>A: Yanıt",
			"classDiagram\n Animal <|-- Duck",
			"stateDiagram-v2\n [*] --> Still",
			"erDiagram\n A ||--o{ B : has",
			"gantt\n dateFormat YYYY-MM-DD\n section A\n Task :a1, 2026-01-01, 10d",
			"pie title Pets\n \"Dogs\" : 3\n \"Cats\" : 1",
			"gitGraph\n commit\n branch dev\n commit",
			"mindmap\n root\n  a\n  b",
			"timeline\n 2025 : a\n 2026 : b",
		] {
			let drawn = draw_one(Kind::Diagram, source);
			let drawn = drawn.unwrap_or_else(|err| panic!("{source}: {err}"));
			assert!(drawn.width > 1.0 && drawn.height > 1.0, "{source}");
		}
	}

	#[test]
	fn bad_input_is_an_error_not_a_crash() {
		assert!(draw_one(Kind::InlineMath, r"\frac{").is_err());
		assert!(draw_one(Kind::InlineMath, r"\def\a{\a\a}\a").is_err());
		assert!(draw_one(Kind::BlockMath, &"{".repeat(15_000)).is_err());
		assert!(draw_one(Kind::BlockMath, &"x".repeat(MAX_MATH + 1)).is_err());
		assert!(draw_one(Kind::Diagram, "not a diagram").is_err());
		assert!(draw_one(Kind::Diagram, "").is_err());
	}

	#[test]
	fn results_keep_the_order() {
		let sources = ["a", r"\frac{", "b"].map(|text| Source {
			kind: Kind::InlineMath,
			text: text.into(),
		});
		let drawn = draw_all(sources.to_vec(), style());
		assert_eq!(
			drawn.iter().map(Result::is_ok).collect::<Vec<_>>(),
			[true, false, true]
		);
	}
}
