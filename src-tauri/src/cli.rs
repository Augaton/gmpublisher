use std::{collections::HashMap, path::PathBuf};

use clap::{value_parser, Arg, Command};
use parking_lot::{const_mutex, Mutex};
use steamworks::PublishedFileId;

use crate::{
	gma::{ExtractDestination, ExtractGMAMut},
	steam::publishing::{verify_whitelist, Publication, LEGAL_AGREEMENT_URL},
	GMAFile,
};

lazy_static! {
	pub static ref CLI_MODE: bool = std::env::args_os().len() > 1;
	static ref STRINGS: HashMap<String, serde_json::Value> = serde_json::from_str(include_str!("../../i18n/en.json")).unwrap();
}

/// How long to wait for Steam to answer, in seconds
const STEAM_TIMEOUT: u64 = 5;

/// The types of addon, as they are spelled in GMA files. Must match those of the form in PreparePublish.svelte.
const ADDON_TYPES: &[&str] = &[
	"ServerContent",
	"gamemode",
	"map",
	"weapon",
	"vehicle",
	"npc",
	"tool",
	"effects",
	"model",
	"entity",
];

/// Turns a message of the app into a sentence, e.g. `ERR_STEAM_ERROR:Timeout`
fn describe(message: &str, data: Option<&str>) -> String {
	let (code, data) = match data {
		Some(data) => (message, data),
		None => message.split_once(':').unwrap_or((message, "")),
	};
	match STRINGS.get(code).and_then(|string| string.as_str()) {
		Some(string) => string.replace("{data}", data),
		None => message.to_string(),
	}
}

pub(super) fn print_status(status: String) {
	// The same status is sent many times during an upload
	static LAST_STATUS: Mutex<String> = const_mutex(String::new());
	let mut last_status = LAST_STATUS.lock();
	if *last_status != status {
		// There is no progress bar to fill in the numbers of `Packing {pct}% (...)`
		std::println!("{}...", describe(&status, None).split(" {").next().unwrap_or_default());
		*last_status = status;
	}
}

pub(super) fn print_error(error: &str, data: Option<&str>) {
	std::eprintln!("Error: {}", describe(error, data));
}

/// Separates the type of an addon from its other tags on the Workshop
fn split_tags(workshop_tags: Vec<String>) -> (Option<String>, Vec<String>) {
	let mut addon_type = None;
	let mut tags = Vec::new();
	for tag in workshop_tags {
		if let Some(known_type) = ADDON_TYPES.iter().find(|known_type| known_type.eq_ignore_ascii_case(&tag)) {
			addon_type.get_or_insert(known_type.to_string());
		} else if !tag.eq_ignore_ascii_case("addon") {
			tags.push(tag.to_lowercase());
		}
	}
	(addon_type, tags)
}

fn extract(gma_path: PathBuf, out: Option<PathBuf>) -> bool {
	if !gma_path.is_file() {
		std::eprintln!("Invalid GMA file path provided.");
		return false;
	}

	let dest = match out {
		Some(out) => ExtractDestination::Directory(out),
		None => ExtractDestination::Temp,
	};

	let transaction = transaction!();
	let result = GMAFile::open(gma_path).and_then(|mut gma| gma.extract(dest, &transaction, true));
	if let Err(ref error) = result {
		transaction.error(error.to_string(), turbonone!());
	}
	result.is_ok()
}

fn update(id: PublishedFileId, content_path: PathBuf, changes: Option<String>, icon_path: Option<PathBuf>) -> bool {
	let started = std::time::Instant::now();
	while !steam!().initialized() {
		if started.elapsed().as_secs() >= STEAM_TIMEOUT {
			std::eprintln!("Error: Steam isn't running, or this account doesn't own Garry's Mod.");
			return false;
		}
		sleep_ms!(50);
	}

	// Everything that isn't on the command line stays the same on the Workshop
	let item = match steam!().fetch_workshop_item_sync(id) {
		Ok(Some(item)) => item,
		Ok(None) => {
			print_error("ERR_ITEM_NOT_FOUND", None);
			return false;
		}
		Err(error) => {
			print_error("ERR_STEAM_ERROR", Some(&error.to_string()));
			return false;
		}
	};
	let (Some(addon_type), tags) = split_tags(item.tags) else {
		std::eprintln!("Error: This Workshop item has no addon type. Update it once from the app to choose one.");
		return false;
	};

	let content_path = dunce::canonicalize(&content_path).unwrap_or(content_path);
	let (addon_ignore, upscale) = {
		let settings = app_data!().settings.read();
		(
			settings.addon_ignore_globs.get(&id).cloned().unwrap_or_default(),
			settings.upscale_addon_icon,
		)
	};

	match verify_whitelist(content_path.clone(), addon_ignore.clone()) {
		Ok((files, ..)) => {
			std::println!("Updating {} ({}) with {} files", item.title, id.0, files.len());
		}
		Err(error) => {
			print_error(&error.to_string(), None);
			return false;
		}
	}

	let transaction = transaction!();
	let result = Publication {
		content_path,
		icon_path,
		title: item.title,
		description: None,
		tags,
		addon_type,
		upscale,
		update_id: Some(id),
		changes,
		addon_ignore,
	}
	.run(&transaction);

	match result {
		Ok((id, legal_agreement)) => {
			transaction.finished(turbonone!());
			std::println!("Done: https://steamcommunity.com/sharedfiles/filedetails/?id={}", id.0);
			if legal_agreement {
				std::println!(
					"The addon stays hidden until you accept the Workshop legal agreement: {}",
					LEGAL_AGREEMENT_URL
				);
			}
			true
		}
		Err(error) => {
			transaction.error(error.to_string(), turbonone!());
			false
		}
	}
}

/// Release builds have no console on Windows. Use the one of the terminal that started the app, if any.
#[cfg(target_os = "windows")]
fn attach_console() {
	#[link(name = "kernel32")]
	extern "system" {
		fn AttachConsole(process_id: u32) -> i32;
	}
	const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

	unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn command() -> Command {
	Command::new("gmpublisher")
		.version(env!("CARGO_PKG_VERSION"))
		.author("William Venner <william@venner.io>")
		.about("Publish, extract and work with GMA files")
		.args(&[
			Arg::new("extract")
				.short('e')
				.long("extract")
				.value_name("FILE")
				.value_parser(value_parser!(PathBuf))
				.help("Extracts a .GMA file"),
			Arg::new("out")
				.short('o')
				.long("out")
				.value_name("PATH")
				.value_parser(value_parser!(PathBuf))
				.help("Sets the output path for extracting GMAs. Defaults to the temp directory.")
				.requires("extract"),
			Arg::new("update")
				.short('u')
				.long("update")
				.value_name("PublishedFileId")
				.value_parser(value_parser!(u64))
				.help("Updates an addon of yours on the Workshop. Steam has to be running.")
				.requires("in")
				.conflicts_with("extract"),
			Arg::new("in")
				.short('i')
				.long("in")
				.value_name("PATH")
				.value_parser(value_parser!(PathBuf))
				.help("Sets the directory the GMA for updating will be built from.")
				.requires("update"),
			Arg::new("changes")
				.short('c')
				.long("changes")
				.value_name("CHANGES")
				.help("Sets the changelog for an update.")
				.requires("update"),
			Arg::new("icon")
				.long("icon")
				.value_name("PATH")
				.value_parser(value_parser!(PathBuf))
				.help("Path to a (max 1 MB) JPG/PNG/GIF file for Workshop preview image updating.")
				.requires("update"),
		])
}

pub(super) fn stdin() -> bool {
	if !*CLI_MODE {
		return false;
	}

	#[cfg(target_os = "windows")]
	attach_console();

	// Remove the logging::panic() hook
	let _ = std::panic::take_hook();

	// An AppImage starts in its own directory. The paths are relative to the one that it was started from.
	if std::env::var_os("APPIMAGE").is_some() {
		if let Some(original_dir) = std::env::var_os("OWD") {
			std::env::set_current_dir(original_dir).ok();
		}
	}

	let mut matches = command().get_matches();

	dprintln!("{:#?}", matches);

	let success = if let Some(gma_path) = matches.remove_one::<PathBuf>("extract") {
		extract(gma_path, matches.remove_one("out"))
	} else if let Some(id) = matches.remove_one::<u64>("update") {
		update(
			PublishedFileId(id),
			matches.remove_one("in").expect("Required by clap"),
			matches.remove_one("changes"),
			matches.remove_one("icon"),
		)
	} else {
		true
	};

	if !success {
		std::process::exit(1);
	}

	true
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn arguments() {
		command().debug_assert();

		let parse = |args: &[&str]| command().try_get_matches_from([&["gmpublisher"], args].concat());
		assert!(parse(&["--update", "123", "--in", "addon", "--changes", "Fixed", "--icon", "a.png"]).is_ok());
		assert!(parse(&["-e", "a.gma", "-o", "out"]).is_ok());
		assert!(parse(&["--update", "123"]).is_err());
		assert!(parse(&["--update", "abc", "--in", "addon"]).is_err());
		assert!(parse(&["--in", "addon"]).is_err());
		assert!(parse(&["-e", "a.gma", "--update", "123", "--in", "addon"]).is_err());
	}

	#[test]
	fn messages_are_readable() {
		assert_eq!(describe("ERR_STEAM_ERROR:Timeout: 5s", None), "Steam Error: Timeout: 5s");
		assert_eq!(describe("ERR_PATH_IO_ERROR", Some("/a:b")), "I/O Error (/a:b)");
		assert_eq!(describe("Illegal path", None), "Illegal path");
	}

	#[test]
	fn workshop_tags_are_split() {
		let split = |tags: &[&str]| split_tags(tags.iter().map(|tag| tag.to_string()).collect());
		assert_eq!(
			split(&["Addon", "Weapon", "Fun", "Realism"]),
			(Some("weapon".to_string()), vec!["fun".to_string(), "realism".to_string()])
		);
		assert_eq!(split(&["servercontent", "addon"]), (Some("ServerContent".to_string()), vec![]));
		assert_eq!(split(&["Addon", "Fun"]), (None, vec!["fun".to_string()]));
	}
}
