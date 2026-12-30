//! Image files of a document: reading, fetching and checking them.
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;

use super::link::percent_decode;
use crate::fs::FileSystem;

/// The largest image file read or fetched.
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
	Png,
	Jpeg,
	Gif,
	Webp,
	Bmp,
	Tiff,
	Ico,
	Svg,
}

/// An image whose format is known and, for SVG, whose content is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
	pub format: Format,
	pub bytes: Vec<u8>,
}

impl ImageFile {
	pub fn new(bytes: Vec<u8>) -> Result<Self> {
		let format = sniff(&bytes).context("not an image Rubric can show")?;
		if format == Format::Svg {
			let text = std::str::from_utf8(&bytes).context("the SVG is not UTF-8")?;
			check_svg(text).map_err(|err| anyhow::anyhow!(err))?;
		}
		Ok(Self { format, bytes })
	}
}

/// The format, from the content; names and content types can lie.
fn sniff(bytes: &[u8]) -> Option<Format> {
	Some(match bytes {
		[0x89, b'P', b'N', b'G', ..] => Format::Png,
		[0xff, 0xd8, 0xff, ..] => Format::Jpeg,
		[b'G', b'I', b'F', b'8', ..] => Format::Gif,
		[
			b'R',
			b'I',
			b'F',
			b'F',
			_,
			_,
			_,
			_,
			b'W',
			b'E',
			b'B',
			b'P',
			..,
		] => Format::Webp,
		[b'B', b'M', ..] => Format::Bmp,
		[b'I', b'I', 0x2a, 0, ..] | [b'M', b'M', 0, 0x2a, ..] => Format::Tiff,
		[0, 0, 1, 0, ..] => Format::Ico,
		_ => {
			let start = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
			let start = start.trim_start_matches('\u{feff}').trim_start();
			if start.starts_with('<') && start.contains("<svg") {
				Format::Svg
			} else {
				return None;
			}
		}
	})
}

/// Whether the name has the extension of an image. Other files are never
/// read as images.
pub fn has_image_name(path: &str) -> bool {
	let Some((_, extension)) = path.rsplit_once('.') else {
		return false;
	};
	matches!(
		extension.to_ascii_lowercase().as_str(),
		"png"
			| "apng"
			| "jpg"
			| "jpeg"
			| "jfif"
			| "gif"
			| "webp"
			| "bmp"
			| "tif"
			| "tiff"
			| "ico"
			| "svg"
	)
}

/// Checks an SVG and returns its size in pixels.
///
/// The SVG renderer opens files named in `<image href>`, and on Windows a
/// network path there would send the user's credentials to that server. Only
/// embedded bitmaps are let through. This uses the renderer's own XML parser,
/// so entities cannot hide a reference.
pub fn check_svg(text: &str) -> Result<(f32, f32), String> {
	let options = roxmltree::ParsingOptions {
		allow_dtd: true,
		..Default::default()
	};
	let document = roxmltree::Document::parse_with_options(text, options)
		.map_err(|err| format!("The SVG is not valid: {err}"))?;
	for node in document.descendants().filter(|node| node.is_element()) {
		if !matches!(node.tag_name().name(), "image" | "feImage") {
			continue;
		}
		for attribute in node.attributes().filter(|item| item.name() == "href") {
			let value = attribute.value().trim();
			let embedded = value.starts_with('#')
				|| ["png", "jpeg", "jpg", "gif", "webp"].iter().any(|kind| {
					value
						.strip_prefix("data:image/")
						.and_then(|rest| rest.strip_prefix(kind))
						.is_some_and(|rest| rest.starts_with([';', ',']))
				});
			if !embedded {
				return Err("The SVG refers to other files and is not shown.".into());
			}
		}
	}

	let root = document.root_element();
	let length = |name: &str| {
		root.attribute(name)
			.map(|value| value.trim().trim_end_matches("px"))
			.and_then(|value| value.parse::<f32>().ok())
	};
	let view_box: Vec<f32> = root
		.attribute("viewBox")
		.unwrap_or_default()
		.split([' ', ',', '\n', '\t'])
		.filter_map(|part| part.parse().ok())
		.collect();
	let view_box = match view_box[..] {
		[_, _, width, height] => Some((width, height)),
		_ => None,
	};
	// Without any size, browsers use 300 by 150.
	let (width, height) = match (length("width"), length("height"), view_box) {
		(Some(width), Some(height), _) => (width, height),
		(Some(width), None, Some((w, h))) if w > 0.0 => (width, width * h / w),
		(None, Some(height), Some((w, h))) if h > 0.0 => (height * w / h, height),
		(_, _, Some(size)) => size,
		_ => (300.0, 150.0),
	};
	if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
		return Err("The SVG has no size.".into());
	}
	Ok((width, height))
}

/// Size and modification time, to notice that an image file changed.
pub type Stamp = Option<(u64, Option<i128>)>;

pub async fn stamp(fs: &dyn FileSystem, path: &str) -> Stamp {
	let metadata = fs.stat(path).await.ok()?;
	Some((metadata.len, metadata.modified_ns))
}

/// Reads an image from the document's host.
pub async fn read(fs: Arc<dyn FileSystem>, path: String) -> Result<ImageFile> {
	if !has_image_name(&path) {
		bail!("not an image file");
	}
	let metadata = fs.stat(&path).await?;
	if !metadata.is_file {
		bail!("not a file");
	}
	if metadata.len > MAX_BYTES {
		bail!("the image is too large");
	}
	ImageFile::new(fs.read(&path).await?)
}

/// Decodes a `data:` URL.
pub fn from_data_url(url: &str) -> Result<ImageFile> {
	let (header, data) = url
		.get(..5)
		.filter(|scheme| scheme.eq_ignore_ascii_case("data:"))
		.and_then(|_| url[5..].split_once(','))
		.context("not a data URL")?;
	if data.len() as u64 > MAX_BYTES * 2 {
		bail!("the image is too large");
	}
	let data = percent_decode(data);
	let bytes = if header.to_ascii_lowercase().ends_with(";base64") {
		let compact: String = data.chars().filter(|c| !c.is_whitespace()).collect();
		base64::engine::general_purpose::STANDARD
			.decode(&compact)
			.or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))?
	} else {
		data.into_bytes()
	};
	ImageFile::new(bytes)
}

/// Fetches an image from the web. Only HTTPS, redirects included. Nothing
/// about the user or the document is sent.
pub async fn fetch(url: String) -> Result<ImageFile> {
	static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
	let client = match CLIENT.get() {
		Some(client) => client,
		None => {
			let client = reqwest::Client::builder()
				.user_agent(crate::APP_ID)
				.https_only(true)
				.referer(false)
				.redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
				.timeout(FETCH_TIMEOUT)
				.build()?;
			CLIENT.get_or_init(|| client)
		}
	};
	let mut response = client.get(&url).send().await?.error_for_status()?;
	let mut bytes = Vec::new();
	while let Some(chunk) = response.chunk().await? {
		if (bytes.len() + chunk.len()) as u64 > MAX_BYTES {
			bail!("the image is too large");
		}
		bytes.extend_from_slice(&chunk);
	}
	ImageFile::new(bytes)
}

#[cfg(test)]
mod tests {
	use super::*;

	const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"/>"#;

	#[test]
	fn svg_sizes() {
		assert_eq!(check_svg(SVG), Ok((20.0, 10.0)));
		let size = |attributes: &str| {
			check_svg(&format!(
				r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}/>"#
			))
		};
		assert_eq!(size(r#"viewBox="0 0 40 20""#), Ok((40.0, 20.0)));
		assert_eq!(
			size(r#"width="80px" viewBox="0,0,40,20""#),
			Ok((80.0, 40.0))
		);
		assert_eq!(size(r#"width="100%" viewBox="0 0 4 2""#), Ok((4.0, 2.0)));
		assert_eq!(size(""), Ok((300.0, 150.0)));
		assert!(size(r#"width="0" height="5""#).is_err());
		assert!(check_svg("<svg").is_err());
	}

	#[test]
	fn svgs_that_open_files_are_refused() {
		let with = |body: &str, dtd: &str| {
			check_svg(&format!(
				r#"{dtd}<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="9" height="9">{body}</svg>"#
			))
		};
		for body in [
			r#"<image href="\\server\share\a.png"/>"#,
			r#"<image xlink:href="&#92;&#92;server/a.png"/>"#,
			r#"<g><image href="other.svg"/></g>"#,
			r#"<filter><feImage href="//server/a.png"/></filter>"#,
			r#"<image href="data:image/svg+xml;base64,AAAA"/>"#,
			r#"<image href="data:text/plain,AAAA"/>"#,
		] {
			assert!(with(body, "").is_err(), "{body}");
		}
		let entity = r#"<!DOCTYPE svg [<!ENTITY x "\\server\a.png">]>"#;
		assert!(with(r#"<image href="&x;"/>"#, entity).is_err());
		assert!(with(r#"<image href="data:image/png;base64,AAAA"/>"#, "").is_ok());
		assert!(with(r##"<use href="#a"/>"##, "").is_ok());
	}

	#[test]
	fn data_urls() {
		let png = "data:image/png;base64,iVBORw0KGgo=";
		assert_eq!(from_data_url(png).unwrap().format, Format::Png);
		let svg = format!("data:image/svg+xml,{}", SVG.replace('<', "%3C"));
		assert_eq!(from_data_url(&svg).unwrap().format, Format::Svg);
		assert!(from_data_url("data:text/plain,hello").is_err());
		assert!(from_data_url("https://a.b").is_err());
	}

	#[test]
	fn the_content_decides_the_format() {
		assert_eq!(sniff(b"\xff\xd8\xff\xe0"), Some(Format::Jpeg));
		assert_eq!(
			sniff("\u{feff}<?xml version=\"1.0\"?>\n<svg>".as_bytes()),
			Some(Format::Svg)
		);
		// A compressed SVG would hide its references from the check.
		assert_eq!(sniff(&[0x1f, 0x8b, 8, 0]), None);
		assert!(has_image_name("a/B.PNG"));
		assert!(!has_image_name("/home/me/.env"));
	}

	#[tokio::test]
	async fn only_image_files_are_read() {
		let dir = tempfile::tempdir().unwrap();
		let fs: Arc<dyn FileSystem> = Arc::new(crate::fs::LocalFs::new());
		let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
		std::fs::write(path("a.svg"), SVG).unwrap();
		std::fs::write(path("b.png"), "text").unwrap();
		assert!(read(fs.clone(), path("a.svg")).await.is_ok());
		assert!(read(fs.clone(), path("b.png")).await.is_err());
		assert!(read(fs.clone(), path("missing.png")).await.is_err());
		std::fs::write(path("secret"), SVG).unwrap();
		assert!(read(fs, path("secret")).await.is_err());
	}

	#[tokio::test]
	async fn plain_http_is_not_fetched() {
		let err = fetch("http://127.0.0.1:9/a.png".into()).await.unwrap_err();
		assert!(err.is::<reqwest::Error>() || err.to_string().contains("scheme"));
	}
}
