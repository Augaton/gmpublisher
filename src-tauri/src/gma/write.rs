use byteorder::{LittleEndian, WriteBytesExt};
use lazy_static::lazy_static;
use rayon::{
	iter::{IntoParallelRefIterator, ParallelIterator},
	ThreadPool,
};
use std::{
	collections::{BTreeMap, BTreeSet, HashMap, LinkedList},
	fs::{self, File},
	io::{self, BufWriter, Cursor, ErrorKind, Read, Seek, SeekFrom, Write},
	path::{Path, PathBuf},
};

use path_slash::PathExt;
use walkdir::WalkDir;

use crate::{transactions::Transaction, GMAFile, NTStringWriter};

use super::{whitelist, GMAError, GMAMetadata};

use super::GMA_HEADER;

lazy_static! {
	static ref THREAD_POOL: ThreadPool = thread_pool!();
}

/// How many files are read in parallel, and how much of each. A batch is read while the previous one is written,
/// so this limits the memory used to two batches.
const READ_AHEAD_FILES: usize = 32;
const READ_AHEAD_SIZE: u64 = 1024 * 1024;
const COPY_BUFFER_SIZE: usize = 256 * 1024;

/// Opens a file and reads its start, which is all of it for most files
fn read_ahead(path: &Path) -> io::Result<impl Read> {
	let src = File::open(path)?;
	let mut start = Vec::new();
	(&src).take(READ_AHEAD_SIZE).read_to_end(&mut start)?;
	Ok(Cursor::new(start).chain(src))
}

fn read_batch(batch: &[(String, PathBuf)]) -> Vec<io::Result<impl Read>> {
	batch.par_iter().map(|(_, path)| read_ahead(path)).collect()
}

/// Appends a file to the GMA, and returns its size and its checksum. `contents_crc32` is the checksum of all the files.
/// Returns `None` if the transaction was cancelled, or if the file can't be read, in which case the error has been sent.
fn copy_file<R: Read>(
	path: &Path,
	src: io::Result<R>,
	f: &mut BufWriter<File>,
	buf: &mut [u8],
	contents_crc32: &mut crc32fast::Hasher,
	transaction: &Transaction,
) -> Result<Option<(u64, u32)>, GMAError> {
	let unreadable = |_| {
		transaction.error("ERR_PATH_IO_ERROR", path.display().to_string());
		Ok(None)
	};

	let mut src = match src {
		Ok(src) => src,
		Err(err) => return unreadable(err),
	};
	let mut size = 0;
	let mut crc32 = crc32fast::Hasher::new();
	while !transaction.aborted() {
		match src.read(buf) {
			Ok(0) => return Ok(Some((size, crc32.finalize()))),
			Ok(len) => {
				f.write_all(&buf[..len])?;
				crc32.update(&buf[..len]);
				contents_crc32.update(&buf[..len]); // much faster than combining the checksum of each file
				size += len as u64;
			}
			Err(err) if err.kind() == ErrorKind::Interrupted => {}
			Err(err) => return unreadable(err),
		}
	}
	Ok(None)
}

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
		let mut head = Vec::new(); // everything before the contents of the files

		let src_path = src_path.as_ref();

		let metadata = self.metadata.as_ref().expect("Expected metadata to be set");
		let ignore = metadata.ignore().map(Vec::as_slice).unwrap_or_default();

		let (title, addon_json) = match metadata {
			GMAMetadata::Legacy { title, .. } => (title.as_str(), None),
			GMAMetadata::Standard { title, .. } => (title.as_str(), Some(metadata)),
		};

		head.write_all(GMA_HEADER)?;

		head.write_u8(3)?; // gma version

		// steamid [unused]
		head.write_u64::<LittleEndian>(0)?;

		// timestamp [unused]
		// Without the current time, an addon that hasn't changed gives the same GMA, and Steam has nothing new to upload
		head.write_u64::<LittleEndian>(0)?;

		// required content [unused]
		head.write_u8(0)?;

		// addon name
		head.write_nt_string(title)?;

		// addon description
		match addon_json {
			Some(addon_json) => head.write_nt_string(serde_json::ser::to_string(addon_json).as_deref().unwrap())?,
			None => head.write_nt_string("Description")?,
		};

		// addon author [unused]
		head.write_nt_string("Author Name")?;

		// addon version [unused]
		head.write_i32::<LittleEndian>(1)?;

		// file list
		let mut file_list: BTreeMap<String, PathBuf> = BTreeMap::new();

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
			if file_list.insert(relative_path.clone(), path).is_some() {
				transaction.error(format!("ERR_DUPLICATE_ENTRIES:{}", relative_path), turbonone!());
				break;
			}
		}

		// The size and the checksum of a file are only known once it has been copied,
		// so the contents are written first, after the room that the list of entries needs
		let entries_size: usize = file_list.keys().map(|path| 4 + path.len() + 1 + 8 + 4).sum(); // index + path + null + size + crc32
		let contents_start = head.len() + entries_size + 4; // the list ends with a null index
		f.seek(SeekFrom::Start(contents_start as u64))?;

		let mut contents_crc32 = crc32fast::Hasher::new();
		let mut buf = vec![0; COPY_BUFFER_SIZE];
		let total = file_list.len() as f64;
		let file_list: Vec<(String, PathBuf)> = file_list.into_iter().collect();
		let mut i: u32 = 0;
		let mut batches = file_list.chunks(READ_AHEAD_FILES);
		let mut batch = batches.next().unwrap_or_default();
		let mut sources = THREAD_POOL.install(|| read_batch(batch));
		while !batch.is_empty() && !transaction.aborted() {
			let next_batch = batches.next().unwrap_or_default();
			let mut next_sources = Vec::new();
			THREAD_POOL.in_place_scope(|scope| {
				scope.spawn(|_| next_sources = read_batch(next_batch));

				for ((relative_path, path), src) in batch.iter().zip(sources) {
					let Some((size, crc32)) = copy_file(path, src, &mut f, &mut buf, &mut contents_crc32, &transaction)? else {
						break;
					};

					i += 1;
					head.write_u32::<LittleEndian>(i)?;
					head.write_nt_string(relative_path)?;
					head.write_i64::<LittleEndian>(size as i64)?;
					head.write_u32::<LittleEndian>(crc32)?;

					transaction.progress(i as f64 / total);
				}
				Ok::<_, GMAError>(())
			})?;
			batch = next_batch;
			sources = next_sources;
		}

		// Either cancelled by the user, or a file failed and the error has already been sent
		if transaction.aborted() {
			return Err(GMAError::Cancelled);
		}

		head.write_u32::<LittleEndian>(0)?;
		debug_assert_eq!(head.len(), contents_start);

		let mut crc32 = crc32fast::Hasher::new();
		crc32.update(&head);
		crc32.combine(&contents_crc32);
		f.write_u32::<LittleEndian>(crc32.finalize())?;

		f.seek(SeekFrom::Start(0))?;
		f.write_all(&head)?;

		// Dropping the writer would ignore the error, and a full disk would publish a truncated GMA
		f.flush()?;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::gma::GMAFilePointers;

	fn gma(path: PathBuf, ignore: &[&str]) -> GMAFile {
		GMAFile {
			path,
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
		}
	}

	fn pack(name: &str, ignore: &[&str], files: &[&str], transaction: Transaction) -> Result<Vec<String>, GMAError> {
		let root = std::env::temp_dir().join(format!("gmpublisher_test_{}_{}", std::process::id(), name));
		let src = root.join("src");
		for file in files {
			let path = src.join(file);
			fs::create_dir_all(path.parent().unwrap()).unwrap();
			fs::write(path, file).unwrap();
		}

		let gma = gma(root.join("out.gma"), ignore);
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
	fn packed_files_are_intact() {
		let root = std::env::temp_dir().join(format!("gmpublisher_test_{}_intact", std::process::id()));
		let files = [
			("lua/a.lua", b"hello".to_vec()),
			("lua/empty.lua", vec![]),
			("sound/z.wav", (0..READ_AHEAD_SIZE + 7).map(|i| (i % 251) as u8).collect()),
		];
		let small = (0..READ_AHEAD_FILES * 2).map(|i| (format!("lua/small/{i}.lua"), i.to_string().into_bytes()));
		let files: Vec<(String, Vec<u8>)> = files.map(|(path, contents)| (path.to_string(), contents)).into_iter().chain(small).collect();
		for (path, contents) in &files {
			let path = root.join("src").join(path);
			fs::create_dir_all(path.parent().unwrap()).unwrap();
			fs::write(path, contents).unwrap();
		}

		gma(root.join("out.gma"), &[]).create(root.join("src"), transaction!()).unwrap();
		let bytes = fs::read(root.join("out.gma")).unwrap();
		let mut packed = GMAFile::open(root.join("out.gma")).unwrap();
		packed.entries().unwrap();
		fs::remove_dir_all(root).unwrap();

		let entries = packed.entries.unwrap();
		assert_eq!(entries.len(), files.len());
		for (path, contents) in &files {
			let entry = &entries[path];
			let start = (packed.pointers.entries + entry.index) as usize;
			assert_eq!(&bytes[start..start + entry.size as usize], contents, "{}", path);
			assert_eq!(entry.crc, crc32fast::hash(contents), "{}", path);
		}

		// The time of packing would make every GMA different
		assert_eq!(bytes[13..21], [0; 8]);

		// Like gmad, the GMA ends with its own checksum
		let (gma, crc32) = bytes.split_at(bytes.len() - 4);
		assert_eq!(crc32, crc32fast::hash(gma).to_le_bytes());
	}

	/// Measures how long an addon takes to pack:
	/// `BENCH_ADDON=/path/to/addon cargo test --release bench_packing -- --ignored --nocapture`
	///
	/// Only the first run reads the disk, and only if the files aren't already in the cache of the system.
	#[test]
	#[ignore = "needs an addon"]
	fn bench_packing() {
		let addon = PathBuf::from(std::env::var_os("BENCH_ADDON").expect("Set BENCH_ADDON to the directory of an addon"));
		let root = std::env::temp_dir().join(format!("gmpublisher_test_{}_bench", std::process::id()));
		fs::create_dir_all(&root).unwrap();
		let gma = gma(root.join("out.gma"), &[]);
		whitelist::check(""); // downloads the whitelist, which the app does when it starts
		let runs: Vec<_> = (0..6)
			.map(|_| {
				let transaction = transaction!();
				let started = std::time::Instant::now();
				let result = gma.create(&addon, transaction.clone()).map(|_| started.elapsed());
				transaction.cancel(); // or dropping it reports an error
				result
			})
			.collect();
		let size = fs::metadata(&gma.path).map(|metadata| metadata.len());
		fs::remove_dir_all(&root).unwrap();

		std::println!("{} MB", size.unwrap() / 1_000_000);
		for (i, run) in runs.into_iter().enumerate() {
			std::println!("run {}: {:.2?}", i + 1, run.unwrap());
		}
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
