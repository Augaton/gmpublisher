fn main() {
	if cfg!(target_os = "linux") {
		// libsteam_api.so sits next to the binary in the ZIP, and in /usr/lib/gmpublisher in the .deb and .rpm
		println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/../lib/gmpublisher");
	}

	tauri_build::build()
}
