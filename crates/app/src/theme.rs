//! Rubric's single dark theme.
use std::rc::Rc;

use gpui_kit::App;
use gpui_kit::component::{Theme, ThemeMode, ThemeSet};

const RUBRIC_DARK: &str = include_str!("../assets/rubric-dark.json");

pub fn init(cx: &mut App) {
	Theme::change(ThemeMode::Dark, None, cx);
	match serde_json::from_str::<ThemeSet>(RUBRIC_DARK) {
		Ok(set) => {
			if let Some(config) = set.themes.into_iter().next() {
				let config = Rc::new(config);
				Theme::update(cx, |theme| theme.apply_config(&config));
			}
		}
		Err(err) => log::error!("built-in theme does not parse: {err}"),
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn the_theme_parses() {
		let set: gpui_kit::component::ThemeSet = serde_json::from_str(super::RUBRIC_DARK).unwrap();
		assert_eq!(set.themes.len(), 1);
		assert!(set.themes[0].mode.is_dark());
		assert!(set.themes[0].highlight.is_some());
	}
}
