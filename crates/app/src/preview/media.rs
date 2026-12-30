//! The pictures of a preview: drawn formulas and diagrams, and images.
//!
//! The text view asks for them while it draws, from closures that cannot
//! reach the preview's entity, so they live behind a mutex both sides share.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::component::Theme;
use gpui_kit::{Hsla, Image, ImageFormat, RenderImage, Rgba, SvgRenderer};
use rubric_core::markdown::drawing::{self, Drawing, Source, Style};
use rubric_core::markdown::image::{Format, ImageFile, Stamp};

/// KaTeX's size relative to the text around it.
const MATH_SCALE: f32 = 1.21;
/// The longest side of a drawing's bitmap, in pixels. Drawings are painted
/// at twice their size to stay sharp; very large ones at less.
const MAX_BITMAP: f32 = 6000.;

/// A drawn formula or diagram, with its size in logical pixels.
#[derive(Clone)]
pub struct Art {
	pub image: Arc<RenderImage>,
	pub width: f32,
	pub height: f32,
	pub baseline: f32,
}

/// An image of the document, by the address written there.
#[derive(Clone)]
pub enum Slot {
	Loading,
	Ready(Arc<RenderImage>, Stamp),
	Failed(String, Stamp),
	/// On the web, and loading from there is not allowed yet.
	Blocked,
}

#[derive(Default)]
pub struct Media {
	pub drawings: HashMap<Source, Result<Art, String>>,
	pub images: HashMap<String, Slot>,
	/// Images that were drawn but not requested yet.
	pub wanted: Vec<String>,
	/// The width drawings have to fit in.
	pub width: f32,
	/// The body text's size, which formulas were drawn for.
	pub font_size: f32,
}

#[derive(Clone, Default)]
pub struct SharedMedia(Arc<Mutex<Media>>);

impl SharedMedia {
	pub fn lock(&self) -> MutexGuard<'_, Media> {
		self.0.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

impl Media {
	/// Every bitmap, for freeing them.
	pub fn take_bitmaps(&mut self) -> Vec<Arc<RenderImage>> {
		let drawings = self.drawings.drain().filter_map(|(_, art)| art.ok());
		let mut bitmaps: Vec<_> = drawings.map(|art| art.image).collect();
		bitmaps.extend(self.images.drain().filter_map(|(_, slot)| match slot {
			Slot::Ready(image, _) => Some(image),
			_ => None,
		}));
		bitmaps
	}
}

fn hex(color: Hsla, background: Hsla) -> String {
	let color = Rgba::from(background.blend(color));
	let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
	format!(
		"#{:02x}{:02x}{:02x}",
		channel(color.r),
		channel(color.g),
		channel(color.b)
	)
}

/// The colors and sizes of formulas and diagrams.
pub fn style(theme: &Theme, font_size: f32) -> Style {
	let background = theme.background;
	let hex = |color| hex(color, background);
	Style {
		math_size: font_size * MATH_SCALE,
		text: hex(theme.foreground),
		background: hex(background),
		surface: hex(theme.secondary),
		group: hex(theme.sidebar),
		border: hex(theme.muted_foreground.opacity(0.6)),
		line: hex(theme.muted_foreground),
		note: hex(theme.warning.opacity(0.25)),
		series: [
			theme.blue,
			theme.green,
			theme.magenta,
			theme.yellow,
			theme.cyan,
			theme.red,
		]
		.map(|color| hex(color.opacity(0.75)))
		.to_vec(),
	}
}

/// Draws formulas and diagrams into bitmaps. Blocks; for background threads.
pub fn draw(
	sources: Vec<Source>,
	style: Style,
	renderer: &SvgRenderer,
) -> Vec<(Source, Result<Art, String>)> {
	let drawn = drawing::draw_all(sources.clone(), style);
	let art = drawn
		.into_iter()
		.map(|drawing| drawing.and_then(|drawing| rasterize(drawing, renderer)));
	sources.into_iter().zip(art).collect()
}

fn rasterize(drawing: Drawing, renderer: &SvgRenderer) -> Result<Art, String> {
	let longest = drawing.width.max(drawing.height);
	// The renderer doubles this.
	let scale = (MAX_BITMAP / 2. / longest).min(1.);
	let image = renderer
		.parse_svg(drawing.svg.as_bytes())
		.and_then(|svg| renderer.render_parsed(&svg, scale))
		.map_err(|err| err.to_string())?;
	Ok(Art {
		image,
		width: drawing.width,
		height: drawing.height,
		baseline: drawing.baseline,
	})
}

/// Decodes an image file. Blocks; for background threads.
pub fn decode(file: ImageFile, renderer: SvgRenderer) -> anyhow::Result<Arc<RenderImage>> {
	let format = match file.format {
		Format::Png => ImageFormat::Png,
		Format::Jpeg => ImageFormat::Jpeg,
		Format::Gif => ImageFormat::Gif,
		Format::Webp => ImageFormat::Webp,
		Format::Bmp => ImageFormat::Bmp,
		Format::Tiff => ImageFormat::Tiff,
		Format::Ico => ImageFormat::Ico,
		Format::Svg => ImageFormat::Svg,
	};
	Image::from_bytes(format, file.bytes).to_image_data(renderer)
}
