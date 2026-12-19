//! One remote host: its single connection, its state and reconnects.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::bail;
use tokio::sync::{Mutex, watch};

use super::session::{self, KeyCache, Live};
use super::{HostSettings, Prompter, SshOptions};

/// The state shown in the status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
	Connecting,
	Connected,
	/// The connection dropped; another try starts after a wait.
	Reconnecting {
		attempt: u32,
		error: String,
	},
	/// Reconnecting stopped: the reason needs the user (for example a
	/// changed host key or a refused login).
	Failed(String),
	/// Closed by the user.
	Closed,
}

impl ConnectionState {
	pub fn label(&self) -> String {
		match self {
			ConnectionState::Connecting => "connecting".into(),
			ConnectionState::Connected => "connected".into(),
			ConnectionState::Reconnecting { attempt, .. } => {
				format!("reconnecting (try {attempt})")
			}
			ConnectionState::Failed(_) => "disconnected".into(),
			ConnectionState::Closed => "closed".into(),
		}
	}
}

/// A remote host with one shared connection. File operations, searches and
/// processes all borrow the live connection; when it drops, a background
/// task reconnects with backoff.
pub struct SshHost {
	settings: HostSettings,
	prompter: Arc<dyn Prompter>,
	options: SshOptions,
	keys: KeyCache,
	live: Mutex<Option<Arc<Live>>>,
	state: watch::Sender<ConnectionState>,
	reconnecting: AtomicBool,
	closed: AtomicBool,
	/// How many connections were made: 1 after the first, more after each
	/// reconnect.
	connections: AtomicU64,
}

/// Errors that a retry cannot fix.
fn is_permanent(error: &anyhow::Error) -> bool {
	let text = format!("{error:#}");
	text.contains("host key") || text.contains("did not accept") || text.contains("cancelled")
}

impl SshHost {
	/// Connects for the first time. Errors are returned, not retried.
	pub async fn connect(
		settings: HostSettings,
		prompter: Arc<dyn Prompter>,
		options: SshOptions,
	) -> anyhow::Result<Arc<Self>> {
		let (state, _) = watch::channel(ConnectionState::Connecting);
		let host = Arc::new(Self {
			settings,
			prompter,
			options,
			keys: Default::default(),
			live: Mutex::new(None),
			state,
			reconnecting: AtomicBool::new(false),
			closed: AtomicBool::new(false),
			connections: AtomicU64::new(0),
		});
		match session::connect(
			&host.settings,
			host.prompter.clone(),
			&host.options,
			&host.keys,
		)
		.await
		{
			Ok(live) => {
				host.install(live).await;
				Ok(host)
			}
			Err(err) => {
				host.state
					.send_replace(ConnectionState::Failed(format!("{err:#}")));
				Err(err)
			}
		}
	}

	pub fn settings(&self) -> &HostSettings {
		&self.settings
	}

	/// Follows the connection state.
	pub fn state(&self) -> watch::Receiver<ConnectionState> {
		self.state.subscribe()
	}

	pub fn current_state(&self) -> ConnectionState {
		self.state.borrow().clone()
	}

	/// How many times this host has connected. A quick reconnect can go
	/// from Connected to Connected without a visible state in between, so
	/// this tells that it happened.
	pub fn connections(&self) -> u64 {
		self.connections.load(Ordering::SeqCst)
	}

	async fn install(self: &Arc<Self>, live: Live) {
		let live = Arc::new(live);
		*self.live.lock().await = Some(live.clone());
		self.connections.fetch_add(1, Ordering::SeqCst);
		self.state.send_replace(ConnectionState::Connected);
		// Watch for the end of this connection.
		let weak = Arc::downgrade(self);
		let lost = live.lost.clone();
		crate::runtime::handle().spawn(async move {
			loop {
				let notified = lost.notified();
				if live.is_closed() {
					break;
				}
				// Keepalive failures end the connection; check now and then too.
				tokio::select! {
					_ = notified => {}
					_ = tokio::time::sleep(Duration::from_secs(2)) => {}
				}
				if live.is_closed() {
					break;
				}
			}
			drop(live);
			if let Some(host) = weak.upgrade() {
				host.start_reconnect();
			}
		});
	}

	/// The live connection. If it dropped, this starts reconnecting and fails
	/// at once, so no caller waits on the network for long.
	pub(crate) async fn live(self: &Arc<Self>) -> anyhow::Result<Arc<Live>> {
		if self.closed.load(Ordering::SeqCst) {
			bail!("The connection to {} is closed.", self.settings.label);
		}
		let live = self.live.lock().await.clone();
		match live {
			Some(live) if !live.is_closed() => Ok(live),
			_ => {
				self.start_reconnect();
				match self.current_state() {
					ConnectionState::Failed(reason) => {
						bail!("{} is disconnected: {reason}", self.settings.label)
					}
					_ => bail!(
						"The connection to {} was lost. Reconnecting.",
						self.settings.label
					),
				}
			}
		}
	}

	/// Marks the connection as lost after an operation failed on it.
	pub(crate) fn report_failure(self: &Arc<Self>, live: &Live) {
		if live.is_closed() {
			self.start_reconnect();
		}
	}

	fn start_reconnect(self: &Arc<Self>) {
		if self.closed.load(Ordering::SeqCst) || self.reconnecting.swap(true, Ordering::SeqCst) {
			return;
		}
		let host = self.clone();
		crate::runtime::handle().spawn(async move {
			host.reconnect_loop().await;
			host.reconnecting.store(false, Ordering::SeqCst);
		});
	}

	async fn reconnect_loop(self: &Arc<Self>) {
		let mut wait = self.options.backoff_start;
		let mut attempt = 0;
		*self.live.lock().await = None;
		loop {
			if self.closed.load(Ordering::SeqCst) {
				return;
			}
			attempt += 1;
			match session::connect(
				&self.settings,
				self.prompter.clone(),
				&self.options,
				&self.keys,
			)
			.await
			{
				Ok(live) => {
					log::info!("reconnected to {}", self.settings.label);
					self.install(live).await;
					return;
				}
				Err(err) if is_permanent(&err) => {
					log::warn!("not reconnecting to {}: {err:#}", self.settings.label);
					self.state
						.send_replace(ConnectionState::Failed(format!("{err:#}")));
					return;
				}
				Err(err) => {
					log::info!(
						"reconnect {attempt} to {} failed: {err:#}",
						self.settings.label
					);
					self.state.send_replace(ConnectionState::Reconnecting {
						attempt,
						error: format!("{err:#}"),
					});
				}
			}
			tokio::time::sleep(wait).await;
			wait = (wait * 2).min(self.options.backoff_max);
		}
	}

	/// Tries to connect again now, for a "Reconnect" command after a failure.
	pub fn reconnect_now(self: &Arc<Self>) {
		self.start_reconnect();
	}

	/// Closes the connection for good.
	pub async fn close(&self) {
		self.closed.store(true, Ordering::SeqCst);
		if let Some(live) = self.live.lock().await.take() {
			let _ = live
				.handle
				.disconnect(russh::Disconnect::ByApplication, "", "en")
				.await;
		}
		self.state.send_replace(ConnectionState::Closed);
	}
}
