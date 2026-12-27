use std::{
	fs::{File, OpenOptions},
	io::Write,
	panic::PanicInfo,
	path::Path,
};

use crossbeam::channel::Sender;

use crate::{app_data, ignore};

pub enum LogMessage {
	Stdout(String),
	Stderr(String),
}

lazy_static! {
	static ref LOGS_DIR: std::path::PathBuf = {
		let mut logs = app_data!().temp_dir().to_path_buf();
		logs.push("logs");
		logs
	};
}

/// A log that gets larger than this is set aside at the next start
const MAX_LOG_SIZE: u64 = 1024 * 1024;

/// Opens a log without erasing it, as the reason of a crash is usually looked for after having started gmpublisher again
fn open_log(path: &Path) -> std::io::Result<File> {
	if path.metadata().is_ok_and(|metadata| metadata.len() > MAX_LOG_SIZE) {
		ignore! { std::fs::rename(path, path.with_extension("old.log")) };
	}

	let mut f = OpenOptions::new().append(true).create(true).open(path)?;
	let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
	writeln!(f, "\n=== gmpublisher v{}, {} ===", env!("CARGO_PKG_VERSION"), now)?;
	Ok(f)
}

lazy_static! {
	pub static ref LOG_CHANNEL: Sender<LogMessage> = {
		let (tx, rx) = crossbeam::channel::unbounded();
		std::thread::spawn(move || {
			if let Err(err) = std::fs::create_dir_all(&*LOGS_DIR) {
				return std::eprintln!("Failed to create logs directory: {:#?}", err);
			}

			let mut stdout = match open_log(&LOGS_DIR.join("stdout.log")) {
				Ok(f) => f,
				Err(err) => return std::eprintln!("Failed to open stdout log file: {:#?}", err),
			};
			let mut stderr = match open_log(&LOGS_DIR.join("stderr.log")) {
				Ok(f) => f,
				Err(err) => return std::eprintln!("Failed to open stderr log file: {:#?}", err),
			};

			while let Ok(log) = rx.recv() {
				match log {
					LogMessage::Stdout(log) => {
						ignore! { stdout.write_all(log.as_bytes()) };
						ignore! { stdout.write_all(&[b'\n']) };
					}
					LogMessage::Stderr(log) => {
						ignore! { stderr.write_all(log.as_bytes()) };
						ignore! { stderr.write_all(&[b'\n']) };
					}
				}
			}
		});
		tx
	};
}

#[macro_export]
macro_rules! println {
	($($arg:tt)*) => {
		let log = format!($($arg)*);
		// On the command line, only the result of the command is printed
		if !*crate::cli::CLI_MODE {
			std::println!("{}", &log);
		}
		crate::ignore! { crate::logging::LOG_CHANNEL.send(crate::logging::LogMessage::Stdout(log)) };
	};
}

#[macro_export]
macro_rules! eprintln {
	($($arg:tt)*) => {
		let log = format!($($arg)*);
		std::eprintln!("{}", &log);
		crate::ignore! { crate::logging::LOG_CHANNEL.send(crate::logging::LogMessage::Stderr(log)) };
	};
}

pub fn panic(panic: &PanicInfo) {
	let backtrace = backtrace::Backtrace::new();

	if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(LOGS_DIR.join("stderr.log")) {
		f.sync_data().ok();
		write!(f, "\n\n!!!!!!!!!!!!! PANIC !!!!!!!!!!!!!\n{}\n{:#?}\n\n", panic, &backtrace).ok();
	}

	std::eprintln!("{}\n{:#?}", panic, backtrace);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn logs_are_kept_until_they_are_too_large() {
		let dir = std::env::temp_dir().join(format!("gmpublisher_test_logs_{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("stderr.log");

		std::fs::write(&path, "previous crash").unwrap();
		drop(open_log(&path).unwrap());
		let appended = std::fs::read_to_string(&path).unwrap();

		std::fs::write(&path, vec![b'a'; MAX_LOG_SIZE as usize + 1]).unwrap();
		drop(open_log(&path).unwrap());
		let restarted = path.metadata().unwrap().len();
		let set_aside = dir.join("stderr.old.log").metadata().unwrap().len();
		std::fs::remove_dir_all(&dir).unwrap();

		assert!(appended.starts_with("previous crash\n=== gmpublisher v"));
		assert!(restarted < 100);
		assert_eq!(set_aside, MAX_LOG_SIZE + 1);
	}
}
