use std::{
	fs::{self, File},
	io::{BufWriter, Cursor, Read, SeekFrom},
	path::{Path, PathBuf},
	sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{app_data, transactions::Transaction};

use super::{whitelist, GMAEntry, GMAError, GMAFile, GMAMetadata, GMAReader};

use lazy_static::lazy_static;
use rayon::{
	iter::{IntoParallelRefIterator, ParallelIterator},
	ThreadPool,
};
use serde::{Deserialize, Serialize};

lazy_static! {
	pub static ref THREAD_POOL: ThreadPool = thread_pool!();
}

/// How much is decompressed between two updates of the progress
const DECOMPRESS_CHUNK: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum ExtractionOverwriteMode {
	Overwrite,
	#[default]
	Recycle,
	Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum ExtractDestination {
	#[default]
	Temp,
	Downloads,
	Addons,
	/// path/to/addon/*
	Directory(PathBuf),
	/// path/to/addon/addon_name_123456790/*
	NamedDirectory(PathBuf),
}
impl ExtractDestination {
	fn prepare<S: AsRef<str>>(self, extracted_name: S) -> PathBuf {
		use ExtractDestination::*;

		let push_extracted_name = |mut path: PathBuf| {
			path.push(extracted_name.as_ref());
			Some(path)
		};

		let recycle_existing = !matches!(self, Directory(_));

		let mut path = match self {
			Temp => None,

			Directory(path) => Some(path),

			Addons => app_data!().gmod_dir().map(|mut path| {
				path.push("GarrysMod");
				path.push("addons");
				path.push(extracted_name.as_ref());
				path
			}),

			Downloads => app_data!().downloads_dir().to_owned().and_then(push_extracted_name),

			NamedDirectory(path) => push_extracted_name(path),
		}
		.unwrap_or_else(|| push_extracted_name(app_data!().temp_dir().to_owned()).unwrap());

		if recycle_existing && path.exists() {
			let success = match &app_data!().settings.read().extract_overwrite_mode {
				ExtractionOverwriteMode::Overwrite => true,
				ExtractionOverwriteMode::Recycle => trash::delete(&path).is_ok(),
				ExtractionOverwriteMode::Delete => fs::remove_dir_all(&path).is_ok(),
			};
			if !success {
				let dir_name = path.file_name().unwrap().to_string_lossy().to_string();
				path.pop();

				let mut i: u8 = 0;
				while i < 255 {
					i += 1;

					path.push(format!("{} ({})", dir_name, i));

					if !path.exists() {
						break;
					} else {
						path.pop();
					}
				}
			}
		}

		path
	}
}

impl GMAFile {
	pub fn decompress<P: AsRef<Path>>(path: P, transaction: Transaction) -> Result<GMAFile, GMAError> {
		main_thread_forbidden!();

		let input = File::open(path.as_ref())?;

		let bytes_total = input.metadata()?.len();
		transaction.data((turbonone!(), bytes_total));

		let lzma_decoder = xz2::stream::Stream::new_lzma_decoder(u64::MAX).map_err(|err| {
			eprintln!("LZMA error: {err:?}");
			GMAError::LZMA
		})?;

		let mut xz_decoder = xz2::read::XzDecoder::new_stream(input, lzma_decoder);

		let mut output = Vec::with_capacity(bytes_total as usize);
		let result = loop {
			if transaction.aborted() {
				return Err(GMAError::Cancelled);
			}

			match xz_decoder.by_ref().take(DECOMPRESS_CHUNK).read_to_end(&mut output) {
				Ok(0) => break Ok(()),
				Ok(_) => {
					transaction.progress(xz_decoder.total_in() as f64 / bytes_total as f64);
					if output.len() as u64 > bytes_total {
						transaction.data((turbonone!(), output.len()));
					}
				}
				Err(err) => break Err(err),
			}
		};

		if let Err(err) = result {
			// No idea why, but XZ always errors with "corrupt xz stream" even when the decompression succeeds.
			// Maybe a difference in the way Gmod encoded the XZ stream?
			// Let's just check if the file has been fully read, then naively continue.
			let mut input = xz_decoder.into_inner();
			if input.read(&mut [0u8]).ok() != Some(0) {
				eprintln!("LZMA error: {err:#?}");
				return Err(GMAError::LZMA);
			}
		}

		output.shrink_to_fit();

		let decompressed_size = output.len() as u64;

		let mut gma = GMAFile::read_header(GMAReader::MemBuffer(Cursor::new(output.into())), path)?;
		gma.size = decompressed_size;

		Ok(gma)
	}

	fn stream_entry_bytes_with_transaction(
		handle: &mut GMAReader,
		entries_start: u64,
		entry_path: &PathBuf,
		entry: &GMAEntry,
		transaction: &Transaction,
	) -> Result<(), GMAError> {
		use std::io::Write;

		fs::create_dir_all(entry_path.with_file_name(""))?;
		let f = File::create(entry_path)?;

		handle.seek(SeekFrom::Start(entries_start + entry.index))?;

		let mut w = BufWriter::new(f);
		crate::stream_bytes_with_transaction(&mut **handle, &mut w, entry.size as usize, transaction)?;

		w.flush()?;

		Ok(())
	}

	fn stream_entry_bytes(handle: &mut GMAReader, entries_start: u64, entry_path: &PathBuf, entry: &GMAEntry) -> Result<(), GMAError> {
		use std::io::Write;

		fs::create_dir_all(entry_path.with_file_name(""))?;
		let f = File::create(entry_path)?;

		handle.seek(SeekFrom::Start(entries_start + entry.index))?;

		let mut w = BufWriter::new(f);
		crate::stream_bytes(&mut **handle, &mut w, entry.size as usize)?;

		w.flush()?;

		Ok(())
	}
}

/// Whether an entry can be opened with its default application.
/// A GMA can contain anything, and opening a program would run it, so only the file types allowed on the Workshop are.
fn is_safe_to_open(entry_path: &str) -> bool {
	whitelist::check(&entry_path.to_lowercase())
}

/// The files of a type or in a folder that the Workshop doesn't allow, such as programs.
/// Those that are common in addons and that gmpublisher ignores when it packs them, such as a readme, are expected.
fn unexpected_files<'a>(entry_paths: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
	let mut unexpected: Vec<&str> = entry_paths
		.filter(|path| {
			let path = path.to_lowercase();
			!whitelist::check(&path) && whitelist::filter_default_ignored(&path)
		})
		.map(String::as_str)
		.collect();
	unexpected.sort_unstable();
	unexpected
}

pub trait ExtractGMAImmut {
	fn extract(
		&self,
		dest: ExtractDestination,
		transaction: &Transaction,
		open_after_extract: bool,
	) -> Result<PathBuf, GMAError>;
	fn extract_entry(&self, entry_path: String, transaction: &Transaction, open_after_extract: bool) -> Result<PathBuf, GMAError>;
	fn extract_entry_with_handle(
		&self,
		entry_path: String,
		transaction: &Transaction,
		open_after_extract: bool,
		handle: Option<GMAReader>,
	) -> Result<PathBuf, GMAError>;
}
pub trait ExtractGMAMut {
	fn extract(
		&mut self,
		dest: ExtractDestination,
		transaction: &Transaction,
		open_after_extract: bool,
	) -> Result<PathBuf, GMAError>;
	fn extract_entry(&mut self, entry_path: String, transaction: &Transaction, open_after_extract: bool) -> Result<PathBuf, GMAError>;
}
impl ExtractGMAImmut for GMAFile {
	fn extract(
		&self,
		dest: ExtractDestination,
		transaction: &Transaction,
		open_after_extract: bool,
	) -> Result<PathBuf, GMAError> {
		let result = THREAD_POOL.install(move || {
			let dest_path = dest.prepare(&self.extracted_name);
			let entries_start = self.pointers.entries;

			let entries = self.entries.as_ref().unwrap();
			let entries_len_f = entries.len() as f64;

			self.read()?; // Don't waste time with the threads if the file fails to open

			let i = AtomicUsize::new(0);
			let failed = AtomicBool::new(false);

			entries.par_iter().try_for_each(|(entry_path, entry)| -> Result<(), GMAError> {
				let mut handle = self.read()?;

				if transaction.aborted() {
					return Err(GMAError::Cancelled);
				}

				let final_path = dest_path.join(entry_path);
				if !final_path.starts_with(&dest_path) {
					transaction.error("Illegal path", entry_path.clone());
				} else if let Err(err) = GMAFile::stream_entry_bytes(&mut handle, entries_start, &final_path, entry) {
					// Extract as many entries as possible, the error is returned once they are all done
					eprintln!("Failed to extract {}: {}", entry_path, err);
					failed.store(true, Ordering::Release);
				}

				let i = i.fetch_add(1, Ordering::AcqRel) + 1;
				transaction.progress((i as f64) / entries_len_f);

				Ok(())
			})?;

			if failed.into_inner() {
				return Err(GMAError::IOError);
			}

			let metadata = self.metadata.as_ref().unwrap();
			if let GMAMetadata::Standard { .. } = metadata {
				if let Ok(json) = serde_json::ser::to_string_pretty(metadata) {
					fs::create_dir_all(&dest_path)?;
					fs::write(dest_path.join("addon.json"), json.as_bytes())?;
				}
			}

			if !transaction.aborted() {
				let unexpected = unexpected_files(entries.keys());
				if !unexpected.is_empty() {
					eprintln!("{} has files that aren't allowed on the Workshop: {}", self.extracted_name, unexpected.join(", "));
					transaction.data(serde_json::json!({ "unexpectedFiles": unexpected }));
				}

				transaction.finished(dest_path.to_owned());

				if open_after_extract {
					crate::path::open(&dest_path);
				}
			}

			Ok(dest_path)
		});

		if let Err(ref error) = result {
			transaction.error(error.to_string(), turbonone!());
		}

		result
	}

	fn extract_entry_with_handle(
		&self,
		entry_path: String,
		transaction: &Transaction,
		open_after_extract: bool,
		handle: Option<GMAReader>,
	) -> Result<PathBuf, GMAError> {
		let mut base = app_data!().temp_dir().to_owned();
		base.push("gmpublisher");
		base.push(&self.extracted_name);

		let mut path = base.clone();
		path.push(&entry_path);

		if !path.starts_with(&base) {
			return Err(GMAError::FormatError);
		}

		let mut handle = match handle {
			Some(handle) => handle,
			None => self.read()?,
		};

		let entry = self
			.entries
			.as_ref()
			.expect("Expected entries to be read by this point")
			.get(&entry_path)
			.ok_or(GMAError::EntryNotFound)?;

		let result =
			GMAFile::stream_entry_bytes_with_transaction(&mut handle, self.pointers.entries, &path, entry, transaction).map(|_| path.to_owned());

		if let Err(ref error) = result {
			transaction.error(error.to_string(), turbonone!());
		} else if !transaction.aborted() {
			transaction.finished(path.to_owned());
			if open_after_extract {
				if is_safe_to_open(&entry_path) {
					crate::path::open(path);
				} else {
					crate::path::open_file_location(path);
				}
			}
		}

		result
	}

	fn extract_entry(&self, entry_path: String, transaction: &Transaction, open_after_extract: bool) -> Result<PathBuf, GMAError> {
		ExtractGMAImmut::extract_entry_with_handle(self, entry_path, transaction, open_after_extract, None)
	}
}
impl ExtractGMAMut for GMAFile {
	fn extract(
		&mut self,
		dest: ExtractDestination,
		transaction: &Transaction,
		open_after_extract: bool,
	) -> Result<PathBuf, GMAError> {
		THREAD_POOL.install(move || {
			if let Err(error) = self.entries() {
				transaction.error(error.to_string(), turbonone!());
				return Err(error);
			}
			(*self).extract(dest, transaction, open_after_extract)
		})
	}
	fn extract_entry(&mut self, entry_path: String, transaction: &Transaction, open_after_extract: bool) -> Result<PathBuf, GMAError> {
		THREAD_POOL.install(move || {
			let handle = self.entries()?;
			(*self).extract_entry_with_handle(entry_path, transaction, open_after_extract, handle)
		})
	}
}

#[tauri::command]
pub fn extract_gma(gma_path: PathBuf, dest: ExtractDestination) -> Option<u32> {
	let mut gma = GMAFile::open(gma_path).ok()?;
	gma.entries().ok()?;

	let transaction = transaction!();
	let id = transaction.id;

	rayon::spawn(move || {
		gma.extract(dest, &transaction, true).ok();
	});

	Some(id)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A GMA with two entries, `lua/a.lua` ("hello") and `lua/b.lua` ("world")
	fn gma_bytes() -> Vec<u8> {
		let mut bytes = b"GMAD\x03".to_vec();
		bytes.extend([0; 17]); // steamid, timestamp, required content
		bytes.extend(b"Test\0{\"type\":\"tool\",\"tags\":[]}\0Author\0\x01\0\0\0");
		for (i, path) in ["lua/a.lua", "lua/b.lua"].iter().enumerate() {
			bytes.extend((i as u32 + 1).to_le_bytes());
			bytes.extend(path.as_bytes());
			bytes.push(0);
			bytes.extend(5i64.to_le_bytes());
			bytes.extend(0u32.to_le_bytes());
		}
		bytes.extend(0u32.to_le_bytes());
		bytes.extend(b"helloworld");
		bytes
	}

	#[test]
	fn decompresses_legacy_downloads() {
		// Larger than a chunk, to go through several
		let mut bytes = gma_bytes();
		bytes.resize(DECOMPRESS_CHUNK as usize * 2 + 123, b'x');

		let options = xz2::stream::LzmaOptions::new_preset(1).unwrap();
		let encoder = xz2::stream::Stream::new_lzma_encoder(&options).unwrap();
		let mut compressed = Vec::new();
		xz2::read::XzEncoder::new_stream(&bytes[..], encoder)
			.read_to_end(&mut compressed)
			.unwrap();

		let path = std::env::temp_dir().join(format!("gmpublisher_test_lzma_{}.bin", std::process::id()));
		let decompress = |compressed: &[u8], transaction: Transaction| {
			fs::write(&path, compressed).unwrap();
			GMAFile::decompress(&path, transaction)
		};
		let complete = decompress(&compressed, transaction!());
		let corrupted = decompress(&[&compressed[..13], &[0xff; 4096][..]].concat(), transaction!());
		let cancelled = transaction!();
		cancelled.cancel();
		let cancelled = decompress(&compressed, cancelled);
		fs::remove_file(&path).unwrap();

		let mut gma = complete.unwrap();
		assert_eq!(gma.size, bytes.len() as u64);
		assert_eq!(gma.membuffer.as_ref().unwrap().as_ref(), &bytes[..]);
		gma.entries().unwrap();
		assert_eq!(gma.entries.unwrap().len(), 2);
		assert!(corrupted.is_err());
		assert!(matches!(cancelled, Err(GMAError::Cancelled)));
	}

	#[test]
	fn programs_are_not_safe_to_open() {
		for path in ["lua/autorun/a.lua", "LUA/A.LUA", "materials/a.png"] {
			assert!(is_safe_to_open(path), "{}", path);
		}
		for path in ["lua/readme.txt.exe", "lua/a.LNK", "lua/a.lua.bat", "lua/a.exe.", "setup.exe", "a.desktop"] {
			assert!(!is_safe_to_open(path), "{}", path);
		}
	}

	#[test]
	fn unexpected_files_are_reported() {
		let paths = ["lua/a.lua", "lua/bin/gmcl_a_win64.dll", "LUA/B.LUA", "README.md", "addon.json", "lua/a.lua.exe"].map(String::from);
		assert_eq!(unexpected_files(paths.iter()), ["lua/a.lua.exe", "lua/bin/gmcl_a_win64.dll"]);
	}

	#[test]
	fn truncated_entry_is_an_error_but_others_are_extracted() {
		let root = std::env::temp_dir().join(format!("gmpublisher_test_extract_{}", std::process::id()));
		let extract = |name: &str, bytes: &[u8]| {
			fs::create_dir_all(&root).unwrap();
			let path = root.join(name).with_extension("gma");
			fs::write(&path, bytes).unwrap();
			let dest = ExtractDestination::Directory(root.join(name));
			ExtractGMAMut::extract(&mut GMAFile::open(path).unwrap(), dest, &transaction!(), false)
		};

		let bytes = gma_bytes();
		let complete = extract("complete", &bytes);
		let truncated = extract("truncated", &bytes[..bytes.len() - 3]);
		let read = |path: &str| fs::read(root.join(path)).unwrap();
		let extracted = (read("complete/lua/a.lua"), read("complete/lua/b.lua"), read("truncated/lua/a.lua"));
		fs::remove_dir_all(&root).unwrap();

		assert!(complete.is_ok());
		assert!(matches!(truncated, Err(GMAError::IOError)));
		assert_eq!(extracted, (b"hello".to_vec(), b"world".to_vec(), b"hello".to_vec()));
	}
}
