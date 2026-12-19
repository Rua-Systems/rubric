//! Rubric: a small, fast code editor.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size};
use rubric_core::{APP_NAME, config, recovery};

use rubric_app::workspace::{Startup, Workspace};

fn usage() -> String {
	format!(
		"{APP_NAME} {}\n\nUsage: rubric [PATH]\n\nOpens PATH (a file or a folder) in a new window.",
		env!("CARGO_PKG_VERSION")
	)
}

fn main() {
	env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

	let mut startup = Startup {
		data_dir: config::config_dir(),
		..Startup::default()
	};
	for arg in std::env::args_os().skip(1) {
		match arg.to_str() {
			Some("-h" | "--help") => {
				println!("{}", usage());
				return;
			}
			Some("-V" | "--version") => {
				println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
				return;
			}
			_ => startup.path = Some(PathBuf::from(arg)),
		}
	}

	let loaded = match config::config_path() {
		Some(path) => config::load(&path),
		None => config::Loaded {
			config: config::Config::default(),
			error: None,
		},
	};
	if let Some(error) = &loaded.error {
		log::warn!("config: {error}");
	}

	gpui_kit::application()
		.with_assets(gpui_kit::assets::Assets)
		.run(move |cx| {
			rubric_app::init(cx);

			let options = WindowOptions {
				window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
					None,
					size(px(1280.), px(820.)),
					cx,
				))),
				app_id: Some(rubric_core::APP_ID.to_string()),
				..TitleBar::window_options()
			};
			let recovery_root = recovery::default_root();
			gpui_kit::open_window(options, cx, move |window, cx| {
				let view = cx.new(|cx| Workspace::new(startup, loaded, recovery_root, window, cx));
				let guard = view.downgrade();
				window.on_window_should_close(cx, move |window, cx| {
					guard
						.update(cx, |workspace, cx| workspace.can_close(window, cx))
						.unwrap_or(true)
				});
				view
			})
			.detach_and_log_err(cx);

			cx.on_window_closed(|cx, _| {
				if cx.windows().is_empty() {
					cx.quit();
				}
			})
			.detach();
		});
}
