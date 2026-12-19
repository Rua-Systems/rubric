//! The base protocol: JSON messages with a `Content-Length` header.
use serde_json::Value;
use tokio::io::{
	AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
};

/// Messages larger than this are refused.
const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// Reads one message. `None` at the end of the stream.
pub async fn read_message<R: AsyncBufRead + Unpin>(
	reader: &mut R,
) -> anyhow::Result<Option<Value>> {
	let mut length = None;
	let mut line = String::new();
	loop {
		line.clear();
		if reader.read_line(&mut line).await? == 0 {
			return Ok(None);
		}
		let header = line.trim_end_matches(['\r', '\n']);
		if header.is_empty() {
			if length.is_some() {
				break;
			}
			// Tolerate blank lines between messages.
			continue;
		}
		if let Some((name, value)) = header.split_once(':')
			&& name.trim().eq_ignore_ascii_case("content-length")
		{
			length = Some(value.trim().parse::<usize>()?);
		}
	}
	let length = length.unwrap_or(0);
	anyhow::ensure!(
		length <= MAX_MESSAGE,
		"a message of {length} bytes is too large"
	);
	let mut body = vec![0; length];
	reader.read_exact(&mut body).await?;
	Ok(Some(serde_json::from_slice(&body)?))
}

pub async fn write_message<W: AsyncWrite + Unpin>(
	writer: &mut W,
	message: &Value,
) -> anyhow::Result<()> {
	let body = serde_json::to_vec(message)?;
	let header = format!("Content-Length: {}\r\n\r\n", body.len());
	writer.write_all(header.as_bytes()).await?;
	writer.write_all(&body).await?;
	writer.flush().await?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn messages_round_trip() {
		crate::runtime::handle().block_on(async {
			let mut buffer = Vec::new();
			let message = serde_json::json!({"jsonrpc": "2.0", "method": "çalış", "params": [1]});
			write_message(&mut buffer, &message).await.unwrap();
			write_message(&mut buffer, &message).await.unwrap();
			let mut reader = tokio::io::BufReader::new(&buffer[..]);
			assert_eq!(
				read_message(&mut reader).await.unwrap(),
				Some(message.clone())
			);
			assert_eq!(read_message(&mut reader).await.unwrap(), Some(message));
			assert_eq!(read_message(&mut reader).await.unwrap(), None);
		});
	}
}
