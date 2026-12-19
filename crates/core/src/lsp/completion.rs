//! A language server as a [`CompletionSource`].
use std::sync::Arc;

use lsp_types::{CompletionResponse, CompletionTextEdit, Documentation};

use super::{Encoding, LineIndex, Server, to_uri};
use crate::completion::{CancelToken, CompletionItem, CompletionRequest, CompletionSource};
use crate::fs::BoxFuture;

/// Menu items from one language server. Items come back with byte ranges
/// in the request's text, so the caller needs no protocol knowledge.
pub struct LspCompletion {
	server: Arc<Server>,
}

impl LspCompletion {
	pub fn new(server: Arc<Server>) -> Self {
		Self { server }
	}
}

impl CompletionSource for LspCompletion {
	fn name(&self) -> &str {
		&self.server.key().name
	}

	fn complete(
		&self,
		request: CompletionRequest,
		cancel: CancelToken,
	) -> BoxFuture<Vec<CompletionItem>> {
		let server = self.server.clone();
		Box::pin(async move {
			let Some(location) = request.location.as_ref() else {
				return Ok(Vec::new());
			};
			let Some(client) = server.ready().await else {
				return Ok(Vec::new());
			};
			let Some(provider) = client.capabilities().completion_provider.clone() else {
				return Ok(Vec::new());
			};
			let encoding = client.encoding();
			let index = LineIndex::new(&request.text);
			let triggers = provider.trigger_characters.unwrap_or_default();
			let context = match &request.trigger {
				Some(character) if triggers.contains(character) => lsp_types::CompletionContext {
					trigger_kind: lsp_types::CompletionTriggerKind::TRIGGER_CHARACTER,
					trigger_character: Some(character.clone()),
				},
				_ => lsp_types::CompletionContext {
					trigger_kind: lsp_types::CompletionTriggerKind::INVOKED,
					trigger_character: None,
				},
			};
			let params = lsp_types::CompletionParams {
				text_document_position: lsp_types::TextDocumentPositionParams {
					text_document: lsp_types::TextDocumentIdentifier {
						uri: to_uri(location)?,
					},
					position: index.position(request.offset, encoding),
				},
				work_done_progress_params: Default::default(),
				partial_result_params: Default::default(),
				context: Some(context),
			};
			let items = match client
				.request::<lsp_types::request::Completion>(params, Some(&cancel))
				.await?
			{
				Some(CompletionResponse::Array(items)) => items,
				Some(CompletionResponse::List(list)) => list.items,
				None => Vec::new(),
			};
			Ok(items
				.into_iter()
				.map(|item| convert(item, &index, encoding))
				.collect())
		})
	}

	fn trigger_characters(&self, _language: &str) -> Vec<String> {
		self.server
			.client()
			.and_then(|client| client.capabilities().completion_provider.clone())
			.and_then(|provider| provider.trigger_characters)
			.unwrap_or_default()
	}
}

/// A protocol item as ours: positions become byte offsets in the text.
pub fn convert(
	item: lsp_types::CompletionItem,
	index: &LineIndex,
	encoding: Encoding,
) -> CompletionItem {
	let is_snippet = item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET);
	let range = |range: lsp_types::Range| {
		index.offset(range.start, encoding)..index.offset(range.end, encoding)
	};
	let (replace, text) = match item.text_edit {
		Some(CompletionTextEdit::Edit(edit)) => (Some(range(edit.range)), edit.new_text),
		Some(CompletionTextEdit::InsertAndReplace(edit)) => {
			(Some(range(edit.replace)), edit.new_text)
		}
		None => (None, item.insert_text.unwrap_or_else(|| item.label.clone())),
	};
	let documentation = item.documentation.map(|documentation| match documentation {
		Documentation::String(text) => text,
		Documentation::MarkupContent(content) => content.value,
	});
	let kind = item
		.kind
		.and_then(|kind| serde_json::to_value(kind).ok())
		.and_then(|value| value.as_u64())
		.map(|kind| kind as u32);
	CompletionItem {
		label: item.label,
		insert_text: Some(text),
		replace,
		detail: item.detail,
		documentation,
		kind,
		is_snippet,
		sort_text: item.sort_text,
		filter_text: item.filter_text,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn items_get_byte_ranges() {
		let text = "let ğü = fo";
		let index = LineIndex::new(text);
		let item = lsp_types::CompletionItem {
			label: "foo".into(),
			text_edit: Some(CompletionTextEdit::Edit(lsp_types::TextEdit {
				// UTF-16 columns 9..11 are the bytes of "fo".
				range: lsp_types::Range::new(
					lsp_types::Position::new(0, 9),
					lsp_types::Position::new(0, 11),
				),
				new_text: "foo(${1:x})".into(),
			})),
			insert_text_format: Some(lsp_types::InsertTextFormat::SNIPPET),
			kind: Some(lsp_types::CompletionItemKind::FUNCTION),
			..Default::default()
		};
		let item = convert(item, &index, Encoding::Utf16);
		assert_eq!(item.replace, Some(11..13));
		assert_eq!(&text[11..13], "fo");
		assert_eq!(item.insert_text.as_deref(), Some("foo(${1:x})"));
		assert!(item.is_snippet);
		assert_eq!(item.kind, Some(3));
	}

	#[test]
	fn items_without_an_edit_replace_the_typed_word() {
		let index = LineIndex::new("x");
		let item = convert(
			lsp_types::CompletionItem {
				label: "value".into(),
				..Default::default()
			},
			&index,
			Encoding::Utf16,
		);
		assert_eq!(item.replace, None);
		assert_eq!(item.insert_text.as_deref(), Some("value"));
	}
}
