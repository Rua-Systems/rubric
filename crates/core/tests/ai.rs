//! AI completion against a local mock endpoint: the request, the key,
//! slow answers, cancellation, errors and malformed output.
use std::sync::Arc;
use std::time::{Duration, Instant};

use rubric_core::ai::testing::{MockServer, Reply};
use rubric_core::ai::{AiCompletion, AiStatus};
use rubric_core::completion::{CancelToken, CompletionRequest, CompletionSource};
use rubric_core::config::AiConfig;
use rubric_core::runtime;
use serde_json::json;

const KEY: &str = "sk-test-not-a-real-key-123";

fn config(server: &MockServer) -> AiConfig {
	AiConfig {
		enabled: true,
		endpoint: server.url().to_string(),
		model: "coder-small".into(),
		api_key_env: "RUBRIC_TEST_AI_KEY".into(),
		max_prefix_chars: 40,
		max_suffix_chars: 20,
		max_tokens: 48,
		timeout_ms: 2_000,
		..AiConfig::default()
	}
}

fn source(config: &AiConfig) -> AiCompletion {
	AiCompletion::from_config(config, |name| {
		(name == "RUBRIC_TEST_AI_KEY").then(|| KEY.to_string())
	})
	.unwrap()
	.unwrap()
}

fn request(text: &str, cursor: &str) -> CompletionRequest {
	CompletionRequest {
		location: None,
		language: "typescript".into(),
		version: 1,
		text: Arc::from(text),
		offset: text.find(cursor).unwrap(),
		trigger: None,
	}
}

fn inline(source: &AiCompletion, request: CompletionRequest) -> anyhow::Result<Option<String>> {
	runtime::handle().block_on(source.inline(request, CancelToken::new()))
}

#[test]
fn off_by_default() {
	assert!(
		AiCompletion::from_config(&AiConfig::default(), |_| None)
			.unwrap()
			.is_none()
	);
}

#[test]
fn a_completion_round_trip_sends_a_window_and_the_key() {
	let server = MockServer::start(Reply::text("total + değer;\n"));
	let ai = source(&config(&server));
	let mut text = String::new();
	for line in 0..20 {
		text.push_str(&format!("const line{line} = {line};\n"));
	}
	text.push_str("function sum() {\n\treturn |\n}\n");
	for line in 0..20 {
		text.push_str(&format!("// after {line}\n"));
	}
	let text = text.replace('|', "");
	let cursor = text.find("return ").unwrap() + "return ".len();
	let mut request = request(&text, "return");
	request.offset = cursor;

	assert_eq!(
		inline(&ai, request).unwrap().as_deref(),
		Some("total + değer;")
	);
	let received = server.received();
	assert_eq!(received.len(), 1);
	let sent = &received[0];
	assert_eq!(sent.path, "/v1/completions");
	assert_eq!(
		sent.header("authorization"),
		Some(format!("Bearer {KEY}").as_str())
	);
	assert_eq!(sent.body["model"], json!("coder-small"));
	assert_eq!(sent.body["max_tokens"], json!(48));
	let prompt = sent.body["prompt"].as_str().unwrap();
	let suffix = sent.body["suffix"].as_str().unwrap();
	assert!(
		prompt.ends_with("function sum() {\n\treturn "),
		"{prompt:?}"
	);
	assert!(prompt.chars().count() <= 40, "{prompt:?}");
	assert!(!prompt.contains("line0 "), "only a window is sent");
	assert!(suffix.starts_with("\n}\n"), "{suffix:?}");
	assert!(suffix.chars().count() <= 20, "{suffix:?}");
	assert_eq!(ai.status(), AiStatus::Ready);
}

#[test]
fn no_key_header_without_a_key_variable() {
	let server = MockServer::start(Reply::json(json!({"response": "1"})));
	let mut config = config(&server);
	config.api_key_env.clear();
	let ai = AiCompletion::from_config(&config, |_| panic!("no variable is read"))
		.unwrap()
		.unwrap();
	assert_eq!(
		inline(&ai, request("let x = ", " = ")).unwrap().as_deref(),
		Some("1")
	);
	assert_eq!(server.received()[0].header("authorization"), None);
}

#[test]
fn a_key_a_header_cannot_hold_is_refused_without_showing_it() {
	let server = MockServer::start(Reply::text("x"));
	let ai = AiCompletion::from_config(&config(&server), |_| Some("anahtar-ğ".into()))
		.unwrap()
		.unwrap();
	let err = inline(&ai, request("let x = ", " = "))
		.unwrap_err()
		.to_string();
	assert!(err.contains("API key"), "{err}");
	assert!(!err.contains("anahtar"), "{err}");
	assert!(server.received().is_empty());
}

#[test]
fn a_missing_key_variable_sends_nothing() {
	let server = MockServer::start(Reply::text("x"));
	let ai = AiCompletion::from_config(&config(&server), |_| None)
		.unwrap()
		.unwrap();
	let err = inline(&ai, request("let x = ", " = ")).unwrap_err();
	assert!(err.to_string().contains("RUBRIC_TEST_AI_KEY"), "{err}");
	assert!(server.received().is_empty());
}

#[test]
fn errors_are_reported_without_the_key() {
	let server = MockServer::start(Reply::status(
		500,
		&format!("{{\"error\":\"boom\",\"echo\":\"{KEY}\"}}"),
	));
	let ai = source(&config(&server));
	let err = inline(&ai, request("let x = ", " = "))
		.unwrap_err()
		.to_string();
	assert!(err.contains("500"), "{err}");
	let AiStatus::Failed(status) = ai.status() else {
		panic!("the status shows the failure");
	};
	assert!(status.contains("500"));

	server.reply_with(|_| Reply::status(401, "unauthorized"));
	let err = inline(&ai, request("let x = ", " = "))
		.unwrap_err()
		.to_string();
	assert!(err.contains("401"), "{err}");
	assert!(!err.contains("Bearer"), "{err}");

	// A later success clears the status.
	server.reply_with(|_| Reply::text("2"));
	assert_eq!(
		inline(&ai, request("let x = ", " = ")).unwrap().as_deref(),
		Some("2")
	);
	assert_eq!(ai.status(), AiStatus::Ready);
}

#[test]
fn malformed_output_is_an_error_not_a_suggestion() {
	let server = MockServer::start(Reply::status(200, "this is not json"));
	let ai = source(&config(&server));
	assert!(inline(&ai, request("let x = ", " = ")).is_err());
	for body in [
		json!({"choices": []}),
		json!({"choices": [{"text": 7}]}),
		json!(["x"]),
	] {
		server.reply_with(move |_| Reply::json(body.clone()));
		assert!(inline(&ai, request("let x = ", " = ")).is_err());
	}
	// Whitespace only is no suggestion.
	server.reply_with(|_| Reply::text("   \n"));
	assert_eq!(inline(&ai, request("let x = ", " = ")).unwrap(), None);
}

#[test]
fn a_slow_endpoint_times_out() {
	let server = MockServer::start(Reply::text("late").after(Duration::from_secs(3)));
	let mut config = config(&server);
	config.timeout_ms = 300;
	let ai = source(&config);
	let started = Instant::now();
	let err = inline(&ai, request("let x = ", " = ")).unwrap_err();
	assert!(err.to_string().contains("timed out"), "{err}");
	assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn cancelling_drops_a_slow_request() {
	let server = MockServer::start(Reply::text("late").after(Duration::from_secs(5)));
	let ai = source(&config(&server));
	let cancel = CancelToken::new();
	let started = Instant::now();
	let result = runtime::handle().block_on(async {
		let answer = ai.inline(request("let x = ", " = "), cancel.clone());
		let stop = async {
			tokio::time::sleep(Duration::from_millis(100)).await;
			cancel.cancel();
		};
		let (result, ()) = tokio::join!(answer, stop);
		result
	});
	assert_eq!(result.unwrap(), None);
	assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn text_with_a_private_key_is_never_sent() {
	let server = MockServer::start(Reply::text("x"));
	let ai = source(&config(&server));
	let text = "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----\nlet x = ";
	assert_eq!(inline(&ai, request(text, " = ")).unwrap(), None);
	assert!(server.received().is_empty());
}

#[test]
fn plain_http_to_a_public_host_is_refused() {
	let config = AiConfig {
		enabled: true,
		endpoint: "http://example.com/v1/completions".into(),
		..AiConfig::default()
	};
	let err = AiCompletion::from_config(&config, |_| None).err().unwrap();
	assert!(err.to_string().contains("plain HTTP"), "{err}");
	let config = AiConfig {
		endpoint: "https://example.com/v1/completions".into(),
		..config
	};
	assert!(
		AiCompletion::from_config(&config, |_| None)
			.unwrap()
			.is_some()
	);
}
