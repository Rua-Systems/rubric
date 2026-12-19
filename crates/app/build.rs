//! Puts the application icon into the Windows executable. GPUI loads the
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
	std::fs::write(&out, format!("1 ICON \"{path}\"\n")).expect("write the resource script");
	embed_resource::compile_for(&out, ["rubric"], embed_resource::NONE)
		.manifest_required()
		.unwrap_or_else(|err| panic!("cannot embed the icon: {err}"));
}
