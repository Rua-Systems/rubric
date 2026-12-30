//! What the preview adds to the text view's Markdown: formulas, diagrams,
//! frontmatter and GitHub's alerts.
use gpui_kit::component::text::{
	FrontmatterPlugin, InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode,
	MarkdownParseContext, MarkdownPlugin, markdown_ast::Node,
};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
	App, Div, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div, img,
	px,
};
use rubric_core::markdown::drawing::{Kind, Source};
use rubric_core::markdown::drawing_of;

use super::media::{Art, SharedMedia};

/// Builds the extensions of one preview. Call it once per preview: the text
/// view parses the document again when it gets different ones.
pub fn build(media: SharedMedia) -> MarkdownExtensions {
	let extensions = MarkdownExtensions::default()
		.frontmatter()
		.plugin(FrontmatterPlugin::new())
		.plugin(InlineMath(media.clone()))
		.plugin(Drawings(media));
	[
		("note", "Note", IconName::Info),
		("tip", "Tip", IconName::CircleCheck),
		("important", "Important", IconName::CircleAlert),
		("warning", "Warning", IconName::TriangleAlert),
		("caution", "Caution", IconName::CircleX),
	]
	.into_iter()
	.fold(extensions, |extensions, (name, title, icon)| {
		extensions.block_surface(name, move |_, cx| {
			alert(title, icon.clone(), alert_color(name, cx), cx)
		})
	})
}

fn alert_color(name: &str, cx: &App) -> Hsla {
	let theme = cx.theme();
	match name {
		"note" => theme.blue,
		"tip" => theme.green,
		"important" => theme.magenta,
		"warning" => theme.yellow,
		_ => theme.red,
	}
}

fn alert(title: &'static str, icon: IconName, color: Hsla, _: &App) -> Div {
	v_flex()
		.px_4()
		.py_2()
		.border_l_4()
		.border_color(color)
		.bg(color.opacity(0.08))
		.child(
			h_flex()
				.gap_2()
				.pb_1()
				.text_color(color)
				.child(Icon::new(icon).small())
				.child(title),
		)
}

fn node(name: &'static str, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
	let source = drawing_of(node, cx.source())?;
	let raw = cx.node_source(node).unwrap_or_default().to_string();
	Some(
		MarkdownNode::new(name, source.clone())
			.text(source.text)
			.markdown(raw),
	)
}

/// `$...$` and `$$...$$` within a line of text.
struct InlineMath(SharedMedia);

impl MarkdownPlugin for InlineMath {
	fn name(&self) -> &str {
		"inline-math"
	}

	fn parse(&self, ast: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
		matches!(ast, Node::InlineMath(_)).then(|| node("inline-math", ast, cx))?
	}

	fn render_inline(
		&self,
		node: &MarkdownNode,
		context: &InlineRenderContext,
		_: &mut Window,
		cx: &mut App,
	) -> Option<InlineElement> {
		let (art, available, body) = {
			let media = self.0.lock();
			let art = media.drawings.get(node.data::<Source>()?)?.clone();
			(art, media.width, media.font_size)
		};
		match art {
			Ok(art) => {
				// Formulas are drawn for body text; headings are larger.
				let scale = f32::from(context.font_size()) / body.max(1.);
				let scale = scale.min(fit(&art, available));
				Some(
					InlineElement::new(
						img(art.image)
							.w(px(art.width * scale))
							.h(px(art.height * scale)),
					)
					.with_baseline(px(art.baseline * scale)),
				)
			}
			Err(_) => Some(InlineElement::new(
				div()
					.text_color(cx.theme().danger)
					.child(node.as_markdown().to_string()),
			)),
		}
	}
}

/// Formulas on their own lines and Mermaid diagrams.
struct Drawings(SharedMedia);

impl MarkdownPlugin for Drawings {
	fn is_block(&self) -> bool {
		true
	}

	fn name(&self) -> &str {
		"drawing"
	}

	fn parse(&self, ast: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
		// A paragraph that is only `$$...$$` is a formula on its own line.
		if let Node::Paragraph(paragraph) = ast
			&& let [math @ Node::InlineMath(_)] = &paragraph.children[..]
		{
			return node("drawing", math, cx).filter(|node| {
				node.data::<Source>()
					.is_some_and(|source| source.kind == Kind::BlockMath)
			});
		}
		matches!(ast, Node::Math(_) | Node::Code(_)).then(|| node("drawing", ast, cx))?
	}

	fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
		let source = node.data::<Source>();
		let (art, available) = {
			let media = self.0.lock();
			(
				source
					.and_then(|source| media.drawings.get(source))
					.cloned(),
				media.width,
			)
		};
		match art {
			Some(Ok(art)) => {
				let scale = fit(&art, available);
				h_flex()
					.w_full()
					.justify_center()
					.py_2()
					.child(
						img(art.image)
							.w(px(art.width * scale))
							.h(px(art.height * scale)),
					)
					.into_any_element()
			}
			Some(Err(error)) => {
				let what = match source.map(|source| source.kind) {
					Some(Kind::Diagram) => "diagram",
					_ => "formula",
				};
				failed(what, &error, node.as_text(), cx).into_any_element()
			}
			None => code(node.as_text(), cx).into_any_element(),
		}
	}
}

/// How much to shrink a drawing so that it fits the width.
fn fit(art: &Art, available: f32) -> f32 {
	if available > 0. {
		(available / art.width).min(1.)
	} else {
		1.
	}
}

fn code(source: &str, cx: &App) -> Div {
	div()
		.p_3()
		.rounded_md()
		.bg(cx.theme().muted)
		.font_family(cx.theme().mono_font_family.clone())
		.text_sm()
		.child(source.to_string())
}

fn failed(what: &str, error: &str, source: &str, cx: &App) -> Div {
	let message: SharedString = format!("This {what} cannot be drawn: {error}").into();
	v_flex()
		.gap_1()
		.child(
			h_flex()
				.gap_2()
				.text_sm()
				.text_color(cx.theme().danger)
				.child(Icon::new(IconName::TriangleAlert).small())
				.child(message),
		)
		.child(code(source, cx))
}
