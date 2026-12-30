//! Puts the application icon and the version into the Windows executable. GPUI loads the
//! window icon from resource 1. Other systems need nothing here.
use std::path::PathBuf;

fn main() {
	println!("cargo:rerun-if-changed=assets/icon/rubric.ico");
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
		return;
	}
	let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
	let icon = manifest.join("assets").join("icon").join("rubric.ico");
	let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("rubric.rc");
	let path = icon.display().to_string().replace('\\', "\\\\");
	let version = env!("CARGO_PKG_VERSION");
	let numbers = format!(
		"{},{},{},0",
		env!("CARGO_PKG_VERSION_MAJOR"),
		env!("CARGO_PKG_VERSION_MINOR"),
		env!("CARGO_PKG_VERSION_PATCH")
	);
	// Windows shows the description as the program's name, for example in
	// Task Manager. 0x40004 and 1: a Windows program; 0409 04B0: English, UTF-16.
	let script = format!(
		r#"1 ICON "{path}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 1
BEGIN
	BLOCK "StringFileInfo"
	BEGIN
		BLOCK "040904B0"
		BEGIN
			VALUE "FileDescription", "Rubric"
			VALUE "ProductName", "Rubric"
			VALUE "FileVersion", "{version}"
			VALUE "ProductVersion", "{version}"
			VALUE "OriginalFilename", "rubric.exe"
		END
	END
	BLOCK "VarFileInfo"
	BEGIN
		VALUE "Translation", 0x409, 0x4B0
	END
END
"#
	);
	std::fs::write(&out, script).expect("write the resource script");
	embed_resource::compile_for(&out, ["rubric"], embed_resource::NONE)
		.manifest_required()
		.unwrap_or_else(|err| panic!("cannot embed the icon: {err}"));
}
