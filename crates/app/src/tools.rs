//! The language tools of one buffer: the language servers it is open in,
//! the snippets of its profile, and (when configured) AI completion. This is
//! the single provider the editor component talks to for completion, hover
//! and go to definition.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, DefinitionProvider, HoverProvider, Rope};
use gpui_kit::{App, AppContext as _, Task, Window};
use lsp_types::{
	CompletionContext, CompletionResponse, CompletionTextEdit, InlineCompletionContext,
	InlineCompletionItem, InlineCompletionResponse, TextEdit,
};
use rubric_core::ai::AiCompletion;
use rubric_core::completion::{
	self, BufferVersion, CompletionRequest, CompletionSource, RequestSlot, SnippetSource,
	expand_snippet, settle, word_before,
};
use rubric_core::language::Language;
use rubric_core::location::Location;
use rubric_core::lsp::{self, Encoding, LineIndex, LspCompletion, Server};
use rubric_core::profile::Snippet;
use rubric_core::runtime;

struct Attached {
	server: Arc<Server>,
	/// The version last sent to this server.
	sent: u64,
}

#[derive(Default)]
struct State {
	location: Option<Location>,
	language: Option<Language>,
	servers: Vec<Attached>,
	snippets: Option<Arc<SnippetSource>>,
	/// AI completion, when configured and this file may be sent.
	ai: Option<AiCompletion>,
}

/// Shared between the buffer (which reports edits) and the editor (which
/// asks for completions).
pub struct BufferTools {
	state: RefCell<State>,
	version: BufferVersion,
	completion: RequestSlot,
	inline: RequestSlot,
	hover: RequestSlot,
	definition: RequestSlot,
}

impl BufferTools {
	pub fn new(version: BufferVersion) -> Rc<Self> {
		Rc::new(Self {
			state: RefCell::default(),
			version,
			completion: RequestSlot::new(),
			inline: RequestSlot::new(),
			hover: RequestSlot::new(),
			definition: RequestSlot::new(),
		})
	}

	fn language_id(state: &State) -> Option<String> {
		let location = state.location.as_ref()?;
		let language = state.language?;
		Some(lsp::language_id(
			language.id,
			location.file_name().unwrap_or_default(),
		))
	}

	/// Points the tools at the buffer's file. Servers it was open in are
	/// told the file closed.
	pub fn set_file(&self, location: Option<Location>, language: Language) {
		let mut state = self.state.borrow_mut();
		if state.location != location || state.language != Some(language) {
			if let Some(old) = &state.location {
				for attached in &state.servers {
					attached.server.close(old);
				}
			}
			state.servers.clear();
		}
		state.location = location;
		state.language = Some(language);
	}

	/// Opens the buffer in `servers` and closes it in servers no longer
	/// listed. Servers stay running either way.
	pub fn set_servers(&self, servers: Vec<Arc<Server>>, text: &Rope) {
		let mut state = self.state.borrow_mut();
		let Some(location) = state.location.clone() else {
			return;
		};
		let language_id = Self::language_id(&state).unwrap_or_default();
		let version = self.version.get();
		let mut kept = Vec::new();
		for attached in state.servers.drain(..) {
			if servers
				.iter()
				.any(|server| Arc::ptr_eq(server, &attached.server))
			{
				kept.push(attached);
			} else {
				attached.server.close(&location);
			}
		}
		let mut text_arc: Option<Arc<str>> = None;
		for server in servers {
			if kept
				.iter()
				.any(|attached| Arc::ptr_eq(&attached.server, &server))
			{
				continue;
			}
			let text = text_arc
				.get_or_insert_with(|| Arc::from(text.to_string().as_str()))
				.clone();
			server.open(&location, &language_id, version as i32, text);
			kept.push(Attached {
				server,
				sent: version,
			});
		}
		state.servers = kept;
	}

	pub fn servers(&self) -> Vec<Arc<Server>> {
		self.state
			.borrow()
			.servers
			.iter()
			.map(|attached| attached.server.clone())
			.collect()
	}

	pub fn set_snippets(&self, snippets: Vec<Snippet>) {
		self.state.borrow_mut().snippets =
			(!snippets.is_empty()).then(|| Arc::new(SnippetSource::new(snippets)));
	}

	/// AI completion for this buffer: `None` when it is off or the file
	/// must not be sent.
	pub fn set_ai(&self, ai: Option<AiCompletion>) {
		let mut state = self.state.borrow_mut();
		if ai.is_none() {
			self.inline.cancel();
		}
		state.ai = ai;
	}

	pub fn has_ai(&self) -> bool {
		self.state.borrow().ai.is_some()
	}

	/// Sends the current text to servers that have an older version.
	pub fn sync(&self, text: &Rope) {
		let mut state = self.state.borrow_mut();
		let Some(location) = state.location.clone() else {
			return;
		};
		let version = self.version.get();
		let mut text_arc: Option<Arc<str>> = None;
		for attached in &mut state.servers {
			if attached.sent != version {
				let text = text_arc
					.get_or_insert_with(|| Arc::from(text.to_string().as_str()))
					.clone();
				attached.server.change(&location, version as i32, text);
				attached.sent = version;
			}
		}
	}

	pub fn saved(&self) {
		let state = self.state.borrow();
		if let Some(location) = &state.location {
			for attached in &state.servers {
				attached.server.save(location);
			}
		}
	}

	/// Closes the buffer in every server (the buffer is closing).
	pub fn detach(&self) {
		let mut state = self.state.borrow_mut();
		if let Some(location) = state.location.clone() {
			for attached in state.servers.drain(..) {
				attached.server.close(&location);
			}
		}
	}

	pub fn has_tools(&self) -> bool {
		let state = self.state.borrow();
		!state.servers.is_empty() || state.snippets.is_some()
	}

	/// The menu sources: the language servers, then the snippets.
	fn sources(&self) -> Vec<Arc<dyn CompletionSource>> {
		let state = self.state.borrow();
		let mut sources: Vec<Arc<dyn CompletionSource>> = state
			.servers
			.iter()
			.map(|attached| {
				Arc::new(LspCompletion::new(attached.server.clone())) as Arc<dyn CompletionSource>
			})
			.collect();
		if let Some(snippets) = &state.snippets {
			sources.push(snippets.clone());
		}
		sources
	}

	fn request(&self, text: &Rope, offset: usize, trigger: Option<String>) -> CompletionRequest {
		let state = self.state.borrow();
		CompletionRequest {
			location: state.location.clone(),
			language: state
				.language
				.map(|language| language.id.to_string())
				.unwrap_or_default(),
			version: self.version.get(),
			text: Arc::from(text.to_string().as_str()),
			offset,
			trigger,
		}
	}
}

/// Our item as the editor wants it: the editor inserts a text edit as is,
/// with positions in characters, and has no snippet session.
fn editor_item(
	item: completion::CompletionItem,
	text: &str,
	index: &LineIndex,
	offset: usize,
) -> lsp_types::CompletionItem {
	let replace = item.replace.unwrap_or_else(|| word_before(text, offset));
	let insert = item.insert_text.unwrap_or_else(|| item.label.clone());
	let insert = if item.is_snippet {
		expand_snippet(&insert)
	} else {
		insert
	};
	let range = lsp_types::Range::new(
		index.position(replace.start, Encoding::Utf32),
		index.position(replace.end, Encoding::Utf32),
	);
	lsp_types::CompletionItem {
		label: item.label,
		kind: item
			.kind
			.and_then(|kind| serde_json::from_value(serde_json::Value::from(kind)).ok()),
		detail: item.detail,
		documentation: item.documentation.map(lsp_types::Documentation::String),
		sort_text: item.sort_text,
		filter_text: item.filter_text,
		insert_text_format: Some(lsp_types::InsertTextFormat::PLAIN_TEXT),
		text_edit: Some(CompletionTextEdit::Edit(TextEdit {
			range,
			new_text: insert,
		})),
		..Default::default()
	}
}

/// Used when no AI completion is configured.
const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(300);

impl CompletionProvider for BufferTools {
	fn completions(
		&self,
		text: &Rope,
		offset: usize,
		trigger: CompletionContext,
		_window: &mut Window,
		cx: &mut App,
	) -> Task<Result<CompletionResponse>> {
		// The editor asks while it applies the edit, before the buffer hears of
		// it: report the text here so the request and the server get the
		// version of the text just typed.
		self.version.observe(crate::buffer::fingerprint(text));
		self.sync(text);
		let cancel = self.completion.begin();
		let request = self.request(text, offset, trigger.trigger_character);
		let sources = self.sources();
		let version = self.version.clone();
		let work = runtime::spawn(async move {
			let mut items = Vec::new();
			for source in sources {
				let answer = source.complete(request.clone(), cancel.clone());
				match settle(answer, &cancel, &version, request.version).await {
					Ok(Ok(found)) => items.extend(found),
					Ok(Err(err)) => log::debug!("{}: completion failed: {err:#}", source.name()),
					// Cancelled or outdated: the editor asks again.
					Err(_) => return Ok(CompletionResponse::Array(Vec::new())),
				}
			}
			let index = LineIndex::new(&request.text);
			let items = completion::refine(items, &request.text, request.offset);
			Ok(CompletionResponse::Array(
				items
					.into_iter()
					.map(|item| editor_item(item, &request.text, &index, offset))
					.collect(),
			))
		});
		cx.background_spawn(work)
	}

	fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
		if !self.has_tools() || new_text.is_empty() {
			return false;
		}
		let language = self
			.state
			.borrow()
			.language
			.map(|language| language.id)
			.unwrap_or_default();
		if self
			.sources()
			.iter()
			.flat_map(|source| source.trigger_characters(language))
			.any(|trigger| new_text.ends_with(trigger.as_str()))
		{
			return true;
		}
		new_text
			.chars()
			.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
	}

	fn inline_completion_debounce(&self) -> Duration {
		self.state
			.borrow()
			.ai
			.as_ref()
			.map(AiCompletion::debounce)
			.unwrap_or(DEFAULT_DEBOUNCE)
	}

	fn inline_completion(
		&self,
		text: &Rope,
		offset: usize,
		_trigger: InlineCompletionContext,
		_window: &mut Window,
		cx: &mut App,
	) -> Task<Result<InlineCompletionResponse>> {
		let Some(ai) = self.state.borrow().ai.clone() else {
			return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
		};
		let cancel = self.inline.begin();
		let request = self.request(text, offset, None);
		let version = self.version.clone();
		cx.background_spawn(runtime::spawn(async move {
			let answer = ai.inline(request.clone(), cancel.clone());
			let items = match settle(answer, &cancel, &version, request.version).await {
				Ok(Ok(Some(text))) => vec![InlineCompletionItem {
					insert_text: text,
					filter_text: None,
					range: None,
					command: None,
					insert_text_format: None,
				}],
				_ => Vec::new(),
			};
			Ok(InlineCompletionResponse::Array(items))
		}))
	}
}

impl HoverProvider for BufferTools {
	fn hover(
		&self,
		text: &Rope,
		offset: usize,
		_window: &mut Window,
		cx: &mut App,
	) -> Task<Result<Option<lsp_types::Hover>>> {
		self.sync(text);
		let cancel = self.hover.begin();
		let servers = self.servers();
		let uri = self
			.state
			.borrow()
			.location
			.as_ref()
			.and_then(|location| lsp::to_uri(location).ok());
		let text = Arc::<str>::from(text.to_string().as_str());
		cx.background_spawn(runtime::spawn(async move {
			let Some(uri) = uri else { return Ok(None) };
			let index = LineIndex::new(&text);
			for server in servers {
				let Some(client) = server.ready().await else {
					continue;
				};
				if client.capabilities().hover_provider.is_none() {
					continue;
				}
				let encoding = client.encoding();
				let params = lsp_types::HoverParams {
					text_document_position_params: lsp_types::TextDocumentPositionParams {
						text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
						position: index.position(offset, encoding),
					},
					work_done_progress_params: Default::default(),
				};
				if let Ok(Some(mut hover)) = client
					.request::<lsp_types::request::HoverRequest>(params, Some(&cancel))
					.await
				{
					hover.range = hover.range.map(|range| {
						lsp_types::Range::new(
							index.to_chars(range.start, encoding),
							index.to_chars(range.end, encoding),
						)
					});
					return Ok(Some(hover));
				}
			}
			Ok(None)
		}))
	}
}

impl DefinitionProvider for BufferTools {
	fn definitions(
		&self,
		text: &Rope,
		offset: usize,
		_window: &mut Window,
		cx: &mut App,
	) -> Task<Result<Vec<lsp_types::LocationLink>>> {
		self.sync(text);
		let cancel = self.definition.begin();
		let servers = self.servers();
		let location = self.state.borrow().location.clone();
		let text = Arc::<str>::from(text.to_string().as_str());
		cx.background_spawn(runtime::spawn(async move {
			let Some(location) = location else {
				return Ok(Vec::new());
			};
			let uri = lsp::to_uri(&location)?;
			let index = LineIndex::new(&text);
			for server in servers {
				let Some(client) = server.ready().await else {
					continue;
				};
				if client.capabilities().definition_provider.is_none() {
					continue;
				}
				let encoding = client.encoding();
				let params = lsp_types::GotoDefinitionParams {
					text_document_position_params: lsp_types::TextDocumentPositionParams {
						text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
						position: index.position(offset, encoding),
					},
					work_done_progress_params: Default::default(),
					partial_result_params: Default::default(),
				};
				let answer = client
					.request::<lsp_types::request::GotoDefinition>(params, Some(&cancel))
					.await;
				let links = match answer {
					Ok(Some(lsp_types::GotoDefinitionResponse::Scalar(target))) => {
						vec![link(target)]
					}
					Ok(Some(lsp_types::GotoDefinitionResponse::Array(targets))) => {
						targets.into_iter().map(link).collect()
					}
					Ok(Some(lsp_types::GotoDefinitionResponse::Link(links))) => links,
					_ => continue,
				};
				// Targets in this file are converted to the editor's
				// character positions; other files are converted once they
				// are open (see the workspace's show document handler).
				let host = location.host().clone();
				return Ok(links
					.into_iter()
					.map(|mut link| {
						let same = lsp::from_uri(&link.target_uri, &host)
							.is_some_and(|target| lsp::same_file(&target, &location));
						if same {
							let convert = |range: lsp_types::Range| {
								lsp_types::Range::new(
									index.to_chars(range.start, encoding),
									index.to_chars(range.end, encoding),
								)
							};
							link.target_range = convert(link.target_range);
							link.target_selection_range = convert(link.target_selection_range);
						}
						link
					})
					.collect());
			}
			Ok(Vec::new())
		}))
	}
}

fn link(location: lsp_types::Location) -> lsp_types::LocationLink {
	lsp_types::LocationLink {
		origin_selection_range: None,
		target_uri: location.uri,
		target_range: location.range,
		target_selection_range: location.range,
	}
}
