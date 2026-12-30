//! Commands, key bindings and the menu bar.
use gpui_kit::component::GlobalState;
use gpui_kit::component::input::{Redo, Undo};
use gpui_kit::{Action, App, KeyBinding, Menu, MenuItem, OwnedMenu, SharedString, actions};
use serde::Deserialize;

actions!(
	rubric,
	[
		NewFile,
		OpenFile,
		OpenFolder,
		CloseFolder,
		Save,
		SaveAs,
		SaveAll,
		CloseTab,
		NextTab,
		PreviousTab,
		QuickOpen,
		CommandPalette,
		FindInFile,
		ReplaceInFile,
		FindNext,
		FindPrevious,
		FindInProject,
		ToggleSidebar,
		ToggleComment,
		GoToLine,
		GoToDefinition,
		ShowCompletions,
		OpenConfig,
		RevealActiveFile,
		RefreshTree,
		ConnectToHost,
		ReconnectHost,
		FormatDocument,
		TrustFolder,
		ToggleOutput,
		StopCommand,
		TogglePreview,
		TogglePreviewToSide,
		GoToHeading,
		Quit,
	]
);

/// Runs a named command of the active file's profile.
#[derive(Clone, Action, PartialEq, Eq, Deserialize)]
#[action(namespace = rubric, no_json)]
pub struct RunProfileCommand {
	pub name: String,
}

/// The key context of the workspace view.
pub const WORKSPACE: &str = "Workspace";

pub fn bind_keys(cx: &mut App) {
	let workspace = Some(WORKSPACE);
	cx.bind_keys([
		KeyBinding::new("ctrl-n", NewFile, workspace),
		KeyBinding::new("ctrl-o", OpenFile, workspace),
		KeyBinding::new("ctrl-k ctrl-o", OpenFolder, workspace),
		KeyBinding::new("ctrl-s", Save, workspace),
		KeyBinding::new("ctrl-shift-s", SaveAs, workspace),
		KeyBinding::new("ctrl-alt-s", SaveAll, workspace),
		KeyBinding::new("ctrl-w", CloseTab, workspace),
		KeyBinding::new("ctrl-f4", CloseTab, workspace),
		KeyBinding::new("ctrl-tab", NextTab, workspace),
		KeyBinding::new("ctrl-pagedown", NextTab, workspace),
		KeyBinding::new("ctrl-shift-tab", PreviousTab, workspace),
		KeyBinding::new("ctrl-pageup", PreviousTab, workspace),
		KeyBinding::new("ctrl-p", QuickOpen, workspace),
		KeyBinding::new("ctrl-shift-p", CommandPalette, workspace),
		KeyBinding::new("f1", CommandPalette, workspace),
		KeyBinding::new("ctrl-f", FindInFile, workspace),
		KeyBinding::new("ctrl-h", ReplaceInFile, workspace),
		KeyBinding::new("f3", FindNext, workspace),
		KeyBinding::new("shift-f3", FindPrevious, workspace),
		KeyBinding::new("ctrl-shift-f", FindInProject, workspace),
		KeyBinding::new("ctrl-b", ToggleSidebar, workspace),
		KeyBinding::new("ctrl-/", ToggleComment, workspace),
		KeyBinding::new("ctrl-g", GoToLine, workspace),
		KeyBinding::new("f12", GoToDefinition, workspace),
		KeyBinding::new("ctrl-space", ShowCompletions, workspace),
		KeyBinding::new("ctrl-,", OpenConfig, workspace),
		KeyBinding::new("shift-alt-f", FormatDocument, workspace),
		KeyBinding::new("ctrl-shift-v", TogglePreview, workspace),
		KeyBinding::new("ctrl-k v", TogglePreviewToSide, workspace),
		KeyBinding::new("ctrl-shift-o", GoToHeading, workspace),
		KeyBinding::new("ctrl-shift-z", Redo, Some("Input")),
	]);
}

/// A command for the palette.
pub struct PaletteEntry {
	pub label: SharedString,
	pub action: Box<dyn Action>,
	/// The shortcut, as shown.
	pub keys: &'static str,
}

pub fn entry(label: impl Into<SharedString>, action: impl Action) -> PaletteEntry {
	let keys = shortcut(&action);
	PaletteEntry {
		label: label.into(),
		action: Box::new(action),
		keys,
	}
}

/// The shortcut shown for an action, matching `bind_keys`.
fn shortcut(action: &dyn Action) -> &'static str {
	let any = action.as_any();
	macro_rules! keys {
		($($action:ty => $keys:literal),* $(,)?) => {
			$(if any.is::<$action>() { return $keys; })*
		};
	}
	keys!(
		NewFile => "Ctrl+N",
		OpenFile => "Ctrl+O",
		OpenFolder => "Ctrl+K Ctrl+O",
		Save => "Ctrl+S",
		SaveAs => "Ctrl+Shift+S",
		SaveAll => "Ctrl+Alt+S",
		CloseTab => "Ctrl+W",
		NextTab => "Ctrl+Tab",
		PreviousTab => "Ctrl+Shift+Tab",
		QuickOpen => "Ctrl+P",
		CommandPalette => "Ctrl+Shift+P",
		FindInFile => "Ctrl+F",
		ReplaceInFile => "Ctrl+H",
		FindInProject => "Ctrl+Shift+F",
		ToggleSidebar => "Ctrl+B",
		ToggleComment => "Ctrl+/",
		GoToLine => "Ctrl+G",
		GoToDefinition => "F12",
		ShowCompletions => "Ctrl+Space",
		OpenConfig => "Ctrl+,",
		FormatDocument => "Shift+Alt+F",
		TogglePreview => "Ctrl+Shift+V",
		TogglePreviewToSide => "Ctrl+K V",
		GoToHeading => "Ctrl+Shift+O",
		Undo => "Ctrl+Z",
		Redo => "Ctrl+Y",
	);
	""
}

/// The commands every workspace offers.
pub fn palette_entries() -> Vec<PaletteEntry> {
	vec![
		entry("File: New File", NewFile),
		entry("File: Open File...", OpenFile),
		entry("File: Open Folder...", OpenFolder),
		entry("File: Close Folder", CloseFolder),
		entry("Remote: Connect to Host...", ConnectToHost),
		entry("Remote: Reconnect", ReconnectHost),
		entry("File: Save", Save),
		entry("File: Save As...", SaveAs),
		entry("File: Save All", SaveAll),
		entry("File: Close Tab", CloseTab),
		entry("Go: Quick Open File", QuickOpen),
		entry("Go: Go to Line...", GoToLine),
		entry("Go: Go to Definition", GoToDefinition),
		entry("Go: Go to Heading (Markdown)...", GoToHeading),
		entry("Go: Next Tab", NextTab),
		entry("Go: Previous Tab", PreviousTab),
		entry("Find: Find in File", FindInFile),
		entry("Find: Replace in File", ReplaceInFile),
		entry("Find: Find in Project", FindInProject),
		entry("Edit: Toggle Comment", ToggleComment),
		entry("Edit: Format Document", FormatDocument),
		entry("Edit: Show Completions", ShowCompletions),
		entry("Edit: Undo", Undo),
		entry("Edit: Redo", Redo),
		entry("View: Toggle Sidebar", ToggleSidebar),
		entry("View: Reveal Active File in Sidebar", RevealActiveFile),
		entry("View: Refresh File Tree", RefreshTree),
		entry("View: Toggle Output", ToggleOutput),
		entry("Markdown: Toggle Preview", TogglePreview),
		entry("Markdown: Toggle Preview to the Side", TogglePreviewToSide),
		entry("Profile: Trust This Folder...", TrustFolder),
		entry("Profile: Stop Command", StopCommand),
		entry("Preferences: Open Config File", OpenConfig),
		entry("Quit", Quit),
	]
}

fn menus() -> Vec<Menu> {
	vec![
		Menu {
			name: "File".into(),
			items: vec![
				MenuItem::action("New File", NewFile),
				MenuItem::action("Open File...", OpenFile),
				MenuItem::action("Open Folder...", OpenFolder),
				MenuItem::action("Close Folder", CloseFolder),
				MenuItem::action("Connect to Host...", ConnectToHost),
				MenuItem::separator(),
				MenuItem::action("Save", Save),
				MenuItem::action("Save As...", SaveAs),
				MenuItem::action("Save All", SaveAll),
				MenuItem::separator(),
				MenuItem::action("Close Tab", CloseTab),
				MenuItem::separator(),
				MenuItem::action("Open Config File", OpenConfig),
				MenuItem::separator(),
				MenuItem::action("Quit", Quit),
			],
			disabled: false,
		},
		Menu {
			name: "Edit".into(),
			items: vec![
				MenuItem::action("Undo", Undo),
				MenuItem::action("Redo", Redo),
				MenuItem::separator(),
				MenuItem::action("Find", FindInFile),
				MenuItem::action("Replace", ReplaceInFile),
				MenuItem::action("Find in Project", FindInProject),
				MenuItem::separator(),
				MenuItem::action("Toggle Comment", ToggleComment),
				MenuItem::action("Show Completions", ShowCompletions),
			],
			disabled: false,
		},
		Menu {
			name: "Go".into(),
			items: vec![
				MenuItem::action("Quick Open...", QuickOpen),
				MenuItem::action("Command Palette...", CommandPalette),
				MenuItem::action("Go to Line...", GoToLine),
				MenuItem::action("Go to Definition", GoToDefinition),
				MenuItem::action("Go to Heading...", GoToHeading),
				MenuItem::separator(),
				MenuItem::action("Next Tab", NextTab),
				MenuItem::action("Previous Tab", PreviousTab),
			],
			disabled: false,
		},
		Menu {
			name: "View".into(),
			items: vec![
				MenuItem::action("Toggle Sidebar", ToggleSidebar),
				MenuItem::action("Reveal Active File", RevealActiveFile),
				MenuItem::action("Refresh File Tree", RefreshTree),
				MenuItem::separator(),
				MenuItem::action("Markdown Preview", TogglePreview),
				MenuItem::action("Markdown Preview to the Side", TogglePreviewToSide),
			],
			disabled: false,
		},
	]
}

/// Installs the menus for the in-window menu bar.
pub fn install_menus(cx: &mut App) {
	cx.set_menus(menus());
	let owned: Vec<OwnedMenu> = menus().into_iter().map(|menu| menu.owned()).collect();
	GlobalState::global_mut(cx).set_app_menus(owned);
}
