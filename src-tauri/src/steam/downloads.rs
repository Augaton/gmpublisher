use parking_lot::{Condvar, Mutex};
use rayon::ThreadPool;

use std::{
	collections::HashSet, path::PathBuf, sync::{atomic::AtomicBool, mpsc, Arc}
};

use steamworks::{ClientManager, FileType, ItemState, PublishedFileId, QueryResults, SteamError, UGC};

use super::{wait_answer, Steam, ANSWER_TIMEOUT, RESULTS_PER_PAGE};

use crate::{
	gma::{ExtractDestination, ExtractGMAMut},
	transaction,
	transactions::Transaction,
	webview_emit, GMAFile, GMOD_APP_ID,
};

lazy_static! {
	pub static ref DOWNLOADS: Downloads = Downloads::init();
	static ref THREAD_POOL: ThreadPool = thread_pool!();
}

#[derive(Debug)]
pub struct DownloadInner {
	item: PublishedFileId,
	transaction: Transaction,
	sent_total: AtomicBool,
	extract_destination: ExtractDestination,
}
impl std::hash::Hash for DownloadInner {
	fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
		self.item.hash(state);
	}
}
impl Eq for DownloadInner {}
impl PartialEq for DownloadInner {
	fn eq(&self, other: &Self) -> bool {
		self.item == other.item
	}
}
impl std::ops::Deref for DownloadInner {
	type Target = PublishedFileId;
	fn deref(&self) -> &Self::Target {
		&self.item
	}
}
pub type Download = Arc<DownloadInner>;

pub struct IDList {
	inner: Vec<PublishedFileId>,
}
impl From<IDList> for Vec<PublishedFileId> {
	fn from(val: IDList) -> Self {
		val.inner
	}
}
impl From<PublishedFileId> for IDList {
	fn from(id: PublishedFileId) -> Self {
		IDList { inner: vec![id] }
	}
}
impl From<Vec<PublishedFileId>> for IDList {
	fn from(ids: Vec<PublishedFileId>) -> Self {
		IDList { inner: ids }
	}
}

/// What an ID entered by the user turns out to be.
#[derive(Debug, PartialEq)]
enum Found {
	Addon,
	Collection(Vec<PublishedFileId>),
	Nothing,
}

/// Finds the addons to download among `ids` and, recursively, in the collections. Each collection item is reported once.
/// `query` is called with at most `RESULTS_PER_PAGE` IDs, which is the most that Steam accepts.
fn find_addons<Q, F>(mut ids: Vec<PublishedFileId>, mut query: Q, mut report: F)
where
	Q: FnMut(&[PublishedFileId]) -> Result<Vec<Found>, SteamError>,
	F: FnMut(PublishedFileId, Result<Found, SteamError>),
{
	let mut seen: HashSet<PublishedFileId> = ids.iter().copied().collect();
	while !ids.is_empty() {
		let page: Vec<PublishedFileId> = ids.drain(..ids.len().min(RESULTS_PER_PAGE)).collect();
		match query(&page) {
			Ok(found) => {
				for (id, found) in page.into_iter().zip(found) {
					if let Found::Collection(children) = &found {
						ids.extend(children.iter().copied().filter(|child| seen.insert(*child)));
					}
					report(id, Ok(found));
				}
			}
			Err(error) => {
				for id in page {
					report(id, Err(error));
				}
			}
		}
	}
}

impl Steam {
	fn query_downloads(&'static self, ids: &[PublishedFileId]) -> Result<Vec<Found>, SteamError> {
		if !self.connected() {
			return Err(SteamError::NoConnection);
		}

		let (tx, rx) = mpsc::channel();
		let count = ids.len() as u32;
		self.client()
			.ugc()
			.query_items(ids.to_vec())
			.map_err(|_| SteamError::Generic)?
			.include_children(true)
			.fetch(move |results: Result<QueryResults<'_>, SteamError>| {
				let found = results.map(|results| {
					(0..count)
						.map(|i| match results.get(i) {
							Some(item) if item.file_type == FileType::Collection => Found::Collection(results.get_children(i).unwrap_or_default()),
							Some(_) => Found::Addon,
							None => Found::Nothing,
						})
						.collect::<Vec<_>>()
				});
				let _ = tx.send(found);
			});
		wait_answer(&rx, ANSWER_TIMEOUT)
	}
}

pub struct Downloads {
	downloading: Mutex<Vec<Download>>,
	watchdog: Condvar,
}
impl Downloads {
	fn init() -> Self {
		Self {
			downloading: Mutex::new(Vec::new()),
			watchdog: Condvar::new(),
		}
	}

	fn extract(folder: PathBuf, item: PublishedFileId, extract_destination: ExtractDestination) {
		THREAD_POOL.spawn(move || {
			let transaction = transaction!();
			transaction.status("locating");

			webview_emit!("ExtractionStarted", (transaction.id, turbonone!(), turbonone!(), Some(item)));

			let mut gma = if folder.is_dir() {
				let mut gma_path = None;

				if let Ok(read_dir) = folder.read_dir() {
					for entry in read_dir.flatten() {
						if !crate::path::has_extension(entry.path(), "gma") {
							continue;
						}
						if gma_path.is_some() {
							// TODO better handling here - just include the extra files in the addon
							gma_path = None;
							break;
						} else {
							gma_path = Some(entry.path());
						}
					}
				}

				if let Some(path) = gma_path {
					match GMAFile::open(path) {
						Ok(gma) => gma,
						Err(err) => return transaction.error(err.to_string(), turbonone!()),
					}
				} else {
					return transaction.error("ERR_DOWNLOAD_MISSING", turbonone!());
				}
			} else if folder.is_file() && crate::path::has_extension(&folder, "bin") {
				match GMAFile::open(&folder) {
					Ok(gma) => gma,
					Err(_) => {
						transaction.status("decompressing");
						match GMAFile::decompress(folder, transaction.clone()) {
							Ok(gma) => {
								transaction.progress_reset();
								gma
							}
							Err(err) => return transaction.error(err.to_string(), turbonone!()),
						}
					}
				}
			} else {
				return transaction.error("ERR_DOWNLOAD_MISSING", turbonone!());
			};

			gma.id = Some(item);

			transaction.status("reading_metadata");
			transaction.data((Some(gma.metadata.as_ref().map(|metadata| metadata.title().to_owned())), gma.size));

			if let Err(err) = gma.extract(extract_destination, &transaction, false, true) {
				transaction.error(err.to_string(), turbonone!());
			}
		});
	}

	/// Shows a download that can't start.
	fn failed<D: serde::Serialize + Send + 'static>(item: PublishedFileId, error: &str, data: D) {
		let transaction = transaction!();
		webview_emit!("DownloadStarted", transaction.id);
		transaction.data((0, item));
		transaction.error(error, data);
	}

	fn push_download(ugc: &UGC<ClientManager>, pending: &mut Vec<Download>, extract_destination: &ExtractDestination, item: PublishedFileId) {
		let state = ugc.item_state(item);
		// Steam only keeps track of the updates of the items that the user is subscribed to. The others stay in its cache
		// for some time, and may be out of date: ask for them again, which only downloads what has changed.
		if state.contains(ItemState::INSTALLED | ItemState::SUBSCRIBED) && !state.intersects(ItemState::NEEDS_UPDATE) {
			if let Some(info) = ugc.item_install_info(item) {
				Downloads::extract(PathBuf::from(info.folder), item, extract_destination.clone());
			} else {
				Downloads::failed(item, "ERR_DOWNLOAD_MISSING", turbonone!());
			}
		} else {
			let download = Arc::new(DownloadInner {
				item,
				sent_total: AtomicBool::new(false),
				transaction: transaction!(),
				extract_destination: extract_destination.clone(),
			});

			webview_emit!("DownloadStarted", download.transaction.id);
			download.transaction.data((0, item));

			pending.push(download);
		}
	}

	pub fn download<IDs: Into<IDList>>(&self, ids: IDs) {
		let ids: Vec<PublishedFileId> = ids.into().into();

		if !steam!().initialized() {
			for item in ids {
				Downloads::failed(item, "ERR_STEAM_ERROR", SteamError::NoConnection.to_string());
			}
			return;
		}

		let extract_destination = app_data!().settings.read().extract_destination.to_owned();

		// The items that were already fetched are addons, the others may be collections
		let (addons, unknown): (Vec<_>, Vec<_>) = match steam!().workshop.try_read_for(std::time::Duration::from_millis(51)) {
			Some(workshop) => ids.into_iter().partition(|id| workshop.0.contains(id)),
			None => (Vec::new(), ids),
		};

		let mut pending = Vec::with_capacity(addons.len() + unknown.len());
		let ugc = steam!().client().ugc();

		find_addons(
			unknown,
			|ids| steam!().query_downloads(ids),
			|item, found| match found {
				Ok(Found::Addon) => {
					steam!().fetch_workshop_items(vec![item]);
					Downloads::push_download(&ugc, &mut pending, &extract_destination, item);
				}
				Ok(Found::Collection(children)) => steam!().fetch_workshop_items(children),
				Ok(Found::Nothing) => Downloads::failed(item, "ERR_ITEM_NOT_FOUND", turbonone!()),
				Err(error) => Downloads::failed(item, "ERR_STEAM_ERROR", error.to_string()),
			},
		);

		for item in addons {
			Downloads::push_download(&ugc, &mut pending, &extract_destination, item);
		}

		if !pending.is_empty() {
			self.downloading.lock().append(&mut pending);
			self.watchdog.notify_one();
		}
	}

	pub(super) fn watchdog() {
		let in_progress: Arc<Mutex<Vec<Arc<DownloadInner>>>> = Arc::new(Mutex::new(vec![]));
		let in_progress_ref = in_progress.clone();
		let _cb = steam!().register_callback(move |result: steamworks::DownloadItemResult| {
			if result.app_id == GMOD_APP_ID {
				let mut in_progress = in_progress_ref.lock();
				if let Ok(pos) = in_progress.binary_search_by_key(&result.published_file_id.0, |download| download.0) {
					let download = in_progress.remove(pos);
					if download.transaction.aborted() {
						return;
					}
					if let Some(error) = result.error {
						dprintln!("ISteamUGC Download ERROR: {:?}", download.item);
						download.transaction.error("ERR_STEAM_ERROR", error);
					} else if let Some(info) = steam!().client().ugc().item_install_info(result.published_file_id) {
						dprintln!("ISteamUGC Download SUCCESS: {:?}", download.item);
						download.transaction.finished(turbonone!());
						Downloads::extract(PathBuf::from(info.folder), download.item, download.extract_destination.clone());
					} else {
						dprintln!("ISteamUGC Download MISSING: {:?}", download.item);
						download.transaction.error("ERR_DOWNLOAD_MISSING", turbonone!());
					}
				} else {
					dprintln!("ISteamUGC Download ???: {:?}", result.published_file_id);
				}
			}
		});

		loop {
			let downloading = {
				let mut downloading = DOWNLOADS.downloading.lock();
				while downloading.is_empty() {
					DOWNLOADS.watchdog.wait(&mut downloading);
				}
				std::mem::take(&mut *downloading)
			};

			let ugc = steam!().client().ugc();

			{
				let mut in_progress = in_progress.lock();
				in_progress.reserve(downloading.len());

				for download in downloading {
					let pos = match in_progress.binary_search_by_key(&download.item, |x| x.item) {
						// Already downloading
						Ok(_) => {
							if !download.transaction.aborted() {
								download.transaction.finished(turbonone!());
							}
							continue;
						}
						Err(pos) => pos,
					};

					if !ugc.download_item(download.item, true) {
						download.transaction.error("ERR_DOWNLOAD_FAILED", turbonone!());
						continue;
					} else {
						dprintln!("Starting ISteamUGC Download for {:?}", download.item);
					}

					in_progress.insert(pos, download);
				}
			}

			loop {
				// Start the new downloads right away, the current ones can be stuck behind something else in Steam
				if !DOWNLOADS.downloading.lock().is_empty() {
					break;
				}
				if let Some(mut in_progress) = in_progress.try_lock() {
					if in_progress.is_empty() {
						break;
					} else {
						let mut i = 0;
						while i < in_progress.len() {
							let download = &in_progress[i];
							if download.transaction.aborted() {
								in_progress.remove(i);
								continue;
							} else if let Some((current, total)) = ugc.item_download_info(download.item) {
								if total > 0 {
									if !download.sent_total.fetch_or(true, std::sync::atomic::Ordering::SeqCst) {
										download.transaction.data((1, total));
									}
									download.transaction.progress(current as f64 / total as f64);
								}
							}
							i += 1;
						}
					}
				}
				sleep_ms!(50);
			}
		}
	}
}

#[tauri::command]
pub fn workshop_download(ids: Vec<PublishedFileId>) {
	downloads!().download(ids);
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ids(ids: impl IntoIterator<Item = u64>) -> Vec<PublishedFileId> {
		ids.into_iter().map(PublishedFileId).collect()
	}

	#[test]
	fn large_collections_are_queried_in_pages() {
		let mut pages = Vec::new();
		let mut addons = Vec::new();
		find_addons(
			ids([1]),
			|page| {
				pages.push(page.len());
				Ok(page
					.iter()
					.map(|id| match id.0 {
						1 => Found::Collection(ids(2..=121)),
						2 => Found::Collection(ids([1, 2, 3, 500])), // contains itself and its parent
						_ => Found::Addon,
					})
					.collect())
			},
			|id, found| {
				if found == Ok(Found::Addon) {
					addons.push(id.0);
				}
			},
		);

		assert_eq!(pages, [1, 50, 50, 21]);
		addons.sort_unstable();
		assert_eq!(addons, (3..=121).chain([500]).collect::<Vec<_>>());
	}

	#[test]
	fn every_item_of_a_failed_query_is_reported() {
		let mut failed = Vec::new();
		find_addons(
			ids(1..=60),
			|page| if page.len() == 50 { Err(SteamError::Timeout) } else { Ok(page.iter().map(|_| Found::Nothing).collect()) },
			|id, found| {
				if found == Err(SteamError::Timeout) {
					failed.push(id.0);
				}
			},
		);
		assert_eq!(failed, (1..=50).collect::<Vec<_>>());
	}
}
