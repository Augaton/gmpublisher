use serde::Serialize;
use std::{
	collections::{HashMap, HashSet},
	ops::DerefMut,
	path::PathBuf,
	sync::mpsc,
};

use steamworks::{PublishedFileId, QueryResult, QueryResults, SteamError, SteamId, UserList, UserListOrder};

use super::{users::SteamUser, wait_answer, Steam, ANSWER_TIMEOUT, RESULTS_PER_PAGE};

use crate::{webview::Addon, GMOD_APP_ID};

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopItem {
	pub id: PublishedFileId,
	pub title: String,
	pub owner: Option<SteamUser>,
	pub time_created: u32,
	pub time_updated: u32,
	pub description: Option<String>,
	pub score: f32,
	pub tags: Vec<String>,
	pub preview_url: Option<String>,
	pub subscriptions: u64,
	pub local_file: Option<PathBuf>,
	//pub search_title: String,
	#[serde(serialize_with = "super::serialize_opt_steamid", rename = "steamid64")]
	pub steamid: Option<SteamId>,

	pub dead: bool,
}
impl From<QueryResult> for WorkshopItem {
	fn from(result: QueryResult) -> Self {
		WorkshopItem {
			id: result.published_file_id,
			title: result.title.clone(),
			steamid: Some(result.owner),
			owner: None,
			time_created: result.time_created,
			time_updated: result.time_updated,
			description: Some(result.description), // TODO parse or strip bbcode?
			score: result.score,
			tags: result.tags,
			preview_url: None,
			subscriptions: 0,
			local_file: None,
			//search_title: result.title.to_lowercase(),
			dead: false,
		}
	}
}
impl From<PublishedFileId> for WorkshopItem {
	fn from(id: PublishedFileId) -> Self {
		WorkshopItem {
			id,
			title: id.0.to_string(),
			steamid: None,
			owner: None,
			time_created: 0,
			time_updated: 0,
			description: None,
			score: 0.,
			tags: Vec::with_capacity(0),
			preview_url: None,
			subscriptions: 0,
			local_file: None,
			//search_title: id.0.to_string(),
			dead: true,
		}
	}
}
impl WorkshopItem {
	/// `None` if Steam doesn't show this item, for example because it was deleted.
	fn from_results(results: &QueryResults<'_>, i: u32) -> Option<Self> {
		let mut item: WorkshopItem = results.get(i)?.into();
		item.preview_url = results.preview_url(i);
		item.subscriptions = results.statistic(i, steamworks::UGCStatisticType::Subscriptions).unwrap_or(0);
		Some(item)
	}
}
impl PartialEq for WorkshopItem {
	fn eq(&self, other: &Self) -> bool {
		if self.time_created == 0 {
			if self.time_updated == 0 {
				self.id.eq(&other.id)
			} else {
				self.time_updated.eq(&other.time_updated)
			}
		} else if other.time_created == 0 {
			self.id.eq(&other.id)
		} else {
			self.time_created.eq(&other.time_created)
		}
	}
}
impl Eq for WorkshopItem {}
impl PartialOrd for WorkshopItem {
	fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
		if self.time_created == 0 {
			if self.time_updated == 0 {
				self.id.partial_cmp(&other.id)
			} else {
				self.time_updated.partial_cmp(&other.time_updated)
			}
		} else if other.time_created == 0 {
			self.id.partial_cmp(&other.id)
		} else {
			self.time_created.partial_cmp(&other.time_created)
		}
	}
}

impl Ord for WorkshopItem {
	fn cmp(&self, other: &Self) -> std::cmp::Ordering {
		if self.time_created == 0 {
			if self.time_updated == 0 {
				self.id.cmp(&other.id)
			} else {
				self.time_updated.cmp(&other.time_updated)
			}
		} else if other.time_created == 0 {
			self.id.cmp(&other.id)
		} else {
			self.time_created.cmp(&other.time_created)
		}
	}
}

impl Steam {
	pub fn workshop_fetcher() {
		loop {
			sleep_ms!(50);

			if !steam!().connected() {
				continue;
			}

			let ids: Vec<PublishedFileId> = {
				let queue = &mut steam!().workshop.write_sync().1;
				let page = queue.len().min(RESULTS_PER_PAGE);
				queue.drain(..page).collect()
			};
			if ids.is_empty() {
				continue;
			}

			if let Err(error) = steam!().fetch_workshop_page(&ids) {
				// The interface asks for each item only once, and is still waiting for these
				eprintln!("[Steam] Failed to fetch {} Workshop items, retrying: {}", ids.len(), error);
				steam!().workshop.write_sync().1.extend(ids);
				sleep!(5);
			}
		}
	}

	fn fetch_workshop_page(&'static self, ids: &[PublishedFileId]) -> Result<(), SteamError> {
		let (tx, rx) = mpsc::channel();
		let count = ids.len() as u32;
		self.client()
			.ugc()
			.query_items(ids.to_vec())
			.map_err(|_| SteamError::Generic)?
			.allow_cached_response(600)
			.fetch(move |results: Result<QueryResults<'_>, SteamError>| {
				let items = results.map(|results| (0..count).map(|i| WorkshopItem::from_results(&results, i)).collect::<Vec<_>>());
				let _ = tx.send(items);
			});
		let items = wait_answer(&rx, ANSWER_TIMEOUT)?;

		search!().reserve(items.len());
		search!().dirty();
		let search_installed_addons = search!().installed_addons.write();

		for (item, id) in items.into_iter().zip(ids) {
			if let Some(item) = &item {
				if let Ok(pos) = search_installed_addons.binary_search_by(|x| match &x.source {
					crate::search::SearchItemSource::InstalledAddons(_, id) => id.as_ref().unwrap().cmp(&item.id),
					_ => unreachable!(),
				}) {
					let search_item = &search_installed_addons[pos];
					if search_item.label() != item.title {
						let terms = unsafe { &mut *search_item.terms.get() };
						let label = unsafe { &mut *search_item.label.get() };
						terms.push(std::mem::take(label));
						*label = item.title.to_owned();
					}
				}
			}

			self.workshop_channel.data(Addon::from(item.unwrap_or_else(|| WorkshopItem::from(*id))));
		}

		Ok(())
	}

	pub fn fetch_workshop_items(&'static self, ids: Vec<PublishedFileId>) {
		self.workshop.write(move |workshop| {
			let (cache, queue) = workshop.deref_mut();
			queue.reserve(ids.len());
			for id in ids.into_iter().filter(|id| cache.insert(*id)) {
				queue.push(id);
			}
		});
	}

	/// Waits for the current details of an item. `None` if Steam doesn't show it.
	pub fn fetch_workshop_item_sync(&'static self, id: PublishedFileId) -> Result<Option<WorkshopItem>, SteamError> {
		let (tx, rx) = mpsc::channel();
		self.client()
			.ugc()
			.query_item(id)
			.map_err(|_| SteamError::Generic)?
			.fetch(move |results: Result<QueryResults<'_>, SteamError>| {
				let _ = tx.send(results.map(|results| WorkshopItem::from_results(&results, 0)));
			});
		wait_answer(&rx, ANSWER_TIMEOUT)
	}

	/// One page of the addons that the user published or subscribed to, and how many there are in total.
	/// The error is meant to be shown by the interface.
	pub(super) fn browse_user_addons(&'static self, list: UserList, order: UserListOrder, page: u32) -> Result<(u32, Vec<WorkshopItem>), String> {
		let query = || {
			let (tx, rx) = mpsc::channel();
			let client = self.client_wait();
			client
				.ugc()
				.query_user(
					client.steam_id.account_id(),
					list,
					steamworks::UGCType::ItemsReadyToUse,
					order,
					steamworks::AppIDs::ConsumerAppId(GMOD_APP_ID),
					page,
				)
				.map_err(|_| SteamError::Generic)?
				.require_tag("addon")
				.fetch(move |results: Result<QueryResults<'_>, SteamError>| {
					let addons = results.map(|results| {
						let items = (0..results.returned_results()).filter_map(|i| WorkshopItem::from_results(&results, i));
						(results.total_results(), items.collect::<Vec<_>>())
					});
					let _ = tx.send(addons);
				});
			wait_answer(&rx, ANSWER_TIMEOUT)
		};
		query().map_err(|error: SteamError| format!("ERR_STEAM_ERROR:{error}"))
	}
}

#[tauri::command]
pub fn browse_my_workshop(page: u32) -> Result<(u32, Vec<Addon>), String> {
	let (total, items) = steam!().browse_user_addons(UserList::Published, UserListOrder::LastUpdatedDesc, page)?;
	for item in &items {
		search!().add(item);
	}
	Ok((total, items.into_iter().map(Addon::from).collect()))
}

#[tauri::command]
pub fn fetch_workshop_items(items: Vec<PublishedFileId>) {
	steam!().fetch_workshop_items(items);
}

#[tauri::command]
pub fn fetch_workshop_item(item: PublishedFileId) {
	steam!().fetch_workshop_items(vec![item]);
}

#[tauri::command]
pub fn workshop_item_channel() -> u32 {
	steam!().workshop_channel.id
}

pub fn free_caches() {
	*steam!().users.write_sync() = HashMap::new();
	*steam!().workshop.write_sync() = (HashSet::new(), Vec::new());
}
