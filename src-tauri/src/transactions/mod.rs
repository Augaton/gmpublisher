mod messages;

use lazy_static::lazy_static;
use parking_lot::RwLock;
use rayon::ThreadPool;
use serde::Serialize;
use std::sync::{
	atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
	Arc, Weak,
};
use tauri::ipc::Channel;

use crate::dprintln;

use self::messages::{Messages, TransactionMessage};

lazy_static! {
	static ref TRANSACTIONS: Transactions = Transactions::init();
	static ref TRANSACTIONS_SLAVE: ThreadPool = thread_pool!(1);
}

pub struct Transactions {
	inner: RwLock<Vec<TransactionRef>>,
	id: AtomicU32,
	messages: Messages,
}
impl std::ops::Deref for Transactions {
	type Target = RwLock<Vec<TransactionRef>>;
	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}
impl Transactions {
	fn init() -> Transactions {
		Transactions {
			inner: RwLock::new(Vec::new()),
			id: AtomicU32::new(0),
			messages: Messages::default(),
		}
	}

	pub fn find(&self, transaction_id: u32) -> Option<Transaction> {
		let transactions = self.inner.read();
		if let Ok(pos) = transactions.binary_search_by_key(&transaction_id, |transaction| transaction.id) {
			let transaction = transactions.get(pos).unwrap().upgrade();
			if transaction.is_some() {
				return transaction;
			} else {
				#[cfg(debug_assertions)]
				panic!("Stale transaction found in transactions list");
			}
		}

		None
	}
}

pub struct TransactionRef {
	pub id: u32,
	ptr: Weak<TransactionInner>,
}
impl std::ops::Deref for TransactionRef {
	type Target = Weak<TransactionInner>;
	fn deref(&self) -> &Self::Target {
		&self.ptr
	}
}
impl PartialOrd for TransactionRef {
	fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
		self.id.partial_cmp(&other.id)
	}
}
impl Ord for TransactionRef {
	fn cmp(&self, other: &Self) -> std::cmp::Ordering {
		self.id.cmp(&other.id)
	}
}
impl PartialEq for TransactionRef {
	fn eq(&self, other: &Self) -> bool {
		self.id == other.id
	}
}
impl Eq for TransactionRef {}

/// In steps of 0.1%, as each one is a message to the interface. 100% is 10000.
#[inline(always)]
fn progress_as_int(progress: f64) -> u16 {
	u16::min((progress * 1000.) as u16, 1000) * 10
}

pub type Transaction = Arc<TransactionInner>;
#[derive(Debug)]
pub struct TransactionInner {
	pub id: u32,
	aborted: AtomicBool,
	/// The progress that the interface shows, which only goes backwards when it is reset
	progress: AtomicU16,
}
impl TransactionInner {
	fn emit(&self, message: TransactionMessage) {
		if *crate::cli::CLI_MODE {
			match message {
				TransactionMessage::Status(_, status) => crate::cli::print_status(status),
				TransactionMessage::Error(_, error, data) => crate::cli::print_error(&error, data.as_str()),
				_ => {}
			}
			return;
		}

		TRANSACTIONS.messages.send(message);
	}

	/// Returns false if the transaction was already over, in which case the interface no longer follows it
	fn abort(&self) -> bool {
		if self.aborted.swap(true, Ordering::AcqRel) {
			return false;
		}

		let id = self.id;
		TRANSACTIONS_SLAVE.spawn(move || {
			let mut transactions = TRANSACTIONS.write();
			if let Ok(pos) = transactions.binary_search_by_key(&id, |transaction| transaction.id) {
				transactions.remove(pos);
			}
		});
		true
	}

	pub fn data<D: Serialize + Send + 'static>(&self, data: D) {
		self.emit(TransactionMessage::Data(self.id, json!(data)));
	}

	pub fn status<S: Into<String>>(&self, status: S) {
		self.emit(TransactionMessage::Status(self.id, status.into()))
	}

	pub fn progress(&self, progress: f64) {
		if self.aborted() {
			dprintln!("Tried to progress an aborted transaction!");
		} else {
			let progress = progress_as_int(progress);
			if self.progress.fetch_max(progress, Ordering::AcqRel) < progress {
				self.emit(TransactionMessage::Progress(self.id, progress));
			}
		}
	}

	pub fn progress_reset(&self) {
		if self.aborted() {
			dprintln!("Tried to reset the progress of an aborted transaction!");
		} else if self.progress.swap(0, Ordering::AcqRel) != 0 {
			self.emit(TransactionMessage::ResetProgress((self.id,)));
		}
	}

	pub fn error<S: Into<String>, D: Serialize + Send + 'static>(&self, msg: S, data: D) {
		if !self.abort() {
			return;
		}

		let (msg, data) = (msg.into(), json!(data));
		if !*crate::cli::CLI_MODE {
			eprintln!("Task {} failed: {} {}", self.id, msg, data);
		}
		self.emit(TransactionMessage::Error(self.id, msg, data));
	}

	pub fn finished<D: Serialize + Send + 'static>(&self, data: D) {
		if self.abort() {
			self.emit(TransactionMessage::Finished(self.id, json!(data)));
		}
	}

	pub fn cancel(&self) {
		self.abort();
	}

	pub fn aborted(&self) -> bool {
		self.aborted.load(Ordering::Acquire)
	}
}
impl Drop for TransactionInner {
	fn drop(&mut self) {
		if !self.aborted() {
			self.error("ERR_UNKNOWN", turbonone!());

			#[cfg(debug_assertions)]
			println!("{:#?}", backtrace::Backtrace::new());
		}
	}
}
impl serde::Serialize for TransactionInner {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		serializer.serialize_u64(self.id as u64)
	}
}

pub fn new() -> Transaction {
	let transaction = Arc::new(TransactionInner {
		id: TRANSACTIONS.id.fetch_add(1, Ordering::SeqCst),
		aborted: AtomicBool::new(false),
		progress: AtomicU16::new(0),
	});

	{
		let mut transactions = TRANSACTIONS.write();
		transactions.push(TransactionRef {
			id: transaction.id,
			ptr: Arc::downgrade(&transaction),
		});
		transactions.reserve(1);
	}

	transaction
}

#[macro_export]
macro_rules! transaction {
	() => {
		crate::transactions::new()
	};
}

#[tauri::command]
pub fn cancel_transaction(id: u32) {
	if let Some(transaction) = TRANSACTIONS.find(id) {
		transaction.cancel();
	}
}

#[tauri::command]
pub fn transaction_channel(channel: Channel<TransactionMessage>) {
	TRANSACTIONS.messages.connect(channel);
}
