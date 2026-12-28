use crate::{
	gma::{GMAEntry, GMAError, GMAFile, GMAFilePointers, GMAMetadata},
	Transaction, GMOD_APP_ID,
};
use image::{DynamicImage, GenericImageView, ImageError, ImageFormat};
use parking_lot::{Condvar, Mutex, RwLock};
use std::{
	fs::File,
	io::{BufReader, Read},
	path::{Path, PathBuf},
	sync::{
		mpsc::{self, Receiver, RecvTimeoutError, SendError, Sender},
		Arc,
	},
	time::{Duration, Instant},
};
use steamworks::{ClientManager, PublishedFileId, SteamError, UpdateStatus, UpdateWatchHandle};

#[cfg(not(target_os = "windows"))]
use std::collections::HashSet;

pub enum PublishError {
	NotWhitelisted(Vec<String>),
	NoEntries,
	DuplicateEntry(String),
	InvalidContentPath,
	MultipleGMAs,
	IconTooLarge,
	IconTooSmall,
	IconInvalidFormat,
	/// Steam would refuse this title, description or changelog
	TextTooLong(String),
	IOError,
	PathIOError(PathBuf),
	GMAError(GMAError),
	SteamError(SteamError),
	ImageError(ImageError),
}
impl std::fmt::Display for PublishError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			PublishError::NotWhitelisted(whitelisted) => write!(f, "ERR_WHITELIST:{}", whitelisted.join("\n")),
			PublishError::NoEntries => write!(f, "ERR_NO_ENTRIES"),
			PublishError::DuplicateEntry(path) => write!(f, "ERR_DUPLICATE_ENTRIES:{}", path),
			PublishError::InvalidContentPath => write!(f, "ERR_INVALID_CONTENT_PATH"),
			PublishError::MultipleGMAs => write!(f, "ERR_MULTIPLE_GMAS"),
			PublishError::IconTooLarge => write!(f, "ERR_ICON_TOO_LARGE"),
			PublishError::IconTooSmall => write!(f, "ERR_ICON_TOO_SMALL"),
			PublishError::IconInvalidFormat => write!(f, "ERR_ICON_INVALID_FORMAT"),
			PublishError::TextTooLong(excerpt) => write!(f, "ERR_TEXT_TOO_LONG:{}", excerpt),
			PublishError::IOError => write!(f, "ERR_IO_ERROR"),
			PublishError::PathIOError(path) => write!(f, "ERR_PATH_IO_ERROR:{}", path.display()),
			PublishError::GMAError(error) => write!(f, "{}", error),
			PublishError::SteamError(error) => write!(f, "ERR_STEAM_ERROR:{}", error),
			PublishError::ImageError(error) => write!(f, "ERR_IMAGE_ERROR:{}", error),
		}
	}
}
impl serde::Serialize for PublishError {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		serializer.serialize_str(&self.to_string())
	}
}
impl From<SteamError> for PublishError {
	fn from(error: SteamError) -> PublishError {
		PublishError::SteamError(error)
	}
}
impl From<GMAError> for PublishError {
	fn from(error: GMAError) -> PublishError {
		PublishError::GMAError(error)
	}
}
impl From<ImageError> for PublishError {
	fn from(error: ImageError) -> PublishError {
		PublishError::ImageError(error)
	}
}
impl From<std::io::Error> for PublishError {
	fn from(error: std::io::Error) -> PublishError {
		eprintln!("I/O error: {}", error); // the interface doesn't show the cause
		PublishError::IOError
	}
}

use super::{unpublished, wait_answer, Steam, ANSWER_TIMEOUT};

/// Steam can say that it isn't handling an upload just before it starts or finishes it, or while it handles another one.
/// After this long without handling any, it has lost it, for example because it was closed.
const LOST_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// The last time Steam was handling an upload, whichever it was
static LAST_UPLOAD_SEEN: Mutex<Option<Instant>> = parking_lot::const_mutex(None);

/// Each upload holds it with the others, except one that has to be alone
static UPLOADS: RwLock<()> = parking_lot::const_rwlock(());

type UploadResult = Result<(PublishedFileId, bool), SteamError>;

pub struct ContentPath(PathBuf);
impl std::ops::Deref for ContentPath {
	type Target = PathBuf;
	fn deref(&self) -> &Self::Target {
		&self.0
	}
}
impl From<ContentPath> for PathBuf {
	fn from(val: ContentPath) -> Self {
		val.0
	}
}
impl ContentPath {
	pub fn new(path: PathBuf) -> Result<ContentPath, PublishError> {
		if !path.is_dir() {
			return Err(PublishError::InvalidContentPath);
		}

		let mut gma_path: Option<PathBuf> = None;
		for path in path.read_dir()?.filter_map(|entry| {
			entry.ok().and_then(|entry| {
				let path = entry.path();
				let extension = path.extension()?;
				if extension == "gma" {
					Some(path)
				} else {
					None
				}
			})
		}) {
			if gma_path.is_some() {
				return Err(PublishError::MultipleGMAs);
			}
			gma_path = Some(path);
		}

		gma_path.map(ContentPath).ok_or(PublishError::NoEntries)
	}
}

const WORKSHOP_ICON_MAX_SIZE: u64 = 1048576;
const WORKSHOP_ICON_MIN_SIZE: u64 = 16;
const WORKSHOP_DEFAULT_ICON: &[u8] = include_bytes!("../../../public/img/gmpublisher_default_icon.png");

pub enum WorkshopIcon {
	Custom {
		image: DynamicImage,
		path: PathBuf,
		format: ImageFormat,
		width: u32,
		height: u32,
		upscale: bool,
	},
	Default,
}
impl WorkshopIcon {
	pub fn can_upscale(width: u32, height: u32, format: ImageFormat) -> bool {
		!matches!(format, ImageFormat::Gif) && ((width < 512 || height < 512) || (width != height))
	}
}
impl WorkshopIcon {
	/// Writes the icon where Steam can read it, which isn't always the case of the original file
	fn into_path(self, dir: &Path) -> Result<PathBuf, PublishError> {
		match self {
			WorkshopIcon::Custom {
				path,
				image,
				width,
				height,
				upscale,
				format,
			} => {
				let staged = dir.join(match format {
					ImageFormat::Png => "icon.png",
					ImageFormat::Gif => "icon.gif",
					_ => "icon.jpg",
				});

				let upscaled = upscale && WorkshopIcon::can_upscale(width, height, format) && {
					let image = image.resize_exact(512, 512, image::imageops::FilterType::CatmullRom);
					image.save_with_format(&staged, format).is_ok()
				};
				if !upscaled {
					std::fs::write(&staged, std::fs::read(path)?)?;
				}

				Ok(staged)
			}
			WorkshopIcon::Default => {
				let staged = dir.join("icon.png");
				std::fs::write(&staged, WORKSHOP_DEFAULT_ICON)?;
				Ok(staged)
			}
		}
	}
}
impl WorkshopIcon {
	pub fn new<P: AsRef<Path>>(path: P, upscale: bool) -> Result<WorkshopIcon, PublishError> {
		let path = path.as_ref();

		let len = path.metadata()?.len();
		if len > WORKSHOP_ICON_MAX_SIZE {
			return Err(PublishError::IconTooLarge);
		} else if len < WORKSHOP_ICON_MIN_SIZE {
			return Err(PublishError::IconTooSmall);
		}

		let file_extension = path.extension().and_then(|x| x.to_str()).unwrap_or("jpg").to_ascii_lowercase();
		let image_format = match file_extension.as_str() {
			"png" => ImageFormat::Png,
			"gif" => ImageFormat::Gif,
			"jpeg" | "jpg" => ImageFormat::Jpeg,
			_ => return Err(PublishError::IconInvalidFormat),
		};

		let image = image::load(BufReader::new(File::open(path)?), image_format)?;
		Ok(WorkshopIcon::Custom {
			path: path.to_path_buf(),
			width: image.width(),
			height: image.height(),
			format: image_format,
			upscale,
			image,
		})
	}
}

/// The directory where an upload is prepared. It is deleted once publishing is over, whatever the outcome.
struct StagingDir(PathBuf);
impl StagingDir {
	/// Each task has its own, as a cancelled one may still be packing. The command line can also run at the same time as the app.
	fn new(transaction: &Transaction) -> Result<StagingDir, PublishError> {
		let name = format!("gmpublisher_publishing_{}_{}", std::process::id(), transaction.id);
		StagingDir::create(&app_data!().staging_dirs(), &name)
	}

	/// Uses the first directory that is writable
	fn create(dirs: &[PathBuf], name: &str) -> Result<StagingDir, PublishError> {
		for dir in dirs {
			let path = dir.join(name);
			std::fs::remove_dir_all(&path).ok(); // left behind by a crash
			match std::fs::create_dir_all(&path) {
				Ok(()) => return Ok(StagingDir(path)),
				Err(error) => {
					eprintln!("Failed to create {}: {}", path.display(), error);
				}
			}
		}
		Err(PublishError::IOError)
	}
}
impl Drop for StagingDir {
	fn drop(&mut self) {
		std::fs::remove_dir_all(&self.0).ok();
	}
}

const DEFAULT_DESCRIPTION: &str = "Uploaded with [url=https://github.com/WilliamVenner/gmpublisher]gmpublisher[/url]";

// The limits of Steam, in bytes
const TITLE_MAX_LEN: usize = 128;
const DESCRIPTION_MAX_LEN: usize = 7999;
const CHANGES_MAX_LEN: usize = 7999;

/// Steamworks panics when Steam refuses a text
fn check_text(text: &str, max_len: usize) -> Result<(), PublishError> {
	if text.len() > max_len || text.contains('\0') {
		let excerpt: String = text.chars().filter(|char| !char.is_control()).take(40).collect();
		return Err(PublishError::TextTooLong(excerpt + "..."));
	}
	Ok(())
}

pub enum WorkshopUpdateType {
	Creation {
		title: String,
		description: Option<String>,
		path: ContentPath,
		tags: Vec<String>,
		addon_type: String,
		preview: PathBuf,
	},
	Update {
		path: ContentPath,
		tags: Vec<String>,
		addon_type: String,
		preview: Option<PathBuf>,
		changes: Option<String>,
	},
}

/// The progress of the current upload step, or `None` if it has to start again from zero.
/// Every step counts from zero, and the progress bar never goes backwards without a reset.
fn step_progress(last_status: &mut UpdateStatus, status: UpdateStatus, progress: u64, total: u64) -> Option<f64> {
	let same_step = std::mem::replace(last_status, status) == status;
	(same_step && total > 0).then(|| progress as f64 / total as f64)
}

/// Runs an upload at the same time as others. Steam doesn't document whether it always accepts that,
/// so an upload that it refuses while there are others is done again, alone, once they are over.
fn upload_with_others<T>(uploads: &RwLock<()>, upload: impl Fn() -> Result<T, PublishError>, waiting: impl FnOnce()) -> Result<T, PublishError> {
	let with_others = uploads.read();
	let result = upload();
	drop(with_others);

	match result {
		Err(PublishError::SteamError(
			SteamError::Generic | SteamError::Busy | SteamError::LockingFailed | SteamError::TooManyPending | SteamError::RateLimitExceeded,
		)) if uploads.try_write().is_none() => {
			waiting();
			let _alone = uploads.write();
			upload()
		}
		result => result,
	}
}

/// The tags of an addon on the Workshop, where its type is one of them
fn workshop_tags(tags: &[String], addon_type: &str) -> Vec<String> {
	let mut tags = tags.to_vec();
	tags.extend(["Addon".to_string(), addon_type.to_string()]);
	tags
}

impl Steam {
	pub fn update(&self, id: PublishedFileId, details: WorkshopUpdateType, transaction: &Transaction) -> Result<bool, PublishError> {
		use WorkshopUpdateType::*;

		self.upload(transaction, |tx| {
			let update = self.client().ugc().start_item_update(GMOD_APP_ID, id);
			let done = move |result| {
				let _ = tx.send(result);
			};

			match &details {
				Creation {
					title,
					description,
					path,
					tags,
					addon_type,
					preview,
				} => update
					.content_path(path)
					.title(title)
					.preview_path(preview)
					.tags(workshop_tags(tags, addon_type), false)
					.description(description.as_deref().unwrap_or(DEFAULT_DESCRIPTION))
					.submit(None, done),

				Update {
					path,
					tags,
					addon_type,
					preview,
					changes,
				} => match preview {
					Some(preview) => update.preview_path(preview),
					None => update,
				}
				.content_path(path)
				.tags(workshop_tags(tags, addon_type), false)
				.submit(changes.as_deref(), done),
			}
		})
	}

	/// Uploads what `start` submits, which it may have to do twice.
	/// Returns whether the user has to accept the Workshop legal agreement.
	fn upload(
		&self,
		transaction: &Transaction,
		start: impl Fn(Sender<UploadResult>) -> UpdateWatchHandle<ClientManager>,
	) -> Result<bool, PublishError> {
		upload_with_others(
			&UPLOADS,
			|| {
				let (tx, rx) = mpsc::channel();
				self.wait_for_update(start(tx), rx, transaction)
			},
			|| {
				transaction.progress_reset();
				transaction.status("queued");
			},
		)
	}

	/// Follows an upload until Steam is done with it
	fn wait_for_update(
		&self,
		update_handle: UpdateWatchHandle<ClientManager>,
		result: Receiver<UploadResult>,
		transaction: &Transaction,
	) -> Result<bool, PublishError> {
		let mut last_status = UpdateStatus::Invalid;
		let started = Instant::now();
		let lost = || LAST_UPLOAD_SEEN.lock().map_or(started, |seen| seen.max(started)).elapsed() >= LOST_UPLOAD_TIMEOUT;
		let result = loop {
			let (status, progress, total) = update_handle.progress();
			if status != UpdateStatus::Invalid {
				*LAST_UPLOAD_SEEN.lock() = Some(Instant::now());
			}
			match status {
				UpdateStatus::Invalid => {}
				UpdateStatus::PreparingConfig => transaction.status("PUBLISH_PREPARING_CONFIG"),
				UpdateStatus::PreparingContent => transaction.status("PUBLISH_PREPARING_CONTENT"),
				UpdateStatus::UploadingContent => transaction.status("PUBLISH_UPLOADING_CONTENT"),
				UpdateStatus::UploadingPreviewFile => transaction.status("PUBLISH_UPLOADING_PREVIEW_FILE"),
				UpdateStatus::CommittingChanges => transaction.status("PUBLISH_COMMITTING_CHANGES"),
			}
			match step_progress(&mut last_status, status, progress, total) {
				Some(progress) => {
					transaction.data(total);
					transaction.progress(progress);
				}
				None => transaction.progress_reset(),
			}

			match result.recv_timeout(Duration::from_millis(50)) {
				Ok(result) => break result,
				Err(RecvTimeoutError::Timeout) if !lost() => {}
				Err(_) => break Err(SteamError::Timeout),
			}
		};

		match result {
			Ok((_, legal_agreement)) => {
				transaction.progress(1.);
				Ok(legal_agreement)
			}
			Err(error) => Err(PublishError::SteamError(error)),
		}
	}

	pub fn publish(&self, details: WorkshopUpdateType, transaction: &Transaction) -> (Option<PublishedFileId>, Result<bool, PublishError>) {
		debug_assert!(matches!(details, WorkshopUpdateType::Creation { .. }));

		let (tx, rx) = mpsc::channel();
		self.client()
			.ugc()
			.create_item(GMOD_APP_ID, steamworks::FileType::Community, move |result| {
				if let Err(SendError(Ok((id, _)))) = tx.send(result) {
					// Too late, the user was already told that it failed: don't leave an empty item on their Workshop.
					// From another thread, since a request can't be made from a callback.
					rayon::spawn(move || steam!().client().ugc().delete_item(id, |_| {}));
				}
			});

		let id = match wait_answer(&rx, ANSWER_TIMEOUT) {
			Ok((id, _)) => id,
			Err(error) => return (None, Err(PublishError::SteamError(error))),
		};

		(Some(id), self.update(id, details, transaction))
	}

	pub fn update_icon(&self, addon_id: PublishedFileId, icon: &Path, transaction: &Transaction) -> Result<bool, PublishError> {
		self.upload(transaction, |tx| {
			self.client()
				.ugc()
				.start_item_update(GMOD_APP_ID, addon_id)
				.preview_path(icon)
				.submit(None, move |result| {
					let _ = tx.send(result);
				})
		})
	}
}

/// A texture that would be much smaller in DXT, the compressed format of the game
#[derive(serde::Serialize)]
pub struct UncompressedTexture {
	path: String,
	/// An estimate, in bytes
	saved: u64,
}

/// Smaller textures have too little to save to be worth a warning
const UNCOMPRESSED_TEXTURE_MIN_SIZE: u64 = 256 * 1024;

/// Estimates how many bytes a texture would lose in DXT5, or in DXT1 if its format has no transparency.
/// Returns `None` if there is nothing to save, or if it can't be read, which packing reports.
/// See https://developer.valvesoftware.com/wiki/VTF_(Valve_Texture_Format)
fn dxt_savings(path: &Path, size: u64) -> Option<u64> {
	if size < UNCOMPRESSED_TEXTURE_MIN_SIZE || !path.extension()?.eq_ignore_ascii_case("vtf") {
		return None;
	}

	let mut header = [0; 56];
	File::open(path).ok()?.read_exact(&mut header).ok()?;
	let format = header.strip_prefix(b"VTF\0")?.last_chunk()?;
	match i32::from_le_bytes(*format) {
		// RGBA8888, ABGR8888, ARGB8888 and BGRA8888: from 32 to 8 bits per pixel
		0 | 1 | 11 | 12 => Some(size / 4 * 3),
		// RGB888, BGR888 and their "bluescreen" variants: from 24 to 4 bits per pixel
		2 | 3 | 9 | 10 => Some(size / 6 * 5),
		// BGRX8888: from 32 to 4 bits per pixel
		16 => Some(size / 8 * 7),
		_ => None,
	}
}

/// Returns the files to publish, their total size, and the textures to compress, starting with those that have the most to save.
/// It runs outside of the main thread, as reading the textures of a large addon would freeze the window.
#[tauri::command(async)]
pub fn verify_whitelist(path: PathBuf, addon_ignore: Vec<String>) -> Result<(Vec<GMAEntry>, u64, Vec<UncompressedTexture>), PublishError> {
	if !path.is_dir() || !path.is_absolute() {
		return Err(PublishError::InvalidContentPath);
	}

	let ignore = with_global_ignore(addon_ignore);

	let mut size = 0;
	let mut failed_extra = false;
	let mut failed = Vec::with_capacity(10);
	let mut files = Vec::new();
	let mut uncompressed = Vec::new();

	#[cfg(not(target_os = "windows"))]
	let mut dedup: HashSet<String> = HashSet::new();

	for file in crate::gma::addon_files(&path, &ignore) {
		let (path, relative_path) = file.map_err(PublishError::PathIOError)?;

		#[cfg(not(target_os = "windows"))]
		{
			if !dedup.insert(relative_path.to_lowercase()) {
				return Err(PublishError::DuplicateEntry(relative_path));
			}
		}

		if !crate::gma::whitelist::check(&relative_path) {
			if failed.len() == 9 {
				failed_extra = true;
				break;
			} else {
				failed.push(relative_path);
			}
		} else if failed.is_empty() {
			let entry_size = path.metadata().map(|metadata| metadata.len()).unwrap_or(0);
			size += entry_size;
			if let Some(saved) = dxt_savings(&path, entry_size) {
				uncompressed.push(UncompressedTexture {
					path: relative_path.clone(),
					saved,
				});
			}
			files.push(GMAEntry {
				path: relative_path,
				size: entry_size,
				crc: 0,
				index: 0,
			});
		}
	}

	if failed.is_empty() {
		if files.is_empty() {
			Err(PublishError::NoEntries)
		} else {
			uncompressed.sort_by_key(|texture| std::cmp::Reverse(texture.saved));
			Ok((files, size, uncompressed))
		}
	} else {
		failed.sort_unstable();

		if failed_extra {
			failed.push("...".to_string());
		}

		Err(PublishError::NotWhitelisted(failed))
	}
}

/// Adds the patterns ignored for every addon to those of one addon
fn with_global_ignore(mut addon_ignore: Vec<String>) -> Vec<String> {
	addon_ignore.extend_from_slice(&app_data!().settings.read().ignore_globs);
	addon_ignore
}

/// An addon to create or to update on the Workshop
pub struct Publication {
	pub content_path: PathBuf,
	pub icon_path: Option<PathBuf>,
	pub title: String,
	/// Only for a new addon
	pub description: Option<String>,
	pub tags: Vec<String>,
	pub addon_type: String,
	pub upscale: bool,
	pub update_id: Option<PublishedFileId>,
	pub changes: Option<String>,
	/// The patterns ignored for this addon only
	pub addon_ignore: Vec<String>,
}
impl Publication {
	/// Returns the id of the addon and whether the user has to accept the Workshop legal agreement
	pub fn run(self, transaction: &Transaction) -> Result<(PublishedFileId, bool), PublishError> {
		if !steam!().initialized() {
			return Err(PublishError::SteamError(SteamError::NoConnection));
		}

		let description = self.description.filter(|description| !description.trim().is_empty());
		if self.update_id.is_none() {
			check_text(&self.title, TITLE_MAX_LEN)?;
			check_text(description.as_deref().unwrap_or_default(), DESCRIPTION_MAX_LEN)?;
		}
		check_text(self.changes.as_deref().unwrap_or_default(), CHANGES_MAX_LEN)?;

		let staging = StagingDir::new(transaction)?;

		let icon = match self.icon_path {
			Some(icon_path) => {
				transaction.status("PUBLISH_PROCESSING_ICON");
				Some(WorkshopIcon::new(icon_path, self.upscale)?)
			}
			None if self.update_id.is_none() => Some(WorkshopIcon::Default),
			None => None,
		};
		let preview = icon.map(|icon| icon.into_path(&staging.0)).transpose()?;

		transaction.status("PUBLISH_PACKING");

		// Apart from the icon, which isn't part of the content
		let content_dir = staging.0.join("content");
		std::fs::create_dir(&content_dir)?;

		let gma = GMAFile {
			// TODO convert to GMAFile::new()
			path: content_dir.join("gmpublisher.gma"),
			size: 0,
			id: None,
			metadata: Some(GMAMetadata::Standard {
				title: self.title.clone(),
				addon_type: self.addon_type.clone(),
				tags: self.tags.clone(),
				ignore: with_global_ignore(self.addon_ignore),
			}),
			entries: None,
			pointers: GMAFilePointers::default(),
			version: 3,
			extracted_name: String::new(),
			modified: None,
			membuffer: None,
		};
		gma.create(&self.content_path, transaction.clone())?;
		let contents = unpublished::gma_contents_checksum(&gma.path)?;

		let path = ContentPath::new(content_dir)?;

		// Steam can't take an upload back, so the task can no longer be cancelled after this point
		if transaction.aborted() {
			return Err(GMAError::Cancelled.into());
		}
		transaction.status("PUBLISH_STARTING");

		if let Some(id) = self.update_id {
			let legal_agreement = steam!().update(
				id,
				WorkshopUpdateType::Update {
					path,
					tags: self.tags,
					addon_type: self.addon_type,
					preview,
					changes: self.changes,
				},
				transaction,
			)?;
			unpublished::published(id, contents);
			return Ok((id, legal_agreement));
		}

		let (id, result) = steam!().publish(
			WorkshopUpdateType::Creation {
				title: self.title,
				description,
				path,
				tags: self.tags,
				addon_type: self.addon_type,
				preview: preview.expect("New addons always have an icon"),
			},
			transaction,
		);
		match (id, result) {
			(Some(id), Ok(legal_agreement)) => {
				unpublished::published(id, contents);
				Ok((id, legal_agreement))
			}
			(id, result) => {
				let error = result.err().unwrap_or(PublishError::SteamError(SteamError::Generic));
				// After a timeout the upload may still have succeeded, so the item isn't deleted
				if !matches!(error, PublishError::SteamError(SteamError::Timeout)) {
					if let Some(id) = id {
						steam!().client().ugc().delete_item(id, |_| {});
					}
				}
				Err(error)
			}
		}
	}
}

/// How many addons are published at the same time. Steam takes several seconds for each one, however small it is.
/// The GMA of each one also takes up space on the disk until it is uploaded.
const PUBLICATIONS_AT_ONCE: usize = 3;

#[derive(Default)]
struct Queue {
	running: Mutex<usize>,
	freed: Condvar,
}

/// The right to publish, given back when it is dropped
struct Turn(Arc<Queue>);
impl Turn {
	/// `waiting` is called if it isn't available immediately
	fn wait(queue: Arc<Queue>, waiting: impl FnOnce()) -> Turn {
		let mut running = queue.running.lock();
		if *running >= PUBLICATIONS_AT_ONCE {
			waiting();
			while *running >= PUBLICATIONS_AT_ONCE {
				queue.freed.wait(&mut running);
			}
		}
		*running += 1;
		drop(running);
		Turn(queue)
	}
}
impl Drop for Turn {
	fn drop(&mut self) {
		*self.0.running.lock() -= 1;
		self.0.freed.notify_one();
	}
}

lazy_static! {
	/// Each publication holds a reference until it is over, even while it waits for its turn
	static ref QUEUE: Arc<Queue> = Arc::default();
}

/// Runs a publication when its turn comes. It returns the page to open if no other publication is left after it.
/// It waits on its own thread, because blocking the threads of rayon would freeze the rest of the app.
fn enqueue<F>(publication: F) -> u32
where
	F: FnOnce(&Transaction) -> Result<Option<String>, PublishError> + Send + 'static,
{
	let transaction = transaction!();
	let id = transaction.id;
	let queue = QUEUE.clone();

	std::thread::spawn(move || {
		let turn = Turn::wait(queue, || transaction.status("queued"));

		// Cancelled while it was waiting
		if transaction.aborted() {
			return;
		}

		let page = match publication(&transaction) {
			Ok(page) => {
				transaction.finished(turbonone!());
				page
			}
			Err(error) => {
				// Does nothing if it was cancelled, or if packing has already reported the error
				transaction.error(error.to_string(), turbonone!());
				None
			}
		};

		// The only reference left is the one of the queue itself
		drop(turn);
		if let Some(page) = page.filter(|_| Arc::strong_count(&QUEUE) == 1) {
			crate::path::open(page);
		}
	});

	id
}

pub const LEGAL_AGREEMENT_URL: &str = "https://steamcommunity.com/workshop/workshoplegalagreement";

#[tauri::command]
pub fn publish_icon(icon_path: PathBuf, upscale: bool, addon_id: PublishedFileId) -> u32 {
	enqueue(move |transaction| {
		if !steam!().initialized() {
			return Err(PublishError::SteamError(SteamError::NoConnection));
		}

		let staging = StagingDir::new(transaction)?;
		let icon = WorkshopIcon::new(icon_path, upscale)?.into_path(&staging.0)?;

		// Steam can't take an upload back, so the task can no longer be cancelled after this point
		if transaction.aborted() {
			return Err(GMAError::Cancelled.into());
		}
		transaction.status("PUBLISH_STARTING");

		if steam!().update_icon(addon_id, &icon, transaction)? {
			crate::path::open(LEGAL_AGREEMENT_URL);
		}
		Ok(None)
	})
}

#[tauri::command]
pub fn publish(
	content_path_src: PathBuf,
	icon_path: Option<PathBuf>,
	title: String,
	description: Option<String>,
	tags: Vec<String>,
	addon_type: String,
	upscale: bool,
	update_id: Option<PublishedFileId>,
	changes: Option<String>,
	addon_ignore: Vec<String>,
) -> u32 {
	enqueue(move |transaction| {
		let publication = Publication {
			content_path: content_path_src.clone(),
			icon_path,
			title,
			description,
			tags,
			addon_type,
			upscale,
			update_id,
			changes,
			addon_ignore: addon_ignore.clone(),
		};
		let (id, legal_agreement) = publication.run(transaction)?;

		if legal_agreement {
			crate::path::open(LEGAL_AGREEMENT_URL);
		}

		{
			let mut settings = app_data!().settings.write();
			settings.my_workshop_local_paths.insert(id, content_path_src);
			// The form saves the patterns itself for an existing addon, but a new one had no id until now
			if update_id.is_none() && !addon_ignore.is_empty() {
				settings.addon_ignore_globs.insert(id, addon_ignore);
			}
		}
		ignore! { app_data!().settings.read().save() };
		app_data!().send();

		// Updating many addons in a row shouldn't open as many pages: only the last one does
		let page = format!("https://steamcommunity.com/sharedfiles/filedetails/?id={}", id.0);
		if update_id.is_none() {
			crate::path::open(page);
			return Ok(None);
		}
		Ok(Some(page))
	})
}

#[tauri::command]
pub fn verify_icon(path: PathBuf) -> Result<(String, bool), PublishError> {
	let WorkshopIcon::Custom { format, width, height, .. } = WorkshopIcon::new(&path, false)? else {
		unreachable!()
	};
	let mime = match format {
		ImageFormat::Png => "png",
		ImageFormat::Gif => "gif",
		_ => "jpeg",
	};
	let base64 = base64::encode(std::fs::read(path)?);
	Ok((
		format!("data:image/{mime};base64,{base64}"),
		WorkshopIcon::can_upscale(width, height, format),
	))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn test_dir(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("gmpublisher_test_{}_{}", name, std::process::id()));
		std::fs::remove_dir_all(&dir).ok();
		std::fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn staging_falls_back_and_cleans_up() {
		let root = test_dir("staging");
		std::fs::write(root.join("not_a_dir"), "").unwrap();

		let staging = StagingDir::create(&[root.join("not_a_dir"), root.join("new")], "task").ok().unwrap();
		assert_eq!(staging.0, root.join("new/task"));

		let icon = WorkshopIcon::Default.into_path(&staging.0).ok().unwrap();
		assert_eq!(std::fs::read(&icon).unwrap(), WORKSHOP_DEFAULT_ICON);

		// The original may be out of reach for Steam
		let custom = root.join("custom.png");
		std::fs::write(&custom, WORKSHOP_DEFAULT_ICON).unwrap();
		let staged = WorkshopIcon::new(&custom, false).and_then(|icon| icon.into_path(&staging.0)).ok().unwrap();
		assert_eq!(staged, staging.0.join("icon.png"));

		drop(staging);
		assert!(!root.join("new/task").exists());
		assert!(StagingDir::create(&[root.join("not_a_dir")], "task").is_err());
		std::fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn long_texts_are_refused() {
		assert!(check_text(&"a".repeat(128), TITLE_MAX_LEN).is_ok());
		// Steam counts bytes, not characters
		assert!(check_text(&"é".repeat(65), TITLE_MAX_LEN).is_err());
		assert!(check_text("a\0b", TITLE_MAX_LEN).is_err());
	}

	#[test]
	fn unwritable_default_icon_is_an_error() {
		let dir = std::env::temp_dir().join(format!("gmpublisher_test_icon_{}", std::process::id()));
		assert!(matches!(WorkshopIcon::Default.into_path(&dir), Err(PublishError::IOError)));

		std::fs::create_dir_all(&dir).unwrap();
		let icon = WorkshopIcon::Default.into_path(&dir).ok().map(|path| std::fs::read(path).unwrap());
		std::fs::remove_dir_all(&dir).unwrap();
		assert_eq!(icon.as_deref(), Some(WORKSHOP_DEFAULT_ICON));
	}

	#[test]
	fn uncompressed_textures_are_detected() {
		let root = test_dir("textures");
		let savings = |name: &str, signature: &[u8], format: i32, size: usize| {
			let mut texture = vec![0; size];
			texture[..4].copy_from_slice(signature);
			texture[52..56].copy_from_slice(&format.to_le_bytes());
			std::fs::write(root.join(name), texture).unwrap();
			dxt_savings(&root.join(name), size as u64)
		};

		const SIZE: usize = 480 * 1024;
		assert_eq!(savings("bgra8888.vtf", b"VTF\0", 12, SIZE), Some(360 * 1024));
		assert_eq!(savings("BGR888.VTF", b"VTF\0", 3, SIZE), Some(400 * 1024));
		assert_eq!(savings("bgrx8888.vtf", b"VTF\0", 16, SIZE), Some(420 * 1024));

		assert_eq!(savings("dxt1.vtf", b"VTF\0", 13, SIZE), None);
		assert_eq!(savings("dxt5.vtf", b"VTF\0", 15, SIZE), None);
		assert_eq!(savings("hdr.vtf", b"VTF\0", 24, SIZE), None);
		assert_eq!(savings("small.vtf", b"VTF\0", 12, 1024), None);
		assert_eq!(savings("not_a_texture.vtf", b"RIFF", 12, SIZE), None);
		assert_eq!(savings("sound.wav", b"VTF\0", 12, SIZE), None);
		assert_eq!(dxt_savings(&root.join("missing.vtf"), SIZE as u64), None);
		std::fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn publications_wait_when_too_many_are_running() {
		let queue: Arc<Queue> = Arc::default();
		let mut turns: Vec<Turn> = (0..PUBLICATIONS_AT_ONCE)
			.map(|_| Turn::wait(queue.clone(), || panic!("there is room")))
			.collect();

		let (tx, rx) = mpsc::channel();
		let waiting = std::thread::spawn({
			let queue = queue.clone();
			move || {
				let _turn = Turn::wait(queue, || tx.send("waiting").unwrap());
				tx.send("running").unwrap();
			}
		});
		assert_eq!(rx.recv(), Ok("waiting"));
		assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Err(RecvTimeoutError::Timeout));

		turns.pop();
		assert_eq!(rx.recv(), Ok("running"));
		waiting.join().unwrap();
		drop(turns);
		assert_eq!(*queue.running.lock(), 0);
	}

	#[test]
	fn refused_uploads_are_done_again_alone() {
		use std::cell::Cell;

		let refuse_first = |uploads: &RwLock<()>, error: SteamError, others_finish: &dyn Fn()| {
			let attempts = Cell::new(0);
			let result = upload_with_others(
				uploads,
				|| {
					attempts.set(attempts.get() + 1);
					match attempts.get() {
						1 => Err(PublishError::SteamError(error)),
						_ => Ok(uploads.try_read().is_none()),
					}
				},
				others_finish,
			);
			(result.ok(), attempts.get())
		};

		let uploads = RwLock::new(());
		let other = Cell::new(Some(uploads.read()));
		assert_eq!(
			refuse_first(&uploads, SteamError::AccessDenied, &|| panic!("others aren't the cause")),
			(None, 1)
		);
		assert_eq!(refuse_first(&uploads, SteamError::LockingFailed, &|| drop(other.take())), (Some(true), 2));
		// There is no other upload left
		assert_eq!(
			refuse_first(&uploads, SteamError::LockingFailed, &|| panic!("nothing to wait for")),
			(None, 1)
		);
	}

	#[test]
	fn progress_restarts_at_each_upload_step() {
		let mut last = UpdateStatus::Invalid;
		assert_eq!(step_progress(&mut last, UpdateStatus::Invalid, 0, 0), None);
		assert_eq!(step_progress(&mut last, UpdateStatus::PreparingContent, 5, 10), None);
		assert_eq!(step_progress(&mut last, UpdateStatus::PreparingContent, 10, 10), Some(1.));
		assert_eq!(step_progress(&mut last, UpdateStatus::UploadingContent, 1, 10), None);
		assert_eq!(step_progress(&mut last, UpdateStatus::UploadingContent, 2, 10), Some(0.2));
		assert_eq!(step_progress(&mut last, UpdateStatus::UploadingContent, 0, 0), None);
	}
}
