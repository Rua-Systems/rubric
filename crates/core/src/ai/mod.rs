//! AI completion: ghost text from an HTTP endpoint the user configures.
//!
//! Off unless `[ai] enabled = true`. The API key is read from the
//! environment variable the config names and is never written anywhere.
//! Only a window around the cursor is sent, and never from files the
//! [`policy`] keeps back.
pub mod adapter;
pub mod context;
pub mod endpoint;
pub mod policy;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use parking_lot::Mutex;
use reqwest::Url;
use zeroize::Zeroizing;

pub use adapter::{Adapter, FimRequest, PromptSuffix};
pub use policy::Policy;

use crate::completion::{CancelToken, CompletionRequest, CompletionSource};
use crate::config::AiConfig;
use crate::fs::BoxFuture;

/// Largest response body read, in bytes.
const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// Where the last request left things, for the status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiStatus {
	Ready,
	/// The last request failed; the message is safe to show.
	Failed(String),
}

/// The AI completion source. Cloning shares it.
#[derive(Clone)]
pub struct AiCompletion(Arc<Inner>);

struct Inner {
	endpoint: Url,
	model: String,
	key: Option<Zeroizing<String>>,
	/// The key's variable is named but not set: nothing is sent.
	missing_key: Option<String>,
	adapter: Box<dyn Adapter>,
	max_before: usize,
	max_after: usize,
	max_tokens: u32,
	debounce: Duration,
	http: reqwest::Client,
	status: Mutex<AiStatus>,
}

impl AiCompletion {
	/// The source for `config`, or `None` when AI completion is off.
	/// `env` looks up environment variables (tests pass their own).
	pub fn from_config(
		config: &AiConfig,
		env: impl Fn(&str) -> Option<String>,
	) -> Result<Option<Self>> {
		if !config.enabled {
			return Ok(None);
		}
		let endpoint = endpoint::check(&config.endpoint)?;
		let adapter = adapter::for_format(&config.format)
			.ok_or_else(|| anyhow!("ai.format {:?} is not supported", config.format))?;
		let (key, missing_key) = if config.api_key_env.trim().is_empty() {
			(None, None)
		} else {
			match env(config.api_key_env.trim()) {
				Some(key) if !key.trim().is_empty() => {
					(Some(Zeroizing::new(key.trim().to_string())), None)
				}
				_ => (None, Some(config.api_key_env.trim().to_string())),
			}
		};
		let timeout = Duration::from_millis(config.timeout_ms.max(100));
		let http = reqwest::Client::builder()
			.timeout(timeout)
			.connect_timeout(timeout)
			// A redirect could lead to plain HTTP or another host.
			.redirect(reqwest::redirect::Policy::none())
			.user_agent(concat!("rubric/", env!("CARGO_PKG_VERSION")))
			.build()?;
		let status = match &missing_key {
			Some(name) => AiStatus::Failed(format!("the environment variable {name} is not set")),
			None => AiStatus::Ready,
		};
		Ok(Some(Self(Arc::new(Inner {
			endpoint,
			model: config.model.clone(),
			key,
			missing_key,
			adapter,
			max_before: config.max_prefix_chars,
			max_after: config.max_suffix_chars,
			max_tokens: config.max_tokens.max(1),
			debounce: Duration::from_millis(config.debounce_ms),
			http,
			status: Mutex::new(status),
		}))))
	}

	pub fn debounce(&self) -> Duration {
		self.0.debounce
	}

	pub fn status(&self) -> AiStatus {
		self.0.status.lock().clone()
	}

	/// The endpoint without its query, for messages.
	pub fn endpoint(&self) -> String {
		endpoint::display(&self.0.endpoint)
	}

	/// Asks for the text between `prefix` and `suffix`.
	pub async fn fill(&self, prefix: &str, suffix: &str) -> Result<Option<String>> {
		let inner = &self.0;
		if let Some(name) = &inner.missing_key {
			bail!("the environment variable {name} is not set");
		}
		let body = inner.adapter.body(&FimRequest {
			model: &inner.model,
			prompt: prefix,
			suffix,
			max_tokens: inner.max_tokens,
		});
		let mut request = inner
			.http
			.post(inner.endpoint.clone())
			.header(reqwest::header::CONTENT_TYPE, "application/json")
			.body(serde_json::to_vec(&body)?);
		if let Some(key) = &inner.key {
			let mut value =
				reqwest::header::HeaderValue::from_str(&format!("Bearer {}", key.as_str()))
					.map_err(|_| anyhow!("the API key contains characters a header cannot hold"))?;
			value.set_sensitive(true);
			request = request.header(reqwest::header::AUTHORIZATION, value);
		}
		let mut response = request.send().await.map_err(describe)?;
		let status = response.status();
		let mut bytes = Vec::new();
		while let Some(chunk) = response.chunk().await.map_err(describe)? {
			if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
				bail!("the response is larger than {} bytes", MAX_RESPONSE_BYTES);
			}
			bytes.extend_from_slice(&chunk);
		}
		if !status.is_success() {
			let text = String::from_utf8_lossy(&bytes);
			let first = text.lines().next().unwrap_or_default();
			let first: String = first.chars().take(160).collect();
			bail!(
				"the endpoint answered {status}{}{first}",
				if first.is_empty() { "" } else { ": " }
			);
		}
		let value: serde_json::Value = serde_json::from_slice(&bytes)
			.map_err(|_| anyhow!("the response is not valid JSON"))?;
		let text = inner.adapter.parse(&value)?;
		Ok(context::clean(&text, suffix))
	}

	fn record(&self, result: &Result<Option<String>>) {
		let status = match result {
			Ok(_) => AiStatus::Ready,
			Err(err) => AiStatus::Failed(format!("{err:#}")),
		};
		*self.0.status.lock() = status;
	}
}

/// A transport error without the URL's query or any header.
fn describe(err: reqwest::Error) -> anyhow::Error {
	let kind = if err.is_timeout() {
		"the request timed out"
	} else if err.is_connect() {
		"cannot connect to the endpoint"
	} else if err.is_body() || err.is_decode() {
		"the response could not be read"
	} else {
		"the request failed"
	};
	anyhow!("{kind}")
}

impl CompletionSource for AiCompletion {
	fn name(&self) -> &str {
		"ai"
	}

	fn inline(&self, request: CompletionRequest, cancel: CancelToken) -> BoxFuture<Option<String>> {
		let this = self.clone();
		Box::pin(async move {
			if policy::contains_secret(&request.text) {
				return Ok(None);
			}
			let (prefix, suffix) = context::window(
				&request.text,
				request.offset,
				this.0.max_before,
				this.0.max_after,
			);
			if prefix.trim().is_empty() && suffix.trim().is_empty() {
				return Ok(None);
			}
			let Some(result) = cancel.run(this.fill(prefix, suffix)).await else {
				return Ok(None);
			};
			this.record(&result);
			if let Err(err) = &result {
				log::debug!("ai completion: {err:#}");
			}
			result
		})
	}
}
