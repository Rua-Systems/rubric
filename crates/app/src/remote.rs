//! The window's side of SSH: questions from connections (host keys,
//! passwords, passphrases) shown as dialogs.
//!
//! Connections run on the shared runtime. They send their questions over a
//! channel; the workspace shows each one and sends the answer back.
use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Window};
use rubric_core::fs::BoxFuture;
use rubric_core::ssh::{HostKeyQuestion, Prompter, Secret, SecretRequest};
use tokio::sync::{mpsc, oneshot};

use crate::prompts::{self, Choice};

pub enum PromptJob {
	HostKey(HostKeyQuestion, oneshot::Sender<bool>),
	Secret(SecretRequest, oneshot::Sender<Option<Secret>>),
}

/// The [`Prompter`] handed to connections.
pub struct UiPrompter {
	jobs: mpsc::UnboundedSender<PromptJob>,
}

impl UiPrompter {
	pub fn new() -> (Self, mpsc::UnboundedReceiver<PromptJob>) {
		let (jobs, receiver) = mpsc::unbounded_channel();
		(Self { jobs }, receiver)
	}
}

impl Prompter for UiPrompter {
	fn trust_host_key(&self, question: HostKeyQuestion) -> BoxFuture<bool> {
		let (answer, reply) = oneshot::channel();
		let sent = self.jobs.send(PromptJob::HostKey(question, answer)).is_ok();
		Box::pin(async move { Ok(sent && reply.await.unwrap_or(false)) })
	}

	fn secret(&self, request: SecretRequest) -> BoxFuture<Option<Secret>> {
		let (answer, reply) = oneshot::channel();
		let sent = self.jobs.send(PromptJob::Secret(request, answer)).is_ok();
		Box::pin(async move {
			if !sent {
				return Ok(None);
			}
			Ok(reply.await.unwrap_or(None))
		})
	}
}

/// Shows one question. Closing the dialog any other way counts as "no".
pub fn show(job: PromptJob, window: &mut Window, cx: &mut App) {
	match job {
		PromptJob::HostKey(question, answer) => {
			let answer = Rc::new(RefCell::new(Some(answer)));
			let message = format!(
				"{} ({}) has not been connected to before. Its {} key fingerprint is\n\n{}\n\n\
				 Trust it only if it matches the key of that server. It will be added to known_hosts.",
				question.host, question.address, question.algorithm, question.fingerprint
			);
			prompts::confirm(
				window,
				cx,
				"Unknown host key",
				message,
				vec![
					("Cancel", Choice::Normal),
					("Trust and Connect", Choice::Primary),
				],
				move |choice, _, _| {
					if let Some(answer) = answer.borrow_mut().take() {
						let _ = answer.send(choice == 1);
					}
				},
			);
		}
		PromptJob::Secret(request, answer) => {
			let answer = Rc::new(RefCell::new(Some(answer)));
			let (title, message, echo) = match &request {
				SecretRequest::Passphrase { key } => (
					"Key passphrase".to_string(),
					format!("Enter the passphrase of {}.", key.display()),
					false,
				),
				SecretRequest::Password { target } => (
					"Password".to_string(),
					format!("Password for {target}."),
					false,
				),
				SecretRequest::Challenge {
					target,
					instructions,
					prompt,
					echo,
				} => {
					let message = if instructions.trim().is_empty() {
						prompt.trim().to_string()
					} else {
						format!("{}\n{}", instructions.trim(), prompt.trim())
					};
					(format!("Login to {target}"), message, *echo)
				}
			};
			prompts::prompt_secret(window, cx, title, message, echo, move |text, _, _| {
				if let Some(answer) = answer.borrow_mut().take() {
					let _ = answer.send(Some(Secret::new(text)));
				}
				Ok(())
			});
		}
	}
}
