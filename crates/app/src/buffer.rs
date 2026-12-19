//! One open file (or an untitled text) and its editor.
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{
	EditorState, InputEvent, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
	Rope, TabSize,
};
use gpui_kit::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task, Window};
use rubric_core::brackets;
use rubric_core::completion::BufferVersion;
use rubric_core::config::EditorConfig;
use rubric_core::document::{DiskState, Indentation, detect_indentation};
use rubric_core::language::{self, Language};
use rubric_core::location::Location;
use rubric_core::lsp::{Encoding, LineIndex};
use rubric_core::recovery;
use rubric_core::text::TextFormat;

use crate::tools::BufferTools;

/// How long the text must rest before it is copied to the recovery folder.
const RECOVERY_DELAY: Duration = Duration::from_millis(1500);
/// Bytes on each side of the cursor searched for a matching bracket.
const BRACKET_WINDOW: usize = 20_000;
/// Edits are sent to language servers after the text rests this long (or
/// at once, before a request).
const SYNC_DELAY: Duration = Duration::from_millis(150);

pub enum BufferEvent {
	/// The text or the dirty state changed.
	Edited,
	/// The cursor moved.
	CursorMoved,
}

pub struct Buffer {
	pub id: u64,
	pub location: Option<Location>,
	/// The name of a buffer that was never saved.
	untitled: String,
	pub editor: Entity<EditorState>,
	pub language: Language,
	pub format: TextFormat,
	/// Why the buffer cannot be saved.
	pub read_only: Option<String>,
	/// The file on disk at the last open or save.
	pub disk: Option<DiskState>,
	pub indentation: Indentation,
	pub version: BufferVersion,
	dirty: bool,
	saved_len: usize,
	saved_hash: u64,
	recovery: Option<Arc<recovery::Session>>,
	recovery_task: Option<Task<()>>,
	brackets: RangeDecorationCollection,
	last_cursor: Option<usize>,
	/// Language servers, snippets and AI completion for this buffer.
	pub tools: Rc<BufferTools>,
	sync_task: Option<Task<()>>,
	/// Diagnostics by language server, as the server sent them.
	diagnostics: BTreeMap<String, (Encoding, Vec<lsp_types::Diagnostic>)>,
	_subscriptions: Vec<Subscription>,
}

impl EventEmitter<BufferEvent> for Buffer {}

pub struct BufferInit {
	pub id: u64,
	pub location: Option<Location>,
	pub untitled: String,
	pub text: String,
	pub format: TextFormat,
	pub read_only: Option<String>,
	pub disk: Option<DiskState>,
	/// Restored from the recovery folder: dirty from the start.
	pub restored: bool,
}

fn hash_rope(rope: &Rope) -> u64 {
	let mut hasher = DefaultHasher::new();
	for chunk in rope.chunks() {
		hasher.write(chunk.as_bytes());
	}
	hasher.finish()
}

/// Length and hash of a text, to tell texts apart cheaply.
pub(crate) fn fingerprint(rope: &Rope) -> (usize, u64) {
	(rope.len(), hash_rope(rope))
}

impl Buffer {
	pub fn new(
		init: BufferInit,
		settings: &EditorConfig,
		recovery: Option<Arc<recovery::Session>>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		let language = match &init.location {
			Some(location) => language::detect(location.file_name().unwrap_or_default()),
			None => language::PLAIN,
		};
		let indentation = detect_indentation(&init.text).unwrap_or(Indentation {
			hard_tabs: !settings.insert_spaces,
			width: settings.tab_width,
		});
		let read_only = init.read_only.is_some();
		let text = init.text;
		let version = BufferVersion::new();
		let tools = BufferTools::new(version.clone());
		tools.set_file(init.location.clone(), language);
		let editor = cx.new(|cx| {
			let mut state = EditorState::new(window, cx)
				.language(language.id)
				.line_number(true)
				.folding(false)
				.searchable(false)
				.soft_wrap(settings.soft_wrap)
				.tab_size(TabSize {
					tab_size: if indentation.hard_tabs {
						settings.tab_width
					} else {
						indentation.width
					},
					hard_tabs: indentation.hard_tabs,
				})
				.default_value(text);
			state.set_readonly(read_only, cx);
			let lsp = state.lsp_mut();
			lsp.completion_provider = Some(tools.clone());
			lsp.hover_provider = Some(tools.clone());
			lsp.definition_provider = Some(tools.clone());
			state
		});
		let brackets = editor.update(cx, |state, cx| {
			state.create_range_decorations_collection(Vec::new(), cx)
		});
		let subscriptions = vec![
			cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
				if matches!(event, InputEvent::Change) {
					this.on_change(cx);
				}
			}),
			cx.observe(&editor, |this, _, cx| this.on_editor_notify(cx)),
		];
		let (saved_len, saved_hash) = {
			let rope = editor.read(cx).text();
			(rope.len(), hash_rope(rope))
		};
		// Version 1 is the text as opened.
		version.observe((saved_len, saved_hash));
		let mut this = Self {
			id: init.id,
			location: init.location,
			untitled: init.untitled,
			editor,
			language,
			format: init.format,
			read_only: init.read_only,
			disk: init.disk,
			indentation,
			version,
			dirty: false,
			saved_len,
			saved_hash,
			recovery,
			recovery_task: None,
			brackets,
			last_cursor: None,
			tools,
			sync_task: None,
			diagnostics: BTreeMap::new(),
			_subscriptions: subscriptions,
		};
		if init.restored {
			this.saved_hash = this.saved_hash.wrapping_add(1);
			this.dirty = true;
			this.schedule_recovery(cx);
		}
		this
	}

	pub fn title(&self) -> String {
		self.location
			.as_ref()
			.and_then(|location| location.file_name().map(str::to_string))
			.unwrap_or_else(|| self.untitled.clone())
	}

	pub fn is_dirty(&self) -> bool {
		self.dirty
	}

	/// The key of this buffer in the recovery folder.
	pub fn recovery_key(&self) -> String {
		format!("buffer-{}", self.id)
	}

	pub fn text(&self, cx: &gpui_kit::App) -> String {
		self.editor.read(cx).text().to_string()
	}

	fn on_change(&mut self, cx: &mut Context<Self>) {
		let rope = self.editor.read(cx).text();
		let fingerprint = fingerprint(rope);
		self.version.observe(fingerprint);
		let clean = fingerprint == (self.saved_len, self.saved_hash);
		self.dirty = !clean;
		self.last_cursor = None;
		self.update_brackets(cx);
		self.schedule_sync(cx);
		if self.dirty {
			self.schedule_recovery(cx);
		} else {
			self.recovery_task = None;
			if let Some(session) = &self.recovery {
				session.remove(&self.recovery_key());
			}
		}
		cx.emit(BufferEvent::Edited);
		cx.notify();
	}

	fn on_editor_notify(&mut self, cx: &mut Context<Self>) {
		let cursor = self.editor.read(cx).cursor();
		if self.last_cursor == Some(cursor) {
			return;
		}
		self.last_cursor = Some(cursor);
		self.update_brackets(cx);
		cx.emit(BufferEvent::CursorMoved);
	}

	fn update_brackets(&mut self, cx: &mut Context<Self>) {
		let state = self.editor.read(cx);
		let cursor = state.cursor();
		let rope = state.text();
		let start = rope.floor_char_boundary(cursor.saturating_sub(BRACKET_WINDOW));
		let end = rope.floor_char_boundary((cursor + BRACKET_WINDOW).min(rope.len()));
		let window_text = rope.slice(start..end).to_string();
		let pair = brackets::find_pair(&window_text, cursor - start);
		let color = cx.theme().muted_foreground;
		let decorations = match pair {
			Some((a, b)) => vec![
				RangeDecoration::new(start + a..start + a + 1)
					.with_style(RangeDecorationStyle::Frame)
					.with_color(color),
				RangeDecoration::new(start + b..start + b + 1)
					.with_style(RangeDecorationStyle::Frame)
					.with_color(color),
			],
			None => Vec::new(),
		};
		self.brackets.set(decorations, cx);
	}

	fn schedule_sync(&mut self, cx: &mut Context<Self>) {
		if self.tools.servers().is_empty() {
			return;
		}
		self.sync_task = Some(cx.spawn(async move |this, cx| {
			cx.background_executor().timer(SYNC_DELAY).await;
			this.update(cx, |this, cx| {
				let text = this.editor.read(cx).text().clone();
				this.tools.sync(&text);
			})
			.ok();
		}));
	}

	/// Replaces the diagnostics of one language server.
	pub fn set_diagnostics(
		&mut self,
		server: &str,
		encoding: Encoding,
		diagnostics: Vec<lsp_types::Diagnostic>,
		cx: &mut Context<Self>,
	) {
		if diagnostics.is_empty() {
			self.diagnostics.remove(server);
		} else {
			self.diagnostics
				.insert(server.to_string(), (encoding, diagnostics));
		}
		self.apply_diagnostics(cx);
	}

	/// Draws the stored diagnostics, converted to the editor's positions.
	fn apply_diagnostics(&mut self, cx: &mut Context<Self>) {
		let text = self.editor.read(cx).text().to_string();
		let index = LineIndex::new(&text);
		let mut converted = Vec::new();
		for (encoding, diagnostics) in self.diagnostics.values() {
			for diagnostic in diagnostics {
				let mut diagnostic = diagnostic.clone();
				diagnostic.range = lsp_types::Range::new(
					index.to_chars(diagnostic.range.start, *encoding),
					index.to_chars(diagnostic.range.end, *encoding),
				);
				converted.push(diagnostic);
			}
		}
		self.editor.update(cx, |state, cx| {
			if let Some(set) = state.diagnostics_mut() {
				set.clear();
				set.extend(converted);
			}
			cx.notify();
		});
		cx.notify();
	}

	/// Errors and warnings, for the status bar.
	pub fn diagnostic_counts(&self) -> (usize, usize) {
		let mut errors = 0;
		let mut warnings = 0;
		for (_, diagnostics) in self.diagnostics.values() {
			for diagnostic in diagnostics {
				match diagnostic.severity {
					Some(lsp_types::DiagnosticSeverity::ERROR) | None => errors += 1,
					Some(lsp_types::DiagnosticSeverity::WARNING) => warnings += 1,
					_ => {}
				}
			}
		}
		(errors, warnings)
	}

	/// Drops every diagnostic (the buffer left its servers).
	pub fn clear_diagnostics(&mut self, cx: &mut Context<Self>) {
		if !self.diagnostics.is_empty() {
			self.diagnostics.clear();
			self.apply_diagnostics(cx);
		}
	}

	fn schedule_recovery(&mut self, cx: &mut Context<Self>) {
		if self.recovery.is_none() {
			return;
		}
		self.recovery_task = Some(cx.spawn(async move |this, cx| {
			cx.background_executor().timer(RECOVERY_DELAY).await;
			let Ok(Some((session, key, entry))) = this.update(cx, |this, cx| {
				if !this.dirty {
					return None;
				}
				let session = this.recovery.clone()?;
				let entry = recovery::Entry::for_location(
					this.location.as_ref(),
					&this.title(),
					this.text(cx),
				);
				Some((session, this.recovery_key(), entry))
			}) else {
				return;
			};
			let result = cx
				.background_executor()
				.spawn(async move { session.store(&key, &entry) })
				.await;
			if let Err(err) = result {
				log::warn!("could not write the recovery copy: {err:#}");
			}
		}));
	}

	/// Records that the editor text is now what is on disk.
	pub fn mark_saved(&mut self, disk: Option<DiskState>, cx: &mut Context<Self>) {
		let rope = self.editor.read(cx).text();
		self.saved_len = rope.len();
		self.saved_hash = hash_rope(rope);
		self.disk = disk;
		self.dirty = false;
		self.recovery_task = None;
		if let Some(session) = &self.recovery {
			session.remove(&self.recovery_key());
		}
		let text = self.editor.read(cx).text().clone();
		self.tools.sync(&text);
		self.tools.saved();
		cx.emit(BufferEvent::Edited);
		cx.notify();
	}

	/// Points the buffer at another file (after Save As or a rename) and
	/// updates the language.
	pub fn set_location(&mut self, location: Location, cx: &mut Context<Self>) {
		let language = language::detect(location.file_name().unwrap_or_default());
		if language != self.language {
			self.language = language;
			self.editor
				.update(cx, |state, cx| state.set_highlighter(language.id, cx));
		}
		self.tools.set_file(Some(location.clone()), language);
		self.diagnostics.clear();
		self.apply_diagnostics(cx);
		self.location = Some(location);
		cx.emit(BufferEvent::Edited);
		cx.notify();
	}

	/// Replaces the text with what is on disk now (the buffer had no unsaved
	/// changes). The cursor stays on its line where possible.
	pub fn reload(
		&mut self,
		text: String,
		format: TextFormat,
		read_only: Option<String>,
		disk: DiskState,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let position = self.editor.read(cx).cursor_position();
		let is_read_only = read_only.is_some();
		self.editor.update(cx, |state, cx| {
			state.set_readonly(is_read_only, cx);
			state.set_value(text, window, cx);
			state.set_cursor_position(position, window, cx);
		});
		self.format = format;
		self.read_only = read_only;
		self.mark_saved(Some(disk), cx);
	}

	/// Drops the unsaved copy in the recovery folder (the buffer is closing).
	pub fn forget_recovery(&mut self) {
		self.tools.detach();
		self.sync_task = None;
		self.recovery_task = None;
		if let Some(session) = &self.recovery {
			session.remove(&self.recovery_key());
		}
	}

	/// The indentation shown in the status bar.
	pub fn indentation_label(&self) -> String {
		if self.indentation.hard_tabs {
			"Tabs".to_string()
		} else {
			format!("Spaces: {}", self.indentation.width)
		}
	}
}
