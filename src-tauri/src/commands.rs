use std::{
	panic::{catch_unwind, AssertUnwindSafe},
	path::PathBuf,
};

/// Short commands, which run one after the other in the order in which the interface sends them, as some depend on it.
/// Each of the others runs on its own thread, because it may read many files or wait for Steam, possibly forever.
const ORDERED_COMMANDS: &[&str] = &[
	"cancel_transaction",
	"error",
	"fetch_workshop_item",
	"fetch_workshop_items",
	"info",
	"js_error",
	"preview_gma",
	"reloaded",
	"transaction_channel",
	"update_settings",
	"warn",
	"window_resized",
	"workshop_item_channel",
];

/// Returns a function that runs commands outside of the thread that calls it
fn dispatcher<C, O, R>(is_ordered: O, run: R) -> impl Fn(C) + Send + Sync + 'static
where
	C: Send + 'static,
	O: Fn(&C) -> bool + Send + 'static,
	R: Fn(C) + Clone + Send + 'static,
{
	let (tx, rx) = std::sync::mpsc::channel::<C>();

	std::thread::spawn(move || {
		while let Ok(command) = rx.recv() {
			if is_ordered(&command) {
				run(command);
			} else {
				let run = run.clone();
				std::thread::spawn(move || run(command));
			}
		}
	});

	move |command| tx.send(command).unwrap()
}

pub fn invoke_handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
	let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
		check_dir,
		check_file,
		open,
		open_file_location,
		file_size,
		crate::webview::reloaded,
		crate::webview::js_error,
		crate::webview::error,
		crate::webview::info,
		crate::webview::warn,
		crate::transactions::transaction_channel,
		crate::transactions::cancel_transaction,
		crate::appdata::update_settings,
		crate::appdata::validate_gmod,
		crate::appdata::window_resized,
		crate::game_addons::browse_installed_addons,
		crate::game_addons::get_installed_addon,
		crate::game_addons::downloader_extract_gmas,
		crate::steam::is_steam_connected,
		crate::steam::get_current_user,
		crate::steam::users::get_steam_user,
		crate::steam::workshop::fetch_workshop_items,
		crate::steam::workshop::fetch_workshop_item,
		crate::steam::workshop::browse_my_workshop,
		crate::steam::workshop::workshop_item_channel,
		crate::steam::downloads::workshop_download,
		crate::steam::publishing::verify_whitelist,
		crate::steam::publishing::publish,
		crate::steam::publishing::verify_icon,
		crate::steam::publishing::publish_icon,
		crate::steam::subscriptions::browse_subscribed_addons,
		crate::steam::unpublished::unpublished_changes,
		crate::addon_size_analyzer::addon_size_analyzer,
		crate::gma::preview::preview_gma,
		crate::gma::preview::extract_preview_entry,
		crate::gma::preview::extract_preview_gma,
		crate::gma::extract::extract_gma,
		crate::search::search,
	];

	let run = move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
		let resolver = invoke.resolver.clone();
		let command = invoke.message.command().to_string();
		match catch_unwind(AssertUnwindSafe(|| handler(invoke))) {
			Ok(true) => {}
			Ok(false) => resolver.reject(format!("command {command} not found")),
			// The panic is already in the logs. The interface would wait forever without an answer.
			Err(_) => resolver.reject("ERR_UNKNOWN"),
		}
	};

	// Tauri runs commands on the main thread, where they would freeze the window
	let dispatch = dispatcher(
		|invoke: &tauri::ipc::Invoke<tauri::Wry>| ORDERED_COMMANDS.contains(&invoke.message.command()),
		run,
	);
	move |invoke| {
		dispatch(invoke);
		true
	}
}

pub fn free_caches() {
	crate::game_addons::free_caches();
	crate::steam::workshop::free_caches();
	search!().clear();
}

#[tauri::command]
pub fn check_file(path: PathBuf, extension: Option<String>) -> bool {
	path.is_absolute()
		&& path.is_file()
		&& match extension {
			Some(extension) => {
				if let Some(picked_extension) = path.extension() {
					extension.eq_ignore_ascii_case(&picked_extension.to_string_lossy())
				} else {
					false
				}
			}
			None => true,
		}
}

#[tauri::command]
pub fn check_dir(path: PathBuf) -> bool {
	path.is_absolute() && path.is_dir()
}

#[tauri::command]
pub fn open(path: PathBuf) {
	crate::path::open(path);
}

#[tauri::command]
pub fn open_file_location(path: PathBuf) {
	crate::path::open_file_location(path);
}

#[tauri::command]
pub fn file_size(path: PathBuf) -> Option<u64> {
	path.metadata().ok().map(|metadata| metadata.len())
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::{sync::mpsc, time::Duration};

	#[test]
	fn slow_commands_do_not_hold_up_the_others() {
		let (tx, rx) = mpsc::channel();
		let (finish_slow, slow) = mpsc::channel::<()>();
		let slow = std::sync::Arc::new(parking_lot::Mutex::new(slow));

		let dispatch = dispatcher(
			|command: &&str| *command != "slow",
			move |command| {
				if command == "slow" {
					slow.lock().recv().unwrap();
				}
				tx.send(command).unwrap();
			},
		);
		for command in ["slow", "first", "second", "third"] {
			dispatch(command);
		}

		let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
		assert_eq!([next(), next(), next()], ["first", "second", "third"]);
		finish_slow.send(()).unwrap();
		assert_eq!(next(), "slow");
	}
}
