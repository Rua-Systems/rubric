//! A local HTTP server that plays a completion endpoint, for tests.
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use crate::runtime;

/// One request the server received.
#[derive(Clone, Debug)]
pub struct Received {
	pub path: String,
	/// Header names lowercased.
	pub headers: Vec<(String, String)>,
	pub body: serde_json::Value,
}

impl Received {
	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers
			.iter()
			.find(|(key, _)| key == name)
			.map(|(_, value)| value.as_str())
	}
}

/// What the server answers.
#[derive(Clone, Debug)]
pub struct Reply {
	pub status: u16,
	pub body: String,
	pub delay: Duration,
}

impl Reply {
	pub fn json(value: serde_json::Value) -> Self {
		Self {
			status: 200,
			body: value.to_string(),
			delay: Duration::ZERO,
		}
	}

	/// An OpenAI style completion answer.
	pub fn text(text: &str) -> Self {
		Self::json(serde_json::json!({"choices": [{"text": text}]}))
	}

	pub fn status(status: u16, body: &str) -> Self {
		Self {
			status,
			body: body.into(),
			delay: Duration::ZERO,
		}
	}

	pub fn after(mut self, delay: Duration) -> Self {
		self.delay = delay;
		self
	}
}

type Respond = dyn Fn(&Received) -> Reply + Send + Sync;

pub struct MockServer {
	url: String,
	received: Arc<Mutex<Vec<Received>>>,
	respond: Arc<Mutex<Arc<Respond>>>,
	task: tokio::task::JoinHandle<()>,
}

impl MockServer {
	/// Starts on a free port of 127.0.0.1, answering with `reply`.
	pub fn start(reply: Reply) -> Self {
		let received = Arc::new(Mutex::new(Vec::new()));
		let respond: Arc<Mutex<Arc<Respond>>> =
			Arc::new(Mutex::new(Arc::new(move |_: &Received| reply.clone())));
		let listener = runtime::handle()
			.block_on(TcpListener::bind("127.0.0.1:0"))
			.expect("bind the mock server");
		let port = listener.local_addr().unwrap().port();
		let task = runtime::handle().spawn({
			let received = received.clone();
			let respond = respond.clone();
			async move {
				while let Ok((stream, _)) = listener.accept().await {
					let received = received.clone();
					let respond = respond.lock().clone();
					tokio::spawn(async move {
						let _ = serve(stream, received, respond).await;
					});
				}
			}
		});
		Self {
			url: format!("http://127.0.0.1:{port}/v1/completions"),
			received,
			respond,
			task,
		}
	}

	pub fn url(&self) -> &str {
		&self.url
	}

	/// Changes the answer for later requests.
	pub fn reply_with(&self, respond: impl Fn(&Received) -> Reply + Send + Sync + 'static) {
		*self.respond.lock() = Arc::new(respond);
	}

	pub fn received(&self) -> Vec<Received> {
		self.received.lock().clone()
	}
}

impl Drop for MockServer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

async fn serve(
	mut stream: tokio::net::TcpStream,
	received: Arc<Mutex<Vec<Received>>>,
	respond: Arc<Respond>,
) -> anyhow::Result<()> {
	let mut data = Vec::new();
	let mut buffer = [0u8; 4096];
	let header_end = loop {
		let read = stream.read(&mut buffer).await?;
		if read == 0 {
			return Ok(());
		}
		data.extend_from_slice(&buffer[..read]);
		if let Some(index) = data.windows(4).position(|window| window == b"\r\n\r\n") {
			break index + 4;
		}
	};
	let head = String::from_utf8_lossy(&data[..header_end]).into_owned();
	let mut lines = head.lines();
	let path = lines
		.next()
		.and_then(|line| line.split(' ').nth(1))
		.unwrap_or_default()
		.to_string();
	let headers: Vec<(String, String)> = lines
		.filter_map(|line| line.split_once(':'))
		.map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_string()))
		.collect();
	let length: usize = headers
		.iter()
		.find(|(key, _)| key == "content-length")
		.and_then(|(_, value)| value.parse().ok())
		.unwrap_or(0);
	while data.len() < header_end + length {
		let read = stream.read(&mut buffer).await?;
		if read == 0 {
			break;
		}
		data.extend_from_slice(&buffer[..read]);
	}
	let body = serde_json::from_slice(&data[header_end..]).unwrap_or(serde_json::Value::Null);
	let request = Received {
		path,
		headers,
		body,
	};
	let reply = respond(&request);
	received.lock().push(request);
	tokio::time::sleep(reply.delay).await;
	let response = format!(
		"HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
		reply.status,
		reply.body.len(),
		reply.body
	);
	stream.write_all(response.as_bytes()).await?;
	stream.shutdown().await?;
	Ok(())
}
