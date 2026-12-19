//! Throwaway Phase 1 spike. Deleted once the foundation gates are recorded.
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Editor, EditorState, TabSize};
use gpui_kit::*;

struct Spike {
	editor: Entity<EditorState>,
}

impl Spike {
	fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
		let editor = cx.new(|cx| {
			EditorState::new(window, cx)
				.language("rust")
				.line_number(true)
				.tab_size(TabSize {
					tab_size: 4,
					hard_tabs: true,
				})
				.soft_wrap(false)
				.default_value("fn main() {\n\tprintln!(\"hello\");\n}\n")
		});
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

fn main() {
	gpui_kit::application()
		.with_assets(gpui_kit::assets::Assets)
		.run(|cx| {
			gpui_kit::init(cx);
			gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
				cx.new(|cx| Spike::new(window, cx))
			})
			.detach_and_log_err(cx);
		});
}
