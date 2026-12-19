//! Request formats. Each adapter turns a fill in the middle request into a
//! request body and finds the completion in the answer.
use anyhow::{Result, anyhow};
use serde_json::{Value, json};

/// What to complete: the text before and after the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FimRequest<'a> {
	pub model: &'a str,
	pub prompt: &'a str,
	pub suffix: &'a str,
	pub max_tokens: u32,
}

pub trait Adapter: Send + Sync {
	fn body(&self, request: &FimRequest<'_>) -> Value;

	/// The completion text in a response body.
	fn parse(&self, response: &Value) -> Result<String>;
}

/// The adapter for a format name from the config.
pub fn for_format(format: &str) -> Option<Box<dyn Adapter>> {
	match format {
		"fim" => Some(Box::new(PromptSuffix)),
		_ => None,
	}
}

/// `prompt` and `suffix` in a JSON body, as OpenAI compatible completion
/// endpoints, Ollama's `/api/generate` and Mistral's FIM endpoint accept.
pub struct PromptSuffix;

impl Adapter for PromptSuffix {
	fn body(&self, request: &FimRequest<'_>) -> Value {
		let mut body = json!({
			"prompt": request.prompt,
			"suffix": request.suffix,
			"max_tokens": request.max_tokens,
			"stream": false,
		});
		if !request.model.is_empty() {
			body["model"] = Value::from(request.model);
		}
		body
	}

	fn parse(&self, response: &Value) -> Result<String> {
		let choice = response.get("choices").and_then(|choices| choices.get(0));
		let text = choice
			.and_then(|choice| choice.get("text"))
			.or_else(|| {
				choice
					.and_then(|choice| choice.get("message"))
					.and_then(|message| message.get("content"))
			})
			// Ollama.
			.or_else(|| response.get("response"))
			// llama.cpp.
			.or_else(|| response.get("content"));
		match text {
			Some(Value::String(text)) => Ok(text.clone()),
			Some(_) => Err(anyhow!("the completion in the response is not text")),
			None => Err(anyhow!("the response has no completion text")),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_body_has_prompt_and_suffix() {
		let body = PromptSuffix.body(&FimRequest {
			model: "coder",
			prompt: "fn main() {",
			suffix: "}",
			max_tokens: 32,
		});
		assert_eq!(
			body,
			json!({"model": "coder", "prompt": "fn main() {", "suffix": "}", "max_tokens": 32, "stream": false})
		);
		let body = PromptSuffix.body(&FimRequest {
			model: "",
			prompt: "a",
			suffix: "b",
			max_tokens: 1,
		});
		assert!(body.get("model").is_none());
	}

	#[test]
	fn known_response_shapes_parse() {
		for response in [
			json!({"choices": [{"text": "x + 1"}]}),
			json!({"choices": [{"message": {"content": "x + 1"}}]}),
			json!({"response": "x + 1", "done": true}),
			json!({"content": "x + 1"}),
		] {
			assert_eq!(
				PromptSuffix.parse(&response).unwrap(),
				"x + 1",
				"{response}"
			);
		}
	}

	#[test]
	fn other_shapes_are_errors() {
		assert!(PromptSuffix.parse(&json!({"choices": []})).is_err());
		assert!(
			PromptSuffix
				.parse(&json!({"choices": [{"text": 5}]}))
				.is_err()
		);
		assert!(PromptSuffix.parse(&json!([1, 2])).is_err());
		assert!(PromptSuffix.parse(&json!({"error": "quota"})).is_err());
	}
}
