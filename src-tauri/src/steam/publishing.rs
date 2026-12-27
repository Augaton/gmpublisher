use crate::{
	gma::{GMAEntry, GMAError, GMAFile, GMAFilePointers, GMAMetadata},
	Transaction, GMOD_APP_ID,
};
use image::{DynamicImage, GenericImageView, ImageError, ImageFormat};
use parking_lot::Mutex;
use std::{
	fs::File,
	io::{BufReader, Read},
	path::{Path, PathBuf},
	sync::{
		mpsc::{self, Receiver, RecvTimeoutError, SendError},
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

use super::{wait_answer, Steam, ANSWER_TIMEOUT};

/// Steam can say that it isn't handling an upload just before it starts or finishes it.
/// After this long, it has lost it, for example because it was closed.
const LOST_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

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

impl Steam {
	pub fn update(&self, id: PublishedFileId, details: WorkshopUpdateType, transaction: &Transaction) -> Result<bool, PublishError> {
		use WorkshopUpdateType::*;

		let (tx, rx) = mpsc::channel();
		let update_handle = match details {
			Creation {
				title,
				description,
				path,
				mut tags,
				addon_type,
				preview,
			} => {
				tags.reserve(tags.len() + 2);
				tags.push("Addon".to_string());
				tags.push(addon_type);

				self.client()
					.ugc()
					.start_item_update(GMOD_APP_ID, id)
					.content_path(&path)
					.title(&title)
					.preview_path(&preview)
					.tags(tags, false)
					.description(description.as_deref().unwrap_or(DEFAULT_DESCRIPTION))
					.submit(None, move |result| {
						let _ = tx.send(result);
					})
			}

			Update {
				path,
				tags,
				addon_type,
				preview,
				changes,
			} => {
				let mut tags = tags;
				tags.reserve(tags.len() + 2);
				tags.push("Addon".to_string());
				tags.push(addon_type);

				let update = self.client().ugc().start_item_update(GMOD_APP_ID, id);
				match preview {
					Some(preview) => update.preview_path(&preview),
					None => update,
				}
				.content_path(&path)
				.tags(tags, false)
				.submit(changes.as_deref(), move |result| {
					let _ = tx.send(result);
				})
			}
		};

		self.wait_for_update(update_handle, rx, transaction)
	}

	/// Follows an upload until Steam is done with it. Returns whether the user has to accept the Workshop legal agreement.
	fn wait_for_update(
		&self,
		update_handle: UpdateWatchHandle<ClientManager>,
		result: Receiver<Result<(PublishedFileId, bool), SteamError>>,
		transaction: &Transaction,
	) -> Result<bool, PublishError> {
		let mut last_status = UpdateStatus::Invalid;
		let mut last_seen = Instant::now();
		let result = loop {
			let (status, progress, total) = update_handle.progress();
			if status != UpdateStatus::Invalid {
				last_seen = Instant::now();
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
				Err(RecvTimeoutError::Timeout) if last_seen.elapsed() < LOST_UPLOAD_TIMEOUT => {}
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
		let (tx, rx) = mpsc::channel();
		let update_handle = self
			.client()
			.ugc()
			.start_item_update(GMOD_APP_ID, addon_id)
			.preview_path(icon)
			.submit(None, move |result| {
				let _ = tx.send(result);
			});

		self.wait_for_update(update_handle, rx, transaction)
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
			(Some(id), Ok(legal_agreement)) => Ok((id, legal_agreement)),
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

lazy_static! {
	/// Publications run one after the other. Each one holds a reference until it is over.
	static ref QUEUE: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
}

/// Runs a publication after those already in the queue.
/// It waits on its own thread, because blocking the threads of rayon would freeze the rest of the app.
fn enqueue<F>(publication: F) -> u32
where
	F: FnOnce(&Transaction) -> Result<(), PublishError> + Send + 'static,
{
	let transaction = transaction!();
	let id = transaction.id;
	let queue = QUEUE.clone();

	std::thread::spawn(move || {
		let _turn = queue.try_lock().unwrap_or_else(|| {
			transaction.status("queued");
			queue.lock()
		});

		// Cancelled while it was waiting
		if transaction.aborted() {
			return;
		}

		match publication(&transaction) {
			Ok(()) => transaction.finished(turbonone!()),
			// Unless it was cancelled, or packing has already reported the error
			Err(error) if !transaction.aborted() => transaction.error(error.to_string(), turbonone!()),
			Err(_) => {}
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
		Ok(())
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

		// Updating many addons in a row shouldn't open as many pages: only the last one does.
		// The two references are the queue itself and this publication.
		if update_id.is_none() || Arc::strong_count(&QUEUE) == 2 {
			crate::path::open(format!("https://steamcommunity.com/sharedfiles/filedetails/?id={}", id.0));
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

		Ok(())
	})
}

#[tauri::command]
pub fn verify_icon(path: PathBuf) -> Result<(String, bool), Transaction> {
	WorkshopIcon::new(&path, false)
		.and_then(|icon| {
			let (prefix, can_upscale) = match icon {
				WorkshopIcon::Custom { format, width, height, .. } => (
					format!(
						"data:image/{};base64,",
						match format {
							ImageFormat::Png => "png",
							ImageFormat::Jpeg => "jpeg",
							ImageFormat::Gif => "gif",
							_ => unreachable!(),
						}
					),
					WorkshopIcon::can_upscale(width, height, format),
				),
				_ => unreachable!(),
			};
			let base64 = base64::encode(std::fs::read(path)?);
			Ok((prefix + &base64, can_upscale))
		})
		.map_err(|error| {
			let transaction = transaction!();
			transaction.error(error.to_string(), turbonone!());
			transaction
		})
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
