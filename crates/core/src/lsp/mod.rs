//! Language servers: the client, the servers by project, and the
//! conversions between our text positions and the protocol's.
pub mod client;
pub mod completion;
pub mod manager;
pub mod position;
pub mod transport;
pub mod uri;

pub use client::{LspClient, RequestError, ServerMessage};
pub use completion::LspCompletion;
pub use manager::{
	LspManager, ManagerEvent, RestartPolicy, Server, ServerKey, ServerSpec, ServerStatus,
};
pub use position::{Encoding, LineIndex};
pub use uri::{from_uri, same_file, to_uri};

/// The `languageId` a server expects for a file of `language` (an id from
/// [`crate::language`]) named `file_name`.
pub fn language_id(language: &str, file_name: &str) -> String {
	let lower = file_name.to_ascii_lowercase();
	match language {
		"tsx" => "typescriptreact".into(),
		"javascript" if lower.ends_with(".jsx") => "javascriptreact".into(),
		"bash" => "shellscript".into(),
		other => other.into(),
	}
}
