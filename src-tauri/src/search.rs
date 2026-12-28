use std::{
	cmp::Reverse,
	collections::HashMap,
	path::PathBuf,
};

use parking_lot::RwLock;
use rayon::prelude::*;
use serde::Serialize;
use steamworks::PublishedFileId;

use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};

use crate::{webview::Addon, GMAFile, WorkshopItem};

const MAX_RESULTS: usize = 10;

#[derive(Clone, Serialize, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
#[serde(tag = "source", content = "association")]
pub enum SearchItemSource {
	InstalledAddons(PathBuf, Option<PublishedFileId>),
	MyWorkshop(PublishedFileId),
}

#[derive(Debug)]
pub struct SearchItem {
	label: String,
	terms: Vec<String>,
	timestamp: u64,
}

pub trait Searchable {
	fn search_item(&self) -> (SearchItemSource, SearchItem);
}
impl Searchable for WorkshopItem {
	fn search_item(&self) -> (SearchItemSource, SearchItem) {
		let mut terms = self.tags.clone();
		terms.push(self.id.0.to_string());
		if let Some(steamid) = &self.steamid {
			terms.push(steamid.raw().to_string());
			terms.push(steamid.steamid32());
		}

		let item = SearchItem {
			label: self.title.to_owned(),
			terms,
			timestamp: self.time_updated as u64,
		};
		(SearchItemSource::MyWorkshop(self.id), item)
	}
}
impl Searchable for GMAFile {
	fn search_item(&self) -> (SearchItemSource, SearchItem) {
		let (label, mut terms) = match &self.metadata {
			Some(metadata) => {
				let mut terms = metadata.tags().cloned().unwrap_or_default();
				terms.extend(metadata.addon_type().map(str::to_owned));
				(metadata.title().to_owned(), terms)
			}
			None => (self.extracted_name.to_owned(), Vec::new()),
		};
		terms.extend(self.id.map(|id| id.0.to_string()));

		let path = dunce::canonicalize(&self.path).unwrap_or_else(|_| self.path.to_owned());
		let item = SearchItem {
			label,
			terms,
			timestamp: self.modified.unwrap_or(0),
		};
		(SearchItemSource::InstalledAddons(path, self.id), item)
	}
}

/// The label and the source of an addon
type SearchResult = (String, SearchItemSource);

#[derive(Default)]
struct Index {
	/// By source, so that an addon that is added again replaces itself
	items: HashMap<SearchItemSource, SearchItem>,
	/// The titles on the Workshop, which can be different from those in the files of the installed addons
	titles: HashMap<PublishedFileId, String>,
}

pub struct Search {
	index: RwLock<Index>,
	matcher: SkimMatcherV2,
}
impl Search {
	pub fn init() -> Search {
		Self {
			index: RwLock::default(),
			matcher: SkimMatcherV2::default().ignore_case().use_cache(true),
		}
	}

	pub fn add<V: Searchable>(&self, item: &V) {
		let (source, item) = item.search_item();
		self.index.write().items.insert(source, item);
	}

	/// Replaces all the installed addons, as some of them may have been removed since the last time
	pub fn set_installed<'a>(&self, addons: impl Iterator<Item = &'a Addon>) {
		let addons: Vec<_> = addons.map(|addon| addon.installed().search_item()).collect();

		let items = &mut self.index.write().items;
		items.retain(|source, _| !matches!(source, SearchItemSource::InstalledAddons(..)));
		items.extend(addons);
	}

	pub fn set_workshop_titles(&self, titles: impl Iterator<Item = (PublishedFileId, String)>) {
		self.index.write().titles.extend(titles);
	}

	/// Returns the best matches
	pub fn find(&self, query: &str) -> Vec<SearchResult> {
		let index = self.index.read();
		let query_lowercase = query.to_lowercase();

		let mut matches: Vec<_> = index
			.items
			.par_iter()
			.filter_map(|(source, item)| {
				let title = match source {
					SearchItemSource::InstalledAddons(_, Some(id)) => index.titles.get(id),
					_ => None,
				};
				let score = title
					.into_iter()
					.chain([&item.label])
					.chain(&item.terms)
					.filter_map(|text| {
						let score = self.matcher.fuzzy_match(text, query)?;
						// The matcher prefers the first letters of several words: "My Awesome Pack" to "Bitmap" for "map"
						Some((text.to_lowercase().contains(&query_lowercase), score))
					})
					.max()?;
				Some((Reverse(score), Reverse(item.timestamp), title.unwrap_or(&item.label), source))
			})
			.collect();

		matches.par_sort_unstable();
		matches.truncate(MAX_RESULTS);

		matches
			.into_iter()
			.map(|(.., label, source)| (label.to_owned(), source.to_owned()))
			.collect()
	}

	pub fn clear(&self) {
		*self.index.write() = Index::default();
	}
}

#[tauri::command]
pub fn search(query: String) -> Vec<SearchResult> {
	game_addons!().discover_addons();
	search!().find(&query)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn workshop_item(id: u64, title: &str, time_updated: u32) -> WorkshopItem {
		WorkshopItem {
			title: title.to_string(),
			time_updated,
			..WorkshopItem::from(PublishedFileId(id))
		}
	}

	fn installed(path: &str, title: &str, id: Option<u64>) -> Addon {
		Addon::Installed(GMAFile {
			path: PathBuf::from(path),
			size: 0,
			id: id.map(PublishedFileId),
			metadata: Some(crate::GMAMetadata::Legacy {
				title: title.to_string(),
				description: String::new(),
			}),
			entries: None,
			pointers: Default::default(),
			version: 3,
			extracted_name: String::new(),
			modified: None,
			membuffer: None,
		})
	}

	fn labels(search: &Search, query: &str) -> Vec<String> {
		search.find(query).into_iter().map(|(label, _)| label).collect()
	}

	#[test]
	fn the_best_matches_come_first() {
		let search = Search::init();
		for i in 0..500 {
			search.add(&workshop_item(i, &format!("w{i} i r e m o d"), 2000 + i as u32));
		}
		search.add(&workshop_item(1000, "Wiremod", 1000));

		let results = search.find("wiremod");
		assert_eq!(results.len(), MAX_RESULTS);
		assert_eq!(results[0].0, "Wiremod");

	}

	#[test]
	fn with_the_same_score_the_last_updated_comes_first() {
		let search = Search::init();
		for (id, time_updated) in [(1, 1000), (2, 3000), (3, 2000)] {
			search.add(&workshop_item(id, "Map", time_updated));
		}
		let ids = search.find("map").into_iter().map(|(_, source)| source);
		assert!(ids.eq([2, 3, 1].map(|id| SearchItemSource::MyWorkshop(PublishedFileId(id)))));
	}

	#[test]
	fn an_updated_addon_is_found_once() {
		let search = Search::init();
		search.add(&workshop_item(1, "My addon", 1000));
		search.add(&workshop_item(2, "Something else", 1500));
		search.add(&workshop_item(1, "My new addon", 2000));

		assert_eq!(labels(&search, "addon"), ["My new addon"]);
	}

	#[test]
	fn installed_addons_are_replaced() {
		let search = Search::init();
		search.add(&workshop_item(9, "My addon", 1000));
		search.set_installed([installed("/a.gma", "Old addon", None)].iter());
		search.set_installed([installed("/b.gma", "Current addon", None)].iter());

		let mut found = labels(&search, "addon");
		found.sort();
		assert_eq!(found, ["Current addon", "My addon"]);
	}

	#[test]
	fn installed_addons_are_found_by_their_title_on_the_workshop() {
		let search = Search::init();
		search.set_workshop_titles([(PublishedFileId(1), "Renamed".to_string())].into_iter());
		search.set_installed([installed("/a.gma", "Original", Some(1)), installed("/b_1.gma", "Copy", Some(1))].iter());

		assert_eq!(labels(&search, "renamed"), ["Renamed", "Renamed"]);
		assert_eq!(labels(&search, "original"), ["Renamed"]);
	}

	/// Titles are received while the user is typing. This used to change the strings that the search was reading.
	#[test]
	fn titles_can_change_during_a_search() {
		let search = Search::init();
		let addons: Vec<Addon> = (0..50).map(|id| installed(&format!("/{id}.gma"), "First title", Some(id))).collect();
		search.set_installed(addons.iter());

		std::thread::scope(|scope| {
			scope.spawn(|| {
				for i in 0..200 {
					search.set_workshop_titles((0..50).map(|id| (PublishedFileId(id), format!("title {}", "x".repeat(i % 60)))));
				}
			});
			for _ in 0..200 {
				assert_eq!(labels(&search, "title").len(), MAX_RESULTS);
			}
		});
	}
}
