use byteorder::{LittleEndian, WriteBytesExt};
use lazy_static::lazy_static;
use rayon::ThreadPool;
use std::{
	collections::{BTreeMap, BTreeSet, HashMap, LinkedList},
	fs::{self, File},
	io::{BufWriter, Seek, Write},
	path::Path,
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

impl GMAFile {
	pub fn write(&self) -> Result<BufWriter<File>, GMAError> {
		Ok(BufWriter::new(File::create(&self.path)?))
	}

	pub fn create<P: AsRef<Path>>(&self, src_path: P, transaction: Transaction) -> Result<(), GMAError> {
		let mut f = self.write()?;

		let src_path = src_path.as_ref();

		let metadata = self.metadata.as_ref().expect("Expected metadata to be set");
		let ignore = metadata.ignore().map(|ignore| ignore.to_vec().into_boxed_slice());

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

			let root_path_strip_len = src_path.to_string_lossy().len();

			let mut total = 0.;
			for (path, relative_path) in WalkDir::new(src_path).follow_links(false).into_iter().filter_map(|entry| {
				entry.ok().and_then(|entry| {
					if entry.file_type().is_file() {
						let path = entry.into_path();

						let relative_path = path.to_slash_lossy()[root_path_strip_len..].trim_matches('/').to_lowercase();

						if whitelist::check(&relative_path) {
							if let Some(ref ignore) = ignore {
								if whitelist::is_ignored(&relative_path, ignore) {
									return None;
								}
							}
							return Some((path, relative_path));
						} else {
							transaction.data(("ERR_WHITELIST", relative_path));
						}
					}
					None
				})
			}) {
				if transaction.aborted() {
					break;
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
						Err(_) => return transaction.error("ERR_PATH_IO_ERROR", path),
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
	fn cancelled_transaction_stops_packing() {
		let transaction = transaction!();
		transaction.cancel();
		assert!(matches!(pack("cancel", &[], &["lua/ok.lua"], transaction), Err(GMAError::Cancelled)));
	}
}
