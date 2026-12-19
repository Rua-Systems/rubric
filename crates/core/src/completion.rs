//! The completion provider interface. Language servers and AI completion
//! both implement [`CompletionSource`]; the editor never knows where a
//! suggestion came from.
//!
//! Every request carries the buffer version it was made for. Requests are
//! cancellable, and a result for an outdated version is dropped.
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::fs::BoxFuture;
use crate::location::Location;

/// A snapshot of the buffer a request is about.
#[derive(Clone, Debug)]
pub struct CompletionRequest {
	pub location: Option<Location>,
	pub language: String,
	/// The buffer version the text belongs to.
	pub version: u64,
	pub text: Arc<str>,
	/// Byte offset of the cursor in `text`.
	pub offset: usize,
	/// The character that triggered the request, if any.
	pub trigger: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
	pub label: String,
	/// Inserted text; the label when `None`.
	pub insert_text: Option<String>,
	/// Byte range of `text` the insertion replaces; the word before the
	/// cursor when `None`.
	pub replace: Option<Range<usize>>,
	pub detail: Option<String>,
	pub documentation: Option<String>,
	/// LSP `CompletionItemKind` number, when known.
	pub kind: Option<u32>,
	/// The insert text is an LSP snippet.
	pub is_snippet: bool,
	pub sort_text: Option<String>,
	pub filter_text: Option<String>,
}

impl CompletionItem {
	pub fn new(label: impl Into<String>) -> Self {
		Self {
			label: label.into(),
			insert_text: None,
			replace: None,
			detail: None,
			documentation: None,
			kind: None,
			is_snippet: false,
			sort_text: None,
			filter_text: None,
		}
	}
}

/// A source of suggestions. Both methods return quickly with a future that
/// runs on the shared runtime.
pub trait CompletionSource: Send + Sync {
	/// A short name for logs and the status bar.
	fn name(&self) -> &str;

	/// Items for the completion menu. Empty by default.
	fn complete(
		&self,
		request: CompletionRequest,
		cancel: CancelToken,
	) -> BoxFuture<Vec<CompletionItem>> {
		let _ = (request, cancel);
		Box::pin(async { Ok(Vec::new()) })
	}

	/// Ghost text to insert at the cursor. `None` by default.
	fn inline(&self, request: CompletionRequest, cancel: CancelToken) -> BoxFuture<Option<String>> {
		let _ = (request, cancel);
		Box::pin(async { Ok(None) })
	}

	/// Characters after which the menu opens by itself.
	fn trigger_characters(&self, language: &str) -> Vec<String> {
		let _ = language;
		Vec::new()
	}
}

/// Cancels one request. Cloning shares the token.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
	cancelled: AtomicBool,
	notify: Notify,
}

impl CancelToken {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn cancel(&self) {
		self.0.cancelled.store(true, Ordering::SeqCst);
		self.0.notify.notify_waiters();
	}

	pub fn is_cancelled(&self) -> bool {
		self.0.cancelled.load(Ordering::SeqCst)
	}

	/// Completes when the token is cancelled.
	pub async fn cancelled(&self) {
		loop {
			let notified = self.0.notify.notified();
			if self.is_cancelled() {
				return;
			}
			notified.await;
		}
	}

	/// Runs `future` until it finishes or the token is cancelled.
	pub async fn run<T>(&self, future: impl Future<Output = T>) -> Option<T> {
		tokio::select! {
			biased;
			_ = self.cancelled() => None,
			value = future => Some(value),
		}
	}
}

impl std::fmt::Debug for CancelToken {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_tuple("CancelToken")
			.field(&self.is_cancelled())
			.finish()
	}
}

/// The version counter of one buffer. Every edit bumps it.
#[derive(Clone, Debug, Default)]
pub struct BufferVersion(Arc<AtomicU64>);

impl BufferVersion {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn get(&self) -> u64 {
		self.0.load(Ordering::SeqCst)
	}

	/// Records an edit and returns the new version.
	pub fn bump(&self) -> u64 {
		self.0.fetch_add(1, Ordering::SeqCst) + 1
	}
}

/// Why a request produced nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
	Cancelled,
	/// The buffer changed while the request ran.
	Outdated,
}

/// One kind of request for one buffer: starting a new request cancels the
/// one before it.
#[derive(Default)]
pub struct RequestSlot {
	current: Mutex<Option<CancelToken>>,
}

impl RequestSlot {
	pub fn new() -> Self {
		Self::default()
	}

	/// Cancels the previous request and returns the token of a new one.
	pub fn begin(&self) -> CancelToken {
		let token = CancelToken::new();
		if let Some(previous) = self.current.lock().replace(token.clone()) {
			previous.cancel();
		}
		token
	}

	/// Cancels the running request, if any.
	pub fn cancel(&self) {
		if let Some(previous) = self.current.lock().take() {
			previous.cancel();
		}
	}
}

/// Awaits a source's answer and drops it if it was cancelled or the buffer
/// moved past `requested_version` meanwhile.
pub async fn settle<T>(
	answer: BoxFuture<T>,
	cancel: &CancelToken,
	version: &BufferVersion,
	requested_version: u64,
) -> Result<anyhow::Result<T>, Dropped> {
	let Some(result) = cancel.run(answer).await else {
		return Err(Dropped::Cancelled);
	};
	if cancel.is_cancelled() {
		return Err(Dropped::Cancelled);
	}
	if version.get() != requested_version {
		return Err(Dropped::Outdated);
	}
	Ok(result)
}

/// The word (letters, digits, `_` and `$`) that ends at `offset`.
pub fn word_before(text: &str, offset: usize) -> Range<usize> {
	let offset = text.floor_char_boundary(offset.min(text.len()));
	let start = text[..offset]
		.char_indices()
		.rev()
		.take_while(|(_, c)| c.is_alphanumeric() || *c == '_' || *c == '$')
		.last()
		.map(|(index, _)| index)
		.unwrap_or(offset);
	start..offset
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

/// A profile's snippets as a source: they show up in the menu when the
/// typed word starts their prefix.
pub struct SnippetSource {
	snippets: Vec<crate::profile::Snippet>,
}

impl SnippetSource {
	pub fn new(snippets: Vec<crate::profile::Snippet>) -> Self {
		Self { snippets }
	}

	pub fn is_empty(&self) -> bool {
		self.snippets.is_empty()
	}
}

/// `CompletionItemKind::SNIPPET` in the protocol.
const SNIPPET_KIND: u32 = 15;

impl CompletionSource for SnippetSource {
	fn name(&self) -> &str {
		"snippets"
	}

	fn complete(
		&self,
		request: CompletionRequest,
		_: CancelToken,
	) -> BoxFuture<Vec<CompletionItem>> {
		let word = word_before(&request.text, request.offset);
		let typed = request.text[word].to_lowercase();
		let items = if typed.is_empty() {
			Vec::new()
		} else {
			self.snippets
				.iter()
				.filter(|snippet| {
					(snippet.languages.is_empty() || snippet.languages.contains(&request.language))
						&& snippet.prefix.to_lowercase().starts_with(&typed)
				})
				.map(|snippet| CompletionItem {
					insert_text: Some(snippet.body.clone()),
					detail: Some(snippet.description.clone()),
					kind: Some(SNIPPET_KIND),
					is_snippet: true,
					..CompletionItem::new(snippet.prefix.clone())
				})
				.collect()
		};
		Box::pin(async move { Ok(items) })
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::runtime;

	struct Slow(Duration);

	impl CompletionSource for Slow {
		fn name(&self) -> &str {
			"slow"
		}

		fn complete(
			&self,
			request: CompletionRequest,
			_: CancelToken,
		) -> BoxFuture<Vec<CompletionItem>> {
			let delay = self.0;
			Box::pin(async move {
				tokio::time::sleep(delay).await;
				Ok(vec![CompletionItem::new(format!("v{}", request.version))])
			})
		}
	}

	fn request(version: u64) -> CompletionRequest {
		CompletionRequest {
			location: None,
			language: "rust".into(),
			version,
			text: Arc::from("fn"),
			offset: 2,
			trigger: None,
		}
	}

	#[test]
	fn results_for_the_current_version_arrive() {
		runtime::handle().block_on(async {
			let source = Slow(Duration::from_millis(5));
			let version = BufferVersion::new();
			let slot = RequestSlot::new();
			let token = slot.begin();
			let v = version.get();
			let items = settle(
				source.complete(request(v), token.clone()),
				&token,
				&version,
				v,
			)
			.await
			.unwrap()
			.unwrap();
			assert_eq!(items[0].label, "v0");
		});
	}

	#[test]
	fn outdated_results_are_dropped() {
		runtime::handle().block_on(async {
			let source = Slow(Duration::from_millis(30));
			let version = BufferVersion::new();
			let token = CancelToken::new();
			let v = version.get();
			let answer = source.complete(request(v), token.clone());
			let edit = {
				let version = version.clone();
				async move {
					tokio::time::sleep(Duration::from_millis(5)).await;
					version.bump();
				}
			};
			let (result, ()) = tokio::join!(settle(answer, &token, &version, v), edit);
			assert_eq!(result.err(), Some(Dropped::Outdated));
		});
	}

	#[test]
	fn a_new_request_cancels_the_previous_one() {
		runtime::handle().block_on(async {
			let source = Slow(Duration::from_secs(10));
			let version = BufferVersion::new();
			let slot = RequestSlot::new();
			let first = slot.begin();
			let answer = source.complete(request(0), first.clone());
			let started = std::time::Instant::now();
			let next = async {
				tokio::time::sleep(Duration::from_millis(5)).await;
				slot.begin();
			};
			let (result, ()) = tokio::join!(settle(answer, &first, &version, 0), next);
			assert_eq!(result.err(), Some(Dropped::Cancelled));
			assert!(started.elapsed() < Duration::from_secs(2));
		});
	}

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

	#[test]
	fn snippets_match_the_typed_prefix_and_language() {
		let source = SnippetSource::new(vec![crate::profile::Snippet {
			prefix: "useState".into(),
			description: "State hook".into(),
			languages: vec!["tsx".into()],
			body: "const [${1:v}] = useState();".into(),
		}]);
		let mut request = request(0);
		request.language = "tsx".into();
		request.text = Arc::from("x = useS");
		request.offset = 8;
		let items = runtime::handle()
			.block_on(source.complete(request.clone(), CancelToken::new()))
			.unwrap();
		assert_eq!(items.len(), 1);
		assert!(items[0].is_snippet);
		request.language = "rust".into();
		let items = runtime::handle()
			.block_on(source.complete(request, CancelToken::new()))
			.unwrap();
		assert!(items.is_empty());
	}

	#[test]
	fn word_before_the_cursor() {
		assert_eq!(word_before("let çay_1", 10), 4..10);
		assert_eq!(word_before("a.b", 2), 2..2);
		assert_eq!(word_before("", 0), 0..0);
		assert_eq!(word_before("$el", 3), 0..3);
	}
}
