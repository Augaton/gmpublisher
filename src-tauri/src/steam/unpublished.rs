//! Finds the addons whose files have changed since they were last published.

use std::{
	collections::HashMap,
	fs::File,
	io::{self, Read},
	path::{Path, PathBuf},
	time::SystemTime,
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use steamworks::PublishedFileId;

use crate::{
	gma::{addon_files, whitelist},
	GMAError, GMAFile,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Published {
	/// The checksum of the paths and the contents of the files that were published
	contents: u32,
	last_check: Option<Check>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Check {
	/// The checksum of the paths, the sizes and the dates of the files. Their contents are only read again when it changes.
	files: u32,
	changed: bool,
}

/// The path of each file in the GMA, and on the disk
type AddonFiles = Vec<(String, PathBuf)>;

fn list_files(dir: &Path, ignore: &[String]) -> Result<AddonFiles, PathBuf> {
	let mut files = addon_files(dir, ignore)
		.map(|file| file.map(|(path, relative_path)| (relative_path.to_lowercase(), path)))
		.collect::<Result<AddonFiles, PathBuf>>()?;
	files.retain(|(relative_path, _)| whitelist::check(relative_path));
	files.sort_unstable();
	Ok(files)
}

fn files_checksum(files: &AddonFiles) -> io::Result<u32> {
	let mut checksum = crc32fast::Hasher::new();
	for (relative_path, path) in files {
		let metadata = path.metadata()?;
		let modified = metadata.modified()?.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
		checksum.update(relative_path.as_bytes());
		checksum.update(&[0]);
		checksum.update(&metadata.len().to_le_bytes());
		checksum.update(&modified.as_nanos().to_le_bytes());
	}
	Ok(checksum.finalize())
}

/// `entries` are the path, the size and the checksum of each file, sorted by path
fn contents_checksum<'a>(entries: impl Iterator<Item = (&'a str, u64, u32)>) -> u32 {
	let mut checksum = crc32fast::Hasher::new();
	for (path, size, crc) in entries {
		checksum.update(path.as_bytes());
		checksum.update(&[0]);
		checksum.update(&size.to_le_bytes());
		checksum.update(&crc.to_le_bytes());
	}
	checksum.finalize()
}

fn read_contents_checksum(files: &AddonFiles) -> io::Result<u32> {
	let mut buf = vec![0; 256 * 1024];
	let mut entries = Vec::with_capacity(files.len());
	for (relative_path, path) in files {
		let mut file = File::open(path)?;
		let mut size = 0;
		let mut crc = crc32fast::Hasher::new();
		loop {
			match file.read(&mut buf) {
				Ok(0) => break,
				Ok(len) => {
					crc.update(&buf[..len]);
					size += len as u64;
				}
				Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
				Err(error) => return Err(error),
			}
		}
		entries.push((relative_path.as_str(), size, crc.finalize()));
	}
	Ok(contents_checksum(entries.into_iter()))
}

pub fn gma_contents_checksum(gma_path: &Path) -> Result<u32, GMAError> {
	let mut gma = GMAFile::open(gma_path)?;
	gma.entries()?;
	let mut entries: Vec<_> = gma.entries.iter().flatten().map(|(path, entry)| (path.as_str(), entry.size, entry.crc)).collect();
	entries.sort_unstable();
	Ok(contents_checksum(entries.into_iter()))
}

impl Published {
	/// Returns whether the files are different from those that were published
	fn check(&mut self, files: &AddonFiles) -> io::Result<bool> {
		let checksum = files_checksum(files)?;
		if let Some(Check { files, changed }) = self.last_check {
			if files == checksum {
				return Ok(changed);
			}
		}

		let changed = read_contents_checksum(files)? != self.contents;
		self.last_check = Some(Check { files: checksum, changed });
		Ok(changed)
	}
}

/// Changes what is known about the published addons. It is read again each time, as the command line can also change it.
fn update(change: impl FnOnce(&mut HashMap<PublishedFileId, Published>)) -> Result<(), anyhow::Error> {
	static UPDATING: Mutex<()> = parking_lot::const_mutex(());
	let _updating = UPDATING.lock();

	let mut published = load();
	change(&mut published);
	std::fs::create_dir_all(&*app_data!().user_data_dir())?;
	Ok(std::fs::write(path(), serde_json::to_vec(&published)?)?)
}

fn path() -> PathBuf {
	app_data!().user_data_dir().join("published.json")
}

/// Without this file, nothing is known until the next time each addon is published
fn load() -> HashMap<PublishedFileId, Published> {
	std::fs::read(path())
		.ok()
		.and_then(|contents| serde_json::from_slice(&contents).ok())
		.unwrap_or_default()
}

/// Remembers what was published
pub fn published(id: PublishedFileId, contents: u32) {
	let saved = update(|published| {
		published.insert(id, Published { contents, last_check: None });
	});
	if let Err(error) = saved {
		eprintln!("Failed to remember what was published: {}", error);
	}
}

/// Returns those of the addons whose files have changed since they were last published with this version or a later one
#[tauri::command]
pub fn unpublished_changes(ids: Vec<PublishedFileId>) -> Vec<PublishedFileId> {
	let mut published = load();
	let mut changed = Vec::new();
	let mut checks = Vec::new();

	for id in ids {
		let Some(published) = published.get_mut(&id) else { continue };
		let (dir, ignore) = {
			let settings = app_data!().settings.read();
			let Some(dir) = settings.my_workshop_local_paths.get(&id).filter(|dir| dir.is_dir()) else {
				continue;
			};
			let addon_ignore = settings.addon_ignore_globs.get(&id).into_iter().flatten();
			(dir.clone(), addon_ignore.chain(&settings.ignore_globs).cloned().collect::<Vec<_>>())
		};

		let result = list_files(&dir, &ignore)
			.map_err(|path| format!("can't read {}", path.display()))
			.and_then(|files| published.check(&files).map_err(|error| error.to_string()));
		match result {
			Ok(true) => changed.push(id),
			Ok(false) => {}
			Err(error) => {
				eprintln!("Failed to look for changes in {}: {}", dir.display(), error);
			}
		}
		checks.push((id, published.clone()));
	}

	if checks.is_empty() {
		return changed;
	}

	// Unless it was published again in the meantime
	let saved = update(|published| {
		for (id, checked) in checks {
			if let Some(published) = published.get_mut(&id).filter(|published| published.contents == checked.contents) {
				*published = checked;
			}
		}
	});
	if let Err(error) = saved {
		eprintln!("Failed to save the last check of the addons: {}", error);
	}

	changed
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::gma::{GMAFilePointers, GMAMetadata};
	use std::fs;

	#[test]
	fn only_different_contents_are_changes() {
		let root = std::env::temp_dir().join(format!("gmpublisher_test_unpublished_{}", std::process::id()));
		fs::remove_dir_all(&root).ok();
		let addon = root.join("addon");
		fs::create_dir_all(addon.join("lua/Autorun")).unwrap();
		fs::write(addon.join("lua/Autorun/a.lua"), "hello").unwrap();
		fs::write(addon.join("lua/b.lua"), "world").unwrap();
		fs::write(addon.join("notes.txt"), "not published").unwrap();

		let ignore = ["notes.txt".to_string()];
		let gma = GMAFile {
			path: root.join("a.gma"),
			size: 0,
			id: None,
			metadata: Some(GMAMetadata::Standard {
				title: "Test".to_string(),
				addon_type: "tool".to_string(),
				tags: vec![],
				ignore: ignore.to_vec(),
			}),
			entries: None,
			pointers: GMAFilePointers::default(),
			version: 3,
			extracted_name: String::new(),
			modified: None,
			membuffer: None,
		};
		let transaction = transaction!();
		gma.create(&addon, transaction.clone()).unwrap();
		transaction.cancel(); // or dropping it reports an error

		let mut published = Published {
			contents: gma_contents_checksum(&gma.path).unwrap(),
			last_check: None,
		};
		let mut check = || published.check(&list_files(&addon, &ignore).unwrap()).unwrap();

		assert!(!check(), "just published");

		// On Windows, a file written twice in a row can keep the same date, and the change would be missed
		let mut date = SystemTime::now();
		let mut write_b = |contents: &str| {
			date += std::time::Duration::from_secs(60);
			fs::write(addon.join("lua/b.lua"), contents).unwrap();
			File::options().write(true).open(addon.join("lua/b.lua")).unwrap().set_modified(date).unwrap();
		};

		write_b("world"); // as if it was downloaded again
		fs::write(addon.join("notes.txt"), "still not published").unwrap();
		assert!(!check(), "same contents");

		write_b("w0rld");
		assert!(check(), "modified");
		assert!(check(), "modified, without reading it again");
		write_b("world");
		assert!(!check(), "restored");

		fs::write(addon.join("lua/c.lua"), "").unwrap();
		assert!(check(), "added");
		fs::remove_file(addon.join("lua/c.lua")).unwrap();
		fs::remove_file(addon.join("lua/b.lua")).unwrap();
		assert!(check(), "removed");

		fs::remove_dir_all(root).unwrap();
	}
}
