//! The Markdown preview: one view per Markdown buffer, beside the editor or
//! in its place.
mod extensions;
mod media;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::text::{
	CaretAffinity, MarkdownExtensions, TaskToggleEvent, TextView, TextViewState,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
	App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable,
	ImageCacheError, ImageSource, InteractiveElement as _, IntoElement, KeyDownEvent, ListOffset,
	ParentElement as _, Pixels, Render, RenderImage, SharedString, Styled as _, Subscription, Task,
	Window, canvas, div, point, prelude::FluentBuilder as _, px, relative,
};
use rubric_core::config::PreviewConfig;
use rubric_core::fs::FileSystem;
use rubric_core::location::Location;
use rubric_core::markdown::{self, Link, image};
use rubric_core::runtime;

use crate::buffer::{Buffer, BufferEvent};
use media::{SharedMedia, Slot};

/// How long typing must rest before the preview follows.
const UPDATE_DELAY: Duration = Duration::from_millis(200);
/// After one side scrolled, how long the other one's scrolling is taken as
/// the answer to it rather than as the user's.
const SCROLL_HOLD: Duration = Duration::from_millis(300);
/// Frames in which a place may come into view before giving up.
const GOAL_TRIES: u8 = 12;
/// The widest text column; wider lines are hard to read.
const MAX_COLUMN: f32 = 900.;
const MIN_MARGIN: f32 = 24.;

/// How a Markdown buffer is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
	#[default]
	Editor,
	/// The editor and the preview.
	Side,
	/// Only the preview.
	Full,
}

pub enum PreviewEvent {
	Open {
		location: Location,
		/// 1-based.
		line: Option<usize>,
		anchor: Option<String>,
	},
	Notice(String),
}

/// Where the document is, which its links and images are relative to.
#[derive(Clone, Default)]
pub struct Place {
	pub document: Option<Location>,
	pub root: Option<Location>,
	pub fs: Option<Arc<dyn FileSystem>>,
}

impl Place {
	fn same(&self, other: &Self) -> bool {
		self.document == other.document
			&& self.root == other.root
			&& match (&self.fs, &other.fs) {
				(Some(a), Some(b)) => Arc::ptr_eq(a, b),
				(None, None) => true,
				_ => false,
			}
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
	Editor,
	Preview,
}

/// A place of the source to bring to the top.
struct Goal {
	offset: usize,
	tries: u8,
}

pub struct Preview {
	focus: FocusHandle,
	buffer: Entity<Buffer>,
	state: Entity<TextViewState>,
	extensions: MarkdownExtensions,
	media: SharedMedia,
	place: Place,
	config: PreviewConfig,
	/// The user allowed images from the web in this preview.
	web_allowed: bool,
	beside_editor: bool,
	/// The text the view shows.
	shown: Option<String>,
	update_task: Option<Task<()>>,
	/// Bitmaps no longer used. The last frame may still show them, so they
	/// are freed at the next update.
	retired: Vec<Arc<RenderImage>>,
	/// Images requested before the place changed must not arrive after it.
	image_epoch: usize,
	width: Pixels,
	/// The scroll position and the number of blocks at the last frame.
	scroll: (ListOffset, usize),
	editor_scroll: Option<f64>,
	/// The preview's position decides next, even when it did not move.
	lead: Option<Side>,
	/// The side that scrolled last, until when the other one only follows.
	hold: Option<(Side, std::time::Instant)>,
	goal: Option<Goal>,
	/// An anchor to go to once the document is shown.
	pending_anchor: Option<String>,
	_subscriptions: Vec<Subscription>,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Focusable for Preview {
	fn focus_handle(&self, _: &App) -> FocusHandle {
		self.focus.clone()
	}
}

impl Preview {
	pub fn new(
		buffer: Entity<Buffer>,
		place: Place,
		config: PreviewConfig,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		let media = SharedMedia::default();
		media.lock().font_size = config.font_size;
		let state = cx.new(|cx| {
			TextViewState::markdown("", cx)
				.scrollable(true)
				.hit_testable(true)
		});
		let subscriptions = vec![
			cx.subscribe_in(&buffer, window, |this, _, event, window, cx| {
				if matches!(event, BufferEvent::Edited) {
					this.schedule_update(UPDATE_DELAY, window, cx);
				}
			}),
			cx.on_release(|this, cx| {
				let mut bitmaps = std::mem::take(&mut this.retired);
				bitmaps.extend(this.media.lock().take_bitmaps());
				for image in bitmaps {
					cx.drop_image(image, None);
				}
			}),
		];
		let mut this = Self {
			focus: cx.focus_handle(),
			buffer,
			state,
			extensions: extensions::build(media.clone()),
			media,
			place,
			config,
			web_allowed: false,
			beside_editor: false,
			shown: None,
			update_task: None,
			retired: Vec::new(),
			image_epoch: 0,
			width: px(0.),
			scroll: (ListOffset::default(), 0),
			editor_scroll: None,
			lead: None,
			hold: None,
			goal: None,
			pending_anchor: None,
			_subscriptions: subscriptions,
		};
		this.schedule_update(Duration::ZERO, window, cx);
		this
	}

	// ----- read access, used by tests -----

	/// The text the preview shows, once it caught up with the editor.
	pub fn shown(&self) -> Option<&str> {
		self.shown.as_deref()
	}

	pub fn text_state(&self) -> &Entity<TextViewState> {
		&self.state
	}

	/// How many formulas and diagrams were drawn, and how many failed.
	pub fn drawing_counts(&self) -> (usize, usize) {
		let media = self.media.lock();
		let failed = media.drawings.values().filter(|art| art.is_err()).count();
		(media.drawings.len() - failed, failed)
	}

	/// The state of an image: "loading", "ready", "blocked" or the error.
	pub fn image_status(&self, url: &str) -> Option<String> {
		self.media.lock().images.get(url).map(|slot| match slot {
			Slot::Loading => "loading".into(),
			Slot::Ready(..) => "ready".into(),
			Slot::Blocked => "blocked".into(),
			Slot::Failed(error, _) => error.clone(),
		})
	}

	// ----- what is shown -----

	/// Which side keeps its place when both become visible.
	pub fn set_beside_editor(&mut self, beside: bool, preview_leads: bool, cx: &mut Context<Self>) {
		if self.beside_editor != beside {
			self.beside_editor = beside;
			self.editor_scroll = None;
			self.lead = Some(if preview_leads {
				Side::Preview
			} else {
				Side::Editor
			});
			cx.notify();
		}
	}

	pub fn set_place(&mut self, place: Place, cx: &mut Context<Self>) {
		if self.place.same(&place) {
			return;
		}
		self.place = place;
		self.forget_images(|_| true, cx);
	}

	pub fn set_config(
		&mut self,
		config: PreviewConfig,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		if self.config == config {
			return;
		}
		let resized = self.config.font_size != config.font_size;
		self.config = config;
		if self.config.web_images {
			self.forget_images(|slot| matches!(slot, Slot::Blocked), cx);
		}
		if resized {
			let old = std::mem::take(&mut self.media.lock().drawings);
			self.retired.extend(
				old.into_values()
					.filter_map(Result::ok)
					.map(|art| art.image),
			);
			self.shown = None;
			self.schedule_update(Duration::ZERO, window, cx);
		}
		cx.notify();
	}

	fn schedule_update(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
		// Replacing the task drops an update that is still waiting or drawing.
		self.update_task = Some(cx.spawn_in(window, async move |this, cx| {
			if !delay.is_zero() {
				cx.background_executor().timer(delay).await;
			}
			let Ok(Some((text, style, renderer, media))) = this.update(cx, |this, cx| {
				let text = this.buffer.read(cx).text(cx);
				(this.shown.as_ref() != Some(&text)).then(|| {
					(
						text,
						media::style(cx.theme(), this.config.font_size),
						cx.svg_renderer(),
						this.media.clone(),
					)
				})
			}) else {
				return;
			};
			// Draw first, so that the new text appears complete.
			let prepared = cx
				.background_executor()
				.spawn(async move {
					let sources = markdown::drawings(&text)?;
					let missing = {
						let media = media.lock();
						sources
							.iter()
							.filter(|source| !media.drawings.contains_key(source))
							.cloned()
							.collect()
					};
					let drawn = media::draw(missing, style, &renderer);
					Some((text, sources, drawn))
				})
				.await;
			let Some((text, sources, drawn)) = prepared else {
				this.update(cx, |_, cx| {
					cx.emit(PreviewEvent::Notice(
						"The preview cannot show this text; it shows the last one it could.".into(),
					));
				})
				.ok();
				return;
			};
			this.update_in(cx, |this, window, cx| {
				for image in this.retired.drain(..) {
					cx.drop_image(image, Some(window));
				}
				{
					let mut media = this.media.lock();
					media.font_size = this.config.font_size;
					media.drawings.extend(drawn);
					let unused: Vec<_> = media
						.drawings
						.extract_if(|source, _| !sources.contains(source))
						.collect();
					this.retired.extend(
						unused
							.into_iter()
							.filter_map(|(_, art)| art.ok())
							.map(|art| art.image),
					);
				}
				this.hold(Side::Editor, cx);
				this.state.update(cx, |state, cx| {
					state.set_text(&text, cx);
					state.invalidate_inline_layout(cx);
				});
				this.shown = Some(text);
				if let Some(anchor) = this.pending_anchor.take() {
					this.go_to_anchor(&anchor, cx);
				}
				cx.notify();
			})
			.ok();
		}));
	}

	// ----- links and task lists -----

	fn on_link(&mut self, url: &str, cx: &mut Context<Self>) {
		let place = &self.place;
		match markdown::resolve_link(place.document.as_ref(), place.root.as_ref(), url) {
			Link::Anchor(anchor) => self.go_to_anchor(&anchor, cx),
			Link::File {
				location,
				line: None,
				anchor,
			} if Some(&location) == place.document.as_ref() => {
				self.go_to_anchor(&anchor.unwrap_or_default(), cx);
			}
			Link::File {
				location,
				line,
				anchor,
			} => cx.emit(PreviewEvent::Open {
				location,
				line,
				anchor,
			}),
			Link::Web(url) => cx.open_url(&url),
			Link::Refused(reason) => cx.emit(PreviewEvent::Notice(reason)),
		}
	}

	/// Scrolls to a heading or an HTML anchor. The empty anchor is the top.
	pub fn go_to_anchor(&mut self, anchor: &str, cx: &mut Context<Self>) {
		let Some(text) = &self.shown else {
			self.pending_anchor = Some(anchor.to_string());
			return;
		};
		if anchor.is_empty() || anchor.eq_ignore_ascii_case("top") {
			return self.go_to_offset(0, cx);
		}
		match markdown::anchor_offset(text, anchor) {
			Some(offset) => self.go_to_offset(offset, cx),
			None => cx.emit(PreviewEvent::Notice(format!(
				"There is no heading \"{anchor}\" in this file."
			))),
		}
	}

	/// Brings a byte offset of the source to the top of the preview.
	pub fn go_to_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
		self.goal = Some(Goal {
			offset,
			tries: GOAL_TRIES,
		});
		// The editor follows once the preview arrived.
		self.lead = Some(Side::Preview);
		cx.notify();
	}

	/// Changes the `[ ]` of a task in the editor's text, as one undo step.
	fn on_task_toggle(
		&mut self,
		event: &TaskToggleEvent,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let buffer = self.buffer.read(cx);
		if buffer.read_only.is_some() {
			cx.emit(PreviewEvent::Notice("The file is read-only.".into()));
			return;
		}
		let range = event.marker_range();
		let text = buffer.text(cx);
		// The positions are those of the shown text. When the editor is ahead
		// of it, the preview is about to update; the user can click again.
		if self.shown.as_ref() != Some(&text)
			|| !text
				.get(range.clone())
				.is_some_and(|marker| matches!(marker, "[ ]" | "[x]" | "[X]"))
		{
			return;
		}
		let marker = if event.checked() { "[x]" } else { "[ ]" };
		let editor = buffer.editor.clone();
		editor.update(cx, |state, cx| {
			let (selection, scroll) = (state.selected_range(), state.scroll_y_f64());
			state.set_selected_range(range, cx);
			state.replace(marker, window, cx);
			// The marker keeps its length, so the selection stays valid.
			state.set_selected_range(selection, cx);
			state.set_scroll_y_f64(scroll, cx);
		});
		self.schedule_update(Duration::ZERO, window, cx);
	}

	// ----- images -----

	/// Forgets images, so that they are requested again when drawn.
	fn forget_images(&mut self, which: impl Fn(&Slot) -> bool, cx: &mut Context<Self>) {
		self.image_epoch += 1;
		let mut media = self.media.lock();
		media.wanted.clear();
		let forgotten: Vec<_> = media
			.images
			.extract_if(|_, slot| matches!(slot, Slot::Loading) || which(slot))
			.collect();
		drop(media);
		self.retired
			.extend(forgotten.into_iter().filter_map(|(_, slot)| match slot {
				Slot::Ready(image, _) => Some(image),
				_ => None,
			}));
		cx.notify();
	}

	fn allow_web_images(&mut self, cx: &mut Context<Self>) {
		self.web_allowed = true;
		self.forget_images(|slot| matches!(slot, Slot::Blocked), cx);
	}

	/// Starts loading the images the last frame asked for.
	fn load_wanted(&mut self, cx: &mut Context<Self>) {
		let wanted = std::mem::take(&mut self.media.lock().wanted);
		for url in wanted {
			self.load_image(url, cx);
		}
	}

	fn load_image(&mut self, url: String, cx: &mut Context<Self>) {
		enum From {
			Data,
			File(Arc<dyn FileSystem>, String),
			Web(String),
		}
		let settle = |this: &Self, slot| {
			this.media.lock().images.insert(url.clone(), slot);
		};
		let failed = |reason: &str| Slot::Failed(reason.to_string(), None);
		let is_data = url
			.get(..5)
			.is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"));
		let place = &self.place;
		let from = if is_data {
			From::Data
		} else {
			match markdown::resolve_link(place.document.as_ref(), place.root.as_ref(), &url) {
				Link::File { location, .. } => match &place.fs {
					Some(fs) => From::File(fs.clone(), location.path().to_string()),
					None => return settle(self, failed("the host is not connected")),
				},
				Link::Web(web) if web.to_ascii_lowercase().starts_with("https:") => {
					if !self.web_allowed && !self.config.web_images {
						settle(self, Slot::Blocked);
						cx.notify();
						return;
					}
					From::Web(web)
				}
				Link::Web(_) => return settle(self, failed("only https addresses are loaded")),
				Link::Anchor(_) => return settle(self, failed("not an image")),
				Link::Refused(reason) => return settle(self, Slot::Failed(reason, None)),
			}
		};
		let renderer = cx.svg_renderer();
		let epoch = self.image_epoch;
		cx.spawn(async move |this, cx| {
			let (result, stamp) = match runtime::spawn({
				let url = url.clone();
				async move {
					let (file, stamp) = match from {
						From::Data => (image::from_data_url(&url), None),
						From::Web(web) => (image::fetch(web).await, None),
						From::File(fs, path) => {
							let stamp = image::stamp(fs.as_ref(), &path).await;
							(image::read(fs, path).await, stamp)
						}
					};
					Ok((file, stamp))
				}
			})
			.await
			{
				Ok((Ok(file), stamp)) => {
					let decoded = runtime::spawn_blocking(move || media::decode(file, renderer));
					(decoded.await, stamp)
				}
				Ok((Err(err), stamp)) => (Err(err), stamp),
				Err(err) => (Err(err), None),
			};
			this.update(cx, |this, cx| {
				if this.image_epoch != epoch {
					return;
				}
				let slot = match result {
					Ok(image) => Slot::Ready(image, stamp),
					Err(err) => Slot::Failed(format!("{err:#}"), stamp),
				};
				this.media.lock().images.insert(url, slot);
				this.state
					.update(cx, |state, cx| state.invalidate_inline_layout(cx));
				cx.notify();
			})
			.ok();
		})
		.detach();
	}

	/// Loads image files again that changed on disk.
	pub fn check_images(&mut self, cx: &mut Context<Self>) {
		let Some(fs) = self.place.fs.clone() else {
			return;
		};
		let place = &self.place;
		let files: Vec<_> = self
			.media
			.lock()
			.images
			.iter()
			.filter_map(|(url, slot)| {
				let stamp = match slot {
					Slot::Ready(_, stamp) | Slot::Failed(_, stamp) => *stamp,
					Slot::Loading | Slot::Blocked => return None,
				};
				match markdown::resolve_link(place.document.as_ref(), place.root.as_ref(), url) {
					Link::File { location, .. } => {
						Some((url.clone(), location.path().to_string(), stamp))
					}
					_ => None,
				}
			})
			.collect();
		if files.is_empty() {
			return;
		}
		let epoch = self.image_epoch;
		cx.spawn(async move |this, cx| {
			let changed = runtime::spawn(async move {
				let mut changed = Vec::new();
				for (url, path, stamp) in files {
					if image::stamp(fs.as_ref(), &path).await != stamp {
						changed.push(url);
					}
				}
				Ok(changed)
			})
			.await
			.unwrap_or_default();
			this.update(cx, |this, cx| {
				if this.image_epoch != epoch {
					return;
				}
				for url in changed {
					// The old image stays until the new one is there.
					let old = this.media.lock().images.get(&url).cloned();
					if let Some(Slot::Ready(image, _)) = old {
						this.retired.push(image);
					}
					this.load_image(url, cx);
				}
			})
			.ok();
		})
		.detach();
	}

	// ----- scrolling -----

	fn hold(&mut self, side: Side, cx: &App) {
		self.hold = Some((side, cx.background_executor().now() + SCROLL_HOLD));
	}

	fn scroll_top(&self, cx: &App) -> (ListOffset, usize) {
		let list = self.state.read(cx).list_state();
		(list.logical_scroll_top(), list.item_count())
	}

	/// Between layout and painting: the text view goes back to the top when
	/// the number of blocks changes, which would happen while typing.
	fn keep_position(&mut self, cx: &App) {
		let (_, count) = self.scroll_top(cx);
		let (saved, saved_count) = self.scroll;
		if count != saved_count && (saved.item_ix > 0 || saved.offset_in_item > px(0.)) {
			self.state.read(cx).list_state().scroll_to(saved);
		}
	}

	/// After each frame: what it showed decides what to load and where to
	/// scroll.
	fn after_paint(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
		self.load_wanted(cx);
		if (self.width - bounds.size.width).abs() > px(0.5) {
			self.width = bounds.size.width;
			let column = bounds.size.width - self.margin() * 2.;
			self.media.lock().width = f32::from(column).max(40.);
			self.state
				.update(cx, |state, cx| state.invalidate_inline_layout(cx));
			cx.notify();
		}
		if self.goal.is_some() {
			self.approach_goal(cx);
		} else if self.beside_editor && self.config.scroll_sync && self.shown.is_some() {
			self.sync_scroll(cx);
		}
		self.scroll = self.scroll_top(cx);
	}

	/// The empty space on each side of the text.
	fn margin(&self) -> Pixels {
		((self.width - px(MAX_COLUMN)) / 2.).max(px(MIN_MARGIN))
	}

	fn approach_goal(&mut self, cx: &mut Context<Self>) {
		let Some(mut goal) = self.goal.take() else {
			return;
		};
		let state = self.state.read(cx);
		if state.is_parsing() || self.shown.is_none() {
			self.goal = Some(goal);
			return;
		}
		let list = state.list_state().clone();
		if goal.offset == 0 {
			list.scroll_to(ListOffset::default());
		} else if let Some(place) =
			state.bounds_for_source_offset(goal.offset, CaretAffinity::Downstream)
		{
			list.scroll_by(place.top() - list.viewport_bounds().top() - px(4.));
		} else if goal.tries > 0 {
			// Not on screen yet: bring it there, and align it in a later frame.
			if let Some(target) = self.rendered_near(goal.offset, cx) {
				self.state.update(cx, |state, cx| {
					state.reveal_range(target..target, cx).ok();
				});
				goal.tries -= 1;
				self.goal = Some(goal);
			}
		}
		if let Some((side, _)) = self.hold {
			self.hold(side, cx);
		}
		cx.notify();
	}

	/// The position in the rendered text of the first thing drawn at or after
	/// a source offset. Blank lines and definitions draw nothing.
	fn rendered_near(&self, offset: usize, cx: &App) -> Option<usize> {
		let text = self.shown.as_ref()?;
		let rendered = self.state.read(cx).rendered_text();
		let mut start = offset;
		for line in text.get(offset..)?.split_inclusive('\n').take(200) {
			let end = start + line.len();
			if let Some(range) = rendered.range_for_source(start..end) {
				return Some(range.start);
			}
			start = end;
		}
		None
	}

	fn sync_scroll(&mut self, cx: &mut Context<Self>) {
		let state = self.buffer.read(cx).editor.read(cx);
		if state.line_height().is_none() || self.state.read(cx).is_parsing() {
			return;
		}
		let editor_top = state.scroll_y_f64();
		let (top, count) = self.scroll_top(cx);
		let editor_moved = self
			.editor_scroll
			.is_some_and(|last| (last - editor_top).abs() > 0.5);
		let preview_moved = count == self.scroll.1
			&& (top.item_ix != self.scroll.0.item_ix
				|| (top.offset_in_item - self.scroll.0.offset_in_item).abs() > px(0.5));
		self.editor_scroll = Some(editor_top);
		let now = cx.background_executor().now();
		let held = self
			.hold
			.filter(|(_, until)| now < *until)
			.map(|(side, _)| side);
		let leads = match self.lead.take() {
			Some(side) => side,
			None if editor_moved && held != Some(Side::Preview) => Side::Editor,
			None if preview_moved && held != Some(Side::Editor) => Side::Preview,
			None => return,
		};
		self.hold(leads, cx);

		match leads {
			Side::Editor => {
				self.start_at_editor(cx);
				self.approach_goal(cx);
			}
			Side::Preview => self.move_editor(cx),
		}
	}

	/// Brings the preview to the first line the editor shows.
	pub fn start_at_editor(&mut self, cx: &App) {
		let state = self.buffer.read(cx).editor.read(cx);
		let row = state.line_height().map_or(0, |height| {
			(-state.scroll_y_f64() / f64::from(height)).floor().max(0.) as usize
		});
		let offset = match row {
			0 => 0,
			row => state.display_map().display_row_column_to_offset(row, 0),
		};
		self.goal = Some(Goal {
			offset,
			tries: GOAL_TRIES,
		});
	}

	/// Scrolls the editor to the first line the preview shows.
	pub fn move_editor(&self, cx: &mut App) {
		let editor = self.buffer.read(cx).editor.clone();
		let state = editor.read(cx);
		let Some(line_height) = state.line_height().map(f64::from) else {
			return;
		};
		let preview = self.state.read(cx);
		let list = preview.list_state();
		let top = list.logical_scroll_top();
		let row = if top.item_ix == 0 && top.offset_in_item <= px(1.) {
			0
		} else {
			let corner = list.viewport_bounds().origin + point(self.margin(), px(6.));
			let Some(hit) = preview.source_offset_for_point(corner) else {
				return;
			};
			let text = state.text();
			let offset = text.floor_char_boundary(hit.offset().min(text.len()));
			state.display_map().offset_to_display_row(offset, false)
		};
		editor.update(cx, |state, cx| {
			state.set_scroll_y_f64(-(row as f64 * line_height), cx);
		});
	}

	fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
		let keys = &event.keystroke;
		if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
			return;
		}
		let list = self.state.read(cx).list_state().clone();
		let page = list.viewport_bounds().size.height * 0.9;
		match keys.key.as_str() {
			"up" => list.scroll_by(px(-40.)),
			"down" => list.scroll_by(px(40.)),
			"pageup" => list.scroll_by(-page),
			"pagedown" => list.scroll_by(page),
			"space" if keys.modifiers.shift => list.scroll_by(-page),
			"space" => list.scroll_by(page),
			"home" => list.scroll_to(ListOffset::default()),
			"end" => list.scroll_to_end(),
			_ => return,
		}
		cx.stop_propagation();
		cx.notify();
	}

	// ----- rendering -----

	fn render_text(&self, cx: &mut Context<Self>) -> impl IntoElement {
		let view = cx.entity().downgrade();
		let toggle_view = view.clone();
		let media = self.media.clone();
		TextView::new(&self.state)
			.scrollable(true)
			.markdown_extensions(self.extensions.clone())
			.image_source(move |url| {
				let slot = {
					let mut media = media.lock();
					match media.images.get(url.as_ref() as &str) {
						Some(slot) => slot.clone(),
						None => {
							let url = url.to_string();
							media.images.insert(url.clone(), Slot::Loading);
							media.wanted.push(url);
							Slot::Loading
						}
					}
				};
				let failed = |message: String| {
					let error = ImageCacheError::Asset(message.into());
					ImageSource::Custom(Arc::new(move |_, _| Some(Err(error.clone()))))
				};
				match slot {
					Slot::Ready(image, _) => ImageSource::Render(image),
					Slot::Loading => ImageSource::Custom(Arc::new(|_, _| None)),
					Slot::Failed(error, _) => failed(error),
					Slot::Blocked => failed("not loaded from the web".into()),
				}
			})
			.on_link_click(move |url, _, _, cx| {
				view.update(cx, |this, cx| this.on_link(url, cx)).ok();
			})
			.link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx))
			.on_task_toggle(move |event, window, cx| {
				toggle_view
					.update(cx, |this, cx| this.on_task_toggle(event, window, cx))
					.ok();
			})
			.code_block_actions(|block, _, _| {
				let start = block.span.map_or(0, |span| span.start);
				Clipboard::new(("copy-code", start)).value(block.code())
			})
			.px(self.margin())
			.text_size(px(self.config.font_size))
			.line_height(relative(1.6))
	}

	fn render_banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
		let blocked = self
			.media
			.lock()
			.images
			.values()
			.any(|slot| matches!(slot, Slot::Blocked));
		blocked.then(|| {
			h_flex()
				.flex_none()
				.px_3()
				.py_1()
				.gap_3()
				.text_xs()
				.border_b_1()
				.border_color(cx.theme().border)
				.text_color(cx.theme().muted_foreground)
				.child("Images from the web are not loaded.")
				.child(
					Button::new("load-web-images")
						.label("Load images")
						.xsmall()
						.ghost()
						.on_click(cx.listener(|this, _, _, cx| this.allow_web_images(cx))),
				)
		})
	}
}

impl Render for Preview {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let before = cx.entity().downgrade();
		let after = before.clone();
		let empty = self
			.shown
			.as_ref()
			.is_some_and(|text| text.trim().is_empty());
		v_flex()
			.id("markdown-preview")
			.key_context("MarkdownPreview")
			.track_focus(&self.focus)
			.on_key_down(cx.listener(Self::on_key_down))
			.size_full()
			.bg(cx.theme().background)
			.children(self.render_banner(cx))
			.child(
				div()
					.relative()
					.flex_1()
					.min_h_0()
					.w_full()
					.child(
						canvas(
							move |_, _, cx| {
								before.update(cx, |this, cx| this.keep_position(cx)).ok();
							},
							|_, _, _, _| {},
						)
						.absolute()
						.size_0(),
					)
					.child(self.render_text(cx))
					.when(empty, |this| {
						this.child(
							div()
								.absolute()
								.top_4()
								.left(self.margin())
								.text_sm()
								.text_color(cx.theme().muted_foreground)
								.child(SharedString::from("Nothing to preview yet.")),
						)
					})
					.child(
						canvas(
							|_, _, _| {},
							move |bounds, _, _, cx| {
								after
									.update(cx, |this, cx| this.after_paint(bounds, cx))
									.ok();
							},
						)
						.absolute()
						.inset_0(),
					),
			)
	}
}
