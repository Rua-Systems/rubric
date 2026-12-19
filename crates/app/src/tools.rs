//! The language tools of one buffer: the language servers it is open in,
//! the snippets of its profile, and (when configured) AI completion. This is
//! the single provider the editor component talks to for completion, hover
//! and go to definition.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, DefinitionProvider, HoverProvider, Rope};
use gpui_kit::{App, AppContext as _, Task, Window};
use lsp_types::{
	CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Position, TextEdit,
};
use rubric_core::completion::{BufferVersion, RequestSlot, word_before};
use rubric_core::language::Language;
use rubric_core::location::Location;
use rubric_core::lsp::{self, Encoding, LineIndex, Server};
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
	snippets: Vec<Snippet>,
}

/// Shared between the buffer (which reports edits) and the editor (which
/// asks for completions).
pub struct BufferTools {
	state: RefCell<State>,
	version: BufferVersion,
	completion: RequestSlot,
	hover: RequestSlot,
	definition: RequestSlot,
}

impl BufferTools {
	pub fn new(version: BufferVersion) -> Rc<Self> {
		Rc::new(Self {
			state: RefCell::default(),
			version,
			completion: RequestSlot::new(),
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
		self.state.borrow_mut().snippets = snippets;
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
		!state.servers.is_empty() || !state.snippets.is_empty()
	}

	fn trigger_characters(&self) -> Vec<String> {
		let state = self.state.borrow();
		let mut characters = Vec::new();
		for attached in &state.servers {
			if let Some(client) = attached.server.client()
				&& let Some(provider) = &client.capabilities().completion_provider
			{
				characters.extend(provider.trigger_characters.clone().unwrap_or_default());
			}
		}
		characters
	}
}

/// Expands LSP snippet syntax into plain text: placeholders keep their
/// default text, tab stops disappear. The editor component has no snippet
/// session, so the cursor ends after the inserted text.
pub fn expand_snippet(body: &str) -> String {
	let mut out = String::new();
	let chars: Vec<char> = body.chars().collect();
	let mut i = 0;
	while i < chars.len() {
		match chars[i] {
			'\\' if i + 1 < chars.len() && matches!(chars[i + 1], '$' | '}' | '\\') => {
				out.push(chars[i + 1]);
				i += 2;
			}
			'$' if i + 1 < chars.len() && chars[i + 1].is_ascii_digit() => {
				i += 1;
				while i < chars.len() && chars[i].is_ascii_digit() {
					i += 1;
				}
			}
			'$' if i + 1 < chars.len() && chars[i + 1] == '{' => {
				// ${1}, ${1:default} or ${1|a,b|}.
				let mut j = i + 2;
				while j < chars.len() && chars[j].is_ascii_digit() {
					j += 1;
				}
				let mut depth = 1;
				let start = j;
				let mut end = j;
				while end < chars.len() {
					match chars[end] {
						'{' => depth += 1,
						'}' => {
							depth -= 1;
							if depth == 0 {
								break;
							}
						}
						_ => {}
					}
					end += 1;
				}
				let inner: String = chars[start..end.min(chars.len())].iter().collect();
				if let Some(default) = inner.strip_prefix(':') {
					out.push_str(&expand_snippet(default));
				} else if let Some(choices) = inner.strip_prefix('|') {
					out.push_str(choices.split([',', '|']).next().unwrap_or_default());
				}
				i = end + 1;
			}
			c => {
				out.push(c);
				i += 1;
			}
		}
	}
	out
}

/// Makes an item insert exactly what it should: the editor inserts an
/// item's text edit as is (positions in characters), and inserts an
/// `insert_text` without replacing the typed word.
fn normalize_item(
	mut item: CompletionItem,
	index: &LineIndex,
	encoding: Encoding,
	word: (Position, Position),
) -> CompletionItem {
	let snippet = item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET);
	let (range, text) = match item.text_edit.take() {
		Some(CompletionTextEdit::Edit(edit)) => (
			(
				index.to_chars(edit.range.start, encoding),
				index.to_chars(edit.range.end, encoding),
			),
			edit.new_text,
		),
		Some(CompletionTextEdit::InsertAndReplace(edit)) => (
			(
				index.to_chars(edit.replace.start, encoding),
				index.to_chars(edit.replace.end, encoding),
			),
			edit.new_text,
		),
		None => (
			word,
			item.insert_text
				.clone()
				.unwrap_or_else(|| item.label.clone()),
		),
	};
	let text = if snippet { expand_snippet(&text) } else { text };
	item.text_edit = Some(CompletionTextEdit::Edit(TextEdit {
		range: lsp_types::Range::new(range.0, range.1),
		new_text: text,
	}));
	item.insert_text = None;
	item.insert_text_format = Some(lsp_types::InsertTextFormat::PLAIN_TEXT);
	item
}

impl CompletionProvider for BufferTools {
	fn completions(
		&self,
		text: &Rope,
		offset: usize,
		trigger: CompletionContext,
		_window: &mut Window,
		cx: &mut App,
	) -> Task<Result<CompletionResponse>> {
		self.sync(text);
		let cancel = self.completion.begin();
		let state = self.state.borrow();
		let servers: Vec<_> = state
			.servers
			.iter()
			.map(|attached| attached.server.clone())
			.collect();
		let language = state
			.language
			.map(|language| language.id)
			.unwrap_or_default();
		let snippets: Vec<Snippet> = state
			.snippets
			.iter()
			.filter(|snippet| {
				snippet.languages.is_empty() || snippet.languages.iter().any(|id| id == language)
			})
			.cloned()
			.collect();
		let uri = state
			.location
			.as_ref()
			.and_then(|location| lsp::to_uri(location).ok());
		drop(state);
		let text = Arc::<str>::from(text.to_string().as_str());
		let version = self.version.clone();
		let requested = version.get();
		let work = runtime::spawn(async move {
			let index = LineIndex::new(&text);
			let word = word_before(&text, offset);
			let word_range = (
				index.position(word.start, Encoding::Utf32),
				index.position(word.end, Encoding::Utf32),
			);
			let typed = text[word.clone()].to_lowercase();
			let mut items = Vec::new();
			if let Some(uri) = uri {
				for server in servers {
					let Some(client) = server.ready().await else {
						continue;
					};
					if client.capabilities().completion_provider.is_none() {
						continue;
					}
					let encoding = client.encoding();
					let params = lsp_types::CompletionParams {
						text_document_position: lsp_types::TextDocumentPositionParams {
							text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
							position: index.position(offset, encoding),
						},
						work_done_progress_params: Default::default(),
						partial_result_params: Default::default(),
						context: Some(trigger.clone()),
					};
					let answer = client
						.request::<lsp_types::request::Completion>(params, Some(&cancel))
						.await;
					let list = match answer {
						Ok(Some(CompletionResponse::Array(items))) => items,
						Ok(Some(CompletionResponse::List(list))) => list.items,
						Ok(None) => Vec::new(),
						Err(err) => {
							log::debug!("{}: completion failed: {err}", client.name());
							Vec::new()
						}
					};
					items.extend(
						list.into_iter()
							.map(|item| normalize_item(item, &index, encoding, word_range)),
					);
				}
			}
			if !typed.is_empty() {
				for snippet in snippets {
					if snippet.prefix.to_lowercase().starts_with(&typed) {
						let item = CompletionItem {
							label: snippet.prefix.clone(),
							kind: Some(lsp_types::CompletionItemKind::SNIPPET),
							detail: Some(snippet.description.clone()),
							insert_text: Some(snippet.body.clone()),
							insert_text_format: Some(lsp_types::InsertTextFormat::SNIPPET),
							..Default::default()
						};
						items.push(normalize_item(item, &index, Encoding::Utf32, word_range));
					}
				}
			}
			if cancel.is_cancelled() || version.get() != requested {
				return Ok(CompletionResponse::Array(Vec::new()));
			}
			Ok(CompletionResponse::Array(items))
		});
		cx.background_spawn(work)
	}

	fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
		if !self.has_tools() || new_text.is_empty() {
			return false;
		}
		if self
			.trigger_characters()
			.iter()
			.any(|trigger| new_text.ends_with(trigger.as_str()))
		{
			return true;
		}
		new_text
			.chars()
			.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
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

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn snippets_expand_to_their_default_text() {
		assert_eq!(
			expand_snippet("const [${1:value}, set${2:Value}] = useState(${3});$0"),
			"const [value, setValue] = useState();"
		);
		assert_eq!(
			expand_snippet("a ${1|x,y|} \\$5 ${2:outer ${3:inner}}"),
			"a x $5 outer inner"
		);
		assert_eq!(expand_snippet("ğüş($1)"), "ğüş()");
	}
}
