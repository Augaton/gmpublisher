use byteorder::{LittleEndian, WriteBytesExt};
use lazy_static::lazy_static;
use rayon::ThreadPool;
use std::{
	collections::{BTreeMap, BTreeSet, HashMap, LinkedList},
	fs::{self, File},
	io::{BufWriter, Seek, Write},
	path::{Path, PathBuf},
	time::SystemTime,
};

use path_slash::PathExt;
use walkdir::WalkDir;

use crate::{transactions::Transaction, GMAFile, NTStringWriter};

use super::{whitelist, GMAError, GMAMetadata};

use super::GMA_HEADER;

lazy_static! {
	static ref THREAD_POOL: ThreadPool = thread_pool!();
}

impl NTStringWriter for BufWriter<File> {}

/// Lists the files of an addon with their path relative to its directory, except the ignored ones.
/// The preview and the GMA both rely on it, so that what is shown is what gets published.
///
/// Links are followed, including Windows junctions. Anything that can't be read, such as a broken link
/// or a link to one of its parents, is returned as an error with its path.
pub fn addon_files<'a>(root: &'a Path, ignore: &'a [String]) -> impl Iterator<Item = Result<(PathBuf, String), PathBuf>> + 'a {
	WalkDir::new(root).follow_links(true).into_iter().filter_map(move |entry| {
		let (path, readable) = match entry {
			Ok(entry) if entry.file_type().is_file() => (entry.into_path(), true),
			Ok(_) => return None,
			Err(err) => (err.path().unwrap_or(root).to_path_buf(), false),
		};

		let relative_path = path.strip_prefix(root).ok()?.to_slash_lossy();
		if !whitelist::filter_default_ignored(&relative_path) || whitelist::is_ignored(&relative_path, ignore) {
			return None;
		}

		Some(if readable { Ok((path, relative_path)) } else { Err(path) })
	})
}

impl GMAFile {
	pub fn write(&self) -> Result<BufWriter<File>, GMAError> {
		Ok(BufWriter::new(File::create(&self.path)?))
	}

	pub fn create<P: AsRef<Path>>(&self, src_path: P, transaction: Transaction) -> Result<(), GMAError> {
		let mut f = self.write()?;

		let src_path = src_path.as_ref();

		let metadata = self.metadata.as_ref().expect("Expected metadata to be set");
		let ignore = metadata.ignore().map(Vec::as_slice).unwrap_or_default();

		let (title, addon_json) = match metadata {
			GMAMetadata::Legacy { title, .. } => (title.as_str(), None),
			GMAMetadata::Standard { title, .. } => (title.as_str(), Some(metadata)),
		};

		f.write_all(GMA_HEADER)?;

		f.write_u8(3)?; // gma version

		// steamid [unused]
		f.write_u64::<LittleEndian>(0)?;

		// timestamp [unused]
		f.write_u64::<LittleEndian>(match SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
			Ok(unix) => unix.as_secs(),
			Err(_) => 0,
		})?;

		// required content [unused]
		f.write_u8(0)?;

		// addon name
		f.write_nt_string(title)?;

		// addon description
		match addon_json {
			Some(addon_json) => f.write_nt_string(serde_json::ser::to_string(addon_json).as_deref().unwrap())?,
			None => f.write_nt_string("Description")?,
		};

		// addon author [unused]
		f.write_nt_string("Author Name")?;

		// addon version [unused]
		f.write_i32::<LittleEndian>(1)?;

		// file list
		let mut file_list: BTreeMap<String, (usize, u64, Box<[u8]>)> = BTreeMap::new();
		let (rx, total) = {
			let (tx, rx) = crossbeam::channel::unbounded();

			let mut total = 0.;
			for file in addon_files(src_path, ignore) {
				if transaction.aborted() {
					break;
				}

				let (path, relative_path) = match file {
					Ok((path, relative_path)) => (path, relative_path.to_lowercase()),
					Err(path) => {
						transaction.error("ERR_PATH_IO_ERROR", path.display().to_string());
						break;
					}
				};

				if !whitelist::check(&relative_path) {
					transaction.data(("ERR_WHITELIST", relative_path));
					continue;
				}

				// Paths are lowercased, so two files on a case-sensitive file system can share the same entry
				let entry = (0, 0, Vec::new().into_boxed_slice());
				if file_list.insert(relative_path.clone(), entry).is_some() {
					transaction.error(format!("ERR_DUPLICATE_ENTRIES:{}", relative_path), turbonone!());
					break;
				}

				let tx = tx.clone();
				let transaction = transaction.clone();
				THREAD_POOL.spawn(move || {
					if transaction.aborted() {
						return;
					}

					let contents = match fs::read(&path) {
						Ok(contents) => contents,
						Err(_) => return transaction.error("ERR_PATH_IO_ERROR", path.display().to_string()),
					};

					let mut crc32 = crc32fast::Hasher::new();
					crc32.reset();
					crc32.update(&contents);
					let crc32 = crc32.finalize();

					// The receiver is gone if writing the GMA failed
					tx.send((relative_path.into_boxed_str(), contents.into_boxed_slice(), crc32)).ok();
				});

				total += 1.;
			}

			(rx, total)
		};

		let mut cursor = f.stream_position()?;
		file_list.iter_mut().enumerate().for_each(|(i, (path, (idx, pos, _)))| {
			*pos = cursor;
			*idx = i + 1;
			cursor += 4 + path.len() as u64 + 1 + 8 + 4; // index + path + null + size + crc32
		});

		let mut i_f: f64 = 0.;
		while let Ok((path, contents, crc32)) = rx.recv() {
			let (i, cursor, read_contents) = file_list.get_mut(&*path).unwrap();

			*read_contents = contents;

			let contents = &**read_contents;

			f.seek(std::io::SeekFrom::Start(*cursor))?;
			f.write_u32::<LittleEndian>(*i as u32)?;
			f.write_all(path.as_bytes())?;
			f.write_u8(0)?;
			f.write_i64::<LittleEndian>(contents.len() as i64)?;
			f.write_u32::<LittleEndian>(crc32)?;

			i_f += 1.;
			transaction.progress(i_f / total);
		}

		// Either cancelled by the user, or an entry failed and the error has already been sent
		if transaction.aborted() {
			return Err(GMAError::Cancelled);
		}

		f.seek(std::io::SeekFrom::Start(cursor))?;
		f.write_u32::<LittleEndian>(0)?;

		for (_, (_, _, contents)) in file_list {
			f.write_all(&contents)?;
		}

		let written = f.buffer();

		let mut crc32 = crc32fast::Hasher::new();
		crc32.reset();
		crc32.update(written);
		let crc32 = crc32.finalize();

		f.write_u32::<LittleEndian>(crc32)?;

		// Dropping the writer would ignore the error, and a full disk would publish a truncated GMA
		f.flush()?;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::gma::GMAFilePointers;

	fn pack(name: &str, ignore: &[&str], files: &[&str], transaction: Transaction) -> Result<Vec<String>, GMAError> {
		let root = std::env::temp_dir().join(format!("gmpublisher_test_{}_{}", std::process::id(), name));
		let src = root.join("src");
		for file in files {
			let path = src.join(file);
			fs::create_dir_all(path.parent().unwrap()).unwrap();
			fs::write(path, file).unwrap();
		}

		let gma = GMAFile {
			path: root.join("out.gma"),
			size: 0,
			id: None,
			metadata: Some(GMAMetadata::Standard {
				title: "Test".to_string(),
				addon_type: "tool".to_string(),
				tags: vec![],
				ignore: ignore.iter().map(|glob| glob.to_string()).collect(),
			}),
			entries: None,
			pointers: GMAFilePointers::default(),
			version: 3,
			extracted_name: String::new(),
			modified: None,
			membuffer: None,
		};

		let result = gma.create(&src, transaction).and_then(|_| {
			let mut gma = GMAFile::open(&gma.path)?;
			gma.entries()?;
			let mut entries: Vec<String> = gma.entries.unwrap().into_keys().collect();
			entries.sort();
			Ok(entries)
		});
		fs::remove_dir_all(root).unwrap();
		result
	}

	#[test]
	fn ignored_files_are_not_packed_whatever_their_case() {
		let entries = pack("ignore", &["lua/Dev/*"], &["lua/Dev/secret.lua", "lua/ok.lua"], transaction!());
		assert_eq!(entries.unwrap(), ["lua/ok.lua"]);
	}

	#[test]
	#[cfg(target_os = "linux")] // needs a case-sensitive file system
	fn case_collision_is_an_error() {
		let transaction = transaction!();
		assert!(pack("collision", &[], &["lua/Foo.lua", "lua/foo.lua"], transaction.clone()).is_err());
		assert!(transaction.aborted());
	}

	#[test]
	#[cfg(unix)]
	fn links_are_followed_and_broken_ones_reported() {
		use std::os::unix::fs::symlink;

		let root = std::env::temp_dir().join(format!("gmpublisher_test_{}_links", std::process::id()));
		let (addon, elsewhere) = (root.join("addon"), root.join("elsewhere"));
		fs::create_dir_all(addon.join("lua")).unwrap();
		fs::create_dir_all(&elsewhere).unwrap();
		fs::write(addon.join("lua/a.lua"), "a").unwrap();
		fs::write(elsewhere.join("b.lua"), "b").unwrap();
		symlink(&elsewhere, addon.join("lua/dir")).unwrap();
		symlink(elsewhere.join("b.lua"), addon.join("lua/file.lua")).unwrap();

		let list = |ignore: &[&str]| {
			let ignore: Vec<String> = ignore.iter().map(|glob| glob.to_string()).collect();
			let files: Result<Vec<_>, _> = addon_files(&addon, &ignore).collect();
			files.map(|files| {
				let mut files: Vec<String> = files.into_iter().map(|(_, relative_path)| relative_path).collect();
				files.sort();
				files
			})
		};

		let followed = list(&[]);
		symlink(root.join("missing"), addon.join("lua/broken.lua")).unwrap();
		let broken = list(&[]);
		let ignored = list(&["lua/broken.lua"]);
		fs::remove_file(addon.join("lua/broken.lua")).unwrap();
		symlink(&addon, addon.join("lua/loop")).unwrap();
		let looping = list(&[]);
		fs::remove_dir_all(&root).unwrap();

		let expected = ["lua/a.lua", "lua/dir/b.lua", "lua/file.lua"];
		assert_eq!(followed.unwrap(), expected);
		assert_eq!(broken, Err(addon.join("lua/broken.lua")));
		assert_eq!(ignored.unwrap(), expected);
		assert_eq!(looping, Err(addon.join("lua/loop")));
	}

	#[test]
	fn cancelled_transaction_stops_packing() {
		let transaction = transaction!();
		transaction.cancel();
		assert!(matches!(pack("cancel", &[], &["lua/ok.lua"], transaction), Err(GMAError::Cancelled)));
	}
}
