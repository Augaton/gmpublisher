use std::{
	collections::HashSet,
	time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};
use serde::Serialize;

use steamworks::{Friend, PersonaChange, SteamId};

use super::Steam;

pub(super) const USER_INFO: PersonaChange = PersonaChange::from_bits_truncate(PersonaChange::NAME.bits() | PersonaChange::AVATAR.bits());

/// The users whose name and avatar were requested from Steam.
#[derive(Default)]
pub(super) struct LoadingUsers {
	users: Mutex<HashSet<SteamId>>,
	loaded: Condvar,
}
impl LoadingUsers {
	pub(super) fn loaded(&self, steamid: SteamId) {
		if self.users.lock().remove(&steamid) {
			self.loaded.notify_all();
		}
	}

	/// `request` returns whether there is something to wait for. Returns false if the user didn't load in time.
	fn wait<F: FnOnce() -> bool>(&self, steamid: SteamId, timeout: Duration, request: F) -> bool {
		// Locked during the request, so that the answer can't be missed
		let mut users = self.users.lock();
		if !request() {
			return true;
		}
		users.insert(steamid);

		let deadline = Instant::now() + timeout;
		while users.contains(&steamid) {
			if self.loaded.wait_until(&mut users, deadline).timed_out() {
				return !users.remove(&steamid);
			}
		}
		true
	}
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SteamUser {
	#[serde(serialize_with = "super::serialize_steamid")]
	pub steamid: SteamId,
	pub name: String,
	pub avatar: Option<crate::Base64Image>,

	pub dead: bool,
}
impl<Manager: steamworks::Manager> From<Friend<Manager>> for SteamUser {
	fn from(friend: Friend<Manager>) -> Self {
		SteamUser {
			steamid: friend.id(),
			name: friend.name(),
			avatar: friend.medium_avatar().map(|buf| crate::base64_image::Base64Image::new(buf, 64, 64)),
			dead: false, // TODO
		}
	}
}

impl Steam {
	// Users //

	pub fn fetch_user(&'static self, steamid: SteamId) -> SteamUser {
		main_thread_forbidden!();

		self.loading_users.wait(steamid, Duration::from_secs(10), || {
			self.client().friends().request_user_information(steamid, false)
		});

		let user = SteamUser::from(self.client().friends().get_friend(steamid));

		{
			let user = user.clone();
			steam!().users.write(move |users| {
				users.insert(user.steamid, user);
			});
		}

		user
	}

	pub fn fetch_users(&'static self, steamids: Vec<SteamId>) -> Vec<SteamUser> {
		// TODO
		//self.users.begin();
		let mut users = Vec::with_capacity(steamids.len());
		steamids
			.into_par_iter()
			.map(|steamid| self.fetch_user(steamid))
			.collect_into_vec(&mut users);
		//self.users.commit();
		users
	}

	pub fn fetch_user_async<F>(&'static self, steamid: SteamId, f: F)
	where
		F: FnOnce(&SteamUser) + 'static + Send,
	{
		match self.users.read().get(&steamid) {
			Some(user) => f(user),
			None => {
				if self.users.task(steamid, f) {
					if self.client().friends().request_user_information(steamid, false) {
						rayon::spawn(move || {
							steam!().users.execute(&steamid, steam!().fetch_user(steamid));
						});
					} else {
						steam!().users.execute(&steamid, steam!().fetch_user(steamid));
					}
				}
			}
		}
	}

	pub fn fetch_users_async<F>(&'static self, steamids: Vec<SteamId>, f: F)
	where
		F: FnOnce(Vec<SteamUser>) + 'static + Send,
	{
		rayon::spawn(move || f(self.fetch_users(steamids)));
	}
}

#[tauri::command]
pub fn get_steam_user(steamid64: String) -> Option<SteamUser> {
	let steamid = SteamId::from_raw(steamid64.parse::<u64>().ok()?);
	steam!().client_wait();
	Some(steam!().fetch_user(steamid))
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::Arc;

	#[test]
	fn users_loading_at_the_same_time_are_all_received() {
		let loading = Arc::new(LoadingUsers::default());
		let waiting = [1, 2, 3].map(|id| {
			let loading = loading.clone();
			std::thread::spawn(move || loading.wait(SteamId::from_raw(id), Duration::from_secs(10), || true))
		});

		while loading.users.lock().len() < 3 {
			std::thread::yield_now();
		}
		for id in [2, 1, 3] {
			loading.loaded(SteamId::from_raw(id));
		}

		for user in waiting {
			assert!(user.join().unwrap());
		}
	}

	#[test]
	fn user_that_never_loads_is_given_up() {
		let loading = LoadingUsers::default();
		assert!(!loading.wait(SteamId::from_raw(1), Duration::from_millis(20), || true));
		assert!(loading.users.lock().is_empty());
		assert!(loading.wait(SteamId::from_raw(1), Duration::ZERO, || false));
	}
}
