use std::{
	collections::{HashMap, HashSet},
	sync::{
		atomic::AtomicBool,
		mpsc::{Receiver, RecvTimeoutError},
	},
	time::Duration,
};

use steamworks::{
	Callback, CallbackHandle, Client, ClientManager, PersonaStateChange, PublishedFileId, SingleClient, SteamError, SteamId, SteamServerConnectFailure,
	SteamServersConnected, SteamServersDisconnected,
};

use atomic_refcell::AtomicRefCell;

use self::{
	downloads::Downloads,
	users::{LoadingUsers, SteamUser, USER_INFO},
};

use crate::{
	octopus::{AtomicRefSome, PromiseCache, PromiseHashCache, RelaxedRwLock},
	Transaction,
};

use crate::webview_emit;

pub mod downloads;
pub mod publishing;
pub mod subscriptions;
pub mod unpublished;
pub mod users;
pub mod workshop;

pub use downloads::DOWNLOADS;

pub const RESULTS_PER_PAGE: usize = steamworks::RESULTS_PER_PAGE as usize;

/// How long to wait for the answer to a request. Steam may never answer, for example if it is closed in the meantime.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits for the answer to a request, which the callback of the request sends from the thread of `Steam::watchdog`.
/// Must not be called from a callback, since no other callback can run until it returns.
fn wait_answer<T>(answer: &Receiver<Result<T, SteamError>>, timeout: Duration) -> Result<T, SteamError> {
	answer.recv_timeout(timeout).unwrap_or_else(|error| {
		Err(match error {
			RecvTimeoutError::Timeout => SteamError::Timeout,
			RecvTimeoutError::Disconnected => SteamError::IOFailure,
		})
	})
}

pub fn serialize_opt_steamid<S>(steamid: &Option<SteamId>, serialize: S) -> Result<S::Ok, S::Error>
where
	S: serde::Serializer,
{
	match steamid {
		Some(steamid) => serialize.serialize_some(&steamid.raw().to_string()),
		None => serialize.serialize_none(),
	}
}

pub fn serialize_steamid<S>(steamid: &SteamId, serialize: S) -> Result<S::Ok, S::Error>
where
	S: serde::Serializer,
{
	serialize.serialize_str(&steamid.raw().to_string())
}

pub struct Interface {
	client: Client,
	single: SingleClient,
	pub steam_id: SteamId,
}
impl std::ops::Deref for Interface {
	type Target = Client;
	fn deref(&self) -> &Self::Target {
		&self.client
	}
}
impl From<(Client, SingleClient)> for Interface {
	fn from((client, single): (Client, SingleClient)) -> Self {
		let user = client.user();

		client.friends().request_user_information(user.steam_id(), false);

		Interface {
			steam_id: user.steam_id(),
			client,
			single,
		}
	}
}

pub struct Steam {
	connected: AtomicBool,

	interface: AtomicRefCell<Option<Interface>>,

	users: PromiseHashCache<SteamId, SteamUser>,
	loading_users: LoadingUsers,

	workshop: RelaxedRwLock<(HashSet<PublishedFileId>, Vec<PublishedFileId>)>,
	workshop_channel: Transaction,
}

unsafe impl Sync for Steam {}
unsafe impl Send for Steam {}

impl Steam {
	pub fn init() -> Steam {
		std::thread::spawn(Steam::connect);
		Steam {
			connected: AtomicBool::new(false),
			interface: AtomicRefCell::new(None),
			users: PromiseCache::new(HashMap::new()),
			loading_users: LoadingUsers::default(),

			workshop: RelaxedRwLock::new((HashSet::new(), Vec::new())),
			workshop_channel: transaction!(),
		}
	}

	/// Dispatches the callbacks. Steam requires that only one thread does it: with several, callbacks get lost or freed twice.
	///
	/// A panic in a callback would break every request made afterwards, so callbacks must never panic.
	/// Steamworks also keeps a single callback per type, so they are all registered once and for all.
	fn watchdog() {
		#[cfg(debug_assertions)]
		std::mem::forget(steam!().register_callback(|c: SteamServerConnectFailure| {
			steam!().set_connected(false);
			println!("[Steam] SteamServerConnectFailure {:#?}", c);
		}));

		std::mem::forget(steam!().register_callback(|_: SteamServersConnected| {
			steam!().set_connected(true);
			println!("[Steam] Connected");
		}));

		std::mem::forget(steam!().register_callback(|c: SteamServersDisconnected| {
			steam!().set_connected(false);
			println!("[Steam] SteamServersDisconnected {:#?}", c);
		}));

		std::mem::forget(steam!().register_callback(|c: PersonaStateChange| {
			if c.flags.contains(USER_INFO) {
				steam!().loading_users.loaded(c.steam_id);
			}
		}));

		loop {
			steam!().client().single.run_callbacks();
			sleep_ms!(50);
		}
	}

	fn on_initialized() {
		std::thread::spawn(Steam::watchdog);
		std::thread::spawn(Steam::workshop_fetcher);

		lazy_static::initialize(&DOWNLOADS);
		std::thread::spawn(Downloads::watchdog);

		steam!().client().friends().set_rich_presence("steam_display", Some("#Status_Generic"));
		steam!().client().friends().set_rich_presence("generic", Some("In gmpublisher"));

		if app_data!().settings.read().gmod.is_none() {
			app_data!().send();
		}

		std::thread::spawn(|| game_addons!().steam_found());
	}

	pub fn connect() {
		let mut last_error = String::new();
		loop {
			let connection = Client::init_app(4000);

			#[cfg(target_os = "windows")]
			{
				// init_app sets these for the whole process, so Steam counts anything we launch as Garry's Mod.
				// Windows only: changing the environment is not thread-safe elsewhere.
				std::env::remove_var("SteamAppId");
				std::env::remove_var("SteamGameId");
			}

			let connection = connection.map_err(|err| {
				// Tried every second, so only log what changes
				let error = format!("{:?}", err);
				if error != last_error {
					eprintln!("[Steam] Failed to connect, trying again until it works: {}", error);
					last_error = error;
				}
			});

			if let Ok(connection) = connection {
				println!("[Steam] Client initialized");

				loop {
					if let Ok(mut interface) = steam!().interface.try_borrow_mut() {
						*interface = Some(connection.into());
						break;
					}
				}

				steam!().set_connected(true);

				Steam::on_initialized();

				break;
			}

			// The Steam library prints several lines at each attempt
			sleep!(1);
		}
	}

	/// False until Steam has been found running. `client()` panics before that.
	pub fn initialized(&self) -> bool {
		self.interface.try_borrow().is_ok_and(|interface| interface.is_some())
	}

	pub fn connected(&self) -> bool {
		self.connected.load(std::sync::atomic::Ordering::Acquire)
	}

	fn set_connected(&self, connected: bool) {
		self.connected.store(connected, std::sync::atomic::Ordering::Release);
		webview_emit!(if connected { "SteamConnected" } else { "SteamDisconnected" });
	}

	pub fn client(&self) -> AtomicRefSome<Interface> {
		self.interface.borrow().into()
	}

	pub fn client_wait(&self) -> AtomicRefSome<Interface> {
		loop {
			if self.connected() {
				if let Ok(interface) = self.interface.try_borrow() {
					return interface.into();
				}
			}
			sleep_ms!(50);
		}
	}

	// Callbacks //
	pub fn register_callback<C, F>(&'static self, f: F) -> CallbackHandle<ClientManager>
	where
		C: Callback,
		F: FnMut(C) + 'static + Send,
	{
		self.client().register_callback(f)
	}
}

#[tauri::command]
pub fn is_steam_connected() -> bool {
	steam!().connected()
}

#[tauri::command]
pub fn get_current_user() -> (String, Option<crate::Base64Image>) {
	steam!().client_wait();
	let user = steam!().fetch_user(steam!().client().steam_id);
	(user.name, user.avatar)
}
