//! Remote folders: connecting to hosts and following their connection state.
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Window};
use rubric_core::fs::FileSystem;
use rubric_core::location::{Host, Location};
use rubric_core::runtime;
use rubric_core::ssh::{
	ConnectionState, HostSettings, SshConfig, SshFs, SshHost, SshOptions, SshPaths,
};

use super::Workspace;
use crate::picker::{Pick, Picker};
use crate::prompts;

/// A connected host.
pub(super) struct RemoteHost {
	pub host: Arc<SshHost>,
	pub fs: Arc<dyn FileSystem>,
	pub state: ConnectionState,
	/// `SshHost::connections` when last seen.
	pub connections: u64,
}

impl Workspace {
	pub(super) fn ssh_options(&self) -> SshOptions {
		SshOptions {
			keepalive: Duration::from_secs(self.config.ssh.keepalive_secs.max(1)),
			connect_timeout: Duration::from_secs(self.config.ssh.connect_timeout_secs.max(1)),
			..SshOptions::default()
		}
	}

	/// The connection state of a host, if it is connected or was.
	pub fn host_state(&self, label: &str) -> Option<ConnectionState> {
		self.remote.get(label).map(|remote| remote.state.clone())
	}

	/// "Connect to Host": pick an alias from `~/.ssh/config` or type one.
	pub(super) fn connect_to_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(paths) = SshPaths::detect() else {
			self.show_notice("No home folder: cannot read ~/.ssh/config.", true, cx);
			return;
		};
		let config = SshConfig::load(&paths);
		for problem in &config.problems {
			log::warn!("ssh config: {problem}");
		}
		let view = cx.entity().downgrade();
		let on_pick = move |pick: Pick, window: &mut Window, cx: &mut App| {
			if let Pick::Host(input) = pick {
				view.update(cx, |this, cx| this.connect_input(&input, window, cx))
					.ok();
			}
		};
		let aliases = config.aliases();
		let picker = cx.new(|cx| Picker::hosts(aliases, on_pick, window, cx));
		Self::open_picker(picker, window, cx);
	}

	/// Resolves what the user picked or typed, then connects.
	pub(super) fn connect_input(
		&mut self,
		input: &str,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(paths) = SshPaths::detect() else {
			return;
		};
		let config = SshConfig::load(&paths);
		match config.resolve(input, &paths) {
			Ok(settings) => self.connect(settings, None, window, cx),
			Err(message) => self.show_notice(message, true, cx),
		}
	}

	/// Connects to a host, then asks which folder to open (`folder` skips the
	/// question).
	pub fn connect(
		&mut self,
		settings: HostSettings,
		folder: Option<String>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let label = settings.label.clone();
		if let Some(remote) = self.remote.get(&label)
			&& remote.state == ConnectionState::Connected
		{
			self.ask_remote_folder(label, folder, window, cx);
			return;
		}
		if !settings.warnings.is_empty() {
			for warning in &settings.warnings {
				log::warn!("{label}: {warning}");
			}
			self.show_notice(
				format!("SSH config: {}", settings.warnings.join(" ")),
				true,
				cx,
			);
		} else {
			self.show_notice(format!("Connecting to {label}..."), false, cx);
		}
		self.connecting = Some(label.clone());
		cx.notify();
		let prompter = self.prompter.clone();
		let options = self.ssh_options();
		cx.spawn_in(window, async move |this, cx| {
			let result =
				runtime::spawn(async move { SshHost::connect(settings, prompter, options).await })
					.await;
			this.update_in(cx, |this, window, cx| {
				this.connecting = None;
				match result {
					Ok(host) => {
						this.show_notice(format!("Connected to {label}."), false, cx);
						this.add_remote(host, cx);
						this.ask_remote_folder(label, folder, window, cx);
					}
					Err(err) => {
						this.show_notice(format!("Cannot connect to {label}: {err:#}"), true, cx)
					}
				}
				cx.notify();
			})
			.ok();
		})
		.detach();
	}

	fn add_remote(&mut self, host: Arc<SshHost>, cx: &mut Context<Self>) {
		let label = host.settings().label.clone();
		let fs: Arc<dyn FileSystem> = Arc::new(SshFs::new(host.clone()));
		let mut state = host.state();
		if let Some(old) = self.remote.insert(
			label.clone(),
			RemoteHost {
				host: host.clone(),
				fs,
				state: host.current_state(),
				connections: host.connections(),
			},
		) {
			let old = old.host;
			runtime::handle().spawn(async move { old.close().await });
		}
		cx.spawn(async move |this, cx| {
			loop {
				let current = state.borrow_and_update().clone();
				let keep = this
					.update(cx, |this, cx| {
						let Some(remote) = this.remote.get_mut(&label) else {
							return false;
						};
						if !Arc::ptr_eq(&remote.host, &host) {
							return false;
						}
						let previous = std::mem::replace(&mut remote.state, current.clone());
						let connections = host.connections();
						let reconnected = connections > remote.connections;
						remote.connections = connections;
						if current == ConnectionState::Connected && reconnected {
							this.show_notice(format!("Reconnected to {label}."), false, cx);
						}
						if let ConnectionState::Failed(reason) = &current
							&& previous != current
						{
							this.show_notice(format!("{label}: {reason}"), true, cx);
						}
						cx.notify();
						true
					})
					.unwrap_or(false);
				if !keep || state.changed().await.is_err() {
					break;
				}
			}
		})
		.detach();
	}

	fn ask_remote_folder(
		&mut self,
		label: String,
		folder: Option<String>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(fs) = self.remote.get(&label).map(|remote| remote.fs.clone()) else {
			return;
		};
		if let Some(folder) = folder {
			self.open_remote_folder(label, folder, window, cx);
			return;
		}
		cx.spawn_in(window, async move |this, cx| {
			let home = fs.home_dir().await.unwrap_or_else(|_| "/".into());
			this.update_in(cx, |_, window, cx| {
				let view = cx.entity().downgrade();
				let title = format!("Open a folder on {label}");
				prompts::prompt_text(window, cx, title, &home, None, move |path, window, cx| {
					let path = path.trim().trim_end_matches('/').to_string();
					if !path.starts_with('/') {
						return Err("Enter an absolute path, starting with /.".into());
					}
					let label = label.clone();
					view.update(cx, |this, cx| {
						this.open_remote_folder(label, path, window, cx)
					})
					.ok();
					Ok(())
				});
			})
			.ok();
		})
		.detach();
	}

	fn open_remote_folder(
		&mut self,
		label: String,
		path: String,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(fs) = self.remote.get(&label).map(|remote| remote.fs.clone()) else {
			return;
		};
		let path = if path.is_empty() {
			"/".to_string()
		} else {
			path
		};
		cx.spawn_in(window, async move |this, cx| {
			let checked = {
				let path = path.clone();
				runtime::spawn(async move { fs.stat(&path).await }).await
			};
			this.update_in(cx, |this, window, cx| match checked {
				Ok(metadata) if metadata.is_dir => {
					this.set_root(Some(Location::new(Host::Ssh(label), path)), window, cx);
				}
				Ok(_) => this.show_notice(format!("{path} is not a folder."), true, cx),
				Err(err) => this.show_notice(format!("Cannot open {path}: {err:#}"), true, cx),
			})
			.ok();
		})
		.detach();
	}

	/// "Reconnect": tries the host of the open folder again now.
	pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
		let label = match self.root(cx).map(|root| root.host().clone()) {
			Some(Host::Ssh(label)) => label,
			_ => {
				self.show_notice("The open folder is not on a remote host.", false, cx);
				return;
			}
		};
		if let Some(remote) = self.remote.get(&label) {
			remote.host.reconnect_now();
			self.show_notice(format!("Reconnecting to {label}..."), false, cx);
		}
	}

	/// Closes every connection, when the window closes.
	pub(super) fn close_connections(&mut self) {
		for (_, remote) in self.remote.drain() {
			let host = remote.host;
			runtime::handle().spawn(async move { host.close().await });
		}
	}
}
